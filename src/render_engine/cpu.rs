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
/// Square bucket sides: the viewport's, a still render's, and a still render's from 3000 px.
const VIEWPORT_BUCKET: usize = 16;
const STILL_BUCKET: usize = 32;
const LARGE_STILL_BUCKET: usize = 64;
const LARGE_STILL_SIDE: usize = 3000;
const PREVIEW_WIDTH_UNIFORM: usize = 53;
const MAX_FIELD_COST: u64 = 16_384;
const MAX_RAY_STEPS: usize = 3072;
const MAX_DISTANCE: f64 = 30.0;

enum PathIntersection {
    Hit(f64),
    Escaped,
    Exhausted,
}

pub fn available_threads() -> usize {
    std::thread::available_parallelism().map_or(1, |threads| threads.get())
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Device {
    #[default]
    Auto,
    Gpu,
    Cpu,
}

impl Device {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Gpu => "GPU",
            Self::Cpu => "CPU",
        }
    }
}

/// CPU ray marching with direct lighting and diffuse environments.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct CpuDirect {
    pub threads: Option<usize>,
    pub navigation_edge: Option<u32>,
    pub reuse_navigation_frame: bool,
    /// Refinement frames also carry the linear colour and the albedo and normal guides.
    pub guides: bool,
}

impl ViewportRenderer for CpuDirect {
    fn render_viewport(
        &self,
        view: &ViewportRequest,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut(ViewportEvent),
    ) -> Result<(), String> {
        render_viewport(
            view,
            self.threads,
            self.navigation_edge,
            self.reuse_navigation_frame,
            self.guides,
            cancel,
            None,
            emit,
        )
    }

    fn render_viewport_continuing(
        &self,
        view: &ViewportRequest,
        cancel: &AtomicBool,
        continuation: &Continuation,
        emit: &mut dyn FnMut(ViewportEvent),
    ) -> Result<(), String> {
        render_viewport(
            view,
            self.threads,
            self.navigation_edge,
            self.reuse_navigation_frame,
            self.guides,
            cancel,
            Some(continuation),
            emit,
        )
    }
}

/// The accumulated tiles of a finished viewport refinement, kept in its `Continuation`.
struct Accumulated(Vec<Bucket>);

impl StillRenderer for CpuDirect {
    fn render(
        &self,
        project: &Project,
        tree: Id,
        request: &Request,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32),
    ) -> Result<image::RgbaImage, String> {
        render(project, tree, request, self.threads, cancel, progress)
    }
}

/// The procedural lighting environments (Studio, Pearl, Copper, Nebula, Gold, Steel, Clay, Jade
/// and Aurora) are styles 1 to 9; 0 is a uniform colour and `HDRI_ENVIRONMENT` an image.
fn studio_style(style: f32) -> Option<u32> {
    (1.0..=9.0).contains(&style).then(|| style as u32)
}

pub fn render(
    project: &Project,
    tree: Id,
    request: &Request,
    threads: Option<usize>,
    cancel: &AtomicBool,
    update: impl FnMut(f32),
) -> Result<image::RgbaImage, String> {
    render_with_guides(project, tree, request, threads, false, cancel, update, None).map(|frame| frame.image)
}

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

    fn get(&self) -> (u32, Option<[f32; 4]>) {
        (self.version.load(Ordering::Relaxed), *self.region.lock().unwrap())
    }
}

/// What the workers tell the preview: a bucket started, or finished (with its reduced pixels
/// in the first pass, so the preview fills in bucket by bucket).
enum PreviewEvent {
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

/// Like `render`, and after a pass (at most once a second) also hands `preview` the image
/// accumulated so far, reduced to `PREVIEW_MAX_SIDE`. Nothing is encoded without a callback.
pub fn render_previewing(
    project: &Project,
    tree: Id,
    request: &Request,
    threads: Option<usize>,
    cancel: &AtomicBool,
    update: impl FnMut(f32),
    preview: Preview<'_>,
) -> Result<image::RgbaImage, String> {
    render_with_guides(project, tree, request, threads, false, cancel, update, Some(preview)).map(|frame| frame.image)
}

/// Like `render`, and also returns the linear colour with the albedo and normal guides an
/// image denoiser takes (`ViewportFrame::hdr`).
pub fn render_guided(
    project: &Project,
    tree: Id,
    request: &Request,
    threads: Option<usize>,
    cancel: &AtomicBool,
    update: impl FnMut(f32),
) -> Result<(image::RgbaImage, HdrFrame), String> {
    render_guided_previewing(project, tree, request, threads, cancel, update, None)
}

/// `render_guided` with the optional progressive preview of `render_previewing`.
pub fn render_guided_previewing(
    project: &Project,
    tree: Id,
    request: &Request,
    threads: Option<usize>,
    cancel: &AtomicBool,
    update: impl FnMut(f32),
    preview: Option<Preview<'_>>,
) -> Result<(image::RgbaImage, HdrFrame), String> {
    let frame = render_with_guides(project, tree, request, threads, true, cancel, update, preview)?;
    let hdr = frame.hdr.ok_or("The CPU renderer returned no denoising guides")?;
    Ok((frame.image, hdr))
}

fn render_with_guides(
    project: &Project,
    tree: Id,
    request: &Request,
    threads: Option<usize>,
    guides: bool,
    cancel: &AtomicBool,
    mut update: impl FnMut(f32),
    preview: Option<Preview<'_>>,
) -> Result<ViewportFrame, String> {
    let field = prepare(project, tree, &request.uniforms, true)?;
    paint(
        &field,
        request,
        threads,
        cancel,
        None,
        ViewportMode::Refine,
        None,
        None,
        guides,
        preview,
        |event| {
            if let ViewportEvent::Progress(progress) = event {
                update(progress.fraction);
            }
        },
    )
}

fn prepare(
    project: &Project,
    tree: Id,
    uniforms: &[f32],
    check_legacy_mutation: bool,
) -> Result<DistanceField, String> {
    let precision = if uniforms[SCENE_OPTIONS_UNIFORM + 3] > 0.5 {
        Precision::Fp32
    } else {
        Precision::Fp64
    };
    let program = crate::math_graph::lower(project.trees(), tree, precision)
        .map_err(|errors| format!("Graph: {errors:?}"))?;
    if check_legacy_mutation
        && uniforms[97] > 0.0
        && !program.uses_builtin(crate::math_graph::Builtin::Mutation)
    {
        return Err("Convert the mutation to scene nodes before rendering on CPU.".into());
    }
    DistanceField::prepare(program, MAX_FIELD_COST)
}

struct CachedField {
    project: Arc<Project>,
    tree: Id,
    fp32: bool,
    field: Arc<DistanceField>,
}

thread_local! {
    // A navigation job renders many frames on one worker thread; the field only depends on the
    // graph and the precision, so lowering and preparing it once per job is enough.
    static NAVIGATION_FIELD: RefCell<Option<CachedField>> = const { RefCell::new(None) };
}

fn navigation_field(
    project: &Arc<Project>,
    tree: Id,
    uniforms: &[f32],
) -> Result<Arc<DistanceField>, String> {
    let fp32 = uniforms[SCENE_OPTIONS_UNIFORM + 3] > 0.5;
    NAVIGATION_FIELD.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(cached) = cache.as_ref()
            && cached.tree == tree
            && cached.fp32 == fp32
            && (Arc::ptr_eq(&cached.project, project) || cached.project.has_same_render_graph(project))
        {
            return Ok(cached.field.clone());
        }
        let field = prepare(project, tree, uniforms, false)?;
        let field = Arc::new(field);
        *cache = Some(CachedField {
            project: project.clone(),
            tree,
            fp32,
            field: field.clone(),
        });
        Ok(field)
    })
}

fn render_viewport(
    view: &ViewportRequest,
    threads: Option<usize>,
    navigation_edge: Option<u32>,
    reuse_navigation_frame: bool,
    guides: bool,
    cancel: &AtomicBool,
    continuation: Option<&Continuation>,
    emit: &mut dyn FnMut(ViewportEvent),
) -> Result<(), String> {
    let mut request = view.image.clone();
    let project = &view.project;
    let projection = Some(view.projection);
    let moving = view.mode == ViewportMode::Navigation;
    let frame = |completed_samples, image| {
        ViewportEvent::Frame(ViewportFrame {
            completed_samples,
            latest_bucket: None,
            image,
            hdr: None,
        })
    };
    let tree = project.render_tree().ok_or("No render tree selected")?;
    let field = if moving {
        navigation_field(project, tree, &request.uniforms)?
    } else {
        let field = prepare(project, tree, &request.uniforms, false)?;
        Arc::new(field)
    };
    let (width, height, samples) = (request.width, request.height, request.samples);
    let refined = request.uniforms[23];
    let preview_scale = request.uniforms[PREVIEW_WIDTH_UNIFORM];
    let divisor = if moving {
        let minimum = if navigation_edge.is_some() { 1 } else { 4 };
        width
            .max(height)
            .div_ceil(navigation_edge.unwrap_or(96).clamp(48, 512))
            .max(minimum)
    } else {
        width.max(height).div_ceil(48).max(4)
    };
    request.width = width.div_ceil(divisor);
    request.height = height.div_ceil(divisor);
    request.samples = 1;
    request.uniforms[23] = 0.0;
    request.uniforms[PREVIEW_WIDTH_UNIFORM] = request.width as f32;
    // A raised sample target continues a finished refinement from its accumulated tiles.
    let resume = continuation
        .filter(|_| !moving)
        .and_then(Continuation::take)
        .and_then(|(completed, saved)| saved.downcast::<Accumulated>().ok().map(|saved| (saved.0, completed)));
    let reuse_navigation_frame = reuse_navigation_frame || resume.is_some();
    if moving || !reuse_navigation_frame {
        let preview = paint(
            &field,
            &request,
            threads,
            cancel,
            projection,
            ViewportMode::Navigation,
            None,
            None,
            false,
            None,
            &mut *emit,
        )?;
        emit(frame(0, preview.image));
    }
    if !moving {
        let longest_side = width.max(height);
        let intermediate = longest_side.div_ceil(192);
        if !reuse_navigation_frame && intermediate > 1 && intermediate < divisor {
            request.width = width.div_ceil(intermediate);
            request.height = height.div_ceil(intermediate);
            let image = paint(
                &field,
                &request,
                threads,
                cancel,
                projection,
                ViewportMode::Navigation,
                None,
                None,
                false,
                None,
                |_| {},
            )?;
            emit(frame(0, image.image));
        }
        (request.width, request.height, request.samples) = (width, height, samples);
        request.uniforms[23] = refined;
        request.uniforms[PREVIEW_WIDTH_UNIFORM] = preview_scale;
        let start = resume.as_ref().map_or(0, |(_, completed)| *completed);
        let target = continuation.map_or(samples, Continuation::target);
        emit(ViewportEvent::Progress(ViewportProgress {
            mode: ViewportMode::Refine,
            fraction: start as f32 / target.max(1) as f32,
        }));
        let final_frame = paint(
            &field,
            &request,
            threads,
            cancel,
            projection,
            ViewportMode::Refine,
            continuation,
            resume,
            guides,
            None,
            &mut *emit,
        )?;
        emit(ViewportEvent::Frame(final_frame));
    }
    Ok(())
}

pub fn focus(project: &Project, uniforms: &[f32], uv: [f32; 2]) -> Option<f32> {
    let field = prepare(project, project.render_tree()?, uniforms, false).ok()?;
    let scene = Scene::from_uniforms(uniforms, None);
    let (origin, ray) = scene.camera_ray(uv, [0.0; 2]);
    let mut sampler = field.sampler();
    let travel = scene
        .trace(
            sampler.is_signed(),
            |point| scene.sample_distance(&mut sampler, point),
            origin,
            ray,
        )
        .ok()??;
    Some((travel * dot(ray, scene.forward)).clamp(0.0001, 30.0) as f32)
}

/// One row of the coarse-start measurement; see `profile_coarse_start`.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct CoarseStartRow {
    pub divisor: u32,
    pub safety: f64,
    /// Mean field calls per fine ray with the normal marcher.
    pub baseline_calls: f64,
    /// Mean field calls per fine ray when it starts from the coarse depth.
    pub fine_calls: f64,
    /// Field calls of the coarse pass, per fine pixel.
    pub coarse_calls: f64,
    /// Fraction of fine rays whose hit depth differs by more than twice the tolerance.
    pub changed: f64,
    /// Fraction of fine rays that hit with the normal marcher and miss when started late.
    pub lost: f64,
}

#[allow(clippy::too_many_arguments)]
fn march_from(
    scene: &Scene,
    sampler: &mut DistanceSampler<'_>,
    quality: f64,
    origin: [f64; 3],
    ray: [f64; 3],
    start: f64,
) -> Result<(Option<f64>, usize), String> {
    let calls = std::cell::Cell::new(0_usize);
    let signed_field = sampler.is_signed();
    let mut sample = |point: [f64; 3]| -> Result<f64, String> {
        calls.set(calls.get() + 1);
        scene.sample_distance(sampler, point)
    };
    let first = if start == 0.0 || signed_field { Some(sample(origin)?) } else { None };
    let side = if signed_field && first.is_some_and(|value| value < 0.0) { -1.0 } else { 1.0 };
    let tolerance = |travel: f64| 0.00008 * travel.max(1.0) * distance_factor(travel) / quality;
    let mut travel = start;
    let mut closest = (f64::INFINITY, start);
    for step in 0..256 {
        let distance = side
            * match first {
                Some(value) if step == 0 && start == 0.0 => value,
                _ => sample(along(origin, ray, travel))?,
            };
        if distance < closest.0 {
            closest = (distance, travel);
        }
        if distance < tolerance(travel) {
            return Ok((Some(travel), calls.get()));
        }
        travel += distance * 0.8;
        if travel > MAX_DISTANCE {
            return Ok((None, calls.get()));
        }
    }
    let (distance, travel) = closest;
    Ok(((distance < 2.0 * tolerance(travel)).then_some(travel), calls.get()))
}

/// Measure how many field calls a moving-frame marcher would save if every ray started from
/// a depth found by a coarse pass (`divisor` times fewer rays per side, minimum depth over the
/// 3 x 3 neighbouring coarse rays, scaled by `safety`), and how often that changes the result.
/// The normal marcher is also run through `march_from` with no start to prove the copy agrees.
#[doc(hidden)]
pub fn profile_coarse_start(
    project: &Project,
    request: &Request,
    divisors: &[u32],
    safeties: &[f64],
) -> Result<(Vec<CoarseStartRow>, usize), String> {
    let field = prepare(
        project,
        project.render_tree().ok_or("Choose a render tree.")?,
        &request.uniforms,
        true,
    )?;
    let mut sampler = field.sampler();
    let scene = Scene::new(request);
    let quality = f64::from(request.uniforms[18].clamp(0.5, 8.0));
    let tolerance = |travel: f64| 0.00008 * travel.max(1.0) * distance_factor(travel) / quality;
    let (width, height) = (request.width, request.height);
    let ray_at = |x: f32, y: f32| {
        let uv = [2.0 * x / width as f32 - 1.0, 1.0 - 2.0 * y / height as f32];
        scene.camera_ray(uv, scene.lens_offset([x as u32, y as u32], 0))
    };
    // Fine rays on a regular grid, with the normal marcher as the baseline.
    let mut fine = Vec::new();
    for y in (4..height).step_by(8) {
        for x in (4..width).step_by(8) {
            let (origin, ray) = ray_at(x as f32 + 0.5, y as f32 + 0.5);
            let mut calls = 0;
            let signed = sampler.is_signed();
            let hit = scene.trace(
                signed,
                |point| {
                    calls += 1;
                    scene.sample_distance(&mut sampler, point)
                },
                origin,
                ray,
            )?;
            let (copy_hit, copy_calls) = march_from(&scene, &mut sampler, quality, origin, ray, 0.0)?;
            fine.push((x, y, origin, ray, hit, calls, copy_hit == hit && copy_calls == calls));
        }
    }
    if fine.is_empty() {
        return Err("No rays to profile".into());
    }
    let disagreements = fine.iter().filter(|entry| !entry.6).count();
    let baseline = fine.iter().map(|entry| entry.5 as f64).sum::<f64>() / fine.len() as f64;
    let mut rows = Vec::new();
    for &divisor in divisors {
        let (columns, rows_count) = (width.div_ceil(divisor) as usize, height.div_ceil(divisor) as usize);
        let mut depths = vec![None; columns * rows_count];
        let mut coarse_total = 0_usize;
        for cy in 0..rows_count {
            for cx in 0..columns {
                let x = ((cx as f32 + 0.5) * divisor as f32).min(width as f32 - 0.5);
                let y = ((cy as f32 + 0.5) * divisor as f32).min(height as f32 - 0.5);
                let (origin, ray) = ray_at(x, y);
                let (hit, calls) = march_from(&scene, &mut sampler, quality, origin, ray, 0.0)?;
                depths[cy * columns + cx] = hit;
                coarse_total += calls;
            }
        }
        for &safety in safeties {
            let (mut calls_total, mut changed, mut lost) = (0_usize, 0_usize, 0_usize);
            for &(x, y, origin, ray, hit, _, _) in &fine {
                let (cx, cy) = ((x / divisor) as i64, (y / divisor) as i64);
                let mut nearest = f64::INFINITY;
                let mut known = true;
                for dy in -1..=1_i64 {
                    for dx in -1..=1_i64 {
                        let (nx, ny) = ((cx + dx).clamp(0, columns as i64 - 1), (cy + dy).clamp(0, rows_count as i64 - 1));
                        match depths[ny as usize * columns + nx as usize] {
                            Some(depth) => nearest = nearest.min(depth),
                            None => known = false,
                        }
                    }
                }
                // A neighbourhood that contains a miss gives no safe start.
                let start = if known { safety * nearest } else { 0.0 };
                let (started, calls) = march_from(&scene, &mut sampler, quality, origin, ray, start)?;
                calls_total += calls;
                match (hit, started) {
                    (Some(a), Some(b)) if (a - b).abs() > 2.0 * tolerance(a) => changed += 1,
                    (Some(_), None) => {
                        changed += 1;
                        lost += 1;
                    }
                    (None, Some(_)) => changed += 1,
                    _ => {}
                }
            }
            rows.push(CoarseStartRow {
                divisor,
                safety,
                baseline_calls: baseline,
                fine_calls: calls_total as f64 / fine.len() as f64,
                coarse_calls: coarse_total as f64 / (width as f64 * height as f64),
                changed: changed as f64 / fine.len() as f64,
                lost: lost as f64 / fine.len() as f64,
            });
        }
    }
    Ok((rows, disagreements))
}

/// One row of the step-budget measurement; see `profile_march_budget`.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct BudgetRow {
    pub steps: usize,
    pub factor: f64,
    /// Mean field calls per ray.
    pub calls: f64,
    /// Shares of rays that end by hitting, by exhausting the budget and being accepted anyway,
    /// by exhausting it and being rejected, and by escaping.
    pub hit: f64,
    pub budget_accepted: f64,
    pub budget_rejected: f64,
    pub escaped: f64,
    /// Against the reference march: share whose hit depth moves by more than one pixel
    /// footprint, share that hit before and miss now, and share that miss before and hit now.
    pub moved: f64,
    pub lost: f64,
    pub gained: f64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RayEnd {
    Hit,
    BudgetAccepted,
    BudgetRejected,
    Escaped,
}

/// The moving-frame marcher of `Scene::trace` with the step budget and the fraction of the
/// distance estimate it advances as parameters.
fn march_budget(
    scene: &Scene,
    sampler: &mut DistanceSampler<'_>,
    quality: f64,
    origin: [f64; 3],
    ray: [f64; 3],
    steps: usize,
    factor: f64,
) -> Result<(Option<f64>, usize, RayEnd), String> {
    let first = scene.sample_distance(sampler, origin)?;
    let signed = sampler.is_signed() && first < 0.0;
    let side = if signed { -1.0 } else { 1.0 };
    let tolerance = |travel: f64| {
        let base = 0.00008 * travel.max(1.0) * distance_factor(travel) / quality;
        if scene.navigation { base.max(0.5 * scene.footprint(travel)) } else { base }
    };
    let mut calls = 1;
    let mut travel = 0.0;
    let mut closest = (f64::INFINITY, 0.0);
    for step in 0..steps {
        let distance = side
            * if step == 0 {
                first
            } else {
                calls += 1;
                scene.sample_distance(sampler, along(origin, ray, travel))?
            };
        if distance < closest.0 {
            closest = (distance, travel);
        }
        if distance < tolerance(travel) {
            return Ok((Some(travel), calls, RayEnd::Hit));
        }
        travel += distance * factor;
        if travel > MAX_DISTANCE {
            return Ok((None, calls, RayEnd::Escaped));
        }
    }
    let (distance, travel) = closest;
    if distance < 2.0 * tolerance(travel) {
        Ok((Some(travel), calls, RayEnd::BudgetAccepted))
    } else {
        Ok((None, calls, RayEnd::BudgetRejected))
    }
}

/// Measure how the step budget and the relaxation factor change the cost and the result of
/// a navigation frame. `request` has the size of the navigation frame (every pixel is
/// traced) and the march uses the navigation footprint tolerance like `paint` does. The
/// reference is 256 steps at factor 0.8, as `Scene::trace` uses for moving frames; the copy
/// is first checked against `Scene::trace` ray by ray.
#[doc(hidden)]
pub fn profile_march_budget(
    project: &Project,
    request: &Request,
    budgets: &[usize],
    factors: &[f64],
) -> Result<(Vec<BudgetRow>, usize), String> {
    let mut request = request.clone();
    request.uniforms[23] = 0.0;
    request.uniforms[PREVIEW_WIDTH_UNIFORM] = request.width as f32;
    let field = prepare(
        project,
        project.render_tree().ok_or("Choose a render tree.")?,
        &request.uniforms,
        false,
    )?;
    let mut sampler = field.sampler();
    let mut scene = Scene::new(&request);
    scene.navigation = true;
    let (width, height) = (request.width, request.height);
    let uv = |u: f32| [u, 0.0];
    let (origin_a, ray_a) = scene.camera_ray(uv(0.0), [0.0; 2]);
    let (origin_b, ray_b) = scene.camera_ray(uv(2.0 / width as f32), [0.0; 2]);
    let gap = |a: [f64; 3], b: [f64; 3]| (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f64>().sqrt();
    scene.pixel_footprint = [gap(ray_a, ray_b), gap(origin_a, origin_b)];
    let quality = f64::from(request.uniforms[18].clamp(0.5, 8.0));
    let mut rays = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let uv = [
                2.0 * (x as f32 + 0.5) / width as f32 - 1.0,
                1.0 - 2.0 * (y as f32 + 0.5) / height as f32,
            ];
            rays.push(scene.camera_ray(uv, scene.lens_offset([x, y], 0)));
        }
    }
    if rays.is_empty() {
        return Err("No rays to profile".into());
    }
    let mut reference = Vec::with_capacity(rays.len());
    let mut disagreements = 0;
    for &(origin, ray) in &rays {
        let signed = sampler.is_signed();
        let mut calls = 0;
        let hit = scene.trace(
            signed,
            |point| {
                calls += 1;
                scene.sample_distance(&mut sampler, point)
            },
            origin,
            ray,
        )?;
        let (copy_hit, copy_calls, _) = march_budget(&scene, &mut sampler, quality, origin, ray, 256, 0.8)?;
        disagreements += usize::from(copy_hit != hit || copy_calls != calls);
        reference.push(hit);
    }
    let mut rows = Vec::new();
    for &steps in budgets {
        for &factor in factors {
            let (mut calls_total, mut moved, mut lost, mut gained) = (0_usize, 0_usize, 0_usize, 0_usize);
            let mut ends = [0_usize; 4];
            for (&(origin, ray), &before) in rays.iter().zip(&reference) {
                let (after, calls, end) = march_budget(&scene, &mut sampler, quality, origin, ray, steps, factor)?;
                calls_total += calls;
                ends[end as usize] += 1;
                match (before, after) {
                    (Some(a), Some(b)) if (a - b).abs() > scene.footprint(a) => moved += 1,
                    (Some(_), None) => lost += 1,
                    (None, Some(_)) => gained += 1,
                    _ => {}
                }
            }
            let share = |count: usize| count as f64 / rays.len() as f64;
            rows.push(BudgetRow {
                steps,
                factor,
                calls: calls_total as f64 / rays.len() as f64,
                hit: share(ends[RayEnd::Hit as usize]),
                budget_accepted: share(ends[RayEnd::BudgetAccepted as usize]),
                budget_rejected: share(ends[RayEnd::BudgetRejected as usize]),
                escaped: share(ends[RayEnd::Escaped as usize]),
                moved: share(moved),
                lost: share(lost),
                gained: share(gained),
            });
        }
    }
    Ok((rows, disagreements))
}

/// Profile a regular grid of primary rays using the same marcher as the renderer.
#[doc(hidden)]
pub fn profile_primary_rays(
    project: &Project,
    request: &Request,
    compare: impl FnOnce(&[[f64; 3]], &mut DistanceSampler<'_>),
) -> Result<(), String> {
    let field = prepare(
        project,
        project.render_tree().ok_or("Choose a render tree.")?,
        &request.uniforms,
        true,
    )?;
    let mut sampler = field.sampler();
    let scene = Scene::new(request);
    let mut points = Vec::new();
    let mut counts = Vec::new();
    let mut hits = 0;
    let start = Instant::now();
    for y in (4..request.height).step_by(8) {
        for x in (4..request.width).step_by(8) {
            let pixel = [x, y];
            let uv = [
                2.0 * (x as f32 + 0.5) / request.width as f32 - 1.0,
                1.0 - 2.0 * (y as f32 + 0.5) / request.height as f32,
            ];
            let (origin, ray) = scene.camera_ray(uv, scene.lens_offset(pixel, 0));
            let previous = points.len();
            let hit = scene.trace(
                sampler.is_signed(),
                |point| {
                    points.push(point);
                    scene.sample_distance(&mut sampler, point)
                },
                origin,
                ray,
            )?;
            hits += usize::from(hit.is_some());
            counts.push(points.len() - previous);
        }
    }
    let trace = start.elapsed();
    let start = Instant::now();
    for &point in &points {
        std::hint::black_box(
            sampler
                .sample(std::hint::black_box(point))
                .map_err(|error| error.to_string())?,
        );
    }
    let evaluation = start.elapsed();
    counts.sort_unstable();
    let rays = counts.len();
    if rays == 0 {
        return Err("No rays to profile".into());
    }
    println!(
        "{rays} primary rays, {hits} hits, {} field calls: mean {:.2}, median {}, p95 {}, max {}",
        points.len(),
        points.len() as f64 / rays as f64,
        counts[rays / 2],
        counts[rays * 95 / 100],
        counts[rays - 1]
    );
    println!(
        "Primary trace incl. logging: {:.3} ms, field replay: {:.3} ms, {:.0} ns/call",
        trace.as_secs_f64() * 1e3,
        evaluation.as_secs_f64() * 1e3,
        evaluation.as_secs_f64() * 1e9 / points.len() as f64
    );
    compare(&points, &mut sampler);
    Ok(())
}

pub fn sample_color(
    project: &Project,
    uniforms: &[f32],
    environment: Option<&Environment>,
    uv: [f32; 2],
    pixel: [u32; 2],
) -> Option<[f32; 3]> {
    let field = prepare(project, project.render_tree()?, uniforms, false).ok()?;
    let [r, g, b, _] = Scene::from_uniforms(uniforms, environment)
        .pixel(&mut field.sampler(), uv, pixel, 0)
        .ok()?;
    Some([r, g, b])
}

struct Bucket {
    x: usize,
    y: usize,
    width: usize,
    pixels: Vec<[f32; 4]>,
    /// Sums over the samples of the albedo and the normal of the first hit, for denoising.
    guides: Vec<[f32; 6]>,
}

impl Bucket {
    /// Square bucket side for an image. The viewport uses 16 px and halves while a worker
    /// would get fewer than 4 buckets; a still render uses 32 px (64 px from 3000 px) and
    /// halves while it would get fewer than 8, so the last buckets of a pass stay short.
    fn tile_size(width: usize, height: usize, workers: usize, still: bool) -> (usize, usize) {
        let (mut side, per_worker) = match (still, width.max(height) >= LARGE_STILL_SIDE) {
            (false, _) => (VIEWPORT_BUCKET, 4),
            (true, false) => (STILL_BUCKET, 8),
            (true, true) => (LARGE_STILL_BUCKET, 8),
        };
        while side > 4 && width.div_ceil(side) * height.div_ceil(side) < workers * per_worker {
            side /= 2;
        }
        (side, side)
    }

    /// Square buckets taken from the centre outwards, like Blender. Each bucket carries its
    /// own position, so a saved accumulation stays valid whatever grid made it.
    fn grid_for(width: usize, height: usize, workers: usize, still: bool) -> Vec<Self> {
        let (tile_width, tile_height) = Self::tile_size(width, height, workers, still);
        let mut buckets = Vec::new();
        for y in (0..height).step_by(tile_height) {
            let rows = tile_height.min(height - y);
            for x in (0..width).step_by(tile_width) {
                let columns = tile_width.min(width - x);
                buckets.push(Self {
                    x,
                    y,
                    width: columns,
                    pixels: vec![[0.0; 4]; columns * rows],
                    guides: vec![[0.0; 6]; columns * rows],
                });
            }
        }
        let (centre_x, centre_y) = (width as i64 / 2, height as i64 / 2);
        buckets.sort_by_key(|bucket| {
            let rows = (bucket.pixels.len() / bucket.width) as i64;
            let dx = bucket.x as i64 + bucket.width as i64 / 2 - centre_x;
            let dy = bucket.y as i64 + rows / 2 - centre_y;
            dx * dx + dy * dy
        });
        buckets
    }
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
    loop {
        let samples = target();
        let sample = completed;
        if cancel.load(Ordering::Relaxed) {
            return Err("Render cancelled".into());
        }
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

/// Longest side of the progressive PNG preview; larger renders are sampled down to it.
pub const PREVIEW_MAX_SIDE: u32 = 1024;
const PREVIEW_INTERVAL: Duration = Duration::from_secs(1);

/// Size of the preview and the pixel step that reaches it.
fn preview_size(width: u32, height: u32) -> (u32, u32, usize) {
    let step = width.max(height).div_ceil(PREVIEW_MAX_SIDE).max(1);
    (width.div_ceil(step), height.div_ceil(step), step as usize)
}

/// The finished first-pass pixels of a bucket that the preview keeps (every `step`-th),
/// with the corner they go to in the preview.
fn preview_tile(bucket: &Bucket, step: usize, settings: &Scene<'_>) -> Option<(u32, u32, image::RgbaImage)> {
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
fn preview_hdr(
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
fn pixel_rect(width: u32, height: u32, region: [f32; 4]) -> (u32, u32, u32, u32) {
    let low = |fraction: f32, size: u32| ((fraction.clamp(0.0, 1.0) * size as f32).floor() as u32).min(size - 1);
    let (x0, y0) = (low(region[0], width), low(region[1], height));
    let x1 = ((region[2].clamp(0.0, 1.0) * width as f32).ceil() as u32).clamp(x0 + 1, width);
    let y1 = ((region[3].clamp(0.0, 1.0) * height as f32).ceil() as u32).clamp(y0 + 1, height);
    (x0, y0, x1 - x0, y1 - y0)
}

/// A full-resolution crop of `snapshot` for `region`, with the region it really covers.
fn crop_detail(snapshot: &image::RgbaImage, region: [f32; 4], hdr: Option<HdrFrame>) -> PreviewDetail {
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
fn preview_image(buckets: &[Bucket], settings: &Scene<'_>, request: &Request, completed: u32) -> image::RgbaImage {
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

fn encode_image(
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

fn hdr_frame(buckets: &[Bucket], settings: &Scene<'_>, request: &Request, completed: u32) -> HdrFrame {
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

fn encode_pixel(value: &[f32; 4], settings: &Scene<'_>, inverse: f32) -> [u8; 4] {
    let alpha = (value[3] * inverse).clamp(0.0, 1.0);
    let factor = inverse / alpha.max(0.00001);
    let input = [value[0], value[1], value[2]].map(|channel| channel * factor);
    let [r, g, b] = color::encode(input, settings.contrast, settings.uniforms);
    [r, g, b, (alpha * 255.0).round() as u8]
}

struct Scene<'a> {
    uniforms: &'a [f32],
    environment: Option<&'a Environment>,
    origin: [f64; 3],
    forward: [f64; 3],
    right: [f64; 3],
    up: [f64; 3],
    light: [f64; 3],
    light_color: [f32; 3],
    color: [f32; 3],
    background: [f32; 3],
    exposure_scale: f32,
    contrast: f32,
    intensity: f32,
    shadows: bool,
    transparent: bool,
    ambient: [f32; 3],
    /// Navigation and preview frames skip cast shadows, and trace rays and normals at the
    /// size of their own (large) pixels, so they finish fast enough to show where the
    /// camera is heading. Ambient occlusion follows the user's setting, probed along the normal
    /// instead of with a random ray.
    navigation: bool,
    /// Records the albedo and normal of the first hit for denoising.
    guided: bool,
    /// Size of one pixel of a navigation frame in world units: `[per unit of travel, constant]`.
    pixel_footprint: [f64; 2],
}

impl<'a> Scene<'a> {
    fn new(request: &'a Request) -> Self {
        Self::from_uniforms(&request.uniforms, request.environment.as_ref())
    }

    fn from_uniforms(u: &'a [f32], environment: Option<&'a Environment>) -> Self {
        let (sin_az, cos_az) = f64::from(u[32]).sin_cos();
        let (sin_el, cos_el) = f64::from(u[33]).sin_cos();
        let [forward, right, up] = basis(u[4], u[5], u[21]);
        let exposure_scale = u[16].exp2();
        let background_scale = if (0.5..=1.5).contains(&u[SCENE_BACKGROUND_UNIFORM + 3]) {
            exposure_scale
        } else {
            1.0
        };
        Self {
            uniforms: u,
            environment,
            origin: std::array::from_fn(|i| f64::from(u[i])),
            forward: forward.map(f64::from),
            right: right.map(f64::from),
            up: up.map(f64::from),
            light: [sin_az * cos_el, sin_el, cos_az * cos_el],
            light_color: [u[28], u[29], u[30]],
            color: if u[12] > 0.0 {
                [0.18, 0.48, 0.62]
            } else {
                [u[24], u[25], u[26]]
            },
            background: [u[80], u[81], u[82]].map(|channel| channel * background_scale),
            exposure_scale,
            contrast: u[51],
            intensity: u[34].max(0.0),
            shadows: u[19] > 0.5,
            transparent: u[SCENE_OPTIONS_UNIFORM + 1] > 0.5,
            ambient: std::array::from_fn(|i| u[LIGHTING_UNIFORM_OFFSET + i]),
            navigation: false,
            guided: false,
            pixel_footprint: [0.0; 2],
        }
    }

    fn camera_ray(&self, uv: [f32; 2], lens: [f32; 2]) -> ([f64; 3], [f64; 3]) {
        let point = world_point_at_depth(self.uniforms, uv, 1.0);
        if self.uniforms[SCENE_OPTIONS_UNIFORM] > 0.0 {
            let origin = world_point_at_depth(self.uniforms, uv, 0.0).map(f64::from);
            return (
                origin,
                normalize(std::array::from_fn(|i| f64::from(point[i]) - origin[i])),
            );
        }
        let shift: [f64; 3] = std::array::from_fn(|i| {
            self.right[i] * f64::from(lens[0]) + self.up[i] * f64::from(lens[1])
        });
        let focus = if lens == [0.0; 2] {
            1.0
        } else {
            f64::from(self.uniforms[41])
        };
        let origin = std::array::from_fn(|i| self.origin[i] + shift[i]);
        let direction = normalize(std::array::from_fn(|i| {
            (f64::from(point[i]) - self.origin[i]) * focus - shift[i]
        }));
        (origin, direction)
    }

    fn lens_offset(&self, [x, y]: [u32; 2], index: u32) -> [f32; 2] {
        let aperture = self.uniforms[42];
        if aperture <= 0.0 || self.uniforms[SCENE_OPTIONS_UNIFORM] > 0.0 {
            return [0.0; 2];
        }
        let seed = x.wrapping_add(13_763_u32.wrapping_mul(y));
        let shift = [44_293, 94_273].map(|offset| {
            (sampling::pixel_hash(seed.wrapping_add(offset)) >> 8) as f32 / 16_777_216.0
        });
        let radius = (shift[0] + index as f32 * 0.438_579_02).fract().sqrt() * aperture;
        let turn = (shift[1] + index as f32 * 0.328_173_4).fract();
        let blades = self.uniforms[BOKEH_UNIFORM_OFFSET];
        if blades < 3.0 {
            let (sin, cos) = (std::f32::consts::TAU * turn).sin_cos();
            return [radius * cos, radius * sin];
        }
        let sector = turn * blades;
        let step = std::f32::consts::TAU / blades;
        let start = sector.floor() * step + self.uniforms[BOKEH_UNIFORM_OFFSET + 1];
        let (sin_a, cos_a) = start.sin_cos();
        let (sin_b, cos_b) = (start + step).sin_cos();
        let blend = sector.fract();
        [
            radius * (cos_a * (1.0 - blend) + cos_b * blend),
            radius * (sin_a * (1.0 - blend) + sin_b * blend),
        ]
    }

    fn detail_at(&self, field: &DistanceSampler<'_>, point: [f64; 3]) -> f32 {
        let reduced = self.uniforms[PREVIEW_WIDTH_UNIFORM] > 0.0
            && self.uniforms[FULL_PRECISION_PREVIEW_UNIFORM] == 0.0;
        field.detail_at(point, self.origin, reduced)
    }

    /// Width of one navigation pixel at `travel` along the ray.
    fn footprint(&self, travel: f64) -> f64 {
        self.pixel_footprint[1] + self.pixel_footprint[0] * travel
    }

    fn sample_distance(&self, field: &mut DistanceSampler<'_>, point: [f64; 3]) -> Result<f64, String> {
        field.sample_with_detail(point, self.detail_at(field, point)).map_err(|error| error.to_string())
    }

    fn trace(
        &self,
        signed_field: bool,
        mut sample: impl FnMut([f64; 3]) -> Result<f64, String>,
        origin: [f64; 3],
        ray: [f64; 3],
    ) -> Result<Option<f64>, String> {
        let first = sample(origin)?;
        let signed = signed_field && first < 0.0;
        let side = if signed { -1.0 } else { 1.0 };
        let quality = f64::from(self.uniforms[18].clamp(0.5, 8.0));
        let mut travel = 0.0;
        let mut closest = (f64::INFINITY, 0.0);
        let steps = if self.uniforms[23] > 0.5 {
            MAX_RAY_STEPS
        } else {
            256
        };
        let tolerance = |travel: f64| {
            let base = 0.00008 * travel.max(1.0) * distance_factor(travel) / quality;
            if self.navigation { base.max(0.5 * self.footprint(travel)) } else { base }
        };
        for step in 0..steps {
            let distance = side
                * if step == 0 {
                    first
                } else {
                    sample(along(origin, ray, travel))?
                };
            if distance < closest.0 {
                closest = (distance, travel);
            }
            if distance < tolerance(travel) {
                return Ok(Some(travel));
            }
            travel += distance * 0.8;
            if travel > MAX_DISTANCE {
                return Ok(None);
            }
        }
        let (distance, travel) = closest;
        Ok(
            (distance < 2.0 * tolerance(travel)).then_some(travel),
        )
    }

    fn pixel(
        &self,
        field: &mut DistanceSampler<'_>,
        uv: [f32; 2],
        pixel: [u32; 2],
        sample: u32,
    ) -> Result<[f32; 4], String> {
        self.pixel_guided(field, uv, pixel, sample, &mut [0.0; 6])
    }

    /// `pixel`, also writing the albedo and the normal of the first hit to `guide`
    /// (zeros on a miss, as the GPU guide passes).
    fn pixel_guided(
        &self,
        field: &mut DistanceSampler<'_>,
        uv: [f32; 2],
        pixel: [u32; 2],
        sample: u32,
        guide: &mut [f32; 6],
    ) -> Result<[f32; 4], String> {
        let (origin, direction) = self.camera_ray(uv, self.lens_offset(pixel, sample));
        let Some(depth) = self.trace(
            field.is_signed(),
            |point| self.sample_distance(field, point),
            origin,
            direction,
        )?
        else {
            return Ok(if self.transparent {
                [0.0; 4]
            } else {
                self.fogged(self.background(direction), 30.0)
            });
        };
        let path_traced = self.uniforms[PATH_UNIFORM_OFFSET] > 0.5 && self.uniforms[23] > 0.5;
        if path_traced && !self.guided {
            return self.path_trace(field, origin, direction, depth, pixel, sample);
        }
        let point = along(origin, direction, depth);
        let normal = self.surface_normal(field, point, direction, depth)?;
        if self.guided {
            let albedo = self.base_color(normal);
            *guide = [albedo[0], albedo[1], albedo[2], normal[0] as f32, normal[1] as f32, normal[2] as f32];
        }
        if path_traced {
            return self.path_trace(field, origin, direction, depth, pixel, sample);
        }
        let view = direction.map(|value| -value);
        let material = Material::new(self.uniforms, self.base_color(normal));
        let ambient = self.ambient_light(normal);
        let visibility = self.ambient_visibility(field, origin, point, normal, depth, pixel, sample)?;
        let mut seed = pixel[0].wrapping_mul(1973).wrapping_add(pixel[1].wrapping_mul(9277))
            .wrapping_add(sample.wrapping_mul(26699));
        // The sun is sampled twice, from the light and from the material, and the two are
        // weighted against each other, so a sharp coat does not leave isolated bright pixels.
        let sun = self.sun_light(field, point, normal, view, origin, depth, &material, &mut seed)?;
        let by_lobe = self.sun_by_lobe(field, point, normal, view, origin, depth, &material, &mut seed)?;
        let transmission = material.ambient_transmission(normal, view);
        let emission = material.emission(normal, view);
        // As on the GPU, an HDRI leaves the sun unoccluded and anything else shares the AO.
        let sun_visibility = if self.uniforms[PATH_UNIFORM_OFFSET + 1] == HDRI_ENVIRONMENT as f32 {
            1.0
        } else {
            visibility
        };
        let color = std::array::from_fn(|i| {
            (material.base[i] * ambient[i] * visibility * transmission
                + (sun[i] + by_lobe[i]) * sun_visibility
                + emission[i])
                * self.exposure_scale
        });
        Ok(self.fogged(color, depth as f32))
    }

    /// Ray-traced ambient occlusion, as `ray_traced_occlusion` in `fractal.wgsl`: four
    /// cosine-weighted rays per sample, one in each quadrant of the pixel's AO sample, and
    /// `1 - strength x mean occlusion` clamped to [0, 1]. Averaged over the samples it converges
    /// without the bands that probes of an inexact fractal distance draw.
    #[allow(clippy::too_many_arguments)]
    fn ambient_visibility(
        &self,
        field: &mut DistanceSampler<'_>,
        camera: [f64; 3],
        point: [f64; 3],
        normal: [f64; 3],
        depth: f64,
        pixel: [u32; 2],
        sample: u32,
    ) -> Result<f32, String> {
        let strength = self.uniforms[14];
        // The slider is the radius at 3.2 units from the camera; it scales with the distance.
        let radius = f64::from(self.uniforms[15]) * depth.max(0.0) / 3.2;
        if self.uniforms[13] <= 0.5 || strength <= 0.0 || radius <= 0.0
            || self.uniforms[PATH_UNIFORM_OFFSET] > 0.5
            || self.uniforms[11] > 0.5 || self.uniforms[6] > 0.5
            || self.ambient == [0.0; 3]
        {
            return Ok(1.0);
        }
        let side = if field.is_signed() && self.sample_distance(field, camera)? < 0.0 {
            -1.0
        } else {
            1.0
        };
        let quality = f64::from(self.uniforms[18]).clamp(0.5, 8.0);
        let hit_tolerance = (0.00008_f64).max(depth * 0.00008) * distance_factor(depth) / quality;
        let bias = (2.0 * hit_tolerance).min(radius * 0.125);
        let origin = along(point, normal, bias);
        let base = ao_sample(pixel, sample);
        let reference = if normal[2].abs() > 0.95 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0] };
        let tangent = normalize([
            reference[1] * normal[2] - reference[2] * normal[1],
            reference[2] * normal[0] - reference[0] * normal[2],
            reference[0] * normal[1] - reference[1] * normal[0],
        ]);
        let bitangent = [
            normal[1] * tangent[2] - normal[2] * tangent[1],
            normal[2] * tangent[0] - normal[0] * tangent[2],
            normal[0] * tangent[1] - normal[1] * tangent[0],
        ];
        let mut occlusion = 0.0;
        for k in 0..4u32 {
            let u = (base[0] + f64::from(k & 1)) * 0.5;
            let v = (base[1] + f64::from(k >> 1)) * 0.5;
            let angle = v * std::f64::consts::TAU;
            let radial = u.sqrt();
            let height = (1.0 - u).max(0.0).sqrt();
            let ray: [f64; 3] = std::array::from_fn(|i| {
                radial * (tangent[i] * angle.cos() + bitangent[i] * angle.sin()) + normal[i] * height
            });
            // Occlusion along one ray: a blocker near the surface counts fully and fades out
            // towards the radius; a ray that runs out of steps is crawling along nearby geometry
            // (an inner corner) and counts as blocked where it stopped.
            let mut distance = bias;
            let mut hit_distance = radius;
            let mut reached = false;
            for _ in 0..64 {
                if distance >= radius {
                    reached = true;
                    break;
                }
                let step = side * self.sample_distance(field, along(origin, ray, distance))?;
                if step <= bias * 0.25 {
                    hit_distance = distance;
                    reached = true;
                    break;
                }
                distance += step * 0.8;
            }
            if !reached {
                hit_distance = distance.min(radius);
            }
            occlusion += 0.25 * (1.0 - smoothstep(0.5 * radius, radius, hit_distance));
        }
        Ok((1.0 - strength * occlusion as f32).clamp(0.0, 1.0))
    }

    fn surface_normal(
        &self,
        field: &mut DistanceSampler<'_>,
        point: [f64; 3],
        direction: [f64; 3],
        depth: f64,
    ) -> Result<[f64; 3], String> {
        let focal = if self.uniforms[40] > 0.0 {
            self.uniforms[40]
        } else {
            1.8
        };
        let smoothness = f64::from(self.uniforms[17]) * distance_factor(depth);
        let footprint =
            f64::from(self.uniforms[20]) * depth / f64::from((self.uniforms[10] * focal).max(1.0));
        let precision_floor = 1e-6
            * point
                .iter()
                .map(|coordinate| coordinate.abs())
                .fold(1.0, f64::max);
        let mut epsilon = smoothness.max(footprint).max(precision_floor);
        if self.navigation {
            epsilon = epsilon.max(0.5 * self.footprint(depth));
        }
        let detail = self.detail_at(field, point);
        let mut gradient = [0.0; 3];
        for axis in 0..3 {
            let mut a = point;
            let mut b = point;
            a[axis] += epsilon;
            b[axis] -= epsilon;
            gradient[axis] = field.sample_with_detail(a, detail).map_err(|error| error.to_string())?
                - field.sample_with_detail(b, detail).map_err(|error| error.to_string())?;
        }
        let mut normal = if (1.0e-24..=1.0e30).contains(&dot(gradient, gradient)) {
            normalize(gradient)
        } else {
            direction.map(|value| -value)
        };
        if dot(normal, direction) > 0.0 {
            normal = normal.map(|value| -value);
        }
        Ok(normal)
    }

    /// Angular size of the sun as the span of its cone in cosine space (`1 - cos` of its radius).
    fn sun_cone(&self) -> f32 {
        self.uniforms[LIGHTING_UNIFORM_OFFSET + 3].max(0.0)
    }

    /// A sun with an angular radius that is being refined: its cone is integrated.
    fn soft_sun(&self) -> bool {
        !self.navigation && self.shadows && self.sun_cone() > 0.0 && self.intensity > 0.0
    }

    fn sun_radiance(&self) -> [f32; 3] {
        self.light_color.map(|channel| channel * self.intensity * std::f32::consts::PI)
    }

    fn sun_blocked(
        &self,
        field: &mut DistanceSampler<'_>,
        point: [f64; 3],
        normal: [f64; 3],
        origin: [f64; 3],
        direction: [f64; 3],
        depth: f64,
    ) -> Result<bool, String> {
        if !self.shadows || self.navigation {
            return Ok(false);
        }
        directional_shadow(
            self,
            field,
            point,
            normal,
            origin,
            direction,
            depth,
            f64::from(self.uniforms[18].clamp(0.5, 8.0)),
            if self.uniforms[23] > 0.5 { 160 } else { 96 },
        )
    }

    /// Light from the sun by choosing a direction toward it: inside its cone when it has one,
    /// weighted against the material's own directions, and in the single sun direction with
    /// softened lobes otherwise. The caller applies the path throughput.
    fn sun_light(
        &self,
        field: &mut DistanceSampler<'_>,
        point: [f64; 3],
        normal: [f64; 3],
        view: [f64; 3],
        origin: [f64; 3],
        depth: f64,
        material: &Material,
        seed: &mut u32,
    ) -> Result<[f32; 3], String> {
        if self.intensity <= 0.0 {
            return Ok([0.0; 3]);
        }
        let soft = self.soft_sun();
        let light = if soft {
            let delta = self.sun_cone() * random(seed);
            path_direction(self.light, f64::from(1.0 - delta), f64::from(random(seed)))
        } else {
            self.light
        };
        let cosine = dot(normal, light).max(0.0) as f32;
        if cosine <= 0.0 || self.sun_blocked(field, point, normal, origin, light, depth)? {
            return Ok([0.0; 3]);
        }
        let bsdf = if soft {
            material.bsdf(normal, view, light)
        } else {
            material.widened(sun_widening(self.uniforms, true)).bsdf(normal, view, light)
        };
        let weight = if soft {
            mis_weight(1.0 / (2.0 * std::f32::consts::PI * self.sun_cone()), bsdf.pdf)
        } else {
            1.0
        };
        let radiance = self.sun_radiance();
        Ok(std::array::from_fn(|i| bsdf.value[i] * radiance[i] * cosine * weight))
    }

    /// What a bounce direction that escapes into the sun's cone adds, before the throughput.
    fn sun_hit_radiance(&self, ray: [f64; 3], pdf: f32) -> [f32; 3] {
        let cone = self.sun_cone();
        if !self.soft_sun() || dot(ray, self.light) < f64::from(1.0 - cone) {
            return [0.0; 3];
        }
        let solid_angle = 2.0 * std::f32::consts::PI * cone;
        let weight = mis_weight(pdf, 1.0 / solid_angle);
        self.sun_radiance().map(|channel| channel / solid_angle * weight)
    }

    /// The second strategy for engines without bounces: a direction chosen by the material,
    /// kept when it points into the sun's cone and is not blocked.
    fn sun_by_lobe(
        &self,
        field: &mut DistanceSampler<'_>,
        point: [f64; 3],
        normal: [f64; 3],
        view: [f64; 3],
        origin: [f64; 3],
        depth: f64,
        material: &Material,
        seed: &mut u32,
    ) -> Result<[f32; 3], String> {
        if !self.soft_sun() {
            return Ok([0.0; 3]);
        }
        let ray = material.sample(normal, view, [random(seed), random(seed), random(seed)]);
        if dot(ray, self.light) < f64::from(1.0 - self.sun_cone()) {
            return Ok([0.0; 3]);
        }
        let bsdf = material.bsdf(normal, view, ray);
        let cosine = dot(normal, ray).max(0.0) as f32;
        if bsdf.pdf <= 0.0 || cosine <= 0.0 || self.sun_blocked(field, point, normal, origin, ray, depth)? {
            return Ok([0.0; 3]);
        }
        let radiance = self.sun_hit_radiance(ray, bsdf.pdf);
        Ok(std::array::from_fn(|i| bsdf.value[i] * cosine / bsdf.pdf * radiance[i]))
    }

    fn base_color(&self, normal: [f64; 3]) -> [f32; 3] {
        let style = self.uniforms[12];
        if style < 1.0 {
            return self.color;
        }
        let view = [dot(self.right, normal), dot(self.up, normal), -dot(self.forward, normal)];
        // Same rotation as `rotated_matcap_normal` in the shader.
        let (sin, cos) = f64::from(self.uniforms[52]).sin_cos();
        let view = [cos * view[0] + sin * view[1], -sin * view[0] + cos * view[1], view[2]];
        matcap_base(style as u32 - 1, normal, view)
    }

    fn path_trace(
        &self,
        field: &mut DistanceSampler<'_>,
        mut origin: [f64; 3],
        mut direction: [f64; 3],
        primary_depth: f64,
        [x, y]: [u32; 2],
        sample: u32,
    ) -> Result<[f32; 4], String> {
        let mut seed = x.wrapping_mul(1973).wrapping_add(y.wrapping_mul(9277))
            .wrapping_add(sample.wrapping_mul(26699));
        let mut environment_seed = seed ^ 0xa511_e9b3;
        let world = PATH_UNIFORM_OFFSET;
        let environment = self.environment
            .filter(|_| self.uniforms[world + 1] == HDRI_ENVIRONMENT as f32);
        let importance = environment
            .filter(|_| self.ambient.iter().any(|&channel| channel > 0.0))
            .and_then(|map| Some((map, map.importance()?)));
        let rotation = self.uniforms[world + 2];
        let side = if field.is_signed() && self.sample_distance(field, origin)? < 0.0 { -1.0 } else { 1.0 };
        let mut depth = primary_depth;
        let mut radiance = [0.0; 3];
        let mut throughput = [1.0; 3];
        let limit = (self.uniforms[PATH_UNIFORM_OFFSET + 3] as u32).clamp(1, 8);
        let quality = f64::from(self.uniforms[18].clamp(0.5, 8.0));
        for bounce in 0..limit {
            let point = along(origin, direction, depth);
            let normal = self.surface_normal(field, point, direction, depth)?;
            let view = direction.map(|value| -value);
            let material = Material::new(self.uniforms, self.base_color(normal));
            let emission = material.emission(normal, view);
            let sun = self.sun_light(field, point, normal, view, origin, depth, &material, &mut seed)?;
            for i in 0..3 {
                radiance[i] += throughput[i] * (emission[i] + sun[i]);
            }
            let bias = 0.00016 * depth.max(1.0) * distance_factor(depth) / quality;
            if let Some((environment, importance)) = importance {
                let (light, pdf) = importance.sample(rotation, &mut environment_seed);
                let cosine = dot(normal, light) as f32;
                if cosine > 0.0 {
                    let bsdf = material.bsdf(normal, view, light);
                    if bsdf.value.iter().any(|&channel| channel > 0.0) && matches!(
                        self.path_intersection(field, along(along(point, normal, bias), light, bias), light, side, quality)?,
                        PathIntersection::Escaped
                    ) {
                        let sample = environment.sample(light, rotation, false);
                        let sky = self.lighting_saturation(std::array::from_fn(|i| sample[i] * self.ambient[i]));
                        let weight = cosine * mis_weight(pdf, bsdf.pdf) / pdf;
                        for i in 0..3 {
                            radiance[i] += throughput[i] * bsdf.value[i] * sky[i] * weight;
                        }
                    }
                }
            }

            let lobe = [random(&mut seed), random(&mut seed), random(&mut seed)];
            direction = material.sample(normal, view, lobe);
            let bsdf = material.bsdf(normal, view, direction);
            if bsdf.pdf <= 0.0 {
                break;
            }
            let factor = dot(normal, direction).max(0.0) as f32 / bsdf.pdf;
            for i in 0..3 {
                throughput[i] *= bsdf.value[i] * factor;
            }
            if bounce >= 2 {
                let survival = throughput.into_iter().fold(0.0_f32, f32::max).clamp(0.05, 0.95);
                if random(&mut seed) >= survival {
                    break;
                }
                throughput = throughput.map(|channel| channel / survival);
            }
            origin = along(along(point, normal, bias), direction, bias);
            match self.path_intersection(field, origin, direction, side, quality)? {
                PathIntersection::Hit(next) => depth = next,
                PathIntersection::Escaped => {
                    let sample = match studio_style(self.uniforms[world + 1]) {
                        Some(style) => studio_radiance(style, direction, rotation),
                        None => environment.map_or([1.0; 3], |env| env.sample(direction, rotation, false)),
                    };
                    let sky = self.lighting_saturation(std::array::from_fn(|i| sample[i] * self.ambient[i]));
                    let weight = importance.map_or(1.0, |(_, importance)| {
                        mis_weight(bsdf.pdf, importance.pdf(direction, rotation))
                    });
                    let sun = self.sun_hit_radiance(direction, bsdf.pdf);
                    for i in 0..3 {
                        radiance[i] += throughput[i] * (sky[i] * weight + sun[i]);
                    }
                    break;
                }
                PathIntersection::Exhausted => break,
            }
        }
        Ok(self.fogged(
            radiance.map(|channel| channel * self.exposure_scale),
            primary_depth as f32,
        ))
    }

    fn path_intersection(
        &self,
        field: &mut DistanceSampler<'_>,
        origin: [f64; 3],
        direction: [f64; 3],
        side: f64,
        quality: f64,
    ) -> Result<PathIntersection, String> {
        let mut travel = 0.0;
        let refined = self.uniforms[23] > 0.5 || self.uniforms[FULL_PRECISION_PREVIEW_UNIFORM] > 0.0;
        for _ in 0..if refined { 320 } else { 128 } {
            let distance = side * self.sample_distance(field, along(origin, direction, travel))?;
            if distance < 0.00008 * travel.max(1.0) * distance_factor(travel) / quality {
                return Ok(PathIntersection::Hit(travel));
            }
            travel += distance * 0.8;
            if travel > MAX_DISTANCE {
                return Ok(PathIntersection::Escaped);
            }
        }
        Ok(PathIntersection::Exhausted)
    }

    fn background(&self, direction: [f64; 3]) -> [f32; 3] {
        let u = self.uniforms;
        let offset = SCENE_BACKGROUND_UNIFORM;
        let world = PATH_UNIFORM_OFFSET;
        let hdr = HDRI_ENVIRONMENT as f32;
        // Procedural environments, as `camera_background` in `path_tracer.wgsl`: a linked
        // background uses its own style, otherwise a path-traced scene shows the lighting one.
        if u[offset + 3] > 0.5 {
            if u[offset + 3] <= 1.5
                && let Some(style) = studio_style(u[offset])
            {
                let sample = studio_radiance(style, direction, u[offset + 1]);
                return std::array::from_fn(|i| sample[i] * self.background[i]);
            }
        } else if u[world] > 0.5
            && u[world + 4] > 0.5
            && let Some(style) = studio_style(u[world + 1])
        {
            let sample = studio_radiance(style, direction, u[world + 2]);
            return std::array::from_fn(|i| sample[i] * self.ambient[i] * self.exposure_scale);
        }
        let (tint, rotation, background) = if u[offset + 3] > 0.5 && u[offset] == hdr {
            (self.background, u[offset + 1], true)
        } else if u[offset + 3] <= 0.5 && u[world + 1] == hdr && u[world + 4] > 0.5 {
            (
                self.ambient.map(|value| value * self.exposure_scale),
                u[world + 2],
                false,
            )
        } else {
            return self.background;
        };
        self.environment.map_or(DEFAULT_BACKGROUND, |environment| {
            let sample = environment.sample(direction, rotation, background);
            std::array::from_fn(|i| sample[i] * tint[i])
        })
    }

    /// Moving frames of a path-traced scene (`navigating` in `fractal.wgsl`) take the ambient
    /// light of a procedural environment from the direction of the normal and four directions
    /// tilted 30 degrees from it, so they show the same colours as the paths of a stopped frame.
    fn studio_ambient(&self, style: u32, normal: [f64; 3]) -> [f32; 3] {
        let rotation = self.uniforms[PATH_UNIFORM_OFFSET + 2];
        let reference = if normal[2].abs() > 0.95 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0] };
        let tangent = normalize([
            reference[1] * normal[2] - reference[2] * normal[1],
            reference[2] * normal[0] - reference[0] * normal[2],
            reference[0] * normal[1] - reference[1] * normal[0],
        ]);
        let bitangent = [
            normal[1] * tangent[2] - normal[2] * tangent[1],
            normal[2] * tangent[0] - normal[0] * tangent[2],
            normal[0] * tangent[1] - normal[1] * tangent[0],
        ];
        let mut sky = studio_radiance(style, normal, rotation).map(|value| 0.4 * value);
        for tap in 0..4 {
            let angle = std::f64::consts::FRAC_PI_2 * f64::from(tap) + std::f64::consts::FRAC_PI_4;
            let ray = std::array::from_fn(|i| {
                0.5 * (tangent[i] * angle.cos() + bitangent[i] * angle.sin()) + 0.866_025_4 * normal[i]
            });
            let radiance = studio_radiance(style, ray, rotation);
            for i in 0..3 {
                sky[i] += 0.15 * radiance[i];
            }
        }
        std::array::from_fn(|i| sky[i] * self.ambient[i])
    }

    /// The Saturation of Environment Lighting, as `lighting_saturation` in `path_tracer.wgsl`:
    /// the uniform holds 1 - saturation and the colour is mixed towards its luminance.
    fn lighting_saturation(&self, color: [f32; 3]) -> [f32; 3] {
        let amount = self.uniforms[PATH_UNIFORM_OFFSET + 5].clamp(0.0, 1.0);
        let luma = 0.2126 * color[0] + 0.7152 * color[1] + 0.0722 * color[2];
        color.map(|channel| channel + (luma - channel) * amount)
    }

    fn ambient_light(&self, normal: [f64; 3]) -> [f32; 3] {
        let light = self.unsaturated_ambient_light(normal);
        self.lighting_saturation(light)
    }

    fn unsaturated_ambient_light(&self, normal: [f64; 3]) -> [f32; 3] {
        let world = PATH_UNIFORM_OFFSET;
        if self.uniforms[world] > 0.5
            && self.uniforms[23] <= 0.5
            && let Some(style) = studio_style(self.uniforms[world + 1])
        {
            return self.studio_ambient(style, normal);
        }
        let Some(environment) = self
            .environment
            .filter(|_| self.uniforms[world + 1] == HDRI_ENVIRONMENT as f32)
        else {
            return self.ambient;
        };
        let irradiance = environment.irradiance(normal, self.uniforms[world + 2]);
        std::array::from_fn(|i| irradiance[i] * self.ambient[i])
    }

    fn fogged(&self, color: [f32; 3], depth: f32) -> [f32; 4] {
        let uniforms = self.uniforms;
        let visibility = (-uniforms[43] * (depth - uniforms[47]).max(0.0)).exp();
        let [r, g, b] = std::array::from_fn(|channel| {
            uniforms[44 + channel] * (1.0 - visibility) + color[channel] * visibility
        });
        [r, g, b, 1.0]
    }
}

/// The AO sample of a pixel, as `pixel_sample(pixel, index, 0)` in `fractal.wgsl`: a per-pixel
/// scramble plus the R2 sequence.
fn ao_sample(pixel: [u32; 2], index: u32) -> [f64; 2] {
    let seed = pixel[0].wrapping_mul(1973).wrapping_add(pixel[1].wrapping_mul(9277));
    let scramble = [pixel_random(seed), pixel_random(seed.wrapping_add(26699))];
    let index = index as f32;
    [
        (scramble[0] + index * 0.754_877_7).fract() as f64,
        (scramble[1] + index * 0.569_840_3).fract() as f64,
    ]
}

/// `pixel_hash` and `pixel_random` of `fractal.wgsl`.
fn pixel_random(seed: u32) -> f32 {
    let mut bits = seed;
    bits = (bits ^ (bits >> 16)).wrapping_mul(0x7feb_352d);
    bits = (bits ^ (bits >> 15)).wrapping_mul(0x846c_a68b);
    bits ^= bits >> 16;
    (bits >> 8) as f32 / 16_777_216.0
}

fn smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn distance_factor(travel: f64) -> f64 {
    1.0 + travel.clamp(0.0, 10.0) * 0.5
}

/// Accent colours `[positive X, Y, Z, negative X, Y, Z]` that tint each matcap style by face.
fn matcap_accents(style: u32) -> [[f32; 3]; 6] {
    match style {
        1 => [[0.79, 0.67, 0.96], [0.97, 0.87, 0.69], [0.67, 0.90, 0.82], [0.96, 0.69, 0.80], [0.62, 0.73, 0.95], [0.65, 0.85, 0.98]],
        2 => [[0.93, 0.32, 0.17], [0.86, 0.60, 0.27], [0.36, 0.68, 0.55], [0.76, 0.45, 0.32], [0.52, 0.28, 0.26], [0.91, 0.49, 0.27]],
        3 => [[0.71, 0.23, 0.93], [0.16, 0.78, 0.92], [0.39, 0.29, 0.96], [0.87, 0.19, 0.58], [0.19, 0.37, 0.81], [0.54, 0.28, 0.73]],
        5 => [[0.93, 0.55, 0.17], [0.96, 0.83, 0.44], [0.75, 0.73, 0.27], [0.84, 0.39, 0.16], [0.67, 0.55, 0.22], [0.97, 0.70, 0.32]],
        6 => [[0.46, 0.61, 0.86], [0.83, 0.77, 0.63], [0.49, 0.74, 0.72], [0.67, 0.61, 0.79], [0.36, 0.49, 0.70], [0.62, 0.72, 0.85]],
        7 => [[0.79, 0.34, 0.24], [0.91, 0.64, 0.39], [0.62, 0.43, 0.39], [0.69, 0.48, 0.28], [0.52, 0.30, 0.24], [0.82, 0.45, 0.32]],
        8 => [[0.15, 0.76, 0.57], [0.62, 0.85, 0.31], [0.19, 0.69, 0.83], [0.22, 0.56, 0.42], [0.15, 0.45, 0.62], [0.27, 0.75, 0.38]],
        _ => [[0.10, 0.70, 0.90], [0.32, 0.85, 0.64], [0.29, 0.48, 0.94], [0.34, 0.30, 0.78], [0.15, 0.45, 0.90], [0.14, 0.76, 0.77]],
    }
}

/// Base colour of the matcap styles, mirroring `surface_base_color` in `path_tracer.wgsl`.
/// `view` is the normal in camera space, already turned by the matcap rotation.
fn matcap_base(style: u32, normal: [f64; 3], view: [f64; 3]) -> [f32; 3] {
    let clamp01 = |v: f32| v.clamp(0.0, 1.0);
    let color: [f32; 3] = if style == 0 {
        let light = dot(normal, normalize([0.5, 0.8, 1.0])).max(0.0) as f32;
        [0.18, 0.48, 0.62].map(|channel| channel * (0.2 + 0.8 * light))
    } else {
        let lit = |axis: [f64; 3]| dot(view, normalize(axis)).max(0.0) as f32;
        let diffuse = lit([-0.4, 0.7, 0.8]);
        let rim = (1.0 - (view[2].abs() as f32).clamp(0.0, 1.0)).powi(2);
        let spec = |power: i32| lit([-0.35, 0.55, 0.85]).powi(power);
        let (broad, sharp) = (spec(8), spec(64));
        let mix = |terms: &[([f32; 3], f32)]| -> [f32; 3] {
            std::array::from_fn(|i| terms.iter().map(|(color, weight)| color[i] * weight).sum())
        };
        match style {
            1 => mix(&[([0.48, 0.53, 0.6], 0.3 + 0.7 * diffuse), ([0.5; 3], spec(24)), ([0.1; 3], rim)]),
            2 => mix(&[([0.47, 0.19, 0.07], 0.25 + 0.8 * diffuse), ([1.0, 0.65, 0.32], spec(24)), ([0.16, 0.06, 0.02], rim)]),
            3 => mix(&[([0.15, 0.08, 0.32], 0.3 + 0.8 * diffuse), ([0.08, 0.5, 0.7], rim), ([0.75, 0.45, 0.9], spec(24))]),
            4 | 5 => mix(&[([0.50, 0.33, 0.10], 0.25 + 0.85 * diffuse), ([1.0, 0.83, 0.42], 0.5 * broad + 0.6 * sharp)]),
            6 => mix(&[([0.22, 0.27, 0.34], 0.22 + 0.8 * diffuse), ([0.7, 0.8, 1.0], 0.45 * broad + sharp), ([0.15, 0.25, 0.4], rim)]),
            7 => mix(&[([0.54, 0.27, 0.18], 0.35 + 0.65 * diffuse), ([0.18, 0.10, 0.07], broad)]),
            8 => mix(&[([0.04, 0.27, 0.22], 0.3 + 0.8 * diffuse), ([0.20, 0.95, 0.70], 0.32 * broad + 0.5 * sharp), ([0.04, 0.18, 0.12], rim)]),
            _ => mix(&[([0.12, 0.06, 0.18], 0.3 + 0.7 * diffuse), ([0.70, 0.20, 0.60], broad), ([0.16, 0.50, 0.95], rim), ([0.9, 0.8, 1.0], sharp)]),
        }
    };
    if style == 9 {
        return color.map(clamp01);
    }
    let direction = if style == 0 { normal } else { view };
    let accents = matcap_accents(style);
    let accent: [f32; 3] = std::array::from_fn(|channel| {
        (0..3)
            .map(|axis| {
                let palette = accents[axis + if direction[axis] >= 0.0 { 0 } else { 3 }];
                (direction[axis] * direction[axis]) as f32 * palette[channel]
            })
            .sum()
    });
    let gain = color::luma(color) / color::luma(accent).max(1e-6);
    std::array::from_fn(|i| clamp01(color[i] * 0.35 + accent[i] * gain * 0.65))
}

fn directional_shadow(
    scene: &Scene<'_>,
    field: &mut DistanceSampler<'_>,
    point: [f64; 3],
    normal: [f64; 3],
    camera: [f64; 3],
    ray: [f64; 3],
    depth: f64,
    quality: f64,
    steps: usize,
) -> Result<bool, String> {
    let side =
        if field.is_signed() && scene.sample_distance(field, camera)? < 0.0 {
            -1.0
        } else {
            1.0
        };
    let tolerance = 0.00008 * depth.max(1.0) * distance_factor(depth) / quality;
    let bias = 2.0 * tolerance;
    let origin = along(point, normal, bias);
    let mut travel = bias;
    for _ in 0..steps {
        if travel >= MAX_DISTANCE {
            break;
        }
        let distance = side * scene.sample_distance(field, along(origin, ray, travel))?;
        if distance <= tolerance * 0.5 {
            return Ok(true);
        }
        travel += distance * 0.8;
    }
    Ok(false)
}

fn along(origin: [f64; 3], ray: [f64; 3], t: f64) -> [f64; 3] {
    std::array::from_fn(|i| origin[i] + ray[i] * t)
}

fn mis_weight(pdf: f32, other: f32) -> f32 {
    pdf * pdf / (pdf * pdf + other * other)
}

fn normalize(vector: [f64; 3]) -> [f64; 3] {
    let size = dot(vector, vector).sqrt();
    if size > 0.0 && size.is_finite() {
        vector.map(|value| value / size)
    } else {
        [0.0, 0.0, 1.0]
    }
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

