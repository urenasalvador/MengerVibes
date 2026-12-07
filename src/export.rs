// SPDX-License-Identifier: GPL-3.0-only

use std::{path::{Path, PathBuf}, sync::{Arc, OnceLock, atomic::{AtomicBool, Ordering}, mpsc::Sender}};

use mengervibes::{math_graph::{Id, Project}, render_engine::{self, CpuDirect, PngTarget}};
use crate::{denoise, gpu_render::still::{GpuStill, Pipelines, Request}};

pub enum Update {
    Compiling(f32),
    Progress(f32),
    Denoising(denoise::Backend),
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
) {
    std::thread::spawn(move || {
        let target = PngTarget::Directory(Path::new("renders"), &name);
        let progress = |fraction| {
            let _ = updates.send(Update::Progress(fraction));
            window.request_redraw();
        };
        let result = match denoise {
            None => render_engine::render_png(&CpuDirect { threads, ..Default::default() }, &project, &request,
                target, &cancel, progress),
            Some(backend) => render_denoised(&project, &request, threads, backend, target, &cancel, progress, || {
                let _ = updates.send(Update::Denoising(backend));
                window.request_redraw();
            }),
        };
        let _ = updates.send(Update::Finished(result));
        window.request_redraw();
    });
}

/// Renders on the CPU with albedo and normal guides, filters the linear colour with OIDN and
/// writes the PNG with the viewport's colour management.
fn render_denoised(
    project: &Project, request: &render_engine::Request, threads: Option<usize>, backend: denoise::Backend,
    target: PngTarget<'_>, cancel: &AtomicBool, progress: impl FnMut(f32), denoising: impl FnOnce(),
) -> Result<PathBuf, String> {
    let tree = project.render_tree().ok_or("Choose a render tree.")?;
    let started = std::time::Instant::now();
    let (_, hdr) = render_engine::cpu::render_guided(project, tree, request, threads, cancel, progress)?;
    if cancel.load(Ordering::Relaxed) { return Err("Render cancelled".into()); }
    denoising();
    let color = denoise::Frame::from_hdr(&hdr)?.filter_color(backend, cancel)?;
    render_engine::write_png(hdr.encode(&color), target, cancel, started.elapsed())
}

