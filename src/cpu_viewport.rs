// SPDX-License-Identifier: GPL-3.0-only

use std::{sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc}, time::{Duration, Instant}};

use mengervibes::render_engine::{CpuDirect, HdrFrame, ViewportRequest, ViewportSession};

use crate::{denoise, viewport_denoise::snapshot_due};

/// Timings of one OIDN run, as the worker measured them.
struct DenoiseTiming {
    prepare_ms: f64,
    oidn_ms: f64,
    filtered_at: Instant,
}

/// The denoised pass on screen, for the Performance panel.
pub(super) struct CpuPresented {
    pub samples: u32,
    pub shown_at: u32,
    pub prepare_ms: f64,
    pub oidn_ms: f64,
    pub present_ms: f64,
}

/// An OIDN run on a snapshot of the refinement, off the UI thread.
struct DenoiseJob {
    result: mpsc::Receiver<Result<(image::RgbaImage, DenoiseTiming), String>>,
    cancel: Arc<AtomicBool>,
    samples: u32,
}

#[derive(Default)]
pub(super) struct CpuViewport {
    denoise: Option<denoise::Backend>,
    denoise_interval: u32,
    job: Option<DenoiseJob>,
    /// The newest due snapshot, waiting for the running job to finish.
    pending: Option<(HdrFrame, u32)>,
    last_started: u32,
    seen_samples: u32,
    /// A denoised image is on screen; noisy refinement frames no longer replace it.
    denoised: bool,
    denoised_info: Option<CpuPresented>,
    target: u32,
    refining: bool,
    still_started: Option<Instant>,
    still_elapsed: Option<Duration>,
    /// Size and render time of the last navigation frame.
    navigation_stats: Option<([u32; 2], f64)>,
    denoise_error: Option<String>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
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
    pub fn poll(&mut self, ctx: &egui::Context, budget_ms: u32, target: u32) {
        self.target = target;
        self.poll_denoise(ctx);
        let Some(frame) = self.session.poll() else {
            return;
        };
        // Fewer samples than the last frame: a new refinement began, so older snapshots are stale.
        if frame.completed_samples < self.seen_samples {
            self.reset_denoise();
            self.start_still_timer();
        }
        self.seen_samples = frame.completed_samples;
        self.finish_still_timer();
        let completed = frame.completed_samples;
        let hdr = frame.hdr;
        let image = frame.image;
        if let Some([x, y, width, height]) = frame.latest_bucket {
            let uv = |x, y| egui::pos2(x as f32 / image.width() as f32, y as f32 / image.height() as f32);
            self.bucket_rect = Some(egui::Rect::from_min_max(uv(x, y), uv(x + width, y + height)));
            // With a denoised image on screen only the tile outline shows progress: the tiles'
            // own pixels are one unfiltered sample.
            if self.denoise.is_some() && self.denoised {
                self.bucket_overlay = None;
                return;
            }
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
            if self.session.last_frame_mode == Some(mengervibes::render_engine::ViewportMode::Navigation) {
                self.navigation_stats = Some(([image.width(), image.height()], f64::from(ms)));
            }
            let edge = self.navigation_edge.unwrap_or(96);
            // Within about 17 % of the budget the size stays, so it does not hunt every frame.
            let budget = budget_ms.max(1) as f32;
            if !self.coasting && !(budget * 0.83..=budget * 1.17).contains(&ms) {
                let scale = (budget / ms.max(1.0)).sqrt().clamp(0.75, 1.25);
                self.navigation_edge = Some(((edge as f32 * scale).round() as u32).clamp(48, 512));
            }
        }
        if let (Some(backend), Some(hdr)) = (self.denoise, hdr) {
            if self.denoise_error.is_none()
                && snapshot_due(self.last_started, completed, target, self.denoise_interval.max(1))
            {
                self.pending = Some((hdr, completed));
            }
            self.start_denoise(backend);
            // Keep the denoised image until the next one is ready.
            if self.denoised {
                return;
            }
        }
        self.show(ctx, image);
    }

    fn show(&mut self, ctx: &egui::Context, image: image::RgbaImage) {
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

    /// OIDN on the CPU viewport: the backend (or `None` for off) and the interval in samples.
    pub fn set_denoise(&mut self, backend: Option<denoise::Backend>, interval: u32) {
        if self.denoise != backend {
            self.reset_denoise();
        }
        self.denoise = backend;
        self.denoise_interval = interval;
    }

    fn reset_denoise(&mut self) {
        if let Some(job) = self.job.take() {
            job.cancel.store(true, Ordering::Relaxed);
        }
        self.pending = None;
        self.last_started = 0;
        self.denoised = false;
        self.denoised_info = None;
        self.denoise_error = None;
    }

    fn start_still_timer(&mut self) {
        self.still_started = Some(Instant::now());
        self.still_elapsed = None;
    }

    /// Stops the still timer once the last pass is on screen (denoised when OIDN is on).
    fn finish_still_timer(&mut self) {
        let Some(started) = self.still_started else { return; };
        if self.still_elapsed.is_some() || self.target == 0 || self.seen_samples < self.target { return; }
        let on_screen = self.denoise.is_none() || self.denoise_error.is_some()
            || self.denoised_info.as_ref().is_some_and(|info| info.samples >= self.target);
        if on_screen { self.still_elapsed = Some(started.elapsed()); }
    }

    /// Elapsed still time: first refinement pass to the last one shown, live while it runs.
    pub fn still_time(&self) -> Option<Duration> {
        self.still_elapsed.or_else(|| self.still_started.map(|started| started.elapsed()))
    }

    pub fn navigation_stats(&self) -> Option<([u32; 2], f64)> { self.navigation_stats }

    pub fn completed_passes(&self) -> u32 { self.seen_samples }

    pub fn presented(&self) -> Option<&CpuPresented> { self.denoised_info.as_ref() }

    pub fn denoise_error(&self) -> Option<&str> { self.denoise_error.as_deref() }

    /// The running OIDN job, if any: samples and device.
    pub fn denoise_running(&self) -> Option<(u32, denoise::Backend)> {
        Some((self.job.as_ref()?.samples, self.denoise?))
    }

    fn start_denoise(&mut self, backend: denoise::Backend) {
        if self.job.is_some() || self.denoise_error.is_some() {
            return;
        }
        let Some((hdr, samples)) = self.pending.take() else { return; };
        let Some(wake) = self.wake.clone() else { return; };
        self.last_started = samples;
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let (send, result) = mpsc::channel();
        self.job = Some(DenoiseJob { result, cancel, samples });
        std::thread::spawn(move || {
            let output = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let started = Instant::now();
                let frame = denoise::Frame::from_hdr(&hdr)?;
                let prepared = Instant::now();
                let color = frame.filter_color(backend, &worker_cancel)?;
                let filtered_at = Instant::now();
                let timing = DenoiseTiming {
                    prepare_ms: (prepared - started).as_secs_f64() * 1000.0,
                    oidn_ms: (filtered_at - prepared).as_secs_f64() * 1000.0,
                    filtered_at,
                };
                Ok((hdr.encode(&color), timing))
            })).unwrap_or_else(|_| Err("CPU viewport denoising failed unexpectedly".to_string()));
            let _ = send.send(output);
            wake();
        });
    }

    fn poll_denoise(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.job else { return; };
        let result = match job.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err("CPU viewport denoising worker disconnected".into()),
        };
        let (stale, samples) = (job.cancel.load(Ordering::Relaxed), job.samples);
        self.job = None;
        if stale {
            return;
        }
        match result {
            Ok((image, timing)) => {
                self.denoised = true;
                self.show(ctx, image);
                self.denoised_info = Some(CpuPresented {
                    samples, shown_at: self.seen_samples,
                    prepare_ms: timing.prepare_ms, oidn_ms: timing.oidn_ms,
                    present_ms: timing.filtered_at.elapsed().as_secs_f64() * 1000.0,
                });
                self.finish_still_timer();
            }
            Err(error) => self.denoise_error = Some(error),
        }
        if let Some(backend) = self.denoise {
            self.start_denoise(backend);
        }
    }

    pub fn update(
        &mut self,
        request: ViewportRequest,
        threads: Option<usize>,
        coasting: bool,
        wake: impl Fn() + Send + Sync + 'static,
    ) {
        self.coasting = coasting;
        if request.mode == mengervibes::render_engine::ViewportMode::Navigation {
            self.refining = false;
            self.still_started = None;
            self.still_elapsed = None;
        } else if !self.refining {
            self.refining = true;
            self.start_still_timer();
        }
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
        self.wake = Some(wake.clone());
        if request.mode == mengervibes::render_engine::ViewportMode::Navigation {
            self.reset_denoise();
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
                guides: self.denoise.is_some(),
            },
            request,
            move || wake(),
        );
    }

    pub fn clear(&mut self) {
        self.reset_denoise();
        self.seen_samples = 0;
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
