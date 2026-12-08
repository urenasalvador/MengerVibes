// SPDX-License-Identifier: GPL-3.0-only

use super::*;

impl GraphWorkspace {
    pub(crate) fn set_white_reference(&mut self, sample: [f32; 3]) {
        let Some(graph) = &mut self.scene else { return };
        let color = match self.scene_view.selected {
            Some(Selected::Node(id)) => graph
                .nodes
                .iter_mut()
                .find(|node| node.id == id)
                .map(|node| &mut node.value),
            _ => graph.defaults.get_mut(&Slot::Color),
        };
        if let Some(Value::Color {
            reinhard, grade, ..
        }) = color
        {
            grade
                .get_or_insert_with(|| crate::color_management::Grade::from_legacy(*reinhard))
                .pick_reference(sample);
        }
    }
    pub(crate) fn set_scene_focus(&mut self, depth: f32) {
        if let Some(camera) = self.scene.as_mut().and_then(SceneGraph::camera_mut) {
            camera.optics.focus = depth;
        }
    }

    pub(crate) fn update_locked_camera_pose(&mut self, view: &Camera) {
        if let Some(graph) = &mut self.scene {
            graph.update_locked_camera_pose(view);
        }
    }

    pub(crate) fn apply_scene_graph(&mut self, app: &mut App) {
        self.sync_scene_field();
        if let Some(graph) = &self.scene {
            graph.apply(app, &mut self.scene_assets);
        }
    }

    pub(in crate::graph_workspace) fn scene_nodes(
        &mut self,
        ui: &mut Ui,
        app: &mut App,
        area: &mengervibes::math_graph::Area,
    ) {
        let rect = ui.available_rect_before_wrap();
        let separator_width = 18.0;
        let toolbar_gap = 8.0;
        let gap = separator_width + toolbar_gap;
        if rect.width() < gap + 24.0 {
            return;
        }
        let max_width = (rect.width() - gap - 52.0).clamp(0.0, 320.0);
        let min_width = max_width.min(90.0);
        let hidden = self.scene_view.library_hidden;
        let width = if hidden {
            0.0
        } else {
            self.scene_view
                .library_width
                .unwrap_or_else(|| (rect.width() * 0.27).clamp(100.0, 190.0))
                .clamp(min_width, max_width)
        };
        let Some(mut graph) = self.scene.take() else {
            return;
        };
        let palette_rect = Rect::from_min_max(rect.min, pos2(rect.left() + width, rect.bottom()));
        let canvas_rect =
            Rect::from_min_max(pos2(palette_rect.right() + gap, rect.top()), rect.max);
        let toggle = Rect::from_min_size(palette_rect.right_top(), vec2(separator_width, 20.0));
        if ui
            .put(
                toggle,
                egui::Button::new(if hidden { ">" } else { "<" }).small(),
            )
            .on_hover_text(if hidden { "Show Nodes" } else { "Hide Nodes" })
            .clicked()
        {
            self.scene_view.library_hidden = !hidden;
            ui.ctx().request_repaint();
        }
        if !hidden && rect.height() > 20.0 {
            let grip =
                Rect::from_min_max(toggle.left_bottom(), pos2(toggle.right(), rect.bottom()));
            let resize = ui
                .interact(grip, ui.id().with("scene_library_resize"), Sense::drag())
                .on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
            let color = if resize.hovered() || resize.dragged() {
                Color32::GRAY
            } else {
                Color32::from_gray(55)
            };
            ui.painter()
                .vline(grip.center().x, grip.y_range(), Stroke::new(1.0_f32, color));
            if resize.dragged() {
                self.scene_view.library_width =
                    Some((width + resize.drag_delta().x).clamp(min_width, max_width));
                ui.ctx().request_repaint();
            }
        }
        let mut palette = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("scene_palette")
                .max_rect(palette_rect),
        );
        palette.set_clip_rect(palette_rect);
        let current = self.active_tree;
        let added = if width > 0.0 {
            egui::ScrollArea::vertical()
                .show(&mut palette, |ui| graph.palette(ui, current))
                .inner
        } else {
            None
        };
        let mut canvas = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("scene_graph")
                .max_rect(canvas_rect),
        );
        canvas.set_clip_rect(canvas_rect);
        canvas.horizontal_wrapped(|ui| {
            if ui
                .button(if app.scene_frame.view_camera {
                    "Free view"
                } else {
                    "View camera"
                })
                .clicked()
            {
                app.toggle_camera_view();
            }
            if ui.button("Edit Field").clicked() {
                let selected_field = match self.scene_view.selected {
                    Some(Selected::Node(id)) => match graph.node(id).map(|node| &node.value) {
                        Some(Value::Field(field)) => *field,
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(tree) = selected_field
                    .or_else(|| graph.field())
                    .or_else(|| graph.default_field())
                {
                    self.active_tree = Some(tree);
                }
                ui.data_mut(|data| data.insert_temp(egui::Id::new((area.id, "field_nodes")), true));
            }
            if ui.button("Reset view").clicked() {
                self.scene_view.offset = Vec2::ZERO;
                self.scene_view.zoom = None;
            }
        });
        let bounds = canvas
            .available_rect_before_wrap()
            .intersect(canvas.clip_rect());
        self.canvas_rects.push((area.id, bounds));
        if self.pending_pan.is_some_and(|(owner, _)| owner == area.id)
            && let Some((_, delta)) = self.pending_pan.take()
        {
            self.scene_view.offset += delta;
        }
        let wire_allowed = self
            .scene_view
            .wire_area
            .is_none_or(|owner| owner == area.id);
        let placed = graph.canvas(
            &mut canvas,
            &mut self.scene_view,
            app.window.is_some(),
            wire_allowed,
        );
        if wire_allowed {
            self.scene_view.wire_area = self.scene_view.wire.map(|_| area.id);
        }
        let placement = placed.or_else(|| {
            added.map(|(name, value)| {
                (
                    name,
                    value,
                    pos2(20.0, 40.0 + graph.nodes.len().min(9) as f32 * 23.0),
                )
            })
        });
        if let Some((name, add, position)) = placement {
            let value = match add {
                Add::Value(value) => Some(value),
                Add::Fractal(fractal) => {
                    let trees =
                        crate::graph_workspace::canvas::FractalTemplate::legacy_definition(fractal, app, None);
                    let root = trees[0].id;
                    self.apply(trees.into_iter().flat_map(crate::graph_workspace::canvas::study_tree_edits))
                        .then_some(Value::Field(Some(root)))
                }
            };
            if let Some(value) = value {
                graph.add(name, value, position, &mut self.scene_view);
            }
        }
        self.scene = Some(graph);
    }

    pub(in crate::graph_workspace) fn scene_properties(&mut self, ui: &mut Ui, app: &mut App) {
        let Some(mut graph) = self.scene.take() else {
            return;
        };
        let path_traced = match graph.value(Slot::Render) {
            Some(Value::Render(render)) => render.path_traced,
            _ => app.lighting.path_traced,
        };
        if let Some(Selected::Node(id)) = self.scene_view.selected {
            if let Some(index) = graph.nodes.iter().position(|node| node.id == id) {
                ui.text_edit_singleline(&mut graph.nodes[index].name);
                let mut value = graph.nodes[index].value.clone();
                self.scene_value(ui, app, &mut value, path_traced);
                graph.nodes[index].value = value;
                ui.separator();
            }
            if ui.button("Scene Output").clicked() {
                self.scene_view.selected = Some(Selected::Output);
            }
        } else {
            ui.heading("Scene Output");
            let mut expose = None;
            for slot in Slot::ALL {
                let connected = graph
                    .links
                    .get(&slot)
                    .and_then(|id| graph.node(*id))
                    .map(|node| (node.id, node.name.clone()));
                let title = connected.as_ref().map_or_else(
                    || format!("{} · Default", slot.label()),
                    |(_, name)| format!("{} · {name}", slot.label()),
                );
                ui.push_id(slot, |ui| {
                    egui::CollapsingHeader::new(title)
                        .default_open(slot == Slot::Field)
                        .show(ui, |ui| {
                            if let Some((id, _)) = connected {
                                if ui.button("Edit connected node").clicked() {
                                    self.scene_view.selected = Some(Selected::Node(id));
                                }
                                if ui.button("Disconnect").clicked() {
                                    graph.disconnect(Pin::Scene(slot));
                                }
                            } else if let Some(value) = graph.defaults.get_mut(&slot) {
                                self.scene_value(ui, app, value, path_traced);
                                if ui.button("Expose as node").clicked() {
                                    expose = Some((slot, value.clone()));
                                }
                            }
                        });
                });
            }
            if let Some((slot, value)) = expose {
                let position = pos2(
                    graph.output[0] - 240.0,
                    graph.output[1] + slot as u8 as f32 * 51.0,
                );
                graph.add(slot.label(), value, position, &mut self.scene_view);
                graph.links.insert(slot, graph.nodes.last().unwrap().id);
            }
        }
        egui::CollapsingHeader::new("Viewport").show(ui, |ui| {
            if let Some(view) = app.viewport_settings_ui(ui) {
                graph.update_locked_camera_pose(&view);
            }
        });
        self.scene = Some(graph);
    }

    fn scene_value(&mut self, ui: &mut Ui, app: &mut App, value: &mut Value, path_traced: bool) {
        match value {
            Value::Field(field) => {
                let selected = field.and_then(|id| self.project().trees().get(&id));
                egui::ComboBox::from_label("Fractal tree")
                    .selected_text(selected.map_or("Choose field", |tree| tree.name.as_str())).show_ui(ui, |ui| {
                        for tree in self.project().trees().values().filter(|tree| {
                            matches!(tree.contract, OutputContract::DistanceField { guarantee, .. }
                                if guarantee != mengervibes::math_graph::DistanceGuarantee::Unverified)
                        }) {
                            ui.selectable_value(field, Some(tree.id), &tree.name);
                        }
                    });
            }
            Value::Camera(camera) => {
                ui.horizontal_wrapped(|ui| {
                    let viewport_camera = if app.scene_frame.view_camera {
                        app.scene_frame.camera.as_ref()
                    } else {
                        None
                    };
                    let (view, ortho) = viewport_camera
                        .map_or((&app.camera, None), |node| (&node.camera, node.ortho_scale));
                    if ui.button("Align camera to view").clicked() {
                        camera.camera = view.clone();
                        camera.camera.velocity = [0.0; 3];
                    }
                    let angular_distance =
                        |a: f32, b: f32| (a - b).sin().abs() + (1.0 - (a - b).cos()).abs();
                    if camera
                        .camera
                        .position
                        .iter()
                        .zip(view.position)
                        .any(|(a, b)| (*a - b).abs() > 0.00001)
                        || angular_distance(camera.camera.yaw, view.yaw) > 0.00001
                        || angular_distance(camera.camera.pitch, view.pitch) > 0.00001
                        || angular_distance(camera.camera.view_roll(), view.view_roll()) > 0.00001
                        || camera.ortho_scale != ortho
                    {
                        ui.weak("Camera differs from viewport");
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    let mut matte = camera.passepartout.unwrap_or(app.show_frame);
                    if ui.checkbox(&mut matte, "Passepartout").changed() {
                        camera.passepartout = Some(matte);
                    }
                    if ui
                        .selectable_label(camera.render_region, "Render Region")
                        .on_hover_text("Limit viewport rendering to the Film frame")
                        .clicked()
                    {
                        camera.render_region = !camera.render_region;
                    }
                });
                ui.checkbox(&mut camera.lock_camera_to_view, "Lock Camera to View")
                    .on_hover_text("Move the active camera while looking through it.");
                if ui
                    .button(if app.scene_frame.view_camera {
                        "Free view"
                    } else {
                        "View active camera"
                    })
                    .clicked()
                {
                    app.toggle_camera_view();
                }
                ui.horizontal_wrapped(|ui| {
                    ui.label("Position");
                    for coordinate in &mut camera.camera.position {
                        crate::numeric_wheel::drag(ui, coordinate, -1000.0..=1000.0, 0.1, |drag| {
                            drag.speed(0.1)
                        });
                    }
                });
                for (label, angle) in [
                    ("Yaw", &mut camera.camera.yaw),
                    ("Pitch", &mut camera.camera.pitch),
                    ("Roll", &mut camera.camera.roll),
                ] {
                    let mut degrees = angle.to_degrees();
                    if crate::precision_slider(ui, &mut degrees, -180.0..=180.0, label, false, true)
                        .changed()
                    {
                        *angle = degrees.to_radians();
                    }
                }
                if let Some(scale) = &mut camera.ortho_scale {
                    crate::precision_slider(
                        ui,
                        scale,
                        0.001..=100.0,
                        "Orthographic height",
                        true,
                        false,
                    );
                } else {
                    let previous = std::mem::replace(&mut app.effects, camera.optics.clone());
                    app.lens_ui(ui);
                    camera.optics = std::mem::replace(&mut app.effects, previous);
                }
            }
            Value::Environment(env) => {
                ui.add_enabled_ui(env.texture.is_none() && !env.embedded, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Color");
                        crate::color_edit_button(ui, &mut env.color);
                    });
                    egui::ComboBox::from_label("Environment")
                        .selected_text(
                            crate::ENVIRONMENT_NAMES[env.studio.min(crate::HDRI_ENVIRONMENT - 1)],
                        )
                        .show_ui(ui, |ui| {
                            for (index, name) in crate::ENVIRONMENT_NAMES[..crate::HDRI_ENVIRONMENT]
                                .iter()
                                .enumerate()
                            {
                                ui.selectable_value(&mut env.studio, index, *name);
                            }
                        });
                });
                if env.texture.is_some() {
                    ui.label("Color from Environment Texture");
                }
                if env.embedded && env.texture.is_none() {
                    ui.label("Embedded HDRI");
                }
                let mut strength = env.strength * env.exposure.clamp(-16.0, 16.0).exp2();
                let max_strength = 10.0_f32.max(strength);
                if crate::precision_slider(
                    ui,
                    &mut strength,
                    0.0..=max_strength,
                    "Strength",
                    false,
                    false,
                )
                .changed()
                {
                    env.strength = strength;
                    env.exposure = 0.0;
                }
                crate::precision_slider(
                    ui,
                    &mut env.rotation,
                    -180.0..=180.0,
                    "Rotation",
                    false,
                    true,
                );
                if !env.background_socket {
                    crate::precision_slider(ui, &mut env.saturation, 0.0..=1.0, "Saturation", false, false)
                        .on_hover_text("Colour of the light the environment casts: 0 grey, 1 its own colours. The visible background keeps its colours.");
                }
            }
            Value::Texture(texture) => {
                let id = ui.id().with("texture_path");
                let mut draft = ui
                    .data(|data| data.get_temp::<String>(id))
                    .unwrap_or_else(|| texture.path.to_string_lossy().into_owned());
                if ui
                    .add(egui::TextEdit::singleline(&mut draft).desired_width(f32::INFINITY))
                    .changed()
                {
                    ui.data_mut(|data| data.insert_temp(id, draft.clone()));
                }
                let current = texture.path.clone();
                let load = ui
                    .horizontal_wrapped(|ui| {
                        let mut load = ui.button("Load").clicked();
                        if ui.button("Browse…").clicked() {
                            app.file_browser = Some(crate::file_browser::FileBrowser::open(
                                crate::graph_workspace::FileTask::Hdri(id), crate::file_browser::Mode::Open, "Open HDRI panorama",
                                hdri::HDRI_FILES, Some(current.as_path()).filter(|path| !path.as_os_str().is_empty()),
                            ));
                        }
                        // A panorama chosen in the dialog (on an earlier frame) loads like Load.
                        if let Some(path) = ui.data_mut(|data| data.remove_temp::<PathBuf>(id.with("picked"))) {
                            draft = path.to_string_lossy().into_owned();
                            load = true;
                        }
                        load
                    })
                    .inner;
                if load {
                    let path = PathBuf::from(draft.trim().trim_matches('"'));
                    texture.path = if path.as_os_str().is_empty() {
                        path
                    } else {
                        std::path::absolute(&path).unwrap_or(path)
                    };
                    self.scene_assets.assets.remove(&texture.path);
                    self.scene_assets.texture(&texture.path);
                    ui.data_mut(|data| data.remove::<String>(id));
                }
                if let Some(Err(error)) = self.scene_assets.assets.get(&texture.path) {
                    ui.label(error);
                }
                ui.small("Linked Radiance HDR · Linear RGB");
                crate::precision_slider(
                    ui,
                    &mut texture.rotation,
                    -180.0..=180.0,
                    "Rotation",
                    false,
                    true,
                );
            }
            Value::Material(material) => {
                material.apply(app);
                app.material_ui(ui);
                *material = Material::capture(app);
            }
            Value::Lighting(light) => {
                light.apply(app);
                app.lighting_ui(ui, path_traced);
                *light = Light::capture(app);
            }
            Value::Film(film) => {
                let mut exposure = film.exposure.unwrap_or(app.exposure);
                if crate::precision_slider(
                    ui,
                    &mut exposure,
                    -8.0..=8.0,
                    "Exposure (EV)",
                    false,
                    false,
                )
                .changed()
                {
                    film.exposure = Some(exposure);
                }
                for (name, value) in ["Width", "Height"].into_iter().zip(&mut film.size) {
                    ui.horizontal(|ui| {
                        ui.label(name);
                        crate::numeric_wheel::drag(ui, value, 64..=8192, 4.0, |drag| {
                            drag.suffix(" px")
                        });
                    });
                }
                if ui.button("Swap width and height").clicked() {
                    film.size.swap(0, 1);
                }
                ui.checkbox(&mut film.transparent, "Transparent background");
                ui.collapsing("Crop", |ui| {
                    for (label, value) in ["Left", "Bottom", "Right", "Top"]
                        .into_iter()
                        .zip(&mut film.crop)
                    {
                        crate::precision_slider(ui, value, 0.0..=1.0, label, false, false);
                    }
                    if ui.button("Reset crop").clicked() {
                        film.crop = [0.0, 0.0, 1.0, 1.0];
                    }
                });
            }
            Value::Render(render) => {
                render.apply(app);
                app.render_device_ui(ui, self.project().render_tree().is_some());
                app.render_settings_body(ui);
                app.surface_ui(ui);
                *render = Render::capture(app);
            }
            Value::Color {
                contrast,
                reinhard,
                grade,
                ..
            } => {
                crate::precision_slider(ui, contrast, 0.25..=2.0, "Contrast", false, false);
                let mut controls = grade
                    .clone()
                    .unwrap_or_else(|| crate::color_management::Grade::from_legacy(*reinhard));
                let before = controls.clone();
                controls.ui(ui, &mut app.picking_white_balance);
                if controls != before {
                    *grade = Some(controls);
                }
                ui.label("Output · sRGB (PNG)");
            }
            Value::Precision(precision) => {
                for (value, label) in [
                    (Precision::Auto, "Auto"),
                    (Precision::Fp32, "FP32"),
                    (Precision::Fp64, "FP64 (CPU export)"),
                ] {
                    ui.radio_value(precision, value, label);
                }
                ui.small("Viewport uses GPU FP32.");
            }
            Value::Effects => {
                ui.label("Empty · HDR linear before color management");
            }
        }
    }

    pub(in crate::graph_workspace) fn sync_scene_field(&mut self) {
        let Some(graph) = &self.scene else { return };
        let renderable = |id: &Id| {
            self.project().trees().get(id).is_some_and(|tree| {
                matches!(tree.contract, OutputContract::DistanceField { guarantee, .. }
                if guarantee != mengervibes::math_graph::DistanceGuarantee::Unverified)
            })
        };
        let field = graph
            .field()
            .filter(renderable)
            .or_else(|| graph.default_field().filter(renderable));
        if field != self.project().render_tree() {
            self.apply([Edit::SelectRenderTree(field)]);
        }
    }
}
