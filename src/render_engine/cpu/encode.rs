// SPDX-License-Identifier: GPL-3.0-only

//! Conversion of accumulated buckets to display pixels and to the linear frame a denoiser takes.

use super::*;

pub(super) fn encode_image(
    buckets: &[Bucket],
    settings: &Scene<'_>,
    request: &Request,
    completed: u32,
    cancel: &AtomicBool,
    mut progress: impl FnMut(f32),
) -> Result<image::RgbaImage, String> {
    let inverse = 1.0 / completed as f32;
    let width = request.width as usize;
    let pixels = width * request.height as usize;
    let mut rgba = vec![0; pixels * 4];
    let mut encoded = 0;
    for bucket in buckets {
        if cancel.load(Ordering::Relaxed) {
            return Err("Render cancelled".into());
        }
        for (row, values) in bucket.pixels.chunks_exact(bucket.width).enumerate() {
            let start = ((bucket.y + row) * width + bucket.x) * 4;
            let output = &mut rgba[start..start + bucket.width * 4];
            for (value, pixel) in values.iter().zip(output.chunks_exact_mut(4)) {
                pixel.copy_from_slice(&encode_pixel(value, settings, inverse));
            }
        }
        encoded += bucket.pixels.len();
        progress(encoded as f32 / pixels as f32);
    }
    image::RgbaImage::from_raw(request.width, request.height, rgba)
        .ok_or("Invalid CPU image buffer".into())
}

pub(super) fn hdr_frame(buckets: &[Bucket], settings: &Scene<'_>, request: &Request, completed: u32) -> HdrFrame {
    let inverse = 1.0 / completed.max(1) as f32;
    let width = request.width as usize;
    let pixels = width * request.height as usize;
    let mut color = vec![[0.0; 3]; pixels];
    let mut albedo = vec![[0.0; 3]; pixels];
    let mut normal = vec![[0.0; 3]; pixels];
    let mut alpha = vec![0u8; pixels];
    for bucket in buckets {
        for (row, (values, guides)) in bucket.pixels.chunks_exact(bucket.width)
            .zip(bucket.guides.chunks_exact(bucket.width)).enumerate()
        {
            let start = (bucket.y + row) * width + bucket.x;
            for (column, (value, guide)) in values.iter().zip(guides).enumerate() {
                let coverage = (value[3] * inverse).clamp(0.0, 1.0);
                let factor = inverse / coverage.max(0.00001);
                let index = start + column;
                color[index] = [value[0], value[1], value[2]].map(|channel| channel * factor);
                albedo[index] = [guide[0], guide[1], guide[2]].map(|channel| channel * inverse);
                normal[index] = [guide[3], guide[4], guide[5]].map(|channel| channel * inverse);
                alpha[index] = (coverage * 255.0).round() as u8;
            }
        }
    }
    HdrFrame::new(request.width, request.height, color, albedo, normal, alpha, settings.contrast, settings.uniforms.to_vec())
}

pub(super) fn encode_pixel(value: &[f32; 4], settings: &Scene<'_>, inverse: f32) -> [u8; 4] {
    let alpha = (value[3] * inverse).clamp(0.0, 1.0);
    let factor = inverse / alpha.max(0.00001);
    let input = [value[0], value[1], value[2]].map(|channel| channel * factor);
    let [r, g, b] = color::encode(input, settings.contrast, settings.uniforms);
    [r, g, b, (alpha * 255.0).round() as u8]
}
