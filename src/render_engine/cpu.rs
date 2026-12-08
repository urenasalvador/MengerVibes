// SPDX-License-Identifier: GPL-3.0-only

use std::{
    cell::RefCell,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use crate::math_graph::{
    Id, Precision, Project,
    cpu::{DistanceField, DistanceSampler},
};

use super::{
    Continuation, Environment, HdrFrame, Request, StillRenderer, ViewportEvent, ViewportFrame, ViewportMode,
    ViewportProgress, ViewportRenderer, ViewportRequest, camera::*, color, environment::{random, studio_radiance}, sampling,
};
use super::principled::{Material, path_direction, sun_widening};

const MAX_PIXELS: usize = 16_777_216;
const PREVIEW_WIDTH_UNIFORM: usize = 53;
const MAX_FIELD_COST: u64 = 16_384;
const MAX_RAY_STEPS: usize = 3072;
const MAX_DISTANCE: f64 = 30.0;

enum PathIntersection {
    Hit(f64),
    Escaped,
    Exhausted,
}

/// The procedural lighting environments (Studio, Pearl, Copper, Nebula, Gold, Steel, Clay, Jade
/// and Aurora) are styles 1 to 9; 0 is a uniform colour and `HDRI_ENVIRONMENT` an image.
fn studio_style(style: f32) -> Option<u32> {
    (1.0..=9.0).contains(&style).then(|| style as u32)
}

fn paint(
    field: &DistanceField,
    request: &Request,
    threads: Option<usize>,
    cancel: &AtomicBool,
    projection: Option<[f32; 4]>,
    mode: ViewportMode,
    continuation: Option<&Continuation>,
    resume: Option<(Vec<Bucket>, u32)>,
    guides: bool,
    mut preview: Option<Preview<'_>>,
    mut emit: impl FnMut(ViewportEvent),
) -> Result<ViewportFrame, String> {
    let mut last_preview: Option<Instant> = None;
    // The last full-resolution image of a pass, which zoomed previews are cropped from.
    let mut snapshot: Option<image::RgbaImage> = None;
    let mut seen_view = 0u32;
    let progress_event = |fraction| ViewportEvent::Progress(ViewportProgress { mode, fraction });
    let (width, height) = (request.width as usize, request.height as usize);
    let Some(pixels) = width
        .checked_mul(height)
        .filter(|&size| size > 0 && size <= MAX_PIXELS)
    else {
        return Err(format!("CPU rendering supports up to {MAX_PIXELS} pixels"));
    };
    let mut settings = Scene::new(request);
    settings.navigation = mode == ViewportMode::Navigation;
    settings.guided = guides && mode == ViewportMode::Refine;
    if settings.navigation {
        // A navigation pixel is far larger than a final pixel, so surfaces closer than half
        // of it to the ray count as hit and the march can stop much earlier.
        let uv = |u: f32| projection.map_or([u, 0.0], |p| [(u - p[0]) * p[2], (0.0 - p[1]) * p[2]]);
        let (origin_a, ray_a) = settings.camera_ray(uv(0.0), [0.0; 2]);
        let (origin_b, ray_b) = settings.camera_ray(uv(2.0 / width as f32), [0.0; 2]);
        let gap = |a: [f64; 3], b: [f64; 3]| (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f64>().sqrt();
        settings.pixel_footprint = [gap(ray_a, ray_b), gap(origin_a, origin_b)];
    }
    let sampling = sampling::PixelSampling::from_uniform(request.uniforms[PIXEL_SAMPLING_UNIFORM]);
    // The viewport session can change the target while this runs.
    let target = || continuation.map_or(request.samples, Continuation::target).max(1);
    let start = Instant::now();
    let maximum = available_threads();
    // Moving frames leave two threads to the UI, which would otherwise be starved by the workers.
    let reserved = if mode == ViewportMode::Navigation { 2 } else { 0 };
    let wanted = threads
        .unwrap_or_else(|| maximum.saturating_sub(reserved).max(1))
        .clamp(1, maximum);
    let (mut buckets, mut completed) = resume
        .filter(|(buckets, _)| buckets.iter().map(|bucket| bucket.pixels.len()).sum::<usize>() == pixels)
        .unwrap_or_else(|| (Bucket::grid_for(width, height, wanted, projection.is_none()), 0));
    let workers = wanted.min(buckets.len());
    let trace_fraction = if projection.is_some() && mode == ViewportMode::Refine {
        0.9
    } else {
        1.0
    };
    let trace = std::env::var_os("MV_TRACE").is_some();
    let label = if mode == ViewportMode::Navigation { "nav" } else { "refine" };
    if trace {
        eprintln!("[trace] {label} {width}x{height} samples={} workers={workers} buckets={} guided={} refined={} threads_asked={threads:?}",
            target(), buckets.len(), settings.guided, request.uniforms[23]);
    }
    loop {
        let samples = target();
        let sample = completed;
        if cancel.load(Ordering::Relaxed) {
            return Err("Render cancelled".into());
        }
        let pass_started = Instant::now();
        let completed_pixels = AtomicU32::new(0);
        let failed = AtomicBool::new(false);
        let pending = Mutex::new(buckets.iter_mut());
        let publish_buckets = projection.is_some() && mode == ViewportMode::Refine;
        let inverse_samples = 1.0 / (sample + 1) as f32;
        let preview_pass = preview.is_some();
        let (preview_events, preview_inbox) = std::sync::mpsc::channel::<PreviewEvent>();
        let (preview_width, preview_height, preview_step) = preview_size(request.width, request.height);
        std::thread::scope(|scope| -> Result<(), String> {
            let (working, completion) = std::sync::mpsc::channel();
            let mut jobs = Vec::new();
            for _ in 0..workers {
                let (settings, completed_pixels, failed, pending) =
                    (&settings, &completed_pixels, &failed, &pending);
                let working = working.clone();
                let events = preview_pass.then(|| preview_events.clone());
                jobs.push(scope.spawn(move || -> Result<(), String> {
                    let mut field = field.sampler();
                    loop {
                        let next = pending.lock().unwrap().next();
                        let Some(bucket) = next else { break };
                        let area = [bucket.x, bucket.y, bucket.width, bucket.pixels.len() / bucket.width];
                        if let Some(events) = &events {
                            let _ = events.send(PreviewEvent::Started(area));
                        }
                        let rows = bucket.pixels.chunks_exact_mut(bucket.width)
                            .zip(bucket.guides.chunks_exact_mut(bucket.width));
                        for (row_index, (row, guide_row)) in rows.enumerate() {
                            let y = bucket.y + row_index;
                            for (column, (pixel, guide_sum)) in row.iter_mut().zip(guide_row).enumerate() {
                                if cancel.load(Ordering::Relaxed) || failed.load(Ordering::Relaxed) {
                                    return Ok(());
                                }
                                let x = bucket.x + column;
                                let coordinates = [x as u32, y as u32];
                                let [dx, dy] = sampling.offset(coordinates, sample);
                                let u = 2.0 * (x as f32 + 0.5 + dx) / width as f32 - 1.0;
                                let v = 1.0 - 2.0 * (y as f32 + 0.5 - dy) / height as f32;
                                let uv = projection
                                    .map_or([u, v], |p| [(u - p[0]) * p[2], (v - p[1]) * p[2]]);
                                let mut guide = [0.0; 6];
                                let color = settings
                                    .pixel_guided(&mut field, uv, coordinates, sample, &mut guide)
                                    .inspect_err(|_| failed.store(true, Ordering::Relaxed))?;
                                for channel in 0..4 {
                                    pixel[channel] += color[channel];
                                }
                                for channel in 0..6 {
                                    guide_sum[channel] += guide[channel];
                                }
                            }
                        }
                        if publish_buckets {
                            let tile = image::RgbaImage::from_fn(
                                bucket.width as u32,
                                (bucket.pixels.len() / bucket.width) as u32,
                                |x, y| image::Rgba(encode_pixel(
                                    &bucket.pixels[y as usize * bucket.width + x as usize],
                                    &settings,
                                    inverse_samples,
                                )),
                            );
                            let _ = working.send((bucket.x as u32, bucket.y as u32, tile));
                        }
                        if let Some(events) = &events {
                            let tile = (sample == 0).then(|| preview_tile(bucket, preview_step, settings)).flatten();
                            let _ = events.send(PreviewEvent::Done(area, tile));
                        }
                        completed_pixels.fetch_add(bucket.pixels.len() as u32, Ordering::Relaxed);
                    }
                    Ok(())
                }));
            }
            drop(working);
            drop(preview_events);
            let mut active: Vec<[usize; 4]> = Vec::new();
            let mut preview_partial = (preview_pass && sample == 0)
                .then(|| image::RgbaImage::from_pixel(preview_width, preview_height, image::Rgba([20, 20, 20, 255])));
            let mut last_bucket_send = Instant::now();
            let mut progress = 0;
            let mut partial = publish_buckets.then(|| image::RgbaImage::new(request.width, request.height));
            let mut latest_bucket = None;
            let mut last_update = Instant::now();
            loop {
                match completion.recv_timeout(Duration::from_millis(12)) {
                    Ok((x, y, tile)) => {
                        if let Some(image) = &mut partial {
                            image::imageops::replace(image, &tile, i64::from(x), i64::from(y));
                            latest_bucket = Some([x, y, tile.width(), tile.height()]);
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
                while let Ok(event) = preview_inbox.try_recv() {
                    match event {
                        PreviewEvent::Started(area) => active.push(area),
                        PreviewEvent::Done(area, tile) => {
                            active.retain(|other| *other != area);
                            if let (Some((x, y, tile)), Some(image)) = (tile, preview_partial.as_mut()) {
                                image::imageops::replace(image, &tile, i64::from(x), i64::from(y));
                            }
                        }
                    }
                }
                if let Some(consumer) = preview.as_mut()
                    && last_bucket_send.elapsed() >= Duration::from_millis(250)
                    && !cancel.load(Ordering::Relaxed)
                {
                    last_bucket_send = Instant::now();
                    let active = active.iter()
                        .map(|[x, y, w, h]| [
                            *x as f32 / width as f32, *y as f32 / height as f32,
                            (x + w) as f32 / width as f32, (y + h) as f32 / height as f32,
                        ])
                        .collect();
                    (consumer.send)(PreviewFrame { image: preview_partial.clone(), hdr: None, active, detail: None });
                }
                // The viewer zoomed or panned: crop the last full pass at once, whatever the
                // workers are doing. Until a first pass exists the request waits.
                if let Some(consumer) = preview.as_mut()
                    && !cancel.load(Ordering::Relaxed)
                {
                    let (version, region) = consumer.view.get();
                    if version != seen_view {
                        match (region, snapshot.as_ref()) {
                            (None, _) => seen_view = version,
                            (Some(region), Some(snapshot)) => {
                                seen_view = version;
                                let detail = crop_detail(snapshot, region, None);
                                let active = active.iter()
                                    .map(|[x, y, w, h]| [
                                        *x as f32 / width as f32, *y as f32 / height as f32,
                                        (x + w) as f32 / width as f32, (y + h) as f32 / height as f32,
                                    ])
                                    .collect();
                                (consumer.send)(PreviewFrame { image: None, hdr: None, active, detail: Some(detail) });
                            }
                            (Some(_), None) => {}
                        }
                    }
                }
                if last_update.elapsed() < Duration::from_millis(80) {
                    continue;
                }
                last_update = Instant::now();
                let count = completed_pixels.load(Ordering::Relaxed);
                if count != progress {
                    progress = count;
                    emit(progress_event(
                        (sample as f32 + trace_fraction * progress as f32 / pixels as f32)
                            / samples as f32,
                    ));
                }
                if let Some(bucket) = latest_bucket.take()
                    && !cancel.load(Ordering::Relaxed)
                {
                    if let Some(image) = &partial {
                        emit(ViewportEvent::Frame(ViewportFrame {
                            completed_samples: sample,
                            latest_bucket: Some(bucket),
                            image: image.clone(),
                            hdr: None,
                        }));
                    }
                }
            }
            for job in jobs {
                job.join()
                    .map_err(|_| "CPU render worker stopped".to_owned())??;
            }
            Ok(())
        })?;
        if cancel.load(Ordering::Relaxed) {
            return Err("Render cancelled".into());
        }
        completed += 1;
        if trace {
            let seconds = pass_started.elapsed().as_secs_f64();
            eprintln!("[trace] {label} pass {completed}/{samples}: {seconds:.3}s ({:.2} Mpx/s)", pixels as f64 / seconds / 1e6);
        }
        // A target lowered below the samples done finishes now.
        let samples = target();
        let finished = completed >= samples
            || (!request.time_limit.is_zero() && start.elapsed() >= request.time_limit);
        if projection.is_some() || finished {
            let image = encode_image(
                &buckets,
                &settings,
                request,
                completed,
                cancel,
                |fraction| {
                    if trace_fraction < 1.0 {
                        emit(progress_event(
                            (sample as f32 + trace_fraction + (1.0 - trace_fraction) * fraction)
                                / samples as f32,
                        ));
                    }
                },
            )?;
            let frame = ViewportFrame {
                completed_samples: completed,
                latest_bucket: None,
                hdr: settings.guided.then(|| hdr_frame(&buckets, &settings, request, completed)),
                image,
            };
            emit(progress_event(completed as f32 / samples as f32));
            if finished {
                if let Some(continuation) = continuation {
                    continuation.save(completed, Box::new(Accumulated(buckets)));
                }
                return Ok(frame);
            }
            emit(ViewportEvent::Frame(frame));
        } else {
            emit(progress_event(completed as f32 / samples as f32));
            if let Some(consumer) = preview.as_mut() {
                // OIDN filters the preview at the end of every pass, the first included.
                let hdr_wanted = settings.guided && (consumer.wants_hdr)();
                if hdr_wanted || last_preview.is_none_or(|at| at.elapsed() >= PREVIEW_INTERVAL) {
                    let image = preview_image(&buckets, &settings, request, completed);
                    let (full_width, full_height) = (request.width, request.height);
                    let step = preview_size(full_width, full_height).2;
                    if step > 1 {
                        snapshot = encode_image(&buckets, &settings, request, completed, cancel, |_| {}).ok();
                    }
                    let detail = consumer.view.get().1.zip(snapshot.as_ref()).map(|(region, snapshot)| {
                        let hdr_rect = hdr_wanted.then(|| pixel_rect(full_width, full_height, region));
                        let hdr = hdr_rect.map(|rect| preview_hdr(&buckets, &settings, completed, rect, 1));
                        crop_detail(snapshot, region, hdr)
                    });
                    // A denoiser takes the zoomed crop when there is one, else the reduced image.
                    let hdr = (hdr_wanted && detail.is_none())
                        .then(|| preview_hdr(&buckets, &settings, completed, (0, 0, full_width, full_height), step));
                    (consumer.send)(PreviewFrame { image: Some(image), hdr, active: Vec::new(), detail });
                    last_preview = Some(Instant::now());
                }
            }
        }
    }
}

mod preview;
mod scene;
use scene::*;
mod api;
mod bucket;
mod encode;
use encode::{encode_image, encode_pixel, hdr_frame};
use bucket::Bucket;
pub use api::{
    CpuDirect, Device, available_threads, focus, render, render_guided, render_guided_previewing, render_previewing,
    sample_color,
};
use api::{Accumulated, prepare};
mod profile;
pub use profile::{BudgetRow, CoarseStartRow, profile_coarse_start, profile_march_budget, profile_primary_rays};
pub use preview::{Preview, PreviewDetail, PreviewFrame, PreviewView, PREVIEW_MAX_SIDE};
use preview::{
    PREVIEW_INTERVAL, PreviewEvent, crop_detail, pixel_rect, preview_hdr, preview_image, preview_size, preview_tile,
};

