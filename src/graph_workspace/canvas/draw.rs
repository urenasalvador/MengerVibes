use super::*;

impl GraphWorkspace {
    pub(super) fn canvas(&mut self, area: Id, tree: &Arc<NodeTree>, view: &mut NodeView, ui: &mut Ui) {
        let rect = ui.available_rect_before_wrap();
        self.canvas_rects.push((area, rect.intersect(ui.clip_rect())));
        if self.pending_pan.is_some_and(|(owner, _)| owner == area)
            && let Some((_, delta)) = self.pending_pan.take()
        {
            view.offset[0] += delta.x;
            view.offset[1] += delta.y;
        }
        let hover = ui.interact(rect, ui.id().with("canvas"), egui::Sense::hover());
        let pointer = ui.input(|state| state.pointer.hover_pos());
        if ui.rect_contains_pointer(rect) {
            let (delta, pan) = ui.input(|state| (state.pointer.delta(), state.pointer.middle_down()));
            if pan && self.canvas_grab.is_none() {
                view.offset[0] += delta.x;
                view.offset[1] += delta.y;
            }
        }

        let zoom = view.zoom.clamp(0.25, 2.5);
        let origin = rect.min + vec2(view.offset[0], view.offset[1]);
        let screen = |xy: [f32; 2]| origin + vec2(xy[0], xy[1]) * zoom;
        if let Some(payload) = hover.dnd_release_payload::<LibraryNode>()
            && (payload.area, payload.tree) == (area, tree.id)
            && let Some(pointer) = pointer
        {
            let point = (pointer - origin) / zoom;
            self.place_library_item(tree.id, payload.item.clone(), [point.x, point.y], view);
            ui.ctx().request_repaint();
            return;
        }
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, 0.0, Color32::from_rgb(18, 23, 28));
        let cards = self.cards(tree);
        let mut sockets = HashMap::new();
        let mut socket_order = Vec::new();
        for card in &cards {
            for (i, &Socket { endpoint: end, .. }) in card.inputs.iter().enumerate() {
                sockets.insert(end, screen(card.position) + vec2(0.0, port_y(i)) * zoom);
                socket_order.push((end, true));
            }
            for (i, &Socket { endpoint: end, .. }) in card.outputs.iter().enumerate() {
                sockets.insert(end, screen(card.position) + vec2(157.0, port_y(i)) * zoom);
                socket_order.push((end, false));
            }
        }
        let on_canvas = |point| ui.clip_rect().intersect(rect).contains(point)
            && ui.ctx().layer_id_at(point).is_none_or(|layer| layer == ui.layer_id());
        let socket_at = |point| {
            let radius = (8.0 * zoom).max(7.0);
            socket_order.iter().rev().map(|&(end, input)| {
                (end, input, sockets[&end].distance_sq(point))
            })
            .filter(|(_, _, distance)| *distance <= radius * radius)
            .min_by(|a, b| a.2.total_cmp(&b.2))
            .map(|(end, input, _)| (end, input))
        };
        let (press, release, down) = ui.input(|input| {
            let mut press = None;
            let mut release = None;
            for event in &input.events {
                if matches!(event, egui::Event::PointerGone) {
                    press = None;
                    release = None;
                }
                if let egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, .. } = event {
                    if *pressed {
                        press = Some(*pos);
                    } else {
                        release = Some(*pos);
                    }
                }
            }
            (press, release, input.pointer.primary_down())
        });
        let hit_socket = pointer.filter(|&point| on_canvas(point)).and_then(socket_at);
        let interface_selection_id = ui.id().with((tree.id, "interface_selection"));
        let focus_id = ui.id().with("canvas_keyboard");
        if let Some(point) = press {
            let focused = on_canvas(point);
            ui.data_mut(|data| data.insert_temp(focus_id, focused));
        }
        let keyboard_here = ui.data(|data| data.get_temp::<bool>(focus_id)).unwrap_or(false)
            || pointer.is_some_and(on_canvas);
        if keyboard_here && !crate::text_edit_is_focused(ui.ctx())
            && self.tree_dialog.is_none() && self.workspace_dialog.is_none()
        {
            if ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::N)) {
                view.hidden_panels[1] = !view.hidden_panels[1];
                ui.ctx().request_repaint();
            }
            if !view.selection.is_empty()
                && ui.input_mut(|input| input.consume_key(egui::Modifiers::CTRL, egui::Key::G))
                && self.make_group(tree, view)
            {
                ui.ctx().request_repaint();
                return;
            }
            let parent = ui.input_mut(|input| input.consume_key(egui::Modifiers::CTRL, egui::Key::Tab));
            if parent || ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Tab)) {
                let group = (!parent).then(|| view.selection.last()).flatten().copied().filter(|id| {
                    tree.nodes.iter().any(|node| node.id == *id && subgroup(&node.kind).is_some())
                });
                let navigated = if let Some(group) = group {
                    view.group_path.push(group);
                    true
                } else {
                    view.group_path.pop().is_some()
                };
                if navigated {
                    view.selection.clear();
                    self.selected_node = None;
                    self.links.remove(&area);
                    ui.ctx().request_repaint();
                    return;
                }
            }
        }
        if let Some(point) = press.filter(|&point| on_canvas(point)) {
            if let Some((endpoint, input)) = socket_at(point) {
                let drag = if input {
                    tree.links.iter().find(|link| link.to == endpoint).map(|link| SocketDrag {
                        tree: tree.id, from: link.from, original_input: Some(endpoint),
                    })
                } else {
                    Some(SocketDrag { tree: tree.id, from: endpoint, original_input: None })
                };
                if let Some(drag) = drag {
                    self.links.insert(area, drag);
                }
            } else if let Some(card) = cards.iter().rev().find(|card| {
                    Rect::from_min_size(screen(card.position), vec2(157.0, card.height()) * zoom).contains(point)
                })
            {
                match card.target() {
                    CardTarget::Node(node) => {
                        if ui.input(|input| input.modifiers.shift) {
                            if view.selection.contains(&node) {
                                view.selection.retain(|&selected| selected != node);
                            } else {
                                view.selection.push(node);
                            }
                        } else {
                            view.selection = vec![node];
                        }
                        self.selected_node = view.selection.last().map(|&node| (tree.id, node));
                        ui.data_mut(|data| data.remove::<&'static str>(interface_selection_id));
                    }
                    CardTarget::Interface { output } => {
                        view.selection.clear();
                        self.selected_node = None;
                        let label = if output { OUTPUT_NODE } else { INPUT_NODE };
                        ui.data_mut(|data| data.insert_temp(interface_selection_id, label));
                    }
                }
                ui.ctx().request_repaint();
            } else {
                view.selection.clear();
                self.selected_node = None;
                ui.data_mut(|data| data.remove::<&'static str>(interface_selection_id));
            }
        }
        if let Some(node) = view.selection.first().copied()
            && ui.data(|data| data.get_temp::<bool>(focus_id)).unwrap_or(false)
            && self.tree_dialog.is_none() && self.workspace_dialog.is_none()
            && !crate::text_edit_is_focused(ui.ctx())
            && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Delete))
            && self.remove_node(tree, node)
        {
            view.selection.clear();
            ui.ctx().request_repaint();
            return;
        }
        if release.is_some() || !down || pointer.is_none() {
            let drag = self.links.remove(&area);
            if let Some(point) = release.filter(|&point| on_canvas(point))
                && let Some(drag) = drag.filter(|drag| drag.tree == tree.id)
            {
                self.drop_wire(drag, socket_at(point));
                ui.ctx().request_repaint();
            }
        }
        let active_wire = self.links.get(&area).copied().filter(|drag| drag.tree == tree.id);
        for edge in &tree.links {
            if active_wire.is_none_or(|drag| drag.original_input != Some(edge.to))
                && let (Some(a), Some(b)) = (sockets.get(&edge.from), sockets.get(&edge.to))
            {
                wire(&painter, *a, *b, Color32::from_rgb(79, 150, 184));
            }
        }
        if let Some(drag) = active_wire
            && let (Some(start), Some(point)) = (sockets.get(&drag.from), pointer)
        {
            wire(&painter, *start, point, Color32::from_rgb(180, 203, 126));
        }

        let mut disconnect = None;
        let interface_selection = view.selection.is_empty()
            .then(|| ui.data(|data| data.get_temp::<&'static str>(interface_selection_id)))
            .flatten();
        for card in &cards {
            let upper = screen(card.position);
            let target = card.target();
            let lock = target.lock();
            let locked = tree.node_locks.contains(&lock);
            let height = card.height();
            let bounds = Rect::from_min_size(upper, vec2(157.0, height) * zoom);
            let selected = match card.node {
                Some(id) => view.selection.contains(&id),
                None => interface_selection == Some(card.title.as_str()),
            };
            painter.rect_filled(
                bounds,
                5.0 * zoom,
                if selected {
                    Color32::from_rgb(50, 74, 99)
                } else {
                    Color32::from_rgb(33, 43, 54)
                },
            );
            let title_clip = Rect::from_min_max(upper, upper + vec2(132.0, 26.0) * zoom);
            let title = match (view.group_path.is_empty(), target) {
                (false, CardTarget::Interface { output: false }) => "Group Input",
                (false, CardTarget::Interface { output: true }) => "Group Output",
                _ => &card.title,
            };
            painter.with_clip_rect(title_clip.intersect(painter.clip_rect())).text(
                upper + vec2(9.0, 12.0) * zoom,
                egui::Align2::LEFT_CENTER,
                title,
                egui::FontId::proportional(14.0 * zoom),
                Color32::WHITE,
            );
            let drag_bounds = Rect::from_min_size(
                upper, vec2(157.0, height - card.footer_height()) * zoom,
            ).intersect(rect);
            let response = ui.interact(drag_bounds, ui.id().with((tree.id, target)), egui::Sense::click_and_drag());
            let lock_rect = Rect::from_center_size(
                upper + vec2(145.0, 12.0) * zoom, vec2(20.0, 22.0) * zoom,
            ).intersect(rect);
            let lock_button = ui.interact(lock_rect, ui.id().with((tree.id, target, "lock")), egui::Sense::click())
                .on_hover_text(if locked { "Unlock node settings" } else { "Lock node settings" });
            let icon_color = if locked || lock_button.hovered() { Color32::WHITE } else { Color32::from_gray(154) };
            draw_lock(&painter, upper + vec2(145.0, 12.0) * zoom, zoom, locked, icon_color);
            if lock_button.clicked() {
                let mut edited = (**self.project().trees().get(&tree.id).unwrap()).clone();
                if !edited.node_locks.remove(&lock) {
                    edited.node_locks.insert(lock);
                }
                if self.apply([Edit::PutTree(edited)]) {
                    ui.ctx().request_repaint();
                }
            }
            if response.double_clicked()
                && let Some(node) = card.node
                && tree.nodes.iter().any(|item| item.id == node && subgroup(&item.kind).is_some())
            {
                view.group_path.push(node);
                view.selection.clear();
                self.links.remove(&area);
            }
            if response.drag_started() && active_wire.is_none() {
                    self.node_drag = Some(NodeDrag {
                        area,
                        tree: tree.id,
                        target,
                        start: card.position,
                        position: card.position,
                        zoom,
                        continuous: false,
                    });
                }
                if let Some(drag) = &mut self.node_drag
                    && (drag.area, drag.tree, drag.target) == (area, tree.id, target)
                    && (response.dragged() || response.drag_stopped())
                {
                    let delta = if drag.continuous { Vec2::ZERO } else { ui.input(|input| input.pointer.delta()) / zoom };
                    drag.position[0] += delta.x;
                    drag.position[1] += delta.y;
                    if response.drag_stopped() {
                        let drag = self.node_drag.take().unwrap();
                        if drag.position != drag.start {
                            let position = drag.position;
                            let edit = match target {
                                CardTarget::Node(node) => Edit::SetNodePosition { tree: tree.id, node, position },
                                CardTarget::Interface { output } => Edit::SetInterfacePosition { tree: tree.id, output, position },
                            };
                            self.apply([edit]);
                        }
                    }
                    if delta != Vec2::ZERO {
                        ui.ctx().request_repaint();
                    }
                }
            for (is_input, list) in [(true, &card.inputs), (false, &card.outputs)] {
                for Socket { endpoint, name, shape } in list {
                    let point = sockets[endpoint];
                    let color = socket_color(shape);
                    let highlighted = active_wire.is_some_and(|drag| drag.from == *endpoint)
                        || active_wire.is_some() && hit_socket.is_some_and(|(hit, _)| hit == *endpoint);
                    painter.circle_filled(point, 4.5 * zoom, color);
                    if highlighted {
                        painter.circle_stroke(point, 6.0 * zoom, Stroke::new(1.0_f32, Color32::WHITE));
                    }
                    painter.text(
                        point + vec2(if is_input { 9.0 } else { -9.0 }, 0.0) * zoom,
                        if is_input {
                            egui::Align2::LEFT_CENTER
                        } else {
                            egui::Align2::RIGHT_CENTER
                        },
                        name,
                        egui::FontId::proportional(10.5 * zoom),
                        Color32::from_gray(220),
                    );
                    let response = ui.interact(
                        Rect::from_center_size(point, Vec2::splat((15.0 * zoom).max(8.0)))
                            .intersect(rect),
                        ui.id().with(*endpoint),
                        egui::Sense::click(),
                    );
                    if response.secondary_clicked() {
                        disconnect = Some(*endpoint);
                    }
                }
            }
            if card.inline || !card.open_inputs.is_empty() {
                let height = card.footer_height();
                let footer = Rect::from_min_size(
                    upper + vec2(8.0, card.height() - height - 3.0) * zoom,
                    vec2(141.0, height) * zoom,
                );
                if footer.intersects(rect) {
                    let mut controls = ui.new_child(egui::UiBuilder::new().id_salt((tree.id, target, "value")).max_rect(footer));
                    controls.set_clip_rect(rect.intersect(footer));
                    controls.spacing_mut().interact_size.y = (19.0 * zoom).max(10.0);
                    controls.spacing_mut().item_spacing.y = 3.0 * zoom;
                    controls.style_mut().override_font_id = Some(egui::FontId::proportional((12.0 * zoom).max(8.0)));
                    if locked || lock_button.clicked() {
                        controls.disable();
                    }
                    let node = card.node.unwrap();
                    if card.inline {
                        self.inline_value(&mut controls, tree.id, node);
                    }
                    for (port, name, shape) in &card.open_inputs {
                        controls.push_id(port, |ui| self.inline_input(ui, tree.id, node, *port, name, shape));
                    }
                }
            }
        }
        if let Some(endpoint) = disconnect {
            let mut edited = (**self.project().trees().get(&tree.id).unwrap()).clone();
            edited.links.retain(|edge| edge.from != endpoint && edge.to != endpoint);
            self.apply([Edit::PutTree(edited)]);
        }
        let scroll = ui.input(|input| input.raw_scroll_delta.y);
        if scroll != 0.0 && ui.rect_contains_pointer(rect) && let Some(cursor) = pointer {
            view.zoom = (zoom * (scroll * 0.0017).exp()).clamp(0.25, 2.5);
            let anchor = cursor - rect.min;
            let adjusted = anchor - (anchor - vec2(view.offset[0], view.offset[1])) * (view.zoom / zoom);
            view.offset = [adjusted.x, adjusted.y];
            ui.ctx().request_repaint();
        }
    }

    fn drop_wire(&mut self, drag: SocketDrag, target: Option<(Endpoint, bool)>) {
        let connection = match target {
            Some((to, true)) => Some(Link { from: drag.from, to }),
            Some((from, false)) => {
                let Some(to) = drag.original_input else { return };
                Some(Link { from, to })
            }
            None if drag.original_input.is_some() => None,
            None => return,
        };
        let Some(current) = self.project().trees().get(&drag.tree) else { return };
        let mut edited = (**current).clone();
        if let Some(connection) = connection
            && edited.links.contains(&connection)
            && drag.original_input.is_none_or(|input| input == connection.to)
        {
            return;
        }
        edited.links.retain(|link| {
            Some(link.to) != drag.original_input && !connection.is_some_and(|new| new.to == link.to)
        });
        edited.links.extend(connection);
        self.apply([Edit::PutTree(edited)]);
    }

    pub(super) fn inline_input(&mut self, ui: &mut Ui, tree: Id, node: Id, port: Id, name: &str, shape: &PortShape) {
        let Some(current) = self.project().trees().get(&tree) else { return };
        let stored = current.input_values.get(&node).and_then(|values| values.get(&port));
        let definition = current.nodes.iter().find(|entry| entry.id == node)
            .and_then(|node| subgroup(&node.kind))
            .and_then(|id| self.project().trees().get(&id));
        let bounded_factor = if let Some(definition) = definition {
            is_mutation_factor(definition, Endpoint::Input { port })
        } else {
            is_mutation_factor(current, Endpoint::Node { node, port })
        };
        let fallback = definition.and_then(|tree| tree.input_defaults.get(&port));
        let draft_id = ui.id().with("input_value");
        if !ui.is_enabled() {
            ui.data_mut(|data| data.remove::<String>(draft_id));
        }
        let mut draft = ui.data(|data| data.get_temp::<String>(draft_id))
            .unwrap_or_else(|| stored.or(fallback).map_or_else(String::new, |value| {
                if bounded_factor { clamp_mutation_factor(value.clone()).to_string() } else { value.to_string() }
            }));
        let response = ui.horizontal(|ui| {
            ui.label(name);
            ui.add(egui::TextEdit::singleline(&mut draft).id(draft_id).hint_text("Set value")
                .desired_width(ui.available_width().max(16.0)))
        }).inner;
        if !ui.is_enabled() {
            return;
        }
        let wheel = crate::numeric_wheel::json_step(ui, &response, &mut draft, shape, Some(&serde_json::json!(0)));
        if response.changed() {
            ui.data_mut(|data| data.insert_temp(draft_id, draft.clone()));
        }
        if !(wheel || response.lost_focus() || response.has_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter))) {
            return;
        }
        let value = if draft.trim().is_empty() {
            None
        } else if let Ok(value) = serde_json::from_str(&draft) {
            Some(if bounded_factor { clamp_mutation_factor(value) } else { value })
        } else {
            self.status = format!("Enter a valid value for {name}.");
            return;
        };
        let value = value.filter(|value| Some(value) != fallback);
        if stored != value.as_ref() {
            let mut edited = (**current).clone();
            if let Some(value) = value {
                edited.input_values.entry(node).or_default().insert(port, value);
            } else if let Some(values) = edited.input_values.get_mut(&node) {
                values.remove(&port);
                if values.is_empty() {
                    edited.input_values.remove(&node);
                }
            }
            self.apply([Edit::PutTree(edited)]);
        }
        ui.data_mut(|data| data.remove::<String>(draft_id));
    }

    fn inline_value(&mut self, ui: &mut Ui, tree: Id, node: Id) {
        let Some(current) = self.project().trees().get(&tree) else { return };
        let Some(kind) = current.nodes.iter().find(|item| item.id == node).map(|node| &node.kind) else { return };
        let edit = match kind {
            NodeKind::Literal { value, output } => {
                let mut value = value.clone();
                edit_json(ui, "Value", &mut value, &output.shape).then_some(InlineValue::Literal(value))
            }
            NodeKind::Parameter { parameter, .. } => {
                let Some(parameter) = current.parameters.iter().find(|item| item.id == *parameter) else { return };
                let mut value = parameter.default.clone();
                edit_json(ui, "Parameter default", &mut value, &parameter.shape).then_some(InlineValue::Parameter(parameter.id, value))
            }
            NodeKind::Iterate { max_iterations, .. } => {
                let mut iterations = *max_iterations;
                crate::numeric_wheel::drag(ui, &mut iterations, 0..=u32::MAX, 1.0, |field| field.prefix("Max repeat "))
                    .changed().then_some(InlineValue::Iterations(iterations))
            }
            _ => None,
        };
        let Some(edit) = edit else { return };
        let mut tree = (**current).clone();
        let kind = &mut tree.nodes.iter_mut().find(|item| item.id == node).unwrap().kind;
        match (edit, kind) {
            (InlineValue::Literal(new), NodeKind::Literal { value, .. }) => *value = new,
            (InlineValue::Parameter(id, new), _) => {
                tree.parameters.iter_mut().find(|item| item.id == id).unwrap().default = new;
            }
            (InlineValue::Iterations(new), NodeKind::Iterate { max_iterations, .. }) => *max_iterations = new,
            _ => unreachable!(),
        }
        self.apply([Edit::PutTree(tree)]);
    }

    fn card_position(&self, tree: Id, target: CardTarget, default: [f32; 2]) -> [f32; 2] {
        self.node_drag.as_ref()
            .filter(|drag| (drag.tree, drag.target) == (tree, target))
            .map(|drag| drag.position)
            .or_else(|| match target {
                CardTarget::Node(node) => self.project().node_position(tree, node),
                CardTarget::Interface { output } => self.project().interface_position(tree, output),
            })
            .unwrap_or(default)
    }

    pub(super) fn cards(&self, tree: &NodeTree) -> Vec<Card> {
        let mut cards = vec![Card {
            node: None,
            position: self.card_position(tree.id, CardTarget::Interface { output: false }, [14.0, 38.0]),
            inline: false,
            open_inputs: vec![],
            title: INPUT_NODE.into(),
            inputs: vec![],
            outputs: tree
                .interface
                .inputs
                .iter()
                .map(|port| Socket::from_port(Endpoint::Input { port: port.id }, port))
                .collect(),
        }];
        for (index, node) in tree.nodes.iter().enumerate() {
            let (inputs, outputs) = match &node.kind {
                NodeKind::Operation { interface, .. } => (
                    interface.inputs.iter().collect(),
                    interface.outputs.iter().collect(),
                ),
                NodeKind::Literal { output, .. } | NodeKind::Parameter { output, .. } => {
                    (vec![], vec![output])
                }
                NodeKind::Group { tree } => self
                    .project()
                    .trees()
                    .get(tree)
                    .map(|tree| {
                        (
                            tree.interface.inputs.iter().collect(),
                            tree.interface.outputs.iter().collect(),
                        )
                    })
                    .unwrap_or_default(),
                NodeKind::Iterate { body, state, .. } => self
                    .project()
                    .trees()
                    .get(body)
                    .map(|tree| {
                        (
                            tree.interface.inputs.iter().collect(),
                            state
                                .iter()
                                .filter_map(|binding| {
                                    tree.interface
                                        .outputs
                                        .iter()
                                        .find(|port| port.id == binding.next)
                                })
                                .collect(),
                        )
                    })
                    .unwrap_or_default(),
            };
            let sockets = |ports: Vec<&Port>| -> Vec<Socket> {
                ports
                    .into_iter()
                    .map(|port| {
                        Socket::from_port(
                            Endpoint::Node {
                                node: node.id,
                                port: port.id,
                            },
                            port,
                        )
                    })
                    .collect()
            };
            let position = self.card_position(tree.id, CardTarget::Node(node.id), [
                    201.0 + (index % 2) as f32 * 190.0,
                    38.0 + (index / 2) as f32 * 115.0,
                ]);
            let inputs = sockets(inputs);
            let open_inputs = inputs.iter().filter_map(|Socket { endpoint, name, shape }| {
                let Endpoint::Node { port, .. } = *endpoint else { return None };
                (!tree.links.iter().any(|link| link.to == *endpoint)).then(|| (port, name.clone(), shape.clone()))
            }).collect();
            cards.push(Card {
                node: Some(node.id),
                position,
                inline: matches!(node.kind, NodeKind::Literal { .. } | NodeKind::Parameter { .. } | NodeKind::Iterate { .. }),
                open_inputs,
                title: node.name.clone(),
                inputs,
                outputs: sockets(outputs),
            });
        }
        cards.push(Card {
            node: None,
            position: self.card_position(tree.id, CardTarget::Interface { output: true }, [579.0, 38.0]),
            inline: false,
            open_inputs: vec![],
            title: OUTPUT_NODE.into(),
            outputs: vec![],
            inputs: tree
                .interface
                .outputs
                .iter()
                .map(|port| Socket::from_port(Endpoint::Output { port: port.id }, port))
                .collect(),
        });
        cards
    }
}
