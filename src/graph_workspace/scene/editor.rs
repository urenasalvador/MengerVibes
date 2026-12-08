// SPDX-License-Identifier: GPL-3.0-only

use super::*;

impl SceneGraph {
    pub(super) fn add(&mut self, name: &str, value: Value, position: Pos2, view: &mut SceneView) {
        let id = Id::new_v4();
        self.nodes.push(Node {
            id,
            name: name.into(),
            value,
            position: [position.x, position.y],
        });
        view.selected = Some(Selected::Node(id));
    }

    pub(super) fn output_color(node: &Node, links: &BTreeMap<Slot, Id>) -> Color32 {
        match &node.value {
            Value::Field(_) => Slot::Field.socket_color(),
            Value::Camera(_) => Slot::Camera.socket_color(),
            Value::Environment(environment) => {
                let is_background = links.get(&Slot::Background) == Some(&node.id);
                let lights_scene = links.get(&Slot::Environment) == Some(&node.id);
                let socket = match (is_background, lights_scene) {
                    (true, false) => Slot::Background,
                    (false, true) => Slot::Environment,
                    _ if environment.background_socket || node.name == Slot::Background.label() => {
                        Slot::Background
                    }
                    _ => Slot::Environment,
                };
                socket.socket_color()
            }
            Value::Material(_) => Slot::Material.socket_color(),
            Value::Lighting(_) => Slot::Lighting.socket_color(),
            Value::Film(_) => Slot::Film.socket_color(),
            Value::Render(_) => Slot::Render.socket_color(),
            Value::Color { .. } => Slot::Color.socket_color(),
            Value::Precision(_) => Slot::Precision.socket_color(),
            Value::Texture(_) => Pin::TEXTURE_COLOR,
            Value::Effects => Pin::EFFECTS_COLOR,
        }
    }

    pub(super) fn connect(&mut self, source: Id, target: Pin) {
        let Some(value) = self.node(source).map(|node| &node.value) else {
            return;
        };
        if !target.accepts(value) {
            return;
        }
        match target {
            Pin::Scene(slot) => {
                self.links.insert(slot, source);
            }
            Pin::Texture(target) => {
                if let Some(Node {
                    value: Value::Environment(env),
                    ..
                }) = self.nodes.iter_mut().find(|node| node.id == target)
                {
                    env.texture = Some(source);
                }
            }
            Pin::Effects(target) => {
                if let Some(Node {
                    value: Value::Film(film),
                    ..
                }) = self.nodes.iter_mut().find(|node| node.id == target)
                {
                    film.effects = Some(source);
                }
            }
        }
    }

    pub(super) fn source(&self, target: Pin) -> Option<Id> {
        match target {
            Pin::Scene(slot) => self.links.get(&slot).copied(),
            Pin::Texture(id) | Pin::Effects(id) => match &self.node(id)?.value {
                Value::Environment(env) => env.texture,
                Value::Film(film) => film.effects,
                _ => None,
            },
        }
    }

    pub(super) fn disconnect(&mut self, target: Pin) {
        match target {
            Pin::Scene(slot) => {
                self.links.remove(&slot);
            }
            Pin::Texture(target) => {
                if let Some(Node {
                    value: Value::Environment(env),
                    ..
                }) = self.nodes.iter_mut().find(|node| node.id == target)
                {
                    env.texture = None;
                }
            }
            Pin::Effects(target) => {
                if let Some(Node {
                    value: Value::Film(film),
                    ..
                }) = self.nodes.iter_mut().find(|node| node.id == target)
                {
                    film.effects = None;
                }
            }
        }
    }

    pub(super) fn delete(&mut self, id: Id) {
        self.nodes.retain(|node| node.id != id);
        self.links.retain(|_, source| *source != id);
        for node in &mut self.nodes {
            if let Value::Environment(env) = &mut node.value
                && env.texture == Some(id)
            {
                env.texture = None;
            }
            if let Value::Film(film) = &mut node.value
                && film.effects == Some(id)
            {
                film.effects = None;
            }
        }
    }

    pub(super) fn palette(&self, ui: &mut Ui, current: Option<Id>) -> Option<(&'static str, Add)> {
        let mut added = None;
        let mut entry = |ui: &mut Ui, name, add: Add| {
            let response = ui.add(egui::Button::new(name).sense(Sense::click_and_drag()));
            if response.drag_started() {
                response.dnd_set_drag_payload((name, add.clone()));
            }
            if response.clicked() {
                added = Some((name, add));
            }
        };
        let default = |slot| self.defaults.get(&slot).unwrap().clone();
        egui::CollapsingHeader::new("Fractals")
            .default_open(true)
            .show(ui, |ui| {
                for fractal in crate::Fractal::ALL {
                    entry(ui, fractal.name(), Add::Fractal(fractal));
                }
                entry(ui, "Existing Field", Add::Value(Value::Field(current)));
            });
        egui::CollapsingHeader::new("Cameras")
            .default_open(true)
            .show(ui, |ui| {
                let camera = default(Slot::Camera);
                entry(ui, "Perspective", Add::Value(camera.clone()));
                if let Value::Camera(mut camera) = camera {
                    camera.ortho_scale = Some(4.0);
                    camera.optics.dof_enabled = false;
                    entry(ui, "Orthographic", Add::Value(Value::Camera(camera)));
                }
            });
        egui::CollapsingHeader::new("Environment")
            .default_open(true)
            .show(ui, |ui| {
                entry(
                    ui,
                    "Environment Texture",
                    Add::Value(Value::Texture(Texture {
                        path: PathBuf::new(),
                        rotation: 0.0,
                    })),
                );
                entry(ui, "Background", Add::Value(default(Slot::Background)));
                entry(
                    ui,
                    "Environment Lighting",
                    Add::Value(default(Slot::Environment)),
                );
            });
        egui::CollapsingHeader::new("Render")
            .default_open(true)
            .show(ui, |ui| {
                for slot in [
                    Slot::Film,
                    Slot::Material,
                    Slot::Lighting,
                    Slot::Render,
                    Slot::Color,
                    Slot::Precision,
                ] {
                    entry(ui, slot.label(), Add::Value(default(slot)));
                }
                entry(ui, "Post Effects", Add::Value(Value::Effects));
            });
        added
    }

    pub(super) fn canvas(
        &mut self,
        ui: &mut Ui,
        view: &mut SceneView,
        native_pan: bool,
        wire_allowed: bool,
    ) -> Option<(&'static str, Add, Pos2)> {
        let bounds = ui.available_rect_before_wrap();
        if !bounds.is_positive() {
            return None;
        }
        let canvas = ui.interact(bounds, ui.id().with("scene_canvas"), Sense::hover());
        let pointer = ui.input(|input| input.pointer.interact_pos());
        let mut zoom = view.zoom.unwrap_or_else(|| {
            (bounds.width() / (self.output[0] + 214.0).max(234.0))
                .min(bounds.height() / (self.output[1] + 305.0).max(300.0))
                .clamp(0.3, 1.0)
        });
        if canvas.hovered() {
            let (delta, pan, scroll) = ui.input(|input| {
                (
                    input.pointer.delta(),
                    input.pointer.middle_down(),
                    input.raw_scroll_delta.y,
                )
            });
            if pan && !native_pan {
                view.offset += delta;
            }
            if scroll != 0.0
                && let Some(point) = pointer
            {
                let anchor = point - bounds.min;
                let next = (zoom * (scroll * 0.002).exp()).clamp(0.3, 2.0);
                view.offset = anchor - (anchor - view.offset) * (next / zoom);
                zoom = next;
                view.zoom = Some(next);
            }
        }
        let origin = bounds.min + view.offset;
        if let Some(payload) = canvas.dnd_release_payload::<(&'static str, Add)>()
            && let Some(pointer) = pointer
        {
            let (name, item) = (*payload).clone();
            let local = (pointer - origin) / zoom;
            return Some((name, item, pos2(local.x, local.y)));
        }
        let at = |position: [f32; 2]| origin + vec2(position[0], position[1]) * zoom;
        let painter = ui.painter().with_clip_rect(bounds);
        painter.rect_filled(bounds, 0.0, Color32::from_rgb(18, 23, 28));
        let output = at(self.output);
        let scene_pin = |index: usize| output + vec2(0.0, 42.0 + index as f32 * 22.0) * zoom;
        let in_pin = |node: &Node| at(node.position) + vec2(0.0, 46.0) * zoom;
        let out_pin = |node: &Node| at(node.position) + vec2(170.0, 26.0) * zoom;
        let targets: Vec<_> = Slot::ALL
            .into_iter()
            .enumerate()
            .map(|(i, slot)| (scene_pin(i), Pin::Scene(slot)))
            .chain(self.nodes.iter().filter_map(|node| {
                let pin = match node.value {
                    Value::Environment(_) => Pin::Texture(node.id),
                    Value::Film(_) => Pin::Effects(node.id),
                    _ => return None,
                };
                Some((in_pin(node), pin))
            }))
            .collect();
        let hovered_target = pointer
            .filter(|point| bounds.contains(*point))
            .and_then(|point| {
                let hit_radius = (11.0 * zoom).max(9.0);
                targets
                    .iter()
                    .map(|(position, target)| (position.distance_sq(point), *target))
                    .filter(|(distance, _)| *distance < hit_radius * hit_radius)
                    .min_by(|(a, _), (b, _)| a.total_cmp(b))
                    .map(|(_, target)| target)
            });
        let wire = |from: Pos2, to: Pos2, color| {
            let bend = (to.x - from.x).abs() * 0.45 + 16.0;
            painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
                [from, from + vec2(bend, 0.0), to - vec2(bend, 0.0), to],
                false,
                Color32::TRANSPARENT,
                Stroke::new(1.7_f32, color),
            ));
        };
        for (point, target) in &targets {
            let source = self.source(*target);
            if let Some(node) = source.and_then(|id| self.node(id)) {
                wire(out_pin(node), *point, target.color());
            }
        }
        if wire_allowed
            && let Some(node) = view.wire.and_then(|id| self.node(id))
            && let Some(pointer) = pointer
        {
            let color = hovered_target
                .filter(|target| target.accepts(&node.value))
                .map_or_else(|| Self::output_color(node, &self.links), Pin::color);
            wire(out_pin(node), pointer, color);
        }
        let header = |point, id, name: &str, selected, width: f32, height: f32| {
            let bounds = Rect::from_min_size(point, vec2(width, height) * zoom);
            painter.rect_filled(bounds, 5.0 * zoom, Color32::from_rgb(32, 42, 52));
            let title = Rect::from_min_size(point, vec2(width, 27.0) * zoom);
            painter.rect_filled(
                title,
                4.0 * zoom,
                if selected {
                    Color32::from_rgb(52, 80, 108)
                } else {
                    Color32::from_rgb(45, 57, 69)
                },
            );
            painter.text(
                point + vec2(9.0, 13.0) * zoom,
                egui::Align2::LEFT_CENTER,
                name,
                egui::FontId::proportional((13.0 * zoom).max(8.0)),
                Color32::WHITE,
            );
            ui.interact(title.intersect(canvas.rect), id, Sense::click_and_drag())
        };
        let root = header(
            output,
            ui.id().with("scene_output"),
            "Scene Output",
            view.selected.unwrap_or(Selected::Output) == Selected::Output,
            200.0,
            55.0 + Slot::ALL.len() as f32 * 22.0,
        );
        if root.clicked() {
            view.selected = Some(Selected::Output);
        }
        if root.dragged() {
            view.dragging_node = true;
            let delta = ui.input(|input| input.pointer.delta()) / zoom;
            self.output[0] += delta.x;
            self.output[1] += delta.y;
        }
        for (index, slot) in Slot::ALL.into_iter().enumerate() {
            let point = scene_pin(index);
            let caption = if self.links.contains_key(&slot) {
                slot.label().to_string()
            } else {
                format!("{} · Default", slot.label())
            };
            painter.text(
                point + vec2(10.0, 0.0) * zoom,
                egui::Align2::LEFT_CENTER,
                caption,
                egui::FontId::proportional((11.0 * zoom).max(7.0)),
                Color32::LIGHT_GRAY,
            );
        }
        for node in &mut self.nodes {
            let point = at(node.position);
            let response = header(
                point,
                ui.id().with(node.id),
                &node.name,
                view.selected == Some(Selected::Node(node.id)),
                170.0,
                63.0,
            );
            if response.clicked() {
                view.selected = Some(Selected::Node(node.id));
                response.request_focus();
            }
            if response.dragged() {
                view.dragging_node = true;
                let delta = ui.input(|input| input.pointer.delta()) / zoom;
                node.position[0] += delta.x;
                node.position[1] += delta.y;
            }
            let pin = out_pin(node);
            painter.circle_filled(pin, 5.0 * zoom, Self::output_color(node, &self.links));
            let socket = ui.interact(
                Rect::from_center_size(pin, Vec2::splat((16.0 * zoom).max(9.0))).intersect(bounds),
                ui.id().with((node.id, "out")),
                Sense::click_and_drag(),
            );
            if wire_allowed && socket.drag_started() {
                view.wire = Some(node.id);
            }
            let caption = match node.value {
                Value::Environment(_) => Some("Color"),
                Value::Film(_) => Some("Post Effects"),
                _ => None,
            };
            if let Some(caption) = caption {
                painter.text(
                    in_pin(node) + vec2(10.0, 0.0) * zoom,
                    egui::Align2::LEFT_CENTER,
                    caption,
                    egui::FontId::proportional((11.0 * zoom).max(7.0)),
                    Color32::LIGHT_GRAY,
                );
            }
        }
        for (i, (point, target)) in targets.iter().enumerate() {
            let color = target.color();
            painter.circle_filled(*point, 5.0 * zoom, color);
            if wire_allowed
                && hovered_target == Some(*target)
                && view
                    .wire
                    .and_then(|source| self.node(source))
                    .is_some_and(|source| target.accepts(&source.value))
            {
                painter.circle_stroke(*point, 8.0 * zoom, Stroke::new(1.5_f32, color));
            }
            let pin = ui
                .interact(
                    Rect::from_center_size(*point, Vec2::splat((17.0 * zoom).max(10.0)))
                        .intersect(bounds),
                    ui.id().with(("scene_pin", i)),
                    Sense::click_and_drag(),
                )
                .on_hover_text("Connect a compatible node. Right click to disconnect.");
            if pin.secondary_clicked() {
                self.disconnect(*target);
            }
            if wire_allowed
                && pin.drag_started()
                && let Some(source) = self.source(*target)
            {
                self.disconnect(*target);
                view.wire = Some(source);
            }
        }
        if wire_allowed
            && ui.input(|input| !input.pointer.primary_down())
            && let Some(source) = view.wire.take()
            && let Some(target) = hovered_target
        {
            self.connect(source, target);
        }
        let focus_id = ui.id().with("scene_keyboard");
        if ui.input(|input| input.pointer.any_pressed()) {
            ui.data_mut(|data| {
                data.insert_temp(focus_id, pointer.is_some_and(|p| bounds.contains(p)))
            });
        }
        let keyboard_here = ui
            .data(|data| data.get_temp::<bool>(focus_id))
            .unwrap_or(false)
            || pointer.is_some_and(|p| bounds.contains(p));
        if wire_allowed
            && keyboard_here
            && !crate::text_edit_is_focused(ui.ctx())
            && !ui.ctx().memory(|memory| memory.any_popup_open())
        {
            if ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
                view.wire = None;
            }
            if let Some(Selected::Node(id)) = view.selected
                && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Delete))
            {
                self.delete(id);
                view.selected = None;
            }
        }
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Pin {
    Scene(Slot),
    Texture(Id),
    Effects(Id),
}

impl Pin {
    pub(super) const TEXTURE_COLOR: Color32 = Color32::from_rgb(240, 161, 105);
    pub(super) const EFFECTS_COLOR: Color32 = Color32::from_rgb(183, 151, 231);

    pub(super) fn color(self) -> Color32 {
        match self {
            Self::Scene(slot) => slot.socket_color(),
            Self::Texture(_) => Self::TEXTURE_COLOR,
            Self::Effects(_) => Self::EFFECTS_COLOR,
        }
    }

    pub(super) fn accepts(self, source: &Value) -> bool {
        match self {
            Self::Scene(slot) => source.accepts(slot),
            Self::Texture(_) => matches!(source, Value::Texture(_)),
            Self::Effects(_) => matches!(source, Value::Effects),
        }
    }
}
