// SPDX-License-Identifier: GPL-3.0-only

use std::{path::{Path, PathBuf}, sync::{Arc, OnceLock, atomic::{AtomicBool, Ordering}, mpsc::Sender}};

use mengervibes::{math_graph::{Id, Project}, render_engine::{self, HdrFrame, PngTarget, Preview, PreviewDetail, PreviewFrame, PreviewView}};
use crate::{denoise, gpu_render::still::{GpuStill, Pipelines, Request}};

pub enum Update {
    Compiling(f32),
    Progress(f32),
    Denoising(denoise::Backend),
    /// The image accumulated so far (CPU PNG renders only), reduced for display.
    Preview(image::RgbaImage),
    /// The buckets being traced, as `[x0, y0, x1, y1]` fractions of the image.
    PreviewBuckets(Vec<[f32; 4]>),
    /// A full-resolution crop for a zoomed preview, and the region of the image it covers.
    PreviewDetail(image::RgbaImage, [f32; 4]),
    /// OIDN started filtering a preview.
    PreviewDenoising,
    /// OIDN finished a preview (`None`: it failed or was cancelled).
    PreviewDenoised(Option<image::RgbaImage>),
    Finished(Result<PathBuf, String>),
}

pub fn spawn_gpu(project: Arc<Project>, tree: Id, device: wgpu::Device, queue: wgpu::Queue, pipelines: Arc<OnceLock<Pipelines>>, source: Arc<str>, request: Request, name: String, cancel: Arc<AtomicBool>, updates: Sender<Update>, window: Arc<winit::window::Window>) {
    std::thread::spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if cancel.load(Ordering::Relaxed) { return Err("Render cancelled".into()); }
            let pipelines = pipelines.get_or_init(|| {
                Pipelines::with_progress(&device, &queue, source, |fraction| {
                    let _ = updates.send(Update::Compiling(fraction));
                    window.request_redraw();
                })
            });
            let _ = updates.send(Update::Progress(0.0));
            window.request_redraw();
            let backend = GpuStill { device: &device, queue: &queue, pipelines, tree, options: &request };
            render_engine::render_png(&backend, &project, &request.shared(),
                PngTarget::Directory(Path::new("renders"), &name), &cancel, |fraction| {
                let update = match request.denoise {
                    Some(backend) if fraction == 1.0 => Update::Denoising(backend),
                    _ => Update::Progress(fraction),
                };
                let _ = updates.send(update);
                window.request_redraw();
            })
        })).unwrap_or_else(|_| Err("Render failed unexpectedly".into()));
        let _ = updates.send(Update::Finished(outcome));
        window.request_redraw();
    });
}

pub(super) fn spawn_cpu(
    project: Arc<mengervibes::math_graph::Project>, request: render_engine::Request, name: String,
    threads: Option<usize>, denoise: Option<denoise::Backend>,
    cancel: Arc<AtomicBool>, updates: Sender<Update>, window: Arc<winit::window::Window>,
    view: Arc<PreviewView>,
) {
    std::thread::spawn(move || {
        let target = PngTarget::Directory(Path::new("renders"), &name);
        let progress = |fraction| {
            let _ = updates.send(Update::Progress(fraction));
            window.request_redraw();
        };
        // No preview while the window is minimized: nobody sees it.
        let minimized = || window.is_minimized().unwrap_or(false);
        // With OIDN, a preview is filtered on its own thread at the end of a pass when the
        // previous filtering is done (at least a second apart); otherwise it is simply skipped.
        let busy = Arc::new(AtomicBool::new(false));
        let denoised_once = Arc::new(AtomicBool::new(false));
        let last_filter = std::cell::Cell::new(None::<std::time::Instant>);
        let wants_hdr = || denoise.is_some() && !minimized() && !busy.load(Ordering::Relaxed)
            && last_filter.get().is_none_or(|at| at.elapsed() >= std::time::Duration::from_secs(1));
        let mut send = |frame: PreviewFrame| {
            if minimized() { return; }
            let PreviewFrame { image, hdr, active, detail } = frame;
            let _ = updates.send(Update::PreviewBuckets(active));
            window.request_redraw();
            let start_filter = |hdr: HdrFrame, backend, region| {
                busy.store(true, Ordering::Relaxed);
                last_filter.set(Some(std::time::Instant::now()));
                spawn_preview_filter(hdr, backend, region, updates.clone(), window.clone(), cancel.clone(),
                    busy.clone(), denoised_once.clone());
            };
            if let Some(PreviewDetail { region, image: crop, hdr: crop_hdr }) = detail {
                match (denoise, crop_hdr) {
                    (Some(backend), Some(hdr)) => start_filter(hdr, backend, Some(region)),
                    // With OIDN a noisy crop is never shown: the last denoised one (or the
                    // reduced preview) stays until the next pass is filtered.
                    (Some(_), None) => {}
                    (None, _) => {
                        let _ = updates.send(Update::PreviewDetail(crop, region));
                        window.request_redraw();
                    }
                }
            }
            let Some(image) = image else { return; };
            if let (Some(backend), Some(hdr)) = (denoise, hdr) {
                start_filter(hdr, backend, None);
            }
            // Once a denoised preview is on screen, noisy ones no longer replace it.
            if !denoised_once.load(Ordering::Relaxed) {
                let _ = updates.send(Update::Preview(image));
                window.request_redraw();
            }
        };
        let preview = Preview { send: &mut send, wants_hdr: &wants_hdr, view: &view };
        let result = match denoise {
            None => (|| {
                let tree = project.render_tree().ok_or("Choose a render tree.")?;
                let started = std::time::Instant::now();
                let image = render_engine::cpu::render_previewing(&project, tree, &request, threads, &cancel, progress, preview)?;
                render_engine::write_png(image, target, &cancel, started.elapsed())
            })(),
            Some(backend) => render_denoised(&project, &request, threads, backend, target, &cancel, progress, preview, || {
                let _ = updates.send(Update::Denoising(backend));
                window.request_redraw();
            }),
        };
        let _ = updates.send(Update::Finished(result));
        window.request_redraw();
    });
}

/// Filters a preview (the reduced image, or the crop of a zoomed one) with OIDN on its own
/// thread, and reports the result. `busy` stays set until it is done.
fn spawn_preview_filter(
    hdr: HdrFrame, backend: denoise::Backend, region: Option<[f32; 4]>, updates: Sender<Update>,
    window: Arc<winit::window::Window>, cancel: Arc<AtomicBool>, busy: Arc<AtomicBool>, denoised_once: Arc<AtomicBool>,
) {
    std::thread::spawn(move || {
        let _ = updates.send(Update::PreviewDenoising);
        window.request_redraw();
        let filtered = denoise::Frame::from_hdr(&hdr)
            .and_then(|frame| frame.filter_color(backend, &cancel))
            .map(|color| hdr.encode(&color))
            .ok()
            .filter(|_| !cancel.load(Ordering::Relaxed));
        match (region, filtered) {
            (Some(region), Some(image)) => { let _ = updates.send(Update::PreviewDetail(image, region)); }
            (Some(_), None) => {}
            (None, filtered) => {
                if filtered.is_some() { denoised_once.store(true, Ordering::Relaxed); }
                let _ = updates.send(Update::PreviewDenoised(filtered));
            }
        }
        busy.store(false, Ordering::Relaxed);
        window.request_redraw();
    });
}

/// Renders on the CPU with albedo and normal guides, filters the linear colour with OIDN and
/// writes the PNG with the viewport's colour management.
fn render_denoised(
    project: &Project, request: &render_engine::Request, threads: Option<usize>, backend: denoise::Backend,
    target: PngTarget<'_>, cancel: &AtomicBool, progress: impl FnMut(f32), preview: Preview<'_>, denoising: impl FnOnce(),
) -> Result<PathBuf, String> {
    let tree = project.render_tree().ok_or("Choose a render tree.")?;
    let started = std::time::Instant::now();
    let (_, hdr) = render_engine::cpu::render_guided_previewing(project, tree, request, threads, cancel, progress, Some(preview))?;
    if cancel.load(Ordering::Relaxed) { return Err("Render cancelled".into()); }
    denoising();
    let color = denoise::Frame::from_hdr(&hdr)?.filter_color(backend, cancel)?;
    render_engine::write_png(hdr.encode(&color), target, cancel, started.elapsed())
}

