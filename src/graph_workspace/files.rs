// SPDX-License-Identifier: GPL-3.0-only

use super::*;

impl GraphWorkspace {
    pub(super) fn files(&mut self, ui: &mut Ui, app: &mut crate::App) {
        ui.menu_button("Project", |ui| {
            let mut load_ui = !self.keep_ui;
            ui.checkbox(&mut load_ui, "Load UI")
                .on_hover_text("Load saved workspaces and area layout when opening or reverting a project.");
            self.keep_ui = !load_ui;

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
                app.file_browser = Some(crate::file_browser::FileBrowser::open(
                    FileTask::OpenProject, crate::file_browser::Mode::Open, "Open Project", PROJECT_FILES, self.path.as_deref(),
                ));
            }
            if ui.button("Import old project…").clicked() {
                ui.close_menu();
                app.file_browser = Some(crate::file_browser::FileBrowser::open(
                    FileTask::ImportOldProject, crate::file_browser::Mode::Open, "Import Old Project", PROJECT_FILES, None,
                ));
            }
            if ui.button("Save…").clicked() {
                ui.close_menu();
                self.open_save_dialog(app, false);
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

    /// Runs what the program's own file dialog was opened for, with the path it returned.
    pub(crate) fn file_chosen(&mut self, app: &mut crate::App, task: FileTask, path: PathBuf) {
        match task {
            FileTask::OpenProject => self.load_from(app, path, "Project opened"),
            FileTask::ImportOldProject => self.load_from_mode(app, path, "Old project imported", true),
            FileTask::SaveProject { exit } => {
                // The dialog has already asked before replacing an existing file.
                let replace = path.exists();
                self.save_to(app, path, replace);
                if exit && !self.is_dirty(app) {
                    app.exit_requested = true;
                }
            }
            FileTask::ExportPreset(id) => app.preset_status = self.export_chosen(id, &path),
            FileTask::ImportPreset => app.preset_status = self.import_chosen(&path),
            FileTask::Hdri(field) => app.egui_ctx.data_mut(|data| data.insert_temp(field.with("picked"), path)),
        }
    }

    pub(super) fn load_from(&mut self, app: &mut crate::App, path: PathBuf, status: &str) {
        self.load_from_mode(app, path, status, false);
    }

    pub(super) fn load_from_mode(&mut self, app: &mut crate::App, path: PathBuf, status: &str, import_old: bool) {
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
                    settings.output.samples = settings.output.samples.clamp(1, crate::MAX_SAMPLES);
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

    pub(crate) fn convert_old_scene(&mut self, app: &mut crate::App, keep_node_base: bool) {
        if self.install_legacy_scene(app, keep_node_base) {
            app.base_weight = 1.0;
            app.mutation = crate::MutationStage::default();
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

    pub(crate) fn load_old_preset(&mut self, app: &mut crate::App, path: &std::path::Path) {
        if app.load_preset(path) {
            self.convert_old_scene(app, false);
        }
    }

    pub(super) fn legacy_preset_graph(&self, app: &crate::App) -> Option<scene::SceneGraph> {
        let field = self.project().render_tree()?;
        let name = &self.project().trees().get(&field)?.name;
        Some(scene::SceneGraph::from_legacy_preset(app, field, name))
    }

    pub(super) fn preset_fields(graph: Option<&scene::SceneGraph>, project: &Project, root: Id) -> Vec<Id> {
        graph.into_iter().flat_map(scene::SceneGraph::field_ids)
            .filter(|id| *id != root && project.trees().contains_key(id))
            .collect::<std::collections::BTreeSet<_>>().into_iter()
            .chain([root]).collect()
    }

    pub(super) fn project_options(&self, app: &crate::App) -> Result<serde_json::Value, serde_json::Error> {
        let mut evaluation = BTreeMap::new();
        for (id, panel) in &self.editors {
            if let Some(settings) = panel.saved_settings(self.project(), self.active_tree)? {
                evaluation.insert(id, settings);
            }
        }
        serde_json::to_value(self.project_settings(app, evaluation))
    }

    pub(super) fn project_settings<Editors>(
        &self,
        app: &crate::App,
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

    pub(super) fn save_to(&mut self, app: &crate::App, path: PathBuf, replace: bool) {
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

    /// Opens the program's own save dialog, on the project's file or "Untitled.menger".
    pub(super) fn open_save_dialog(&self, app: &mut crate::App, exit: bool) {
        let suggestion = self.path.clone().unwrap_or_else(|| PathBuf::from("Untitled.menger"));
        app.file_browser = Some(crate::file_browser::FileBrowser::open(
            FileTask::SaveProject { exit }, crate::file_browser::Mode::Save, "Save Project", PROJECT_FILES, Some(&suggestion),
        ));
    }
}
