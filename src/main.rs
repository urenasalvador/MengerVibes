// SPDX-License-Identifier: GPL-3.0-only

use mengervibes::legacy_preset::{self, *};

mod about;
mod adaptive_viewport;
mod denoise;
mod viewport_denoise;
mod export;
#[cfg(windows)]
mod file_dialog;
mod file_browser;
mod camera_effects;
mod color_management;
mod cpu_render;
mod cpu_viewport;
mod history;
mod hdri;
mod graph_workspace;
mod graph_render;
mod gpu_render;
mod desktop_renderer;
mod preset_gallery;
mod render_cli;
mod startup;
mod pixel_sampling;
mod intelligent_sampling;
mod numeric_wheel;
mod app_viewport;
mod app_navigation;
mod app_panels;
mod app_presets;
mod app_events;
mod camera;
pub(crate) use camera::*;
mod scene_params;
pub(crate) use scene_params::*;
mod lighting;
pub(crate) use lighting::*;
use camera_effects::CameraEffects;
use desktop_renderer::Renderer;
use gpu_render::GpuViewport;
use std::{collections::HashSet, sync::Arc, time::{Duration, Instant}};
use winit::{application::ApplicationHandler, event::{DeviceEvent, DeviceId, ElementState, MouseButton, MouseScrollDelta, WindowEvent}, event_loop::{ActiveEventLoop, EventLoop, ControlFlow}, keyboard::{KeyCode, PhysicalKey}, window::{Window, WindowId}};

const APP_NAME: &str = "MengerVibes";
use mengervibes::render_engine::camera::*;
const CAMERA_UNIFORM_BYTES: u64 = (CAMERA_UNIFORM_FLOATS * std::mem::size_of::<f32>()) as u64;
const CONTRAST_RANGE: std::ops::RangeInclusive<f32> = 0.5..=3.0;
const AO_STRENGTH_RANGE: std::ops::RangeInclusive<f32> = 0.0..=10.0;
const AO_RADIUS_RANGE: std::ops::RangeInclusive<f32> = 0.000001..=2.0;
const MAX_FORMULA_DEPTH: u32 = 14;
const LIGHT_ANGULAR_RADIUS: std::ops::RangeInclusive<f32> = 0.0..=45.0;
const DEFAULT_VIEWPORT_SAMPLES: u32 = 16;
const STARTING_FOCAL_MM: f32 = 60.0;
const MOVING_SAMPLE_COUNTS: [u32; 3] = [1, 2, 4];
const MOVING_SAMPLES_UNIFORM: usize = PATH_UNIFORM_OFFSET + 6;
const MOVING_BOUNCES_UNIFORM: usize = PATH_UNIFORM_OFFSET + 7;
const DETAIL_QUALITY: std::ops::RangeInclusive<f32> = 0.5..=8.0;
const SMOOTHNESS: std::ops::RangeInclusive<f32> = 0.0..=0.2;
const SMOOTHNESS_KEY_FLOOR: f32 = 0.000020;
const FRACTAL_SHADER: &str = concat!(include_str!("contrast.wgsl"), "\n", include_str!("fractal_kernels.wgsl"), "\n", include_str!("fractal.wgsl"), "\n",
    include_str!("path_tracer.wgsl"), "\n", include_str!("pixel_sampling.wgsl"), "\n", include_str!("intelligent_sampling.wgsl"));
const COMPOSITE_SHADER: &str = concat!(include_str!("contrast.wgsl"), "\n", include_str!("composite.wgsl"));
const MAX_SAMPLES: u32 = 4096;
const REFINE_TILE_WIDTH: u32 = 256;
const REFINE_TILE_HEIGHT: u32 = 128;
fn color_edit_button(ui: &mut egui::Ui, color: &mut [f32; 3]) {
    // The RGB widget converts through HSV even when it only paints the swatch.
    let mut edited = *color;
    if ui.color_edit_button_rgb(&mut edited).changed() {
        *color = edited;
    }
}

fn precision_slider(ui: &mut egui::Ui, value: &mut f32, range: std::ops::RangeInclusive<f32>, label: &str, logarithmic: bool, degree_step: bool) -> egui::Response {
    let lo = *range.start();
    let hi = *range.end();
    let log_floor = if lo == 0.0 { 0.0001 } else { lo };
    let (shift, dx) = ui.input(|i| (i.modifiers.shift, i.pointer.delta().x));
    let track_origin = ui.next_widget_position();
    let track_width = ui.spacing().slider_width.max(1.0);
    let ctx = ui.ctx();
    // The slider and its numeric field are separate drag targets. Only the track
    // needs custom handling. The numeric field already supports Shift.
    let track = ctx.dragged_id().or_else(|| ctx.drag_stopped_id())
        .and_then(|id| ctx.read_response(id))
        .filter(|r| {
            (r.rect.left() - track_origin.x).abs() < 1.0
                && (r.rect.width() - track_width).abs() < 1.0
                && r.rect.y_range().contains(track_origin.y + 1.0)
        });
    let fine_value = track.and_then(|track| {
        let fine_id = track.id.with("precision_drag");
        let started = ctx.drag_started_id() == Some(track.id);
        let stopped = ctx.drag_stopped_id() == Some(track.id);
        let relative = ctx.data_mut(|data| {
            let relative = shift || (!started && data.get_temp::<bool>(fine_id).unwrap_or(false));
            data.insert_temp(fine_id, relative && !stopped);
            relative
        });
        relative.then(|| {
            let sensitivity = if shift { 0.1 } else { 1.0 };
            let motion = if started { 0.0 } else { dx * sensitivity / track_width };
            if motion == 0.0 {
                *value
            } else if logarithmic {
                let next = value.max(log_floor) * ((hi / log_floor).ln() * motion).exp();
                if lo == 0.0 && next < log_floor { 0.0 } else { next }
            } else {
                *value + (hi - lo) * motion
            }
        })
    });
    let step = if degree_step { 1.0 } else { numeric_wheel::slider_step(f64::from(lo), f64::from(hi)) };
    // The label sits outside the slider, so the wheel changes the value only over the track
    // and the number, not over the label text.
    ui.horizontal(|ui| {
        let mut slider = egui::Slider::from_get_set(f64::from(lo)..=f64::from(hi), |edit| {
            if let Some(edited) = edit {
                *value = fine_value.unwrap_or(edited as f32).clamp(lo, hi);
            }
            f64::from(*value)
        }).logarithmic(logarithmic).clamping(egui::SliderClamping::Edits);
        if logarithmic && lo == 0.0 {
            slider = slider.smallest_positive(f64::from(log_floor)).smart_aim(false);
        }
        if degree_step { slider = slider.step_by(if shift { 0.1 } else { 1.0 }).fixed_decimals(1).suffix("°"); }
        let response = ui.add(slider);
        let response = numeric_wheel::apply(ui, response, value, range, step);
        if !label.is_empty() { ui.label(label); }
        response
    }).inner
}
fn flag(enabled: bool) -> f32 { f32::from(u8::from(enabled)) }

/// Roboto (SIL OFL 1.1, `assets/fonts/Roboto-OFL.txt`) leads the proportional family; the egui
/// default fonts stay behind it for the symbols and emoji Roboto does not cover.
fn install_interface_font(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "Roboto".to_owned(),
        std::sync::Arc::new(egui::FontData::from_static(include_bytes!("../assets/fonts/Roboto-Regular.ttf"))),
    );
    if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
        family.insert(0, "Roboto".to_owned());
    }
    ctx.set_fonts(fonts);
    // Labels are plain text: no text cursor over them and no selection.
    ctx.all_styles_mut(|style| style.interaction.selectable_labels = false);
}

fn text_edit_is_focused(ctx: &egui::Context) -> bool {
    ctx.memory(|memory| memory.focused())
        .is_some_and(|id| egui::TextEdit::load_state(ctx, id).is_some())
}

#[cfg(windows)]
fn cursor_in_window(window: &Window) -> Option<winit::dpi::PhysicalPosition<f64>> {
    use windows_sys::Win32::{
        Foundation::POINT, Graphics::Gdi::ScreenToClient, UI::WindowsAndMessaging::GetCursorPos,
    };
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let handle = window.window_handle().ok()?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else { return None };
    let mut point = POINT { x: 0, y: 0 };
    // SAFETY: The window handle is live and both calls write to this stack-local POINT.
    if unsafe { GetCursorPos(&mut point) == 0 || ScreenToClient(handle.hwnd.get() as _, &mut point) == 0 } {
        return None;
    }
    Some(winit::dpi::PhysicalPosition::new(f64::from(point.x), f64::from(point.y)))
}

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct OutputSettings {
    width: u32, height: u32, samples: u32,
    device: cpu_render::Device,
    cpu_threads: Option<usize>,
    denoise: Option<denoise::Backend>, viewport_denoise: Option<denoise::Backend>,
    viewport_denoise_interval: u32,
    intelligent_sampling: bool,
    time_limit: f32,
    /// Starts the name of each PNG; lasts for the session.
    #[serde(skip)]
    png_name: String,
    #[serde(skip)]
    status: String,
    #[serde(skip)]
    progress: f32,
}
impl Default for OutputSettings { fn default() -> Self { Self {
    width: 1920, height: 1080, samples: 16, device: cpu_render::Device::Auto, cpu_threads: None, denoise: None, viewport_denoise: None,
    viewport_denoise_interval: viewport_denoise::DEFAULT_INTERVAL, intelligent_sampling: false,
    time_limit: 0.0, png_name: "render".into(), status: String::new(), progress: 0.0,
} } }
struct RenderJob {
    receiver: std::sync::mpsc::Receiver<export::Update>,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    compiling: bool,
    /// Newest progressive preview of a CPU PNG render, painted over the viewport meanwhile.
    preview: Option<egui::TextureHandle>,
    /// Buckets being traced, drawn over the preview.
    preview_buckets: Vec<[f32; 4]>,
    /// Zoom and pan of the preview, and the full-resolution crop for the zoomed view.
    zoom: PreviewZoom,
    detail: Option<(egui::TextureHandle, [f32; 4])>,
    /// Shared with the render: the region of the image the zoomed view needs in detail.
    view: Arc<mengervibes::render_engine::PreviewView>,
    requested: Option<[f32; 4]>,
}

/// `zoom` 1 shows the whole image; `center` is the viewed point as fractions of the image.
struct PreviewZoom { zoom: f32, center: [f32; 2] }

impl Default for PreviewZoom {
    fn default() -> Self { Self { zoom: 1.0, center: [0.5; 2] } }
}

struct App {
    cpu_viewport: cpu_viewport::CpuViewport,
    scene_frame: graph_workspace::scene::SceneFrame, displayed_title: String, graph_workspace: graph_workspace::GraphWorkspace, gpu_progress: gpu_render::progress::Progress, pixel_sampling: pixel_sampling::PixelSampling, adaptive_viewport: adaptive_viewport::AdaptiveViewport, hdri: Option<hdri::Panorama>, hdri_input: String, hdri_status: String, about: about::About, close_dialog: bool, file_browser: Option<file_browser::FileBrowser<graph_workspace::FileTask>>, exit_requested: bool, speed_shown: Option<Instant>, startup: startup::Startup, event_proxy: Option<winit::event_loop::EventLoopProxy<startup::Event>>, window: Option<Arc<Window>>, renderer: Option<Renderer>, camera: Camera, keys: HashSet<KeyCode>, looking: bool, last_frame: Instant, slice: Option<f32>, power: f32, fractal: Fractal, mutation: MutationStage, extra_mutations: Vec<MutationStage>, base_weight: f32, menger_parameters: MengerParameters, mandelbox_parameters: MandelboxParameters, mandelbulb_parameters: MandelbulbParameters, fold_parameters: FoldParameters, sierpinski: SierpinskiParameters, four_branch: FourBranchParameters, orbit_depths: OrbitDepths, diagnostic: bool, material: u32, material_settings: [f32; 5], material_finish: SurfaceFinish, custom_finish: SurfaceFinish, matcap: MatcapMaterial, ao: bool, ao_strength: f32, ao_radius: f32, exposure: f32, contrast: f32, normal_smoothing: f32, quality: f32, distant_filter: f32, lighting: Lighting, still_samples: u32, moving_samples: u32, moving_bounces: u32, ui_deadline: Option<Instant>, last_scene: Vec<f32>, egui_ctx: egui::Context, egui_state: Option<egui_winit::State>, preset_status: String, presets: preset_gallery::Gallery, capture_slot: Option<mengervibes::math_graph::Id>, output: OutputSettings, render_job: Option<RenderJob>, start_export: bool, effects: CameraEffects, background_color: [f32; 3], show_frame: bool, frame: Option<egui::Rect>, picking_white_balance: bool, white_balance_point: Option<[f32; 2]>, picking_focus: bool, focus_point: Option<[f32; 2]>, focus_status: String, history: history::History, history_actions: Vec<history::Action>, modifiers: winit::keyboard::ModifiersState }
/// The preview of a preset: the part of a window capture inside `crop` (the render frame, in
/// points), scaled to fit 200 x 140 without changing its shape. Without a crop the whole image.
fn preset_thumbnail(image: &image::RgbaImage, crop: Option<egui::Rect>, pixels_per_point: f32) -> image::RgbaImage {
    let (width, height) = image.dimensions();
    let (x, y, w, h) = crop
        .map(|rect| {
            let edge = |value: f32, limit: u32, low: u32| ((value * pixels_per_point).round().max(low as f32) as u32).min(limit);
            let (x0, y0) = (edge(rect.min.x, width, 0), edge(rect.min.y, height, 0));
            let (x1, y1) = (edge(rect.max.x, width, x0), edge(rect.max.y, height, y0));
            (x0, y0, x1 - x0, y1 - y0)
        })
        .filter(|(_, _, w, h)| *w > 0 && *h > 0)
        .unwrap_or((0, 0, width, height));
    let cropped = image::imageops::crop_imm(image, x, y, w, h).to_image();
    let scale = (200.0 / w as f32).min(140.0 / h as f32);
    let size = |length: u32| ((length as f32 * scale).round() as u32).max(1);
    image::imageops::resize(&cropped, size(w), size(h), image::imageops::FilterType::Triangle)
}

impl Default for App {
    fn default() -> Self {
        let camera = Camera::starting_view();
        let effects = CameraEffects { focal: STARTING_FOCAL_MM, ..CameraEffects::default() };
        Self { cpu_viewport: Default::default(), scene_frame: Default::default(), displayed_title: String::new(), graph_workspace: graph_workspace::GraphWorkspace::default(), gpu_progress: Default::default(), pixel_sampling: pixel_sampling::PixelSampling::default(), adaptive_viewport: adaptive_viewport::AdaptiveViewport::default(), hdri: None, hdri_input: String::new(), hdri_status: String::new(), about: about::About::default(), close_dialog: false, file_browser: None, exit_requested: false, speed_shown: None, startup: startup::Startup::default(), event_proxy: None, window: None, renderer: None, camera, keys: HashSet::new(), looking: false, last_frame: Instant::now(), slice: None, power: 8.0, fractal: Fractal::default(), mutation: MutationStage::default(), extra_mutations: Vec::new(), base_weight: 1.0, menger_parameters: MengerParameters::default(), mandelbox_parameters: MandelboxParameters::default(), mandelbulb_parameters: MandelbulbParameters::default(), fold_parameters: FoldParameters::default(), sierpinski: SierpinskiParameters::default(), four_branch: FourBranchParameters::default(), orbit_depths: OrbitDepths::default(), diagnostic: false, material: MATCAP_MATERIAL, material_settings: DIFFUSE_DEFAULTS, material_finish: SurfaceFinish::default(), custom_finish: SurfaceFinish::default(), matcap: MatcapMaterial::default(), ao: false, ao_strength: 0.5, ao_radius: 0.048, exposure: 0.0, contrast: 1.0, normal_smoothing: 0.002, quality: 1.0, distant_filter: 2.0, lighting: Lighting::default(), still_samples: DEFAULT_VIEWPORT_SAMPLES, moving_samples: 1, moving_bounces: 1, ui_deadline: None, last_scene: Vec::new(), egui_ctx: egui::Context::default(), egui_state: None, preset_status: String::new(), presets: preset_gallery::Gallery::default(), capture_slot: None, output: OutputSettings::default(), render_job: None, start_export: false, effects, background_color: DEFAULT_BACKGROUND, show_frame: true, frame: None, picking_white_balance: false, white_balance_point: None, picking_focus: false, focus_point: None, focus_status: String::new(), history: history::History::default(), history_actions: Vec::new(), modifiers: winit::keyboard::ModifiersState::empty() }
    }
}

impl App {
    fn section_active(&self) -> bool { self.fractal == Fractal::Mandelbulb && self.slice.is_some() }

    fn project_title(&self) -> String {
        let marker = if self.graph_workspace.is_dirty(self) { " *" } else { "" };
        if let Some(path) = self.graph_workspace.project_path() {
            let name = path.file_stem().unwrap_or(path.as_os_str());
            format!("{} - {APP_NAME} - {}{marker}", path.display(), name.to_string_lossy())
        } else {
            format!("{APP_NAME} - Untitled{marker}")
        }
    }

    fn select_material(&mut self, material: u32) {
        self.material = material;
        self.material_settings = DIFFUSE_DEFAULTS;
        self.material_finish = SurfaceFinish::default();
    }

    fn material_name(&self) -> &'static str {
        MATERIALS.iter().find(|(id, _)| *id == self.material).unwrap_or(&MATERIALS[1]).1
    }

}
impl ApplicationHandler<startup::Event> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() { return; }
        let icon = image::load_from_memory_with_format(
            include_bytes!("../assets/mengervibes.png"),
            image::ImageFormat::Png,
        )
        .expect("Decode the embedded application icon")
        .into_rgba8();
        let (width, height) = icon.dimensions();
        let icon = winit::window::Icon::from_rgba(icon.into_raw(), width, height)
            .expect("Create the application icon");
        let attributes = Window::default_attributes()
            .with_title(self.project_title())
            .with_inner_size(winit::dpi::LogicalSize::new(960, 960))
            .with_window_icon(Some(icon.clone()));
        #[cfg(target_os = "windows")]
        let attributes = {
            use winit::platform::windows::WindowAttributesExtWindows;
            attributes.with_taskbar_icon(Some(icon))
        };
        let window = Arc::new(event_loop.create_window(attributes).expect("Window"));
        window.request_redraw();
        self.window = Some(window);
    }
    fn user_event(&mut self, _: &ActiveEventLoop, event: startup::Event) {
        let Some(window) = self.window.as_ref().cloned() else { return; };
        match event {
            startup::Event::Stage(stage) => self.startup.set_stage(stage),
            startup::Event::UpdateChecked(result) => self.about.finish(result),
            startup::Event::CreateSurface { instance, reply } => startup::create_surface(window.clone(), instance, reply),
            startup::Event::Finished(Err(error)) => self.startup.fail(error),
            startup::Event::Finished(Ok(renderer)) => {
                let mut renderer = *renderer;
                let size = window.inner_size();
                if size.width != renderer.config.width || size.height != renderer.config.height {
                    renderer.resize(size.width, size.height);
                }
                self.renderer = Some(renderer);
                self.egui_state = Some(egui_winit::State::new(
                    self.egui_ctx.clone(), egui::ViewportId::ROOT, &*window,
                    Some(window.scale_factor() as f32), window.theme(), None,
                ));
                install_interface_font(&self.egui_ctx);
                self.last_frame = Instant::now();
                self.observe_history(false);
                let elapsed = self.startup.started.map_or(0.0, |started| started.elapsed().as_secs_f64());
                println!("Startup: viewer ready after {elapsed:.2}s");
                println!("WASD: fly | E/Q: up/down | right mouse: look | wheel: speed | R: reset | C: bulb section | Up/Down: section | Page Up/Down: bulb power");
            }
        }
        window.request_redraw();
    }
    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, mut event: WindowEvent) {
        if self.renderer.is_none() {
            let Some(window) = self.window.as_ref() else { return; };
            match event {
                WindowEvent::CloseRequested => event_loop.exit(),
                WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => window.request_redraw(),
                WindowEvent::RedrawRequested => {
                    self.startup.paint(window);
                    if self.startup.started.is_none() {
                        self.startup.start(window.inner_size(), self.event_proxy.as_ref().expect("Event proxy").clone());
                        if self.startup.next_repaint.is_none() { window.request_redraw(); }
                    }
                }
                _ => {}
            }
            return;
        }
        if let Some(window) = &self.window {
            match &mut event {
                WindowEvent::CursorMoved { position, .. } => {
                    *position = self.graph_workspace.track_cursor(window, *position, self.egui_ctx.pixels_per_point());
                }
                WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Left, .. } => {
                    self.graph_workspace.end_graph_drag(window);
                }
                WindowEvent::MouseInput { state, button: MouseButton::Middle, .. } => {
                    let handled = match state {
                        ElementState::Pressed if !self.input_blocked() && !self.looking => {
                            self.graph_workspace.begin_canvas_grab(window, &self.egui_ctx)
                        }
                        ElementState::Released => self.graph_workspace.end_pan_grab(window),
                        _ => false,
                    };
                    if handled {
                        window.request_redraw();
                        return;
                    }
                }
                WindowEvent::CursorLeft { .. } => self.graph_workspace.forget_cursor(window),
                WindowEvent::Focused(false) => {
                    self.graph_workspace.end_canvas_grab(window, false);
                    self.graph_workspace.forget_cursor(window);
                }
                _ => {}
            }
        }
        if let WindowEvent::ModifiersChanged(modifiers) = &event {
            self.modifiers = modifiers.state();
        }
        let mut text_history_shortcut = false;
        if let WindowEvent::KeyboardInput { event: key, is_synthetic: false, .. } = &event {
            let modifiers = self.modifiers;
            if !self.input_blocked() && modifiers.control_key() && !modifiers.alt_key() && !modifiers.super_key()
                && matches!(key.physical_key, PhysicalKey::Code(KeyCode::KeyZ | KeyCode::KeyY))
            {
                if !text_edit_is_focused(&self.egui_ctx) {
                    if key.state == ElementState::Pressed && !key.repeat {
                        self.history_actions.push(if modifiers.shift_key()
                            || key.physical_key == PhysicalKey::Code(KeyCode::KeyY)
                        {
                            history::Action::Redo
                        } else {
                            history::Action::Undo
                        });
                        if let Some(window) = &self.window { window.request_redraw(); }
                    }
                    return;
                }
                text_history_shortcut = true;
            }
        }
        if matches!(event, WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. })
            && self.egui_ctx.is_pointer_over_area() && !self.looking
            && !self.keys.iter().any(|key| matches!(key, KeyCode::KeyW | KeyCode::KeyA | KeyCode::KeyS | KeyCode::KeyD | KeyCode::KeyE | KeyCode::KeyQ))
        {
            // End camera coasting when an edit in the panel begins.
            self.camera.velocity = [0.0; 3];
            self.observe_history(false);
        }
        let graph_pointer = self.pointer_in_graph_viewport();
        if let (Some(window), Some(state)) = (&self.window, &mut self.egui_state) {
            #[cfg(windows)]
            let graph_pointer = if let WindowEvent::MouseWheel { device_id, .. } = &event
                && let Some(position) = cursor_in_window(window)
            {
                let size = window.inner_size();
                if position.x < 0.0 || position.y < 0.0
                    || position.x >= f64::from(size.width) || position.y >= f64::from(size.height)
                {
                    return;
                }
                // Windows can send a wheel event before the next cursor-move event.
                let _ = state.on_window_event(window, &WindowEvent::CursorMoved { device_id: *device_id, position });
                let point = position.to_logical::<f32>(
                    window.scale_factor() * f64::from(self.egui_ctx.zoom_factor()),
                );
                self.graph_workspace.viewport.is_some_and(|rect| rect.contains(egui::pos2(point.x, point.y)))
                    && !self.egui_ctx.is_using_pointer()
            } else {
                graph_pointer
            };
            let response = state.on_window_event(window, &event);
            // egui reports that RedrawRequested itself needs repainting; asking
            // for another redraw here would make the viewport render forever.
            if response.repaint && !matches!(event, WindowEvent::RedrawRequested) { window.request_redraw(); }
            if text_history_shortcut { return; }
            if matches!(event, WindowEvent::MouseWheel { .. }) && !graph_pointer {
                return;
            }
            let viewport_mouse = graph_pointer && matches!(event, WindowEvent::MouseInput { .. } | WindowEvent::MouseWheel { .. });
            if ((response.consumed && !viewport_mouse) || self.input_blocked()) && matches!(event, WindowEvent::KeyboardInput { .. } | WindowEvent::MouseInput { .. } | WindowEvent::MouseWheel { .. }) {
                if let WindowEvent::KeyboardInput { ref event, .. } = event { if event.state == ElementState::Released { if let PhysicalKey::Code(key) = event.physical_key { self.keys.remove(&key); } } }
                if matches!(event, WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Right, .. }) { self.looking = false; }
                return;
            }
        }
        match event {
            WindowEvent::CloseRequested => self.on_close_requested(event_loop),
            WindowEvent::Resized(size) => self.on_resized(size),
            WindowEvent::KeyboardInput { event, .. } => self.on_keyboard_input(event),
            WindowEvent::MouseInput { state, button: MouseButton::Right, .. } => self.on_right_mouse(state),
            WindowEvent::MouseWheel { delta, .. } => self.on_mouse_wheel(delta),
            WindowEvent::CursorLeft { .. } => self.on_cursor_left(),
            WindowEvent::Focused(false) => self.on_focus_lost(),
            WindowEvent::RedrawRequested => self.on_redraw(event_loop),
            _ => {}
        }
    }
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.renderer.is_none() {
            if let Some(mut deadline) = self.startup.next_repaint {
                let now = Instant::now();
                if now >= deadline {
                    if let Some(window) = &self.window { window.request_redraw(); }
                    deadline = now + Duration::from_secs(1);
                    self.startup.next_repaint = Some(deadline);
                }
                event_loop.set_control_flow(ControlFlow::WaitUntil(deadline));
            } else {
                event_loop.set_control_flow(ControlFlow::Wait);
            }
            return;
        }
        if let Some(renderer) = &mut self.renderer {
            if let Some(result) = renderer.viewport.poll_viewport_work() {
                if let Some(stats) = result { self.adaptive_viewport.observe(stats); }
                if let Some(window) = &self.window {
                    if renderer.viewport.poll_redraw { window.request_redraw(); }
                }
                renderer.viewport.poll_redraw = false;
            }
            if renderer.viewport.viewport_in_flight.is_some() {
                event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + adaptive_viewport::POLL_INTERVAL));
                return;
            }
            match self.gpu_progress.poll_completion(&renderer.viewport.device) {
                Some(true) => {
                    if let Some(window) = &self.window { window.request_redraw(); }
                }
                Some(false) => {
                    event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + adaptive_viewport::POLL_INTERVAL));
                    return;
                }
                None => {}
            }
        }
        let now = Instant::now();
        let repaint_ui = self.ui_deadline.is_some_and(|deadline| deadline <= now);
        if repaint_ui { self.ui_deadline = None; }
        let refine_viewport = self.gpu_progress.tick(now);
        if (repaint_ui || refine_viewport) && let Some(window) = &self.window {
            window.request_redraw();
        }
        let next_deadline = self.gpu_progress.deadline.into_iter().chain(self.ui_deadline).min();
        event_loop.set_control_flow(next_deadline.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }
    fn device_event(&mut self, _: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        if let DeviceEvent::MouseMotion { delta } = event {
            if self.graph_workspace.canvas_motion(delta, self.egui_ctx.pixels_per_point()) {
                if let Some(window) = &self.window { window.request_redraw(); }
            } else if self.looking {
                let dx = delta.0 as f32 * 0.003;
                let dy = delta.1 as f32 * 0.003;
                self.navigate_view(|view| view.look(dx, dy));
                if let Some(window) = &self.window { window.request_redraw(); }
            }
        }
    }
}
fn main() {
    let mut args = std::env::args_os().skip(1);
    let command = args.next();
    let result = match command.as_deref().and_then(std::ffi::OsStr::to_str) {
        Some("--mcp") => Some(mengervibes::math_graph::mcp::run_cli(args)),
        Some("--render-cpu") => Some(render_cli::run(args)),
        _ => None,
    };
    if let Some(result) = result {
        if let Err(error) = result {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    let event_loop = EventLoop::<startup::Event>::with_user_event().build().expect("Event loop");
    let mut app = App { event_proxy: Some(event_loop.create_proxy()), ..App::default() };
    event_loop.run_app(&mut app).expect("Application");
}

