// SPDX-License-Identifier: GPL-3.0-only

use mengervibes::render_engine::{CpuDirect, ViewportRequest, ViewportSession};

#[derive(Default)]
pub(super) struct CpuViewport {
    pub(super) session: ViewportSession<CpuDirect>,
    texture: Option<egui::TextureHandle>,
    bucket_overlay: Option<egui::TextureHandle>,
    bucket_rect: Option<egui::Rect>,
    image: Option<image::RgbaImage>,
    navigation_edge: Option<u32>,
    coasting: bool,
    keep_navigation_frame: bool,
}

impl CpuViewport {
    /// `budget_ms` is the shared Pass budget: the time a moving frame should take.
    pub fn poll(&mut self, ctx: &egui::Context, budget_ms: u32) {
        let Some(frame) = self.session.poll() else {
            return;
        };
        let image = frame.image;
        if let Some([x, y, width, height]) = frame.latest_bucket {
            let uv = |x, y| egui::pos2(x as f32 / image.width() as f32, y as f32 / image.height() as f32);
            self.bucket_rect = Some(egui::Rect::from_min_max(uv(x, y), uv(x + width, y + height)));
            let pixels = egui::ColorImage::from_rgba_unmultiplied(
                [image.width() as usize, image.height() as usize],
                image.as_raw(),
            );
            if let Some(texture) = &mut self.bucket_overlay {
                texture.set(pixels, egui::TextureOptions::NEAREST);
            } else {
                self.bucket_overlay =
                    Some(ctx.load_texture("CPU buckets", pixels, egui::TextureOptions::NEAREST));
            }
            return;
        }
        self.bucket_overlay = None;
        self.bucket_rect = None;
        if self.session.last_frame_mode == Some(mengervibes::render_engine::ViewportMode::Refine)
            && frame.completed_samples == 0
            && self.image.as_ref().is_some_and(|previous| {
                self.keep_navigation_frame
                    || previous.width().max(previous.height()) > image.width().max(image.height())
            })
        {
            return;
        }
        if let Some(latency) = self.session.last_navigation_latency {
            let latency_ms = latency.as_secs_f32() * 1000.0;
            // The latency is rounded up to the next UI frame, so steer by the worker's own time.
            let ms = self
                .session
                .last_navigation_render
                .map_or(latency_ms, |render| render.as_secs_f32() * 1000.0);
            let edge = self.navigation_edge.unwrap_or(96);
            // Within about 17 % of the budget the size stays, so it does not hunt every frame.
            let budget = budget_ms.max(1) as f32;
            if !self.coasting && !(budget * 0.83..=budget * 1.17).contains(&ms) {
                let scale = (budget / ms.max(1.0)).sqrt().clamp(0.75, 1.25);
                self.navigation_edge = Some(((edge as f32 * scale).round() as u32).clamp(48, 512));
            }
        }
        let pixels = egui::ColorImage::from_rgba_unmultiplied(
            [image.width() as usize, image.height() as usize],
            image.as_raw(),
        );
        if let Some(texture) = &mut self.texture {
            texture.set(pixels, egui::TextureOptions::LINEAR);
        } else {
            self.texture =
                Some(ctx.load_texture("CPU viewport", pixels, egui::TextureOptions::LINEAR));
        }
        self.image = Some(image);
    }

    pub fn update(
        &mut self,
        request: ViewportRequest,
        threads: Option<usize>,
        coasting: bool,
        wake: impl Fn() + Send + 'static,
    ) {
        self.coasting = coasting;
        if request.mode == mengervibes::render_engine::ViewportMode::Navigation {
            self.keep_navigation_frame = coasting;
            self.bucket_overlay = None;
            self.bucket_rect = None;
        }
        let navigation_edge =
            if request.mode == mengervibes::render_engine::ViewportMode::Navigation {
                self.navigation_edge
            } else {
                None
            };
        let reuse_navigation_frame = request.mode
            == mengervibes::render_engine::ViewportMode::Refine
            && self.keep_navigation_frame
            && self.image.is_some();
        self.session.update(
            CpuDirect {
                threads,
                navigation_edge,
                reuse_navigation_frame,
            },
            request,
            wake,
        );
    }

    pub fn clear(&mut self) {
        self.session.clear();
        self.texture = None;
        self.bucket_overlay = None;
        self.bucket_rect = None;
        self.image = None;
        self.navigation_edge = None;
        self.coasting = false;
        self.keep_navigation_frame = false;
    }

    pub fn paint(&self, painter: &egui::Painter, rect: egui::Rect) {
        for texture in [&self.texture, &self.bucket_overlay].into_iter().flatten() {
            painter.image(
                texture.id(),
                rect,
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
        if let Some(bucket) = self.bucket_rect {
            let position = |uv: egui::Pos2| rect.min + uv.to_vec2() * rect.size();
            painter.rect_stroke(
                egui::Rect::from_min_max(position(bucket.min), position(bucket.max)),
                0.0,
                egui::Stroke::new(1.0_f32, egui::Color32::WHITE),
                egui::StrokeKind::Inside,
            );
        }
    }

    pub fn image(&self) -> Option<image::RgbaImage> {
        self.image.clone()
    }

    pub fn has_image(&self) -> bool {
        self.texture.is_some()
    }
}
