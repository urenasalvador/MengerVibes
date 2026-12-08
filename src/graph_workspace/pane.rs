// SPDX-License-Identifier: GPL-3.0-only

use super::*;

impl GraphWorkspace {
    pub(super) fn pane(
        &mut self,
        area: &Area,
        root: &mut Ui,
        rect: Rect,
        app: &mut crate::App,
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

    fn preset_panel(&mut self, ui: &mut Ui, app: &mut crate::App) {
        self.presets_visible = true;
        ui.collapsing("Import presets", |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Import preset file…").clicked() {
                    self.import_preset_dialog(app);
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
