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

#[cfg(test)]
pub(crate) use self::canvas::demo_tree;
use self::layout::AreaEdit;
use crate::gpu_render::graph as render;

#[cfg(windows)]
const PROJECT_FILTER: &str = "MengerVibes project (*.menger)\0*.menger\0";

#[cfg(any(windows, test))]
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

    #[cfg(test)]
    pub(super) fn scene_preset(&self, app: &super::App) -> Result<Project, std::io::Error> {
        let project = self.snapshot().ok_or_else(|| std::io::Error::other("No project is open"))?;
        let root = project.render_tree()
            .ok_or_else(|| std::io::Error::other("Choose a render tree before saving a preset"))?;
        let mut preset = ProjectSession::new(Project::new("Scene preset"));
        let fields = Self::preset_fields(self.scene.as_ref(), &project, root);
        preset.transact(0, fields.into_iter().map(|root| Edit::ImportRenderTree { project: &project, root }))
            .map_err(std::io::Error::other)?;
        let mut settings = self.project_settings(app, &self.editors);
        settings.preset_view_camera = Some(app.scene_frame.view_camera);
        let options = serde_json::to_value(settings)
            .map_err(std::io::Error::other)?;
        Ok(preset.project().clone()
            .with_formula_state(Some(root), app.preset_values().to_vec())
            .with_scene(options, app.hdri.as_ref().map(|panorama| panorama.bytes.clone())))
    }

    #[cfg(test)]
    pub(super) fn apply_scene_preset(&mut self, app: &mut super::App, preset: &Project) -> bool {
        let Some(root) = preset.render_tree() else {
            self.status = "Preset has no render tree.".into();
            return false;
        };
        self.ensure_project();
        let settings = preset.scene().and_then(|scene| {
            serde_json::from_value::<SavedProjectSettings<BTreeMap<Id, evaluation::Panel>>>(scene.options.clone()).ok()
        });
        let view_camera = settings.as_ref().and_then(|settings| settings.preset_view_camera).unwrap_or(false);
        let fields = Self::preset_fields(settings.as_ref().and_then(|settings| settings.scene_graph.as_ref()), preset, root);
        let Some(receipt) = self.transact(fields.iter().map(|&root| Edit::ImportRenderTree { project: preset, root })) else {
            return false;
        };
        self.active_tree = self.project().render_tree();
        if let Some(values) = preset.formula_preset() {
            app.restore_scene(values);
        }
        self.scene = None;
        if let Some(scene) = preset.scene() {
            app.apply_project_environment(preset, &scene.environment);
            if let Some(settings) = settings {
                app.output.width = settings.output.width;
                app.output.height = settings.output.height;
                app.output.samples = settings.output.samples;
                app.output.device = settings.output.device;
                app.output.cpu_threads = settings.output.cpu_threads;
                app.output.denoise = settings.output.denoise;
                app.output.time_limit = settings.output.time_limit;
                self.scene = settings.scene_graph;
                if let Some(graph) = &mut self.scene {
                    for (source, imported) in fields.into_iter().zip(receipt.tree_results) {
                        graph.remap_field(source, Some(imported));
                    }
                }
            }
        }
        if self.scene.is_none() {
            self.scene = self.legacy_preset_graph(app);
        }
        app.scene_frame = scene::SceneFrame { view_camera, ..Default::default() };
        self.scene_view = Default::default();
        self.scene_assets = Default::default();
        app.last_scene.clear();
        true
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

#[cfg(test)]
mod tests {
    use super::*;
    use mengervibes::math_graph::Endpoint;

    #[test]
    fn startup_selects_menger_and_preset_saves_the_active_graph() {
        let mut app = crate::App::default();
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| app.ui(ctx));
        let workspace = &app.graph_workspace;
        let id = workspace.project().render_tree().unwrap();
        assert_eq!(workspace.active_tree, Some(id));
        assert_eq!(workspace.project().trees()[&id].nodes[0].name, "Menger");
        crate::graph_render::Recipe::compile(workspace.project(), id).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("Scene.mvpreset");
        workspace.scene_preset(&app).unwrap().save_copy(&path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(u32::from_le_bytes(bytes[8..12].try_into().unwrap()), 4);
        let manifest: serde_json::Value = serde_json::from_slice(&bytes[16..]).unwrap();
        assert_eq!(manifest["app_version"], env!("CARGO_PKG_VERSION"));
        let mut other = GraphWorkspace::default();
        let restored = Project::open(path).unwrap();
        assert!(other.apply_scene_preset(&mut app, &restored));
        assert_eq!(other.project().render_tree(), Some(id));
        assert_eq!(other.project().trees()[&id], restored.trees()[&id]);
    }

    #[test]
    fn importing_old_project_translates_weights_without_overwriting_the_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("Old.menger");
        let mut old = GraphWorkspace::default();
        old.ensure_project();
        let mut settings = crate::App::default();
        settings.fractal = crate::Fractal::Mandelbox;
        settings.base_weight = 0.25;
        settings.mutation.formula = Some(crate::Fractal::Menger);
        settings.mutation.weight = 0.75;
        old.save_to(&settings, path.clone(), false);
        let mut original = std::fs::read(&path).unwrap();
        original[8..12].copy_from_slice(&1_u32.to_le_bytes());
        std::fs::write(&path, &original).unwrap();

        let mut converted = GraphWorkspace::default();
        let mut app = crate::App::default();
        converted.load_from_mode(&mut app, path.clone(), "Imported", true);
        assert!(converted.path.is_none());
        assert_eq!(std::fs::read(path).unwrap(), original);
        assert!(app.mutation.formula.is_none());
        let id = converted.project().render_tree().unwrap();
        let tree = &converted.project().trees()[&id];
        assert!(tree.nodes.iter().any(|node| node.name == "Mandelbox"));
        assert!(tree.nodes.iter().any(|node| node.name == "Menger"));
        assert!(tree.input_values.values().any(|values| values.values().any(|value| value == &serde_json::json!(0.75))));
        crate::graph_render::Recipe::compile(converted.project(), id).unwrap();
    }

    #[test]
    fn menger_study_project_round_trips_with_a_mandelbox_mutation() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("Menger comparison.menger");
        let mut app = crate::App::default();
        app.mutation.formula = Some(crate::Fractal::Mandelbox);
        app.mutation.weight = 0.65;
        let mut workspace = GraphWorkspace::default();
        workspace.ensure_project();
        let trees = mengervibes::math_graph::menger_study(7, 1.22, [9.0, 21.0, -40.0]);
        let id = trees[0].id;
        assert!(workspace.apply(trees.into_iter().map(Edit::PutTree)
            .chain([Edit::SelectRenderTree(Some(id))])));
        workspace.save_to(&app, path.clone(), false);
        let saved = workspace.project().trees()[&id].clone();
        let mut reopened = GraphWorkspace::default();
        let mut restored = crate::App::default();
        reopened.load_from(&mut restored, path, "Opened");
        assert_eq!(reopened.project().trees()[&id], saved);
        assert_eq!(reopened.project().render_tree(), Some(id));
        assert_eq!(restored.mutation.formula, Some(crate::Fractal::Mandelbox));
        assert_eq!(restored.mutation.weight, 0.65);
    }

    #[test]
    fn saved_project_embeds_the_loaded_hdri() {
        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("Studio.hdr");
        let bytes = b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y 1 +X 2\n\x80\x40\x20\x81\x40\x80\x20\x81";
        std::fs::write(&original, bytes).unwrap();
        let mut app = crate::App::default();
        app.set_hdri(Some(crate::hdri::Panorama::load(&original).unwrap()));
        std::fs::remove_file(&original).unwrap();

        let mut workspace = GraphWorkspace::default();
        workspace.ensure_project();
        let path = directory.path().join("Lighting.menger");
        workspace.save_to(&app, path.clone(), false);
        let project = Project::open(path).unwrap();
        let mengervibes::math_graph::Environment::Embedded { resource } = project.scene().unwrap().environment else {
            panic!("embedded scene HDRI");
        };
        let saved = project.resources()[&resource].bytes.clone();
        assert_eq!(saved.as_ref(), bytes);
        let panorama = crate::hdri::Panorama::embedded(saved).unwrap();
        assert!(panorama.embedded);
        assert!(!panorama.texture.has_gpu_textures());
    }

    #[test]
    fn about_stays_at_the_right_edge_when_the_toolbar_wraps() {
        let mut app = crate::App::default();
        app.graph_workspace.loading_preset = Some(Id::new_v4());
        app.output.status = "Rendering the current view to a PNG file".into();
        let ctx = egui::Context::default();
        for width in [1260.0, 360.0] {
            let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 840.0));
            let mut draw = || ctx.run(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ctx| app.ui(ctx));
            draw();
            let frame = draw();
            let label = |name| frame.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == name => Some(text.visual_bounding_rect()),
                _ => None,
            }).unwrap_or_else(|| panic!("Toolbar label {name:?} at width {width}"));
            let about = label("About");
            let project = label("Project");
            let loading = label("Loading preset");
            assert!((0.0..20.0).contains(&(screen.right() - about.right())));
            assert!(project.left() < 20.0);
            assert!((about.center().y - project.center().y).abs() < 5.0);
            assert!(screen.contains_rect(loading));
        }
    }

    #[test]
    fn a_new_workspace_copies_the_active_one_with_its_current_views() {
        let mut app = crate::App::default();
        app.graph_workspace.ensure_project();
        let source = app.graph_workspace.project().active_workspace().unwrap();
        let source_layout = app.graph_workspace.project().workspaces()[&source].layout.clone();
        fn first_area(layout: &Layout) -> Id {
            match layout {
                Layout::Area(area) => area.id,
                Layout::Split { first, .. } => first_area(first),
            }
        }
        let area = first_area(&source_layout);
        app.graph_workspace.views.insert(area, NodeView { zoom: 1.75, ..Default::default() });

        app.graph_workspace.new_workspace();

        let copy = app.graph_workspace.project().active_workspace().unwrap();
        assert_ne!(copy, source);
        let copy_layout = app.graph_workspace.project().workspaces()[&copy].layout.clone();
        fn shape(layout: &Layout, ids: &mut Vec<Id>) -> String {
            match layout {
                Layout::Area(area) => {
                    ids.push(area.id);
                    format!("{:?}", area.editor)
                }
                Layout::Split { axis, ratio, first, second } => {
                    format!("{axis:?}{ratio}({},{})", shape(first, ids), shape(second, ids))
                }
            }
        }
        let (mut source_ids, mut copy_ids) = (Vec::new(), Vec::new());
        assert_eq!(shape(&source_layout, &mut source_ids), shape(&copy_layout, &mut copy_ids));
        assert!(copy_ids.iter().all(|id| !source_ids.contains(id)), "every copied area has a new id");
        let position = source_ids.iter().position(|id| *id == area).unwrap();
        assert_eq!(app.graph_workspace.views[&copy_ids[position]].zoom, 1.75);
        assert_eq!(app.graph_workspace.views[&area].zoom, 1.75);
    }

    #[test]
    fn workspace_dialogs_rename_and_delete_with_undo() {
        let mut app = crate::App::default();
        app.graph_workspace.ensure_project();
        app.graph_workspace.new_workspace();
        let workspace = app.graph_workspace.project().active_workspace().unwrap();
        let saved_layout = app.graph_workspace.project().workspaces()[&workspace].layout.clone();
        let tree_id = app.graph_workspace.active_tree.unwrap();
        app.observe_history(false);

        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1260.0, 840.0));
        let confirm = |app: &mut crate::App, action, label| {
            app.graph_workspace.workspace_dialog = Some((workspace, action));
            let mut draw = |events| ctx.run(egui::RawInput {
                screen_rect: Some(screen), events, ..Default::default()
            }, |ctx| app.ui(ctx));
            draw(vec![]);
            let frame = draw(vec![]);
            let pos = frame.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == label => Some(text.visual_bounding_rect().center()),
                _ => None,
            }).expect("workspace dialog button");
            let button = |pressed| egui::Event::PointerButton {
                pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            };
            draw(vec![egui::Event::PointerMoved(pos), button(true)]);
            draw(vec![button(false)]);
        };

        confirm(&mut app, ItemAction::Rename { name: "Studies".into(), focus: true }, "Rename");
        assert_eq!(app.graph_workspace.project().workspaces()[&workspace].name, "Studies");
        assert_eq!(app.graph_workspace.project().workspaces()[&workspace].layout, saved_layout);
        app.observe_history(false);
        confirm(&mut app, ItemAction::Delete, "Delete");
        assert!(!app.graph_workspace.project().workspaces().contains_key(&workspace));
        assert!(app.graph_workspace.project().active_workspace().is_some());
        assert!(app.graph_workspace.project().trees().contains_key(&tree_id));
        app.observe_history(false);
        app.history_actions.push(crate::history::Action::Undo);
        assert!(app.apply_history_actions());
        assert_eq!(app.graph_workspace.project().workspaces()[&workspace].name, "Studies");
    }

    #[test]
    fn project_filenames_keep_the_full_extension() {
        assert_eq!(project_path("Estudio 1".into()), PathBuf::from("Estudio 1.menger"));
        assert_eq!(project_path("Estudio.1".into()), PathBuf::from("Estudio.1.menger"));
        assert_eq!(project_path("Estudio.MENGER".into()), PathBuf::from("Estudio.MENGER"));
    }

    #[test]
    fn title_marks_edits_until_undo_or_successful_save() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("Study.menger");
        let mut app = crate::App::default();
        let mut workspace = GraphWorkspace::default();
        assert_eq!(app.project_title(), "MengerVibes - Untitled *");
        workspace.ensure_project();
        workspace.new_workspace();
        workspace.save_to(&app, path.clone(), false);
        app.graph_workspace = workspace;
        let title = format!("{} - MengerVibes - Study", path.display());

        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| app.ui(ctx));
        assert_eq!(app.project_title(), title);
        app.observe_history(false);
        app.camera.speed *= 2.0;
        app.observe_history(false);
        assert_eq!(app.project_title(), format!("{title} *"));
        app.history_actions.push(crate::history::Action::Undo);
        assert!(app.apply_history_actions());
        assert_eq!(app.project_title(), title);

        app.output.width = 1024;
        let mut workspace = std::mem::take(&mut app.graph_workspace);
        workspace.save_to(&app, path.clone(), false);
        assert!(workspace.is_dirty(&app));
        workspace.save_to(&app, path, true);
        app.graph_workspace = workspace;
        assert_eq!(app.project_title(), title);
    }

    #[test]
    fn reloading_restores_project_data_and_can_keep_the_current_layout() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("Estudio.menger");
        let mut app = crate::App::default();
        let mut workspace = GraphWorkspace::default();
        workspace.ensure_project();
        let tree_id = workspace.active_tree.unwrap();
        let mut tree = (*workspace.project().trees()[&tree_id]).clone();
        let saved_tree = tree.clone();
        let node = tree.nodes[0].id;
        let node_position = [212.5, -11.0];
        let original_name = tree.name.clone();
        let explore = workspace.project().active_workspace().unwrap();
        let math = workspace.project().workspaces().values()
            .find(|workspace| workspace.name == "Math").unwrap().id;
        let Layout::Split { second, .. } = &workspace.project().workspaces()[&math].layout else { panic!("Math split") };
        let Layout::Split { first, .. } = second.as_ref() else { panic!("Math editors") };
        let Layout::Area(area) = first.as_ref() else { panic!("Node editor") };
        let area_id = area.id;
        let Layout::Split { second, .. } = second.as_ref() else { unreachable!() };
        let Layout::Area(evaluation_area) = second.as_ref() else { panic!("Evaluation editor") };
        let evaluation_id = evaluation_area.id;

        let editor_tree = mengervibes::math_graph::NodeTree::new("Formula in editor");
        let editor_id = editor_tree.id;
        assert!(workspace.apply([
            Edit::PutTree(editor_tree),
            Edit::SelectRenderTree(Some(tree_id)),
            Edit::SetNodePosition { tree: tree_id, node, position: node_position },
        ]));
        workspace.active_tree = Some(editor_id);
        workspace.selected_node = Some((tree_id, node));
        let mut panel = evaluation::Panel::default();
        panel.tree = Some(tree_id);
        let input_id = tree.interface.inputs[0].id;
        panel.inputs.insert(input_id, "[1, 2, 3]".into());
        workspace.editors.insert(evaluation_id, panel);
        app.fractal = crate::Fractal::AmazingSurface;
        app.base_weight = 0.25;
        app.mutation.formula = Some(crate::Fractal::Menger);
        app.mutation.weight = 0.75;
        app.extra_mutations.push(crate::MutationStage {
            formula: Some(crate::Fractal::Mandelbulb),
            weight: 0.5,
            ..Default::default()
        });
        app.camera.position = [3.0, -2.0, 5.0];
        app.effects.focus = 35.0;
        app.exposure = -1.5;
        app.lighting.path_traced = true;
        app.output.width = 1536;
        app.output.height = 864;
        app.output.samples = 120;
        app.output.device = crate::cpu_render::Device::Cpu;
        app.output.cpu_threads = Some(3);
        app.scene_frame.view_camera = true;
        app.output.denoise = Some(crate::denoise::Backend::Cpu);
        app.output.viewport_denoise = Some(crate::denoise::Backend::Gpu);
        app.output.viewport_denoise_interval = 17;
        app.output.intelligent_sampling = true;
        app.output.time_limit = 40.0;
        app.show_frame = false;
        app.adaptive_viewport.enabled = false;
        app.adaptive_viewport.budget_ms = 42;
        app.pixel_sampling = crate::pixel_sampling::PixelSampling::Sobol;
        let scene = app.preset_values();
        let output = app.output.clone();
        workspace.views.insert(area_id, NodeView { zoom: 1.5, ..Default::default() });
        workspace.save_to(&app, path.clone(), false);
        assert_eq!(workspace.path.as_ref(), Some(&path));

        let mut reopened = GraphWorkspace::default();
        let mut fresh = crate::App::default();
        reopened.load_from(&mut fresh, path.clone(), "Project opened");
        assert_eq!(fresh.preset_values(), scene);
        assert!(fresh.output == output);
        assert!(fresh.uses_cpu_viewport() && fresh.scene_frame.view_camera);
        assert_eq!(fresh.pixel_sampling, crate::pixel_sampling::PixelSampling::Sobol);
        assert!(!fresh.adaptive_viewport.enabled && !fresh.show_frame);
        assert_eq!(fresh.adaptive_viewport.budget_ms, 42);
        assert_eq!(*reopened.project().trees()[&tree_id], saved_tree);
        assert!(!saved_tree.nodes.is_empty() && !saved_tree.links.is_empty());
        assert_eq!(reopened.project().node_position(tree_id, node), Some(node_position));
        assert_eq!(reopened.selected_node, Some((tree_id, node)));
        assert_eq!(reopened.editors[&evaluation_id].inputs[&input_id], "[1, 2, 3]");
        fresh.graph_workspace = reopened;
        let ctx = egui::Context::default();
        let frame = ctx.run(egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1260.0, 840.0))),
            ..Default::default()
        }, |ctx| fresh.ui(ctx));
        let labels: Vec<_> = frame.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some(text.galley.text()),
            _ => None,
        }).collect();
        assert!(!labels.contains(&"Estudio"));
        assert!(!labels.contains(&path.to_string_lossy().as_ref()));
        let title = format!("{} - MengerVibes - Estudio", path.display());
        assert_eq!(fresh.project_title(), title);
        fresh.exposure += 0.25;
        assert_eq!(fresh.project_title(), format!("{title} *"));
        fresh.exposure -= 0.25;
        assert_eq!(fresh.project_title(), title);

        tree.name = "Unsaved graph".into();
        assert!(workspace.apply([Edit::PutTree(tree), Edit::SetActiveWorkspace(math)]));
        workspace.views.get_mut(&area_id).unwrap().zoom = 2.0;
        workspace.active_tree = Some(tree_id);
        app.fractal = crate::Fractal::Mandelbox;
        app.base_weight = 1.0;
        app.mutation = Default::default();
        app.extra_mutations.clear();
        app.exposure = 1.5;
        workspace.keep_ui = true;
        workspace.load_from(&mut app, path.clone(), "Project reverted");
        assert_eq!(workspace.project().trees()[&tree_id].name, original_name);
        assert_eq!(workspace.project().active_workspace(), Some(math));
        assert_eq!(workspace.project().render_tree(), Some(tree_id));
        assert_eq!(workspace.active_tree, Some(editor_id));
        assert_eq!(app.fractal, crate::Fractal::AmazingSurface);
        assert_eq!(app.base_weight, 0.25);
        assert_eq!(app.mutation.formula, Some(crate::Fractal::Menger));
        assert_eq!(app.mutation.weight, 0.75);
        assert_eq!(app.extra_mutations[0].formula, Some(crate::Fractal::Mandelbulb));
        assert_eq!(app.extra_mutations[0].weight, 0.5);
        assert_eq!(app.exposure, -1.5);
        let saved_zoom = |workspace: &GraphWorkspace| {
            layout::find(&workspace.project().workspaces()[&math].layout, area_id)
                .unwrap().node_view.as_ref().unwrap().zoom
        };
        assert_eq!(saved_zoom(&workspace), 2.0);

        workspace.keep_ui = false;
        workspace.load_from(&mut app, path.clone(), "Project reverted");
        assert_eq!(workspace.project().active_workspace(), Some(explore));
        assert_eq!(workspace.active_tree, Some(editor_id));
        assert_eq!(saved_zoom(&workspace), 1.5);
        assert_eq!(workspace.path, Some(path));
    }

    #[test]
    fn reset_restores_the_active_workspace_after_creation_or_loading() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("Layouts.menger");
        let mut app = crate::App::default();
        let mut workspace = GraphWorkspace::default();
        workspace.ensure_project();
        let explore = workspace.project().active_workspace().unwrap();
        let mut saved_explore = workspace.project().workspaces()[&explore].clone();
        let Layout::Split { ratio, .. } = &mut saved_explore.layout else {
            panic!("expected the default Explore split");
        };
        *ratio = 0.32;
        assert!(workspace.apply([Edit::PutWorkspace(saved_explore.clone())]));
        workspace.save_to(&app, path.clone(), false);
        workspace.load_from(&mut app, path.clone(), "Project opened");

        workspace.new_workspace();
        let custom = workspace.project().active_workspace().unwrap();
        let initial_custom = workspace.project().workspaces()[&custom].layout.clone();
        let mut changed_custom = workspace.project().workspaces()[&custom].clone();
        changed_custom.name = "Studies".into();
        changed_custom.layout = Layout::Area(Area::new(EditorKind::Properties));
        let mut changed_explore = saved_explore.clone();
        changed_explore.layout = Layout::Area(Area::new(EditorKind::Viewport));
        assert!(workspace.apply([
            Edit::PutWorkspace(changed_explore.clone()),
            Edit::PutWorkspace(changed_custom),
            Edit::SetActiveWorkspace(explore),
            Edit::SetActiveWorkspace(custom),
        ]));

        app.graph_workspace = workspace;
        app.observe_history(false);
        let ctx = egui::Context::default();
        let mut draw = |events| ctx.run(egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1260.0, 840.0))),
            events,
            ..Default::default()
        }, |ctx| app.ui(ctx));
        for label in ["Studies", "Reset workspace"] {
            draw(vec![]);
            let pos = draw(vec![]).shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == label => {
                    Some(text.visual_bounding_rect().center())
                }
                _ => None,
            }).unwrap_or_else(|| panic!("missing menu label: {label}"));
            let button = |pressed| egui::Event::PointerButton {
                pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            };
            draw(vec![egui::Event::PointerMoved(pos), button(true)]);
            draw(vec![button(false)]);
        }
        app.observe_history(false);
        let project = app.graph_workspace.project();
        assert_eq!(project.workspaces()[&custom].layout, initial_custom);
        assert_eq!(project.workspaces()[&custom].name, "Studies");
        assert_eq!(project.workspaces()[&explore], changed_explore);
        assert_eq!(project.active_workspace(), Some(custom));
        app.history_actions.push(crate::history::Action::Undo);
        assert!(app.apply_history_actions());
        assert!(matches!(app.graph_workspace.project().workspaces()[&custom].layout, Layout::Area(_)));

        assert!(app.graph_workspace.apply([Edit::SetActiveWorkspace(explore)]));
        app.graph_workspace.reset_workspace(explore);
        assert_eq!(app.graph_workspace.project().workspaces()[&explore], saved_explore);
        assert!(!Project::open(&path).unwrap().workspaces().contains_key(&custom));
    }

    #[test]
    fn tree_menu_resets_the_loaded_graph_and_deletion_is_saved() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("Trees.menger");
        let mut app = crate::App::default();
        let mut workspace = GraphWorkspace::default();
        workspace.ensure_project();
        let id = workspace.active_tree.unwrap();
        let tree = workspace.project().trees()[&id].clone();
        let node = tree.nodes[0].id;
        let math = workspace.project().workspaces().values()
            .find(|workspace| workspace.name == "Math").unwrap().id;
        assert!(workspace.apply([
            Edit::SetActiveWorkspace(math),
            Edit::SelectRenderTree(Some(id)),
            Edit::SetNodePosition { tree: id, node, position: [12.0, 24.0] },
        ]));
        workspace.save_to(&app, path.clone(), false);
        workspace.load_from(&mut app, path.clone(), "Project opened");
        let mut modified = (*tree).clone();
        modified.parameters[0].default = serde_json::json!(2.0);
        assert!(workspace.apply([
            Edit::PutTree(modified),
            Edit::SetNodePosition { tree: id, node, position: [120.0, 240.0] },
        ]));
        app.graph_workspace = workspace;

        let ctx = egui::Context::default();
        let click = |app: &mut crate::App, label| {
            let mut draw = |events| ctx.run(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1260.0, 840.0))),
                events,
                ..Default::default()
            }, |ctx| app.ui(ctx));
            draw(vec![]);
            let frame = draw(vec![]);
            let labels: Vec<_> = frame.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => {
                    Some((text.galley.text(), text.visual_bounding_rect().center()))
                }
                _ => None,
            }).collect();
            let pos = labels.iter().find(|(text, _)| *text == label).map(|(_, pos)| *pos)
                .unwrap_or_else(|| panic!("missing tree menu label: {label}; displayed {labels:?}"));
            let button = |pressed| egui::Event::PointerButton {
                pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            };
            draw(vec![egui::Event::PointerMoved(pos), button(true)]);
            draw(vec![button(false)]);
        };
        click(&mut app, "Sphere distance");
        click(&mut app, "Rename tree...");
        let Some((target, ItemAction::Rename { name, .. })) = &mut app.graph_workspace.tree_dialog else {
            panic!("expected the tree rename dialog");
        };
        assert_eq!(*target, id);
        "My sphere".clone_into(name);
        click(&mut app, "Rename");
        click(&mut app, "My sphere");
        click(&mut app, "Reset tree");
        let current = &app.graph_workspace.project().trees()[&id];
        assert_eq!(current.name, "My sphere");
        assert_eq!(current.parameters, tree.parameters);
        assert_eq!(app.graph_workspace.project().node_position(id, node), Some([12.0, 24.0]));

        app.observe_history(false);
        click(&mut app, "My sphere");
        click(&mut app, "Delete tree...");
        click(&mut app, "Delete");
        assert!(!app.graph_workspace.project().trees().contains_key(&id));
        let fallback = app.graph_workspace.project().render_tree().unwrap();
        assert_eq!(app.graph_workspace.project().trees()[&fallback].name, "Menger");
        assert!(Project::open(&path).unwrap().trees().contains_key(&id));

        app.observe_history(false);
        app.history_actions.push(crate::history::Action::Undo);
        assert!(app.apply_history_actions());
        assert!(app.graph_workspace.project().trees().contains_key(&id));
        app.history_actions.push(crate::history::Action::Redo);
        assert!(app.apply_history_actions());
        let mut workspace = std::mem::take(&mut app.graph_workspace);
        workspace.save_to(&app, path.clone(), true);
        let saved = Project::open(&path).unwrap();
        assert!(!saved.trees().contains_key(&id));
        assert_eq!(saved.render_tree(), Some(fallback));
        assert_eq!(saved.node_position(id, node), None);
        app.graph_workspace = workspace;
        click(&mut app, "Menger");
        click(&mut app, "Add tree");
        let added = app.graph_workspace.active_tree.unwrap();
        assert_eq!(app.graph_workspace.project().trees()[&added].name, "Formula");
    }

    #[test]
    fn deleting_a_node_cleans_its_saved_links_position_and_selection() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("Node cleanup.menger");
        let app = crate::App::default();
        let mut workspace = GraphWorkspace::default();
        workspace.ensure_project();
        let id = workspace.active_tree.unwrap();
        let tree = workspace.project().trees()[&id].clone();
        let removed = tree.nodes[0].id;
        let math = workspace.project().workspaces().values()
            .find(|workspace| workspace.name == "Math").unwrap();
        let math_id = math.id;
        let Layout::Split { second, .. } = &math.layout else { panic!("Math layout") };
        let Layout::Split { first, .. } = second.as_ref() else { panic!("Math editors") };
        let Layout::Area(area) = first.as_ref() else { panic!("node editor") };
        let area_id = area.id;
        workspace.views.insert(area_id, NodeView {
            pinned_tree: Some(id),
            selection: vec![removed],
            ..Default::default()
        });
        workspace.selected_node = Some((id, removed));
        assert!(workspace.apply([Edit::SetNodePosition {
            tree: id, node: removed, position: [10.0, 20.0],
        }]));

        assert!(workspace.remove_node(&tree, removed));
        workspace.save_to(&app, path.clone(), false);
        let saved = Project::open(&path).unwrap();
        assert!(saved.trees()[&id].nodes.iter().all(|node| node.id != removed));
        assert!(saved.trees()[&id].links.iter().all(|link| {
            [link.from, link.to].iter().all(|endpoint| {
                !matches!(endpoint, Endpoint::Node { node, .. } if *node == removed)
            })
        }));
        assert_eq!(saved.node_position(id, removed), None);
        let area = layout::find(&saved.workspaces()[&math_id].layout, area_id).unwrap();
        assert!(area.node_view.as_ref().unwrap().selection.is_empty());
        assert!(saved.scene().unwrap().options["selected_node"].is_null());
    }

    #[test]
    fn window_hosts_the_viewport_nodes_and_evaluation_together() {
        let ctx = egui::Context::default();
        let mut app = crate::App::default();
        app.graph_workspace.ensure_project();
        let math = app.graph_workspace.project().workspaces().values()
            .find(|workspace| workspace.name == "Math").unwrap().id;
        assert!(app.graph_workspace.apply([Edit::SetActiveWorkspace(math)]));
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1260.0, 840.0));
        let input = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        let output = ctx.run(input, |ctx| {
            app.ui(ctx);
            app.update_render_frame(ctx);
        });
        assert!(!output.shapes.is_empty());
        let viewport = app.graph_workspace.viewport.unwrap();
        assert!(viewport.width() < screen.width() * 0.50 && viewport.height() > 600.0);
        assert!(viewport.contains_rect(app.frame.unwrap()));
        assert_eq!(app.graph_workspace.views.len(), 1);
        assert_eq!(app.graph_workspace.editors.len(), 1);
    }
}
