// SPDX-License-Identifier: GPL-3.0-only

//! Entry points of the CPU renderer: devices, still and viewport renderers, the `render*`
//! functions, focus and colour sampling. The per-pixel work stays in the parent module.

use super::*;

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
pub(super) struct Accumulated(pub(super) Vec<Bucket>);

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

pub(super) fn prepare(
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
