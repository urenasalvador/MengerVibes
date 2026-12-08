// SPDX-License-Identifier: GPL-3.0-only

mod canvas;
mod evaluation;
mod files;
mod groups;
mod legacy_scene;
mod pane;
mod layout;
mod preview;
mod project_presets;
mod types;
mod workspaces;
pub(crate) mod scene;

use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use egui::{Color32, Rect, Ui, UiBuilder};
use mengervibes::math_graph::{
    Area, Edit, EditorKind, Id, NodeTree, NodeView, Project, ProjectSession, SplitAxis,
    Workspace,
};

use self::layout::{AreaEdit, copy_layout, editor_label, explore_layout, math_layout};
pub(crate) use self::types::FileTask;
use self::types::{InitialTree, ItemAction, SavedProjectSettings, SavedState};
pub(crate) use self::types::{InitialTrees, WorkspaceLayouts};
use self::preview::dim_below;
use crate::gpu_render::graph as render;

const PROJECT_FILES: crate::file_browser::Filter =
    crate::file_browser::Filter { name: "MengerVibes project", extensions: &["menger"] };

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
    /// has none (the program then exits once the dialog has saved it). True when it is saved
    /// now, so the program may exit.
    pub(super) fn save_for_exit(&mut self, app: &mut super::App) -> bool {
        let Some(path) = self.path.clone() else {
            self.open_save_dialog(app, true);
            return false;
        };
        self.save_to(app, path, true);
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
            let frame = app.frame.filter(|_| app.uses_cpu_viewport());
            let image_size = [app.output.width, app.output.height].map(|side| side.clamp(64, 8192));
            if let Some(job) = app.render_job.as_mut() {
                dim_below(ctx, header.response.rect.bottom(), frame, job, image_size);
            }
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
}

