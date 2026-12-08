// SPDX-License-Identifier: GPL-3.0-only

//! Progressive PNG preview of the CPU render: types handed to the consumer and the
//! reduction, tiling and cropping helpers used by `paint`.

use super::*;

/// What a progressive PNG preview hands out: the image so far and, when the consumer asked
/// for it, the reduced linear colour with guides so it can denoise the preview.
pub struct PreviewFrame {
    /// `None` when only the working buckets changed.
    pub image: Option<image::RgbaImage>,
    pub hdr: Option<HdrFrame>,
    /// The buckets being traced now, as `[x0, y0, x1, y1]` fractions of the image.
    pub active: Vec<[f32; 4]>,
    /// The region the viewer is zoomed into, at the render's own resolution.
    pub detail: Option<PreviewDetail>,
}

/// A crop of the accumulated image at full resolution, for a zoomed preview (1:1).
pub struct PreviewDetail {
    /// `[x0, y0, x1, y1]` fractions of the image that `image` covers.
    pub region: [f32; 4],
    pub image: image::RgbaImage,
    /// The same crop in linear colour with guides, when the consumer can denoise it.
    pub hdr: Option<HdrFrame>,
}

/// The region of the image the viewer wants at full resolution, set by the app and read by
/// the render between passes. `None`: the reduced preview is enough.
#[derive(Default)]
pub struct PreviewView {
    region: Mutex<Option<[f32; 4]>>,
    version: AtomicU32,
}

impl PreviewView {
    pub fn set(&self, region: Option<[f32; 4]>) {
        *self.region.lock().unwrap() = region;
        self.version.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn get(&self) -> (u32, Option<[f32; 4]>) {
        (self.version.load(Ordering::Relaxed), *self.region.lock().unwrap())
    }
}

/// What the workers tell the preview: a bucket started, or finished (with its reduced pixels
/// in the first pass, so the preview fills in bucket by bucket).
pub(super) enum PreviewEvent {
    Started([usize; 4]),
    Done([usize; 4], Option<(u32, u32, image::RgbaImage)>),
}

/// The consumer of a progressive preview. `send` gets an image after a pass, at most once a
/// second; `wants_hdr` is asked at the end of every pass and, when true, `send` gets the guided
/// frame at once (a denoiser that is free).
pub struct Preview<'a> {
    pub send: &'a mut dyn FnMut(PreviewFrame),
    pub wants_hdr: &'a dyn Fn() -> bool,
    pub view: &'a PreviewView,
}

/// Longest side of the progressive PNG preview; larger renders are sampled down to it.
pub const PREVIEW_MAX_SIDE: u32 = 1024;
pub(super) const PREVIEW_INTERVAL: Duration = Duration::from_secs(1);

/// Size of the preview and the pixel step that reaches it.
pub(super) fn preview_size(width: u32, height: u32) -> (u32, u32, usize) {
    let step = width.max(height).div_ceil(PREVIEW_MAX_SIDE).max(1);
    (width.div_ceil(step), height.div_ceil(step), step as usize)
}

/// The finished first-pass pixels of a bucket that the preview keeps (every `step`-th),
/// with the corner they go to in the preview.
pub(super) fn preview_tile(bucket: &Bucket, step: usize, settings: &Scene<'_>) -> Option<(u32, u32, image::RgbaImage)> {
    let rows = bucket.pixels.len() / bucket.width;
    let columns: Vec<usize> = (bucket.x..bucket.x + bucket.width).filter(|x| x % step == 0).collect();
    let lines: Vec<usize> = (bucket.y..bucket.y + rows).filter(|y| y % step == 0).collect();
    if columns.is_empty() || lines.is_empty() {
        return None;
    }
    let mut tile = image::RgbaImage::new(columns.len() as u32, lines.len() as u32);
    for (ty, y) in lines.iter().enumerate() {
        for (tx, x) in columns.iter().enumerate() {
            let value = &bucket.pixels[(y - bucket.y) * bucket.width + (x - bucket.x)];
            tile.put_pixel(tx as u32, ty as u32, image::Rgba(encode_pixel(value, settings, 1.0)));
        }
    }
    Some(((columns[0] / step) as u32, (lines[0] / step) as u32, tile))
}

/// The linear colour and guides of every `step`-th pixel, for denoising the preview.
pub(super) fn preview_hdr(
    buckets: &[Bucket], settings: &Scene<'_>, completed: u32,
    rect: (u32, u32, u32, u32), step: usize,
) -> HdrFrame {
    let (rect_x, rect_y, rect_width, rect_height) = (rect.0 as usize, rect.1 as usize, rect.2 as usize, rect.3 as usize);
    let (width, height) = (rect_width.div_ceil(step) as u32, rect_height.div_ceil(step) as u32);
    let inverse = 1.0 / completed.max(1) as f32;
    let pixels = width as usize * height as usize;
    let (mut color, mut albedo, mut normal) = (vec![[0.0; 3]; pixels], vec![[0.0; 3]; pixels], vec![[0.0; 3]; pixels]);
    let mut alpha = vec![0u8; pixels];
    for bucket in buckets {
        let bucket_rows = bucket.pixels.len() / bucket.width;
        if bucket.x >= rect_x + rect_width || bucket.x + bucket.width <= rect_x
            || bucket.y >= rect_y + rect_height || bucket.y + bucket_rows <= rect_y
        {
            continue;
        }
        for (row, (values, guides)) in bucket.pixels.chunks_exact(bucket.width)
            .zip(bucket.guides.chunks_exact(bucket.width)).enumerate()
        {
            let y = bucket.y + row;
            if y < rect_y || y >= rect_y + rect_height || (y - rect_y) % step != 0 { continue; }
            for (column, (value, guide)) in values.iter().zip(guides).enumerate() {
                let x = bucket.x + column;
                if x < rect_x || x >= rect_x + rect_width || (x - rect_x) % step != 0 { continue; }
                let coverage = (value[3] * inverse).clamp(0.0, 1.0);
                let factor = inverse / coverage.max(0.00001);
                let index = ((y - rect_y) / step) * width as usize + (x - rect_x) / step;
                color[index] = [value[0], value[1], value[2]].map(|channel| channel * factor);
                albedo[index] = [guide[0], guide[1], guide[2]].map(|channel| channel * inverse);
                normal[index] = [guide[3], guide[4], guide[5]].map(|channel| channel * inverse);
                alpha[index] = (coverage * 255.0).round() as u8;
            }
        }
    }
    HdrFrame::new(width, height, color, albedo, normal, alpha, settings.contrast, settings.uniforms.to_vec())
}

/// The pixel rectangle `(x, y, width, height)` of a region given as image fractions, rounded
/// outwards and at least one pixel.
pub(super) fn pixel_rect(width: u32, height: u32, region: [f32; 4]) -> (u32, u32, u32, u32) {
    let low = |fraction: f32, size: u32| ((fraction.clamp(0.0, 1.0) * size as f32).floor() as u32).min(size - 1);
    let (x0, y0) = (low(region[0], width), low(region[1], height));
    let x1 = ((region[2].clamp(0.0, 1.0) * width as f32).ceil() as u32).clamp(x0 + 1, width);
    let y1 = ((region[3].clamp(0.0, 1.0) * height as f32).ceil() as u32).clamp(y0 + 1, height);
    (x0, y0, x1 - x0, y1 - y0)
}

/// A full-resolution crop of `snapshot` for `region`, with the region it really covers.
pub(super) fn crop_detail(snapshot: &image::RgbaImage, region: [f32; 4], hdr: Option<HdrFrame>) -> PreviewDetail {
    let (width, height) = (snapshot.width(), snapshot.height());
    let (x, y, crop_width, crop_height) = pixel_rect(width, height, region);
    PreviewDetail {
        region: [
            x as f32 / width as f32, y as f32 / height as f32,
            (x + crop_width) as f32 / width as f32, (y + crop_height) as f32 / height as f32,
        ],
        image: image::imageops::crop_imm(snapshot, x, y, crop_width, crop_height).to_image(),
        hdr,
    }
}

/// The accumulated colour of every `step`-th pixel, with the final image's colour management.
pub(super) fn preview_image(buckets: &[Bucket], settings: &Scene<'_>, request: &Request, completed: u32) -> image::RgbaImage {
    let (width, height, step) = preview_size(request.width, request.height);
    let inverse = 1.0 / completed.max(1) as f32;
    let mut image = image::RgbaImage::new(width, height);
    for bucket in buckets {
        for (row, values) in bucket.pixels.chunks_exact(bucket.width).enumerate() {
            let y = bucket.y + row;
            if y % step != 0 { continue; }
            for (column, value) in values.iter().enumerate() {
                let x = bucket.x + column;
                if x % step == 0 {
                    image.put_pixel((x / step) as u32, (y / step) as u32, image::Rgba(encode_pixel(value, settings, inverse)));
                }
            }
        }
    }
    image
}
