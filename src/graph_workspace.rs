// SPDX-License-Identifier: GPL-3.0-only

mod canvas;
mod evaluation;
mod groups;
mod legacy_scene;
mod layout;
mod project_presets;
pub(crate) mod scene;

use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use egui::{Color32, Rect, Ui, UiBuilder};
use mengervibes::math_graph::{
    Area, Edit, EditorKind, Id, Layout, NodeTree, NodeView, Project, ProjectSession, SplitAxis,
    Workspace,
};
use serde::{Deserialize, Serialize};

use self::layout::AreaEdit;
use crate::gpu_render::graph as render;

#[cfg(windows)]
const PROJECT_FILTER: &str = "MengerVibes project (*.menger)\0*.menger\0";

#[cfg(windows)]
fn project_path(path: PathBuf) -> PathBuf {
    if path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("menger")) {
        return path;
    }
    let mut path = path.into_os_string();
    path.push(".menger");
    path.into()
}

enum ItemAction {
    Rename { name: String, focus: bool },
    Delete,
}

pub(super) type WorkspaceLayouts = Arc<BTreeMap<Id, Layout>>;

#[derive(Clone, PartialEq)]
pub(super) struct InitialTree {
    tree: Arc<NodeTree>,
    positions: BTreeMap<Id, [f32; 2]>,
    interfaces: [Option<[f32; 2]>; 2],
}

pub(super) type InitialTrees = Arc<BTreeMap<Id, InitialTree>>;

#[derive(Serialize, Deserialize)]
struct SavedProjectSettings<Editors> {
    output: super::OutputSettings,
    pixel_sampling: super::pixel_sampling::PixelSampling,
    adaptive_resolution: bool,
    navigation_budget_ms: u32,
    show_render_frame: bool,
    hdr_path_field: String,
    #[serde(default)]
    preset_import_path: String,
    maximized: Option<Id>,
    selected_node: Option<(Id, Id)>,
    evaluation: Editors,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scene_graph: Option<scene::SceneGraph>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preset_view_camera: Option<bool>,
}

struct SavedState {
    project: Arc<Project>,
    active_tree: Option<Id>,
    views: BTreeMap<Id, NodeView>,
    scene: [f32; super::PRESET_VALUE_COUNT],
    options: serde_json::Value,
    hdri: Option<Arc<[u8]>>,
}

/// Darkens everything under the header while a PNG render runs, and takes its clicks. The
/// header keeps the progress bar and Cancel render.
fn dim_below(ctx: &egui::Context, top: f32) {
    let screen = ctx.screen_rect();
    let area = egui::Rect::from_min_max(egui::pos2(screen.left(), top), screen.right_bottom());
    egui::Area::new(egui::Id::new("render_dim"))
        .order(egui::Order::Foreground)
        .fixed_pos(area.min)
        .show(ctx, |ui| {
            let (rect, _) = ui.allocate_exact_size(area.size(), egui::Sense::click_and_drag());
            ui.painter().rect_filled(rect, 0.0, egui::Color32::from_black_alpha(150));
        });
}

#[derive(Default)]
pub(super) struct GraphWorkspace {
    session: Option<ProjectSession>,
    initial_layouts: WorkspaceLayouts,
    initial_trees: InitialTrees,
    active_tree: Option<Id>,
    maximized: Option<Id>,
    workspace_dialog: Option<(Id, ItemAction)>,
    tree_dialog: Option<(Id, ItemAction)>,
    views: BTreeMap<Id, NodeView>,
    links: BTreeMap<Id, canvas::SocketDrag>,
    editors: BTreeMap<Id, evaluation::Panel>,
    selected_node: Option<(Id, Id)>,
    node_drag: Option<canvas::NodeDrag>,
    canvas_rects: Vec<(Id, Rect)>,
    cursor_position: Option<winit::dpi::PhysicalPosition<f64>>,
    canvas_grab: Option<canvas::CanvasGrab>,
    pending_pan: Option<(Id, egui::Vec2)>,
    presets_visible: bool,
    pub viewport: Option<Rect>,
    pick_area: Option<Id>,
    pub pick_uv: Option<[f32; 2]>,
    path: Option<PathBuf>,
    saved: Option<SavedState>,
    #[cfg(not(windows))]
    path_input: String,
    keep_ui: bool,
    preset_path: String,
    status: String,
    pub preset_action: Option<super::preset_gallery::Action>,
    pub(super) new_project_requested: bool,
    pub(super) loading_preset: Option<Id>,
    render: render::Controller,
    pub(crate) scene: Option<scene::SceneGraph>,
    scene_view: scene::SceneView,
    scene_assets: scene::AssetCache,
}

impl GraphWorkspace {
    pub(super) fn cancel_pointer_drag(&mut self) {
        self.node_drag = None;
        self.links.clear();
    }
    pub fn project_path(&self) -> Option<&std::path::Path> {
        self.path.as_deref()
    }

    /// Saves the project for "Save and close": to its file, or through the save dialog when it
    /// has none. True when it is saved, so the program may exit.
    pub(super) fn save_for_exit(&mut self, app: &super::App) -> bool {
        match self.path.clone() {
            Some(path) => self.save_to(app, path, true),
            None => self.choose_save_path(app),
        }
        !self.is_dirty(app)
    }

    pub fn is_dirty(&self, app: &super::App) -> bool {
        let (Some(saved), Some(session)) = (&self.saved, &self.session) else {
            return true;
        };
        let project = session.project();
        (!std::ptr::eq(project, saved.project.as_ref()) && project != saved.project.as_ref())
            || self.active_tree != saved.active_tree
            || app.preset_values() != saved.scene
            || self.effective_view_changes().ne(saved.views.iter())
            || !self.project_options(app).is_ok_and(|options| options == saved.options)
            || app.hdri.as_ref().map(|panorama| &panorama.bytes) != saved.hdri.as_ref()
    }

    fn effective_view_changes(&self) -> impl Iterator<Item = (&Id, &NodeView)> {
        let default = NodeView::default();
        self.views.iter().filter(move |(id, view)| {
            self.project().workspaces().values()
                .find_map(|workspace| layout::find(&workspace.layout, **id))
                .is_some_and(|area| area.node_view.as_ref().unwrap_or(&default) != *view)
        })
    }

    pub fn snapshot(&self) -> Option<Arc<Project>> {
        self.session.as_ref().map(ProjectSession::snapshot)
    }

    pub fn dragging_node(&self) -> bool {
        self.node_drag.is_some() || self.scene_view.dragging_node
    }

    pub fn initial_layouts(&self) -> WorkspaceLayouts {
        self.initial_layouts.clone()
    }

    pub fn initial_trees(&self) -> InitialTrees {
        self.initial_trees.clone()
    }

    pub fn update_renderer(
        &mut self,
        renderer: &mut super::GpuViewport,
        window: Arc<winit::window::Window>,
        enabled: bool,
    ) -> bool {
        self.render.update(enabled.then(|| self.snapshot()).flatten(), renderer, move || window.request_redraw())
    }

    pub fn is_preparing_render(&self) -> bool {
        self.render.is_preparing()
    }

    pub fn restore(
        &mut self,
        snapshot: Option<Arc<Project>>,
        initial_layouts: WorkspaceLayouts,
        initial_trees: InitialTrees,
    ) {
        self.initial_layouts = initial_layouts;
        self.initial_trees = initial_trees;
        if let (Some(snapshot), Some(session)) = (&snapshot, &self.session)
            && Arc::ptr_eq(snapshot, &session.snapshot())
        {
            return;
        }
        let previous = self.session.as_ref().map(|session| session.project().id());
        let incoming = snapshot.as_ref().map(|project| project.id());
        if previous != incoming {
            self.views.clear();
            self.editors.clear();
            self.active_tree = None;
            self.path = None;
            self.saved = None;
            self.scene = None;
            self.scene_view = Default::default();
            self.scene_assets = Default::default();
        }
        self.links.clear();
        self.selected_node = None;
        self.node_drag = None;
        self.maximized = None;
        self.workspace_dialog = None;
        self.tree_dialog = None;
        self.pick_area = None;
        self.pick_uv = None;
        self.session = snapshot.map(ProjectSession::from_snapshot);
    }

    /// Drops the open project, its file path and every view; the next frame builds the default
    /// project and scene again.
    pub(super) fn discard_project(&mut self) {
        self.restore(None, Default::default(), Default::default());
        self.path = None;
        self.saved = None;
        self.new_project_requested = false;
        self.status.clear();
    }

    fn ensure_project(&mut self) {
        if self.session.is_some() {
            return;
        }
        let mut session = ProjectSession::new(Project::new("Untitled"));
        let mut explore = session
            .project()
            .workspaces()
            .values()
            .next()
            .unwrap()
            .clone();
        explore.layout = explore_layout();
        let math = Workspace {
            id: Id::new_v4(),
            name: "Math".into(),
            layout: math_layout(),
        };
        let demo = canvas::demo_tree();
        self.active_tree = Some(demo.id);
        session
            .transact(0, [Edit::PutTree(demo), Edit::PutWorkspace(explore), Edit::PutWorkspace(math)])
            .expect("starter workspace");
        self.initial_layouts = Self::capture_layouts(session.project());
        self.initial_trees = Self::capture_trees(session.project());
        self.session = Some(session);
    }

    fn capture_layouts(project: &Project) -> WorkspaceLayouts {
        Arc::new(project.workspaces().iter()
            .map(|(&id, workspace)| (id, workspace.layout.clone()))
            .collect())
    }

    fn initial_tree(project: &Project, tree: &Arc<NodeTree>) -> InitialTree {
        let positions = tree.nodes.iter()
            .filter_map(|node| project.node_position(tree.id, node.id).map(|xy| (node.id, xy)))
            .collect();
        InitialTree {
            tree: tree.clone(),
            positions,
            interfaces: [false, true].map(|output| project.interface_position(tree.id, output)),
        }
    }

    fn capture_trees(project: &Project) -> InitialTrees {
        Arc::new(project.trees().iter()
            .map(|(&id, tree)| (id, Self::initial_tree(project, tree)))
            .collect())
    }

    fn apply<'a>(&mut self, edits: impl IntoIterator<Item = Edit<'a>>) -> bool {
        self.transact(edits).is_some()
    }

    fn transact<'a>(&mut self, edits: impl IntoIterator<Item = Edit<'a>>) -> Option<mengervibes::math_graph::Receipt> {
        let session = self.session.as_mut().expect("workspace initialized");
        match session.transact(session.revision(), edits) {
            Ok(receipt) => {
                let project = session.project();
                if self.initial_trees.keys().ne(project.trees().keys()) {
                    let initial = Arc::make_mut(&mut self.initial_trees);
                    initial.retain(|id, _| project.trees().contains_key(id));
                    for (&id, tree) in project.trees() {
                        initial.entry(id).or_insert_with(|| Self::initial_tree(project, tree));
                    }
                }
                self.status.clear();
                Some(receipt)
            }
            Err(error) => {
                self.status = match error {
                    mengervibes::math_graph::Error::InvalidGraph(issues) => {
                        issues.first().map_or_else(
                            || "Invalid graph".into(),
                            |issue| format!("{:?} · {:?}", issue.code, issue.location),
                        )
                    }
                    error => error.to_string(),
                };
                None
            }
        }
    }

    fn project(&self) -> &Project {
        self.session
            .as_ref()
            .expect("workspace initialized")
            .project()
    }

    fn prepare_scene(&mut self, app: &mut super::App) {
        let fresh = self.session.is_none();
        self.ensure_project();
        if fresh {
            self.install_legacy_scene(app, false);
        }
        if self.scene.is_none() {
            self.scene = Some(scene::SceneGraph::from_app(app, self.project().render_tree()));
        }
    }

    pub(super) fn load_for_render(&mut self, app: &mut super::App, path: PathBuf) -> Result<(), String> {
        if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("txt")) {
            self.ensure_project();
            self.load_old_preset(app, &path);
            if self.project().render_tree().is_none() {
                return Err(app.preset_status.clone());
            }
        } else {
            self.load_from(app, path.clone(), "Project loaded");
            if self.path.as_ref() != Some(&path) {
                return Err(self.status.clone());
            }
        }
        self.prepare_scene(app);
        self.apply_scene_graph(app);
        Ok(())
    }

    pub fn show(&mut self, ctx: &egui::Context, app: &mut super::App) {
        self.prepare_scene(app);
        self.viewport = None;
        self.scene_view.dragging_node = false;
        self.canvas_rects.clear();
        self.presets_visible = false;
        self.active_tree = self
            .active_tree
            .filter(|id| self.project().trees().contains_key(id))
            .or_else(|| self.project().trees().keys().next().copied());

        let header = egui::TopBottomPanel::top("math_workspace_header").show(ctx, |ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                let idle = app.render_job.is_none();
                ui.add_enabled_ui(idle, |ui| app.about_button(ui));
                let size = egui::vec2(ui.available_width().max(0.0), ui.spacing().interact_size.y);
                ui.allocate_ui_with_layout(
                    size,
                    egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true),
                    |ui| {
                        ui.add_enabled_ui(idle, |ui| {
                            self.files(ui, app);
                            self.workspace_menu(ui);
                        });
                        if ui
                            .add_enabled(app.render_job.is_none() && self.project().render_tree().is_some(), egui::Button::new("Render PNG"))
                            .clicked()
                        {
                            app.start_export = true;
                        }
                        if let Some(job) = &app.render_job {
                            if ui.button("Cancel render").clicked() {
                                job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                            }
                        }
                        if app.render_job.is_none() && !app.output.status.is_empty() {
                            ui.label(&app.output.status);
                        }
                        if ui
                            .add_enabled(idle && app.history.can_undo(), egui::Button::new("Undo"))
                            .clicked()
                        {
                            app.history_actions.push(super::history::Action::Undo);
                        }
                        if ui
                            .add_enabled(idle && app.history.can_redo(), egui::Button::new("Redo"))
                            .clicked()
                        {
                            app.history_actions.push(super::history::Action::Redo);
                        }
                        if !self.status.is_empty() {
                            ui.label(&self.status);
                        }
                    },
                );
            });
            self.render_progress_ui(ui, app);
        });
        if app.render_job.is_some() {
            dim_below(ctx, header.response.rect.bottom());
        }
        self.show_workspace_dialog(ctx);
        self.show_tree_dialog(ctx);
        let workspace = self
            .project()
            .active_workspace()
            .and_then(|id| self.project().workspaces().get(&id))
            .cloned();
        let Some(mut workspace) = workspace else {
            app.presets.hide();
            egui::CentralPanel::default().show(ctx, |ui| {
                if ui.button("Add workspace").clicked() {
                    self.new_workspace();
                }
            });
            return;
        };
        let previous = workspace.clone();
        let occupied_viewport = layout::uses_viewport(&workspace.layout);
        let maximized = self
            .maximized
            .and_then(|id| layout::find(&workspace.layout, id))
            .cloned();
        if maximized.is_none() {
            self.maximized = None;
        }
        let mut action = None;
        let joins = layout::join_states(&workspace.layout);
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                let rect = ui.max_rect();
                let mut pane = |area: &Area, ui: &mut Ui, rect: Rect| {
                    let join = joins.iter().find(|(id, _)| *id == area.id).and_then(|(_, join)| *join);
                    if let Some(next) = self.pane(area, ui, rect, app, occupied_viewport, join) {
                        action = Some(next);
                    }
                };
                if let Some(area) = &maximized {
                    pane(area, ui, rect);
                } else {
                    layout::render(&mut workspace.layout, ui, rect, &mut pane);
                }
            });
        if !ctx.input(|input| input.pointer.primary_down()) {
            self.cancel_pointer_drag();
        }
        if !self.presets_visible {
            app.presets.hide();
        }
        match action {
            Some(AreaEdit::Maximize(id)) => {
                self.maximized = if self.maximized == Some(id) {
                    None
                } else {
                    Some(id)
                };
                ctx.request_repaint();
            }
            Some(action) => {
                if layout::edit(&mut workspace.layout, &action) {
                    self.maximized = None;
                }
            }
            None => {}
        }
        if workspace != previous {
            self.apply([Edit::PutWorkspace(workspace)]);
            ctx.request_repaint();
        }
    }

    fn render_progress_ui(&self, ui: &mut egui::Ui, app: &super::App) {
        use mengervibes::render_engine::{ViewportMode, ViewportProgress};
        let shader_progress = self.render.shader_progress();
        let compiling_png = app.render_job.as_ref().is_some_and(|job| job.compiling);
        if self.loading_preset.is_none() && app.render_job.is_none() && app.uses_cpu_viewport()
            && app.cpu_viewport.session.error.is_none()
            && app.cpu_viewport.session.progress.is_some_and(|p| p.mode == ViewportMode::Navigation)
        {
            // A moving camera starts a new preview for each frame. Its individual
            // progress does not describe progress through the navigation session.
            ui.add(egui::ProgressBar::new(0.0)
                .desired_width(ui.available_width()).text("CPU preview"));
            return;
        }
        // Fraction of a still refinement in progress, shown as "Pass n/total" on either device.
        let mut refining = None;
        let mut refined = false;
        let progress = if self.loading_preset.is_some() {
            Some(("Loading preset", None))
        } else if let Some(job) = &app.render_job {
            let fraction = app.output.progress;
            Some((app.output.status.as_str(), (job.compiling || (0.0..1.0).contains(&fraction)).then_some(fraction)))
        } else if app.uses_cpu_viewport() {
            if let Some(error) = &app.cpu_viewport.session.error {
                Some((error.as_str(), Some(0.0)))
            } else {
                if let Some(ViewportProgress { mode: ViewportMode::Refine, fraction }) = app.cpu_viewport.session.progress
                {
                    if fraction < 1.0 { refining = Some(fraction); } else { refined = true; }
                }
                app.cpu_viewport.session.progress.map(|ViewportProgress { fraction, .. }| {
                    let label = if fraction < 1.0 {
                        "Refining viewport on CPU"
                    } else { "CPU viewport complete" };
                    (label, Some(fraction))
                })
            }
        } else if let Some((stage, fraction)) = shader_progress {
            Some((stage, Some(fraction)))
        } else if app.renderer.as_ref().is_some_and(|renderer| {
            renderer.viewport.viewport_denoise.active_snapshot().is_some()
        }) {
            Some(("Denoising viewport", None))
        } else {
            app.gpu_progress.fraction.map(|fraction| {
                if fraction < 1.0 { refining = Some(fraction); } else { refined = true; }
                let label = if fraction < 1.0 { "Refining viewport on GPU" } else { "GPU viewport complete" };
                (label, Some(fraction))
            })
        };
        if let Some((label, fraction)) = progress {
            let decimals = usize::from(app.uses_cpu_viewport() && app.render_job.is_none());
            let text = if let Some(fraction) = refining {
                let total = app.still_sample_target().max(1);
                let passes = fraction * total as f32;
                let completed = (passes.floor() as u32).min(total - 1);
                format!("{label}  ·  Pass {}/{}  ·  {:.0}%", completed + 1, total, (passes - completed as f32) * 100.0)
            } else if refined {
                let total = app.still_sample_target().max(1);
                format!("{label}  ·  Pass {total}/{total}  ·  100%")
            } else {
                fraction.map_or_else(|| label.to_owned(), |value| format!("{label}  {:.*}%", decimals, value * 100.0))
            };
            ui.horizontal(|ui| {
                let compiling = self.loading_preset.is_none()
                    && (compiling_png || app.render_job.is_none() && !app.uses_cpu_viewport() && shader_progress.is_some());
                if compiling {
                    ui.spinner();
                }
                ui.add(egui::ProgressBar::new(fraction.unwrap_or(0.0))
                    .desired_width(ui.available_width()).text(text).animate(fraction.is_none()));
            });
        } else {
            let status = if self.project().render_tree().is_none() {
                "No render tree selected"
            } else {
                &self.render.status
            };
            ui.add_sized([ui.available_width(), ui.spacing().interact_size.y], egui::Label::new(status).truncate())
                .on_hover_text(status);
        }
    }

    fn files(&mut self, ui: &mut Ui, app: &mut super::App) {
        ui.menu_button("Project", |ui| {
            let mut load_ui = !self.keep_ui;
            ui.checkbox(&mut load_ui, "Load UI")
                .on_hover_text("Load saved workspaces and area layout when opening or reverting a project.");
            self.keep_ui = !load_ui;
            #[cfg(not(windows))]
            ui.add(egui::TextEdit::singleline(&mut self.path_input).hint_text("Project path"));

            if ui.button("New")
                .on_hover_text("Start a new project with the default scene, camera and render settings")
                .clicked()
            {
                ui.close_menu();
                #[cfg(windows)]
                if self.is_dirty(app) && !crate::file_dialog::confirm(
                    app.window.as_deref(), "New Project", "Discard unsaved changes and start a new project?".as_ref(),
                ) {
                    return;
                }
                self.new_project_requested = true;
            }
            if ui.button("Open…").clicked() {
                ui.close_menu();
                #[cfg(windows)]
                let choice = crate::file_dialog::choose(
                    app.window.as_deref(), crate::file_dialog::Mode::Open, "Open Project", PROJECT_FILTER, self.path.as_deref(),
                );
                #[cfg(not(windows))]
                let choice = Ok(Some(PathBuf::from(self.path_input.trim())));
                match choice {
                    Ok(Some(path)) => self.load_from(app, path, "Project opened"),
                    Ok(None) => {}
                    Err(error) => self.status = error,
                }
            }
            if ui.button("Import old project…").clicked() {
                ui.close_menu();
                #[cfg(windows)]
                let choice = crate::file_dialog::choose(
                    app.window.as_deref(), crate::file_dialog::Mode::Open, "Import Old Project", PROJECT_FILTER, None,
                );
                #[cfg(not(windows))]
                let choice = Ok(Some(PathBuf::from(self.path_input.trim())));
                match choice {
                    Ok(Some(path)) => self.load_from_mode(app, path, "Old project imported", true),
                    Ok(None) => {}
                    Err(error) => self.status = error,
                }
            }
            if ui.button("Save…").clicked() {
                ui.close_menu();
                #[cfg(windows)]
                self.choose_save_path(app);
                #[cfg(not(windows))]
                self.save_to(app, PathBuf::from(self.path_input.trim()), true);
            }
            if ui.add_enabled(self.path.is_some(), egui::Button::new("Revert")).clicked()
                && let Some(path) = self.path.clone()
            {
                ui.close_menu();
                #[cfg(windows)]
                if !crate::file_dialog::confirm(
                    app.window.as_deref(), "Revert Project", "Reload the saved project and discard unsaved changes?".as_ref(),
                ) {
                    return;
                }
                self.load_from(app, path, "Project reverted");
            }
        });
    }

    fn load_from(&mut self, app: &mut super::App, path: PathBuf, status: &str) {
        self.load_from_mode(app, path, status, false);
    }

    fn load_from_mode(&mut self, app: &mut super::App, path: PathBuf, status: &str, import_old: bool) {
        match Project::open(&path) {
            Ok(project) => {
                let saved_project = Arc::new(project);
                let project = saved_project.as_ref();
                let maximized = self.maximized;
                let selected_node = self.selected_node;
                let saved = match project.scene().map(|scene| {
                    serde_json::from_value::<SavedProjectSettings<BTreeMap<Id, evaluation::Panel>>>(scene.options.clone())
                }).transpose() {
                    Ok(settings) => settings,
                    Err(error) => {
                        self.status = format!("Invalid project settings: {error}");
                        return;
                    }
                };
                let active_tree = self.active_tree.filter(|id| project.trees().contains_key(id));
                let editor_tree = project.editor_tree()
                    .or(if self.keep_ui { active_tree } else { None })
                    .or(project.render_tree())
                    .or_else(|| project.trees().keys().next().copied());
                if let Some(values) = project.formula_preset() {
                    if let Some(scene) = project.scene() {
                        app.restore_scene(values);
                        if let Some(focus) = values.get(37).copied().filter(|focus| *focus > 0.0) {
                            // Picking a surface can focus beyond the legacy preset slider range.
                            app.effects.focus = focus;
                        }
                        app.apply_project_environment(project, &scene.environment);
                    } else {
                        app.restore_formula(values);
                    }
                }
                let initial_trees = Self::capture_trees(project);
                let (project, initial_layouts) = if self.keep_ui && self.session.is_some() {
                    let views = self.effective_view_changes().map(|(&id, view)| (id, view.clone())).collect();
                    let current = self.project().with_area_views(&views);
                    (Arc::new(project.clone().with_workspace_layout_from(&current)), self.initial_layouts())
                } else {
                    (saved_project.clone(), Self::capture_layouts(project))
                };
                self.restore(Some(project), initial_layouts, initial_trees);
                self.views.clear();
                self.editors.clear();
                self.active_tree = editor_tree;
                self.scene = None;
                self.scene_view = Default::default();
                self.scene_assets = Default::default();
                app.scene_frame = Default::default();
                if let Some(mut settings) = saved {
                    settings.output.width = settings.output.width.clamp(64, 8192);
                    settings.output.height = settings.output.height.clamp(64, 8192);
                    settings.output.samples = settings.output.samples.clamp(1, super::MAX_SAMPLES);
                    settings.output.time_limit = settings.output.time_limit.clamp(0.0, 86400.0);
                    settings.output.viewport_denoise_interval = settings.output.viewport_denoise_interval.clamp(1, 512);
                    settings.output.status = std::mem::take(&mut app.output.status);
                    settings.output.progress = app.output.progress;
                    app.output = settings.output;
                    app.pixel_sampling = settings.pixel_sampling;
                    app.adaptive_viewport.enabled = settings.adaptive_resolution;
                    app.adaptive_viewport.budget_ms = settings.navigation_budget_ms.clamp(8, 66);
                    app.adaptive_viewport.restart();
                    app.show_frame = settings.show_render_frame;
                    app.scene_frame.view_camera = settings.preset_view_camera.unwrap_or(false);
                    app.hdri_input = settings.hdr_path_field;
                    self.preset_path = settings.preset_import_path;
                    self.editors = settings.evaluation;
                    self.maximized = settings.maximized;
                    self.selected_node = settings.selected_node;
                    self.scene = settings.scene_graph;
                }
                self.selected_node = self.selected_node.filter(|(tree, node)| {
                    self.project().trees().get(tree).is_some_and(|tree| tree.nodes.iter().any(|item| item.id == *node))
                });
                self.saved = self.project_options(app).ok().map(|options| SavedState {
                    project: saved_project,
                    active_tree: self.active_tree,
                    views: BTreeMap::new(),
                    scene: app.preset_values(),
                    options,
                    hdri: app.hdri.as_ref().map(|panorama| panorama.bytes.clone()),
                });
                if self.keep_ui {
                    self.maximized = maximized;
                    self.selected_node = selected_node
                        .filter(|(tree, node)| {
                            self.project().trees().get(tree)
                                .is_some_and(|tree| tree.nodes.iter().any(|item| item.id == *node))
                        })
                        .or(self.selected_node);
                }
                self.path = Some(path);
                app.keys.clear();
                app.looking = false;
                app.focus_point = None;
                app.last_scene.clear();
                self.status = if self.project().scene().is_some_and(|scene| {
                    !matches!(scene.environment, mengervibes::math_graph::Environment::Uniform)
                        && app.hdri.is_none()
                }) {
                    format!("{status}. {}", app.hdri_status)
                } else {
                    status.into()
                };
                if import_old {
                    self.convert_old_scene(app, true);
                    self.path = None;
                    self.saved = None;
                }
            }
            Err(error) => self.status = error.to_string(),
        }
    }

    pub(super) fn convert_old_scene(&mut self, app: &mut super::App, keep_node_base: bool) {
        if self.install_legacy_scene(app, keep_node_base) {
            app.base_weight = 1.0;
            app.mutation = super::MutationStage::default();
            app.extra_mutations.clear();
            app.slice = None;
            app.last_scene.clear();
            self.scene = self.legacy_preset_graph(app);
            self.scene_view = Default::default();
            self.scene_assets = Default::default();
            app.scene_frame = Default::default();
        } else {
            app.preset_status = format!("Preset conversion failed: {}", self.status);
        }
    }

    pub(super) fn load_old_preset(&mut self, app: &mut super::App, path: &std::path::Path) {
        if app.load_preset(path) {
            self.convert_old_scene(app, false);
        }
    }

    fn legacy_preset_graph(&self, app: &super::App) -> Option<scene::SceneGraph> {
        let field = self.project().render_tree()?;
        let name = &self.project().trees().get(&field)?.name;
        Some(scene::SceneGraph::from_legacy_preset(app, field, name))
    }

    fn preset_fields(graph: Option<&scene::SceneGraph>, project: &Project, root: Id) -> Vec<Id> {
        graph.into_iter().flat_map(scene::SceneGraph::field_ids)
            .filter(|id| *id != root && project.trees().contains_key(id))
            .collect::<std::collections::BTreeSet<_>>().into_iter()
            .chain([root]).collect()
    }

    fn project_options(&self, app: &super::App) -> Result<serde_json::Value, serde_json::Error> {
        let mut evaluation = BTreeMap::new();
        for (id, panel) in &self.editors {
            if let Some(settings) = panel.saved_settings(self.project(), self.active_tree)? {
                evaluation.insert(id, settings);
            }
        }
        serde_json::to_value(self.project_settings(app, evaluation))
    }

    fn project_settings<Editors>(
        &self,
        app: &super::App,
        evaluation: Editors,
    ) -> SavedProjectSettings<Editors> {
        SavedProjectSettings {
            output: app.output.clone(),
            pixel_sampling: app.pixel_sampling,
            adaptive_resolution: app.adaptive_viewport.enabled,
            navigation_budget_ms: app.adaptive_viewport.budget_ms,
            show_render_frame: app.show_frame,
            hdr_path_field: app.hdri_input.clone(),
            preset_import_path: self.preset_path.clone(),
            maximized: self.maximized,
            selected_node: self.selected_node.filter(|(tree, node)| {
                self.project().trees().get(tree)
                    .is_some_and(|tree| tree.nodes.iter().any(|item| item.id == *node))
            }),
            evaluation,
            scene_graph: self.scene.clone().or_else(|| {
                Some(scene::SceneGraph::from_app(app, self.project().render_tree()))
            }),
            preset_view_camera: Some(app.scene_frame.view_camera),
        }
    }

    fn save_to(&mut self, app: &super::App, path: PathBuf, replace: bool) {
        let options = serde_json::to_value(self.project_settings(app, &self.editors))
            .and_then(|options| Ok((options, self.project_options(app)?)));
        let (options, comparison_options) = match options {
            Ok(options) => options,
            Err(error) => {
                self.status = format!("Cannot save project settings: {error}");
                return;
            }
        };
        let views = self.effective_view_changes().map(|(&id, view)| (id, view.clone())).collect();
        let scene = app.preset_values();
        let hdri = app.hdri.as_ref().map(|panorama| panorama.bytes.clone());
        let snapshot = self.session.as_ref().expect("workspace initialized").snapshot();
        let project = snapshot.with_area_views(&self.views)
            .with_formula_state(self.active_tree, scene.to_vec())
            .with_scene(options.clone(), hdri.clone());
        let result = if replace { project.save(&path) } else { project.save_copy(&path) };
        self.status = match result {
            Ok(()) => {
                self.saved = Some(SavedState {
                    project: snapshot,
                    active_tree: self.active_tree,
                    views,
                    scene,
                    options: comparison_options,
                    hdri,
                });
                self.path = Some(path);
                "Project saved".into()
            }
            Err(error) => error.to_string(),
        };
    }

    #[cfg(windows)]
    fn choose_save_path(&mut self, app: &super::App) {
        use crate::file_dialog::{self, Mode};

        let window = app.window.as_deref();
        let suggestion = self.path.as_deref().unwrap_or(std::path::Path::new("Untitled.menger"));
        let path = match file_dialog::choose(window, Mode::Save, "Save Project", PROJECT_FILTER, Some(suggestion)) {
            Ok(Some(path)) => project_path(path),
            Ok(None) => return,
            Err(error) => {
                self.status = error;
                return;
            }
        };
        match path.try_exists() {
            Ok(false) => self.save_to(app, path, false),
            Ok(true) => {
                let mut message = std::ffi::OsString::from("Replace this project?\n\n");
                message.push(&path);
                if file_dialog::confirm(window, "Replace Project", &message) {
                    self.save_to(app, path, true);
                }
            }
            Err(error) => self.status = error.to_string(),
        }
    }

    fn workspace_menu(&mut self, ui: &mut Ui) {
        let choices: Vec<_> = self
            .project()
            .workspaces()
            .values()
            .map(|work| (work.id, work.name.clone()))
            .collect();
        let active = self.project().active_workspace();
        ui.menu_button(
            choices
                .iter()
                .find(|(id, _)| Some(*id) == active)
                .map_or("Workspaces", |(_, name)| name.as_str()),
            |ui| {
                for (id, name) in &choices {
                    if ui.selectable_label(Some(*id) == active, name).clicked() {
                        if Some(*id) != active {
                            self.maximized = None;
                            self.pick_area = None;
                            self.node_drag = None;
                            self.apply([Edit::SetActiveWorkspace(*id)]);
                        }
                        ui.close_menu();
                    }
                }
                ui.separator();
                if ui.button("Add workspace").clicked() {
                    self.new_workspace();
                    ui.close_menu();
                }
                if let Some((id, name)) = choices.iter().find(|(id, _)| Some(*id) == active) {
                    if ui.button("Reset workspace").clicked() {
                        self.reset_workspace(*id);
                        ui.close_menu();
                    }
                    if ui.button("Rename workspace…").clicked() {
                        self.workspace_dialog = Some((
                            *id,
                            ItemAction::Rename {
                                name: name.clone(),
                                focus: true,
                            },
                        ));
                        ui.close_menu();
                    }
                    if ui.button("Delete workspace…").clicked() {
                        self.workspace_dialog = Some((*id, ItemAction::Delete));
                        ui.close_menu();
                    }
                }
            },
        );
    }

    fn new_workspace(&mut self) {
        let workspaces = self.project().workspaces();
        let name = (workspaces.len() + 1..)
            .map(|number| format!("Math {number}"))
            .find(|name| workspaces.values().all(|workspace| workspace.name != *name))
            .expect("available workspace name");
        // The new workspace is a copy of the active one as it is now (its areas with their current
        // views and evaluation panels, each under a new id); without an active workspace it is
        // the default Math layout.
        let mut copied_views = BTreeMap::new();
        let mut copied_editors = BTreeMap::new();
        let layout = match self.project().active_workspace().and_then(|active| self.project().workspaces().get(&active)) {
            Some(active) => copy_layout(&active.layout, &self.views, &self.editors, &mut copied_views, &mut copied_editors),
            None => math_layout(),
        };
        let workspace = Workspace {
            id: Id::new_v4(),
            name,
            layout,
        };
        let id = workspace.id;
        let initial_layout = workspace.layout.clone();
        if self.apply([Edit::PutWorkspace(workspace), Edit::SetActiveWorkspace(id)]) {
            Arc::make_mut(&mut self.initial_layouts).insert(id, initial_layout);
            self.views.extend(copied_views);
            self.editors.extend(copied_editors);
            self.maximized = None;
            self.pick_area = None;
            self.node_drag = None;
        }
    }

    fn reset_workspace(&mut self, id: Id) {
        let (Some(mut workspace), Some(initial_layout)) = (
            self.project().workspaces().get(&id).cloned(),
            self.initial_layouts.get(&id).cloned(),
        ) else {
            return;
        };
        let previous = std::mem::replace(&mut workspace.layout, initial_layout.clone());
        if previous == initial_layout || self.apply([Edit::PutWorkspace(workspace)]) {
            let other_area = |area: &Id| {
                layout::find(&previous, *area).is_none()
                    && layout::find(&initial_layout, *area).is_none()
            };
            self.views.retain(|area, _| other_area(area));
            self.links.retain(|area, _| other_area(area));
            self.maximized = None;
            self.pick_area = None;
            self.pick_uv = None;
            self.node_drag = None;
        }
    }

    fn show_workspace_dialog(&mut self, ctx: &egui::Context) {
        let Some((id, mut action)) = self.workspace_dialog.take() else {
            return;
        };
        let Some(workspace) = self.project().workspaces().get(&id) else {
            return;
        };
        let prompt = format!("Delete {:?} and its area layout?", workspace.name);
        match Self::show_item_dialog(ctx, "workspace", &mut action, &prompt) {
            Some(true) => match action {
                ItemAction::Rename { name, .. } if name.trim() != workspace.name => {
                    let mut workspace = workspace.clone();
                    workspace.name = name.trim().to_owned();
                    self.apply([Edit::PutWorkspace(workspace)]);
                }
                ItemAction::Delete => self.delete_workspace(id),
                ItemAction::Rename { .. } => {}
            },
            None => self.workspace_dialog = Some((id, action)),
            Some(false) => {}
        }
    }

    fn show_item_dialog(
        ctx: &egui::Context,
        item: &str,
        action: &mut ItemAction,
        delete_prompt: &str,
    ) -> Option<bool> {
        let dialog = egui::Modal::new(egui::Id::new(("edit_item", item))).show(ctx, |ui| {
            let mut enter = false;
            let (button, enabled) = match action {
                ItemAction::Rename { name, focus } => {
                    ui.heading(format!("Rename {item}"));
                    let field = ui.text_edit_singleline(name);
                    if std::mem::take(focus) {
                        field.request_focus();
                    }
                    enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                    ("Rename", !name.trim().is_empty())
                }
                ItemAction::Delete => {
                    ui.heading(format!("Delete {item}"));
                    ui.label(delete_prompt);
                    ("Delete", true)
                }
            };
            ui.horizontal(|ui| {
                let cancel = ui.button("Cancel").clicked();
                let confirm = ui.add_enabled(enabled, egui::Button::new(button)).clicked();
                (cancel, confirm || enabled && enter)
            })
            .inner
        });
        let (cancel, confirm) = dialog.inner;
        if confirm {
            Some(true)
        } else if cancel || dialog.should_close() {
            Some(false)
        } else {
            None
        }
    }

    fn show_tree_dialog(&mut self, ctx: &egui::Context) {
        let Some((id, mut action)) = self.tree_dialog.take() else {
            return;
        };
        let Some(tree) = self.project().trees().get(&id).cloned() else {
            return;
        };
        let prompt = format!("Delete {:?} from this project?", tree.name);
        match Self::show_item_dialog(ctx, "tree", &mut action, &prompt) {
            Some(true) => match action {
                ItemAction::Rename { name, .. } if name.trim() != tree.name => {
                    let mut tree = (*tree).clone();
                    tree.name = name.trim().to_owned();
                    self.apply([Edit::PutTree(tree)]);
                }
                ItemAction::Delete => self.delete_tree(id),
                ItemAction::Rename { .. } => {}
            },
            None => self.tree_dialog = Some((id, action)),
            Some(false) => {}
        }
    }

    fn reset_tree(&mut self, id: Id) {
        let (Some(initial), Some(current)) = (self.initial_trees.get(&id), self.project().trees().get(&id)) else {
            return;
        };
        let mut tree = (*initial.tree).clone();
        tree.name.clone_from(&current.name);
        let clear_render = self.project().render_tree() == Some(id)
            && !matches!(tree.contract, mengervibes::math_graph::OutputContract::DistanceField { .. });
        let positions = initial.positions.iter().map(|(&node, &position)| {
            Edit::SetNodePosition { tree: id, node, position }
        });
        let edits = [Edit::PutTree(tree), Edit::ClearNodePositions(id)]
            .into_iter()
            .chain(positions)
            .chain([false, true].into_iter().zip(initial.interfaces).filter_map(|(output, position)| {
                position.map(|position| Edit::SetInterfacePosition { tree: id, output, position })
            }))
            .chain(clear_render.then_some(Edit::SelectRenderTree(None)))
            .collect::<Vec<_>>();
        if self.apply(edits) {
        self.links.retain(|_, drag| drag.tree != id);
            self.selected_node = self.selected_node.filter(|(tree, _)| *tree != id);
            self.node_drag = None;
        }
    }

    fn delete_tree(&mut self, id: Id) {
        if let Some(owner) = self.project().trees().values().find(|tree| {
            tree.id != id && tree.nodes.iter().any(|node| canvas::subgroup(&node.kind) == Some(id))
        }) {
            self.status = format!("Cannot delete this tree while {:?} uses it.", owner.name);
            return;
        }
        let replace_default = self.scene.as_ref().and_then(scene::SceneGraph::default_field) == Some(id);
        let mut edits = vec![Edit::RemoveTree(id)];
        let replacement = if replace_default {
            let trees = canvas::FractalTemplate::legacy_definition(
                super::Fractal::Menger, &super::App::default(), None,
            );
            let root = trees[0].id;
            edits.extend(trees.into_iter().flat_map(canvas::study_tree_edits));
            Some(root)
        } else {
            None
        };
        if self.apply(edits) {
            if let Some(graph) = &mut self.scene {
                graph.remap_field(id, None);
                if let Some(field) = replacement {
                    graph.set_default_field(field);
                }
            }
            self.sync_scene_field();
            for layout in Arc::make_mut(&mut self.initial_layouts).values_mut() {
                layout.forget_tree(id);
            }
            if self.active_tree == Some(id) {
                self.active_tree = self.project().render_tree()
                    .or_else(|| self.project().trees().keys().next().copied());
            }
            for view in self.views.values_mut().filter(|view| view.pinned_tree == Some(id)) {
                view.pinned_tree = None;
                view.group_path.clear();
                view.selection.clear();
            }
            self.editors.retain(|_, panel| panel.tree != Some(id));
            self.links.retain(|_, drag| drag.tree != id);
            self.selected_node = self.selected_node.filter(|(tree, _)| *tree != id);
            self.node_drag = None;
        }
    }

    fn delete_workspace(&mut self, id: Id) {
        let deleted = self.project().workspaces()[&id].layout.clone();
        if self.apply([Edit::RemoveWorkspace(id)]) {
            Arc::make_mut(&mut self.initial_layouts).remove(&id);
            self.maximized = None;
            self.pick_area = None;
            self.node_drag = None;
            self.links.retain(|area, _| layout::find(&deleted, *area).is_none());
            self.editors.retain(|area, _| layout::find(&deleted, *area).is_none());
        }
    }

    fn pane(
        &mut self,
        area: &Area,
        root: &mut Ui,
        rect: Rect,
        app: &mut super::App,
        occupied_viewport: bool,
        join: Option<bool>,
    ) -> Option<AreaEdit> {
        if rect.width() < 1.0 || rect.height() < 1.0 {
            return None;
        }
        let mut ui = root.new_child(UiBuilder::new().id_salt(area.id).max_rect(rect.shrink(4.0)));
        ui.set_clip_rect(rect);
        let is_viewport = area.editor == EditorKind::Viewport && self.viewport.is_none();
        if !is_viewport {
            ui.painter()
                .rect_filled(rect, 0.0, Color32::from_rgb(24, 28, 33));
        }
        let header_shape = ui.painter().add(egui::Shape::Noop);
        let mut action = None;
        let header = ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_id_salt("editor")
                .width(78.0_f32.min(ui.available_width()))
                .truncate()
                .selected_text(editor_label(area.editor))
                .show_ui(ui, |ui| {
                    for editor in [
                        EditorKind::Viewport,
                        EditorKind::NodeEditor,
                        EditorKind::Properties,
                        EditorKind::Evaluation,
                        EditorKind::Presets,
                        EditorKind::Performance,
                    ] {
                        if editor == EditorKind::Viewport
                            && occupied_viewport
                            && area.editor != editor
                        {
                            continue;
                        }
                        if ui
                            .selectable_label(area.editor == editor, editor_label(editor))
                            .clicked()
                            && area.editor != editor
                        {
                            action = Some(AreaEdit::Change(area.id, editor));
                        }
                    }
                });
            ui.menu_button("Area", |ui| {
                for (label, edit) in [
                    (
                        "Split left / right",
                        AreaEdit::Split(area.id, SplitAxis::Horizontal),
                    ),
                    (
                        "Split top / bottom",
                        AreaEdit::Split(area.id, SplitAxis::Vertical),
                    ),
                    (
                        if self.maximized.is_some() {
                            "Restore areas"
                        } else {
                            "Maximize area"
                        },
                        AreaEdit::Maximize(area.id),
                    ),
                    ("Join with sibling", AreaEdit::Close(area.id)),
                ] {
                    let joining = matches!(edit, AreaEdit::Close(_));
                    let enabled = !joining || (join == Some(true) && self.maximized.is_none());
                    let mut button = ui.add_enabled(enabled, egui::Button::new(label));
                    if joining && !enabled {
                        button = button.on_disabled_hover_text(match join {
                            Some(false) => "The sibling is split into several areas: join those first.",
                            None => "This area has no sibling.",
                            Some(true) => "Restore the areas first.",
                        });
                    }
                    if button.clicked() {
                        action = Some(edit);
                        ui.close_menu();
                        break;
                    }
                }
            });
            if is_viewport && self.pick_area.is_some() {
                ui.label("Click a surface point");
            }
        });
        ui.add_space(6.0);
        let body = ui.available_rect_before_wrap().intersect(rect);
        let header_bottom = (header.response.rect.bottom() + 6.0).min(rect.bottom());
        ui.painter().set(header_shape, egui::Shape::rect_filled(
            Rect::from_min_max(rect.min, egui::pos2(rect.right(), header_bottom)),
            0.0,
            Color32::from_rgb(35, 43, 52),
        ));
        if !body.is_positive() {
            return action;
        }
        ui.set_clip_rect(body);
        match area.editor {
            EditorKind::Viewport if is_viewport => {
                self.viewport = Some(Rect::from_min_max(
                    egui::pos2(rect.left(), body.top()),
                    rect.max,
                ))
            }
            EditorKind::Viewport => {
                ui.label("The other viewport is active.");
            }
            EditorKind::NodeEditor => {
                let field_default = self.project().active_workspace()
                    .and_then(|id| self.project().workspaces().get(&id))
                    .is_some_and(|workspace| workspace.name == "Math");
                let id = egui::Id::new((area.id, "field_nodes"));
                let mut field = ui.data(|data| data.get_temp::<bool>(id)).unwrap_or(field_default);
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut field, false, "Scene");
                    ui.selectable_value(&mut field, true, "Field");
                });
                ui.data_mut(|data| data.insert_temp(id, field));
                if field { self.node_panel(area, &mut ui, app); }
                else { self.scene_nodes(&mut ui, app, area); }
            }
            EditorKind::Evaluation => self.evaluation_panel(
                area,
                &mut ui,
                app.renderer
                    .as_ref()
                    .filter(|_| !app.uses_cpu_viewport() && !self.render.is_preparing())
                    .map(|renderer| (&renderer.viewport.device, &renderer.viewport.queue)),
            ),
            EditorKind::Properties => {
                egui::ScrollArea::vertical().show(&mut ui, |ui| {
                    ui.spacing_mut().slider_width = 64.0;
                    egui::Frame::new().inner_margin(egui::Margin::symmetric(8, 2))
                        .show(ui, |ui| self.scene_properties(ui, app));
                });
            }
            EditorKind::Presets => self.preset_panel(&mut ui, app),
            EditorKind::Performance => {
                egui::ScrollArea::vertical().show(&mut ui, |ui| app.viewport_diagnostics_ui(ui));
            }
        }
        action
    }

    fn preset_panel(&mut self, ui: &mut Ui, app: &mut super::App) {
        self.presets_visible = true;
        ui.collapsing("Import presets", |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Import preset file…").clicked() {
                    app.preset_status = self.import_preset_dialog(app);
                }
                if ui.button("Import old presets folder")
                    .on_hover_text("Adds the presets of the presets folder (the slot_N files) to this project; the files are not changed")
                    .clicked()
                {
                    app.preset_status = self.import_old_presets_message();
                }
            });
        });
        let cards = self.preset_cards();
        self.preset_action = app.presets.ui(ui, &app.preset_status, &cards);
    }

    pub fn capture_point(&mut self, ctx: &egui::Context, frame: Rect) {
        if self.pick_area.is_none() {
            return;
        }
        if let Some(point) = ctx
            .input(|state| state.pointer.interact_pos())
            .filter(|point| frame.contains(*point))
        {
            ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
            if ctx.input(|state| state.pointer.primary_clicked()) {
                self.pick_uv = Some([
                    2.0 * (point.x - frame.left()) / frame.width() - 1.0,
                    1.0 - 2.0 * (point.y - frame.top()) / frame.height(),
                ]);
            }
        }
        if ctx.input(|state| state.key_pressed(egui::Key::Escape)) {
            self.pick_area = None;
        }
    }

    pub fn accept_point(&mut self, point: Option<[f32; 3]>) {
        if let Some(area) = self.pick_area.take() {
            let active = self.active_tree;
            let tree = self
                .editors
                .get(&area)
                .and_then(|editor| editor.tree)
                .or(active);
            let port = tree
                .and_then(|tree| self.project().trees().get(&tree))
                .and_then(|tree| {
                    if let mengervibes::math_graph::OutputContract::DistanceField {
                        position, ..
                    } = tree.contract
                    {
                        return Some(position);
                    }
                    tree.interface
                        .inputs
                        .iter()
                        .find(|input| canvas::is_vec3(&input.shape))
                        .map(|input| input.id)
                });
            match (point, port) {
                (Some(point), Some(port)) => {
                    if let Some(editor) = self.editors.get_mut(&area) {
                        editor
                            .inputs
                            .insert(port, serde_json::json!(point).to_string());
                    }
                    self.status = "Surface point sent to Evaluation".into();
                }
                (None, _) => self.status = "No surface at that point".into(),
                _ => self.status = "This tree needs a 3D position input".into(),
            }
        }
    }
}

fn editor_label(editor: EditorKind) -> &'static str {
    match editor {
        EditorKind::Viewport => "Viewport",
        EditorKind::NodeEditor => "Nodes",
        EditorKind::Properties => "Properties",
        EditorKind::Evaluation => "Evaluation",
        EditorKind::Presets => "Presets",
        EditorKind::Performance => "Performance",
    }
}

fn explore_layout() -> Layout {
    Layout::Split {
        axis: SplitAxis::Horizontal,
        ratio: 0.70,
        first: Box::new(Layout::Split {
            axis: SplitAxis::Vertical,
            ratio: 0.57,
            first: Box::new(Layout::Area(Area::new(EditorKind::Viewport))),
            second: Box::new(Layout::Area(Area::new(EditorKind::NodeEditor))),
        }),
        second: Box::new(Layout::Area(Area::new(EditorKind::Properties))),
    }
}

/// Copies `layout` giving every area a new id. Live node views and evaluation panels are copied
/// under the new ids; an area without a live view keeps the view saved in the layout.
fn copy_layout(
    layout: &Layout,
    views: &BTreeMap<Id, NodeView>,
    editors: &BTreeMap<Id, evaluation::Panel>,
    copied_views: &mut BTreeMap<Id, NodeView>,
    copied_editors: &mut BTreeMap<Id, evaluation::Panel>,
) -> Layout {
    match layout {
        Layout::Area(area) => {
            let mut copy = Area::new(area.editor);
            copy.node_view = views.get(&area.id).cloned().or_else(|| area.node_view.clone());
            if let Some(view) = views.get(&area.id) {
                copied_views.insert(copy.id, view.clone());
            }
            let panel = editors.get(&area.id).and_then(|panel| {
                serde_json::from_value::<evaluation::Panel>(serde_json::to_value(panel).ok()?).ok()
            });
            if let Some(panel) = panel {
                copied_editors.insert(copy.id, panel);
            }
            Layout::Area(copy)
        }
        Layout::Split { axis, ratio, first, second } => Layout::Split {
            axis: *axis,
            ratio: *ratio,
            first: Box::new(copy_layout(first, views, editors, copied_views, copied_editors)),
            second: Box::new(copy_layout(second, views, editors, copied_views, copied_editors)),
        },
    }
}

fn math_layout() -> Layout {
    Layout::Split {
        axis: SplitAxis::Horizontal,
        ratio: 0.44,
        first: Box::new(Layout::Area(Area::new(EditorKind::Viewport))),
        second: Box::new(Layout::Split {
            axis: SplitAxis::Vertical,
            ratio: 0.69,
            first: Box::new(Layout::Area(Area::new(EditorKind::NodeEditor))),
            second: Box::new(Layout::Area(Area::new(EditorKind::Evaluation))),
        }),
    }
}

