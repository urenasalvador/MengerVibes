use super::*;

impl GraphWorkspace {
    pub(in crate::graph_workspace) fn node_panel(&mut self, area: &Area, ui: &mut Ui, app: &crate::App) {
        let mut view = self
            .views
            .remove(&area.id)
            .unwrap_or_else(|| area.node_view.clone().unwrap_or_default());
        let tree = view.retain_valid_nodes(self.project().trees(), self.active_tree);
        let mut changed_tree = false;
        ui.horizontal_wrapped(|ui| {
            let previous = view.pinned_tree.or(self.active_tree);
            let mut selected = previous;
            let action = self.node_tree_menu(ui, &mut selected, tree);
            match (action, tree) {
                (Some(TreeMenuAction::Add), _) => {
                    let new = NodeTree::new("Formula");
                    let id = new.id;
                    if self.apply([Edit::PutTree(new)]) {
                        self.active_tree = Some(id);
                        selected = Some(id);
                        if view.pinned_tree.is_some() {
                            view.pinned_tree = Some(id);
                        }
                        view.group_path.clear();
                        view.selection.clear();
                        changed_tree = true;
                    }
                }
                (Some(TreeMenuAction::Reset), Some(id)) => {
                    self.reset_tree(id);
                    view.selection.clear();
                    changed_tree = true;
                }
                (Some(TreeMenuAction::Dialog(action)), Some(id)) => self.tree_dialog = Some((id, action)),
                _ => {}
            }
            if !changed_tree && selected != previous {
                if view.pinned_tree.is_some() {
                    view.pinned_tree = selected;
                } else {
                    self.active_tree = selected;
                }
                view.group_path.clear();
                view.selection.clear();
                changed_tree = true;
            }
            let mut pinned = view.pinned_tree.is_some();
            if ui.checkbox(&mut pinned, "Pin").changed() {
                view.pinned_tree = if pinned { selected } else { None };
            }
        });
        if !changed_tree
            && let Some(tree) = tree.and_then(|id| self.project().trees().get(&id).cloned())
        {
            let mut fit = false;
            ui.horizontal_wrapped(|ui| {
                fit = ui.button("Fit graph").clicked();
                if ui.add_enabled(!view.selection.is_empty(), egui::Button::new("Make group"))
                    .on_hover_text("Group selected nodes (Ctrl+G)").clicked()
                {
                    self.make_group(&tree, &mut view);
                }
                if self.project().render_tree() != Some(tree.id)
                    && matches!(tree.contract, OutputContract::DistanceField { guarantee, .. } if guarantee != DistanceGuarantee::Unverified)
                    && ui.button("Set as render tree").clicked()
                {
                    if self.apply([Edit::SelectRenderTree(Some(tree.id))])
                        && let Some(scene) = &mut self.scene
                    {
                        scene.set_field(Some(tree.id));
                    }
                }
                if let Some(node) = view.selection.first().copied() {
                    if tree
                        .nodes
                        .iter()
                        .any(|item| item.id == node && subgroup(&item.kind).is_some())
                        && ui.button("Make single user").clicked()
                    {
                        self.apply([Edit::MakeSingleUser {
                            owner: tree.id,
                            node,
                        }]);
                    }
                }
            });
            if self.group_path(ui, &mut view) {
                ui.ctx().request_repaint();
            } else {
                let updated = self.project().trees().get(&tree.id).cloned().unwrap_or(tree);
                self.editor_columns(area.id, &updated, &mut view, ui, fit, app);
            }
        } else if !changed_tree {
            ui.label("Create a tree to edit its nodes.");
        }
        self.views.insert(area.id, view);
    }

    pub(in crate::graph_workspace) fn remove_node(&mut self, tree: &NodeTree, node: Id) -> bool {
        if tree.node_locks.contains(&NodeLock::Node(node)) {
            return false;
        }
        let references_node = |endpoint| matches!(endpoint, Endpoint::Node { node: id, .. } if id == node);
        let mut changed = tree.clone();
        changed.nodes.retain(|item| item.id != node);
        changed.links.retain(|edge| !references_node(edge.from) && !references_node(edge.to));
        if !self.apply([Edit::PutTree(changed)]) {
            return false;
        }
        self.selected_node = self.selected_node.filter(|&selected| selected != (tree.id, node));
        self.links.retain(|_, drag| {
            drag.tree != tree.id
                || !(references_node(drag.from) || drag.original_input.is_some_and(references_node))
        });
        self.node_drag = None;
        true
    }

    pub(in crate::graph_workspace) fn tree_selector(&self, ui: &mut Ui, salt: &str, current: &mut Option<Id>) {
        let label = current
            .and_then(|id| self.project().trees().get(&id))
            .map_or("Choose tree", |tree| &tree.name);
        egui::ComboBox::from_id_salt(salt).width(88.0_f32.min(ui.available_width())).truncate().selected_text(label)
            .show_ui(ui, |ui| {
                for tree in self.project().trees().values() {
                    ui.selectable_value(current, Some(tree.id), &tree.name);
                }
            });
    }

    fn node_tree_menu(
        &self,
        ui: &mut Ui,
        current: &mut Option<Id>,
        editable: Option<Id>,
    ) -> Option<TreeMenuAction> {
        let label = current
            .and_then(|id| self.project().trees().get(&id))
            .map_or("Choose tree", |tree| &tree.name);
        egui::menu::menu_custom_button(ui, egui::Button::new(label).truncate(), |ui| {
                egui::ScrollArea::vertical().max_height(200.0).show(ui, |ui| {
                    for tree in self.project().trees().values() {
                        if ui.selectable_value(current, Some(tree.id), &tree.name).clicked() {
                            ui.close_menu();
                        }
                    }
                });
                ui.separator();
                if ui.button("Add tree").clicked() {
                    ui.close_menu();
                    return Some(TreeMenuAction::Add);
                }
                let tree = editable.and_then(|id| self.project().trees().get(&id))?;
                let action = if ui.button("Reset tree").clicked() {
                    TreeMenuAction::Reset
                } else if ui.button("Rename tree...").clicked() {
                    TreeMenuAction::Dialog(ItemAction::Rename { name: tree.name.clone(), focus: true })
                } else if ui.button("Delete tree...").clicked() {
                    TreeMenuAction::Dialog(ItemAction::Delete)
                } else {
                    return None;
                };
                ui.close_menu();
                Some(action)
            })
            .inner.flatten()
    }

    pub(super) fn editor_columns(&mut self, area: Id, tree: &Arc<NodeTree>, view: &mut NodeView, ui: &mut Ui, fit: bool, app: &crate::App) {
        let rect = ui.available_rect_before_wrap();
        let gap = 18.0;
        if rect.width() <= gap * 2.0 {
            return;
        }
        let max_width = (rect.width() - gap * 2.0) * 0.42;
        let min_width = max_width.min(90.0);
        let defaults = [(rect.width() * 0.21).min(185.0), (rect.width() * 0.25).min(240.0)];
        let widths: [f32; 2] = std::array::from_fn(|side| {
            if view.hidden_panels[side] { 0.0 } else {
                view.panel_widths[side].unwrap_or(defaults[side]).clamp(min_width, max_width)
            }
        });
        let [library_width, inspector_width] = widths;
        let left = Rect::from_min_max(rect.min, egui::pos2(rect.left() + library_width, rect.bottom()));
        let right = Rect::from_min_max(egui::pos2(rect.right() - inspector_width, rect.top()), rect.max);
        let center = Rect::from_min_max(left.right_top() + vec2(gap, 0.0), right.left_bottom() - vec2(gap, 0.0));
        if !center.is_positive() {
            return;
        }
        let mut library = ui.new_child(egui::UiBuilder::new().id_salt("library").max_rect(left));
        library.set_clip_rect(library.clip_rect().intersect(left));
        let mut canvas = ui.new_child(egui::UiBuilder::new().id_salt("graph").max_rect(center));
        canvas.set_clip_rect(canvas.clip_rect().intersect(center));
        let mut inspector = ui.new_child(egui::UiBuilder::new().id_salt("inspector").max_rect(right));
        inspector.set_clip_rect(inspector.clip_rect().intersect(right));
        for (side, x) in [left.right(), center.right()].into_iter().enumerate() {
            let hidden = view.hidden_panels[side];
            let icon = if (side == 0) == hidden { "›" } else { "‹" };
            let button = Rect::from_min_size(egui::pos2(x, rect.top()), vec2(gap, 20.0));
            let panel_name = ["Nodes", "Inspector"][side];
            let action = if hidden { "Show" } else { "Hide" };
            if ui.put(button, egui::Button::new(icon).small())
                .on_hover_text(format!("{action} {panel_name}")).clicked()
            {
                view.hidden_panels[side] = !hidden;
                ui.ctx().request_repaint();
            }
            if !hidden && rect.height() > 20.0 {
                let handle = Rect::from_min_max(button.left_bottom(), egui::pos2(x + gap, rect.bottom()));
                let resize = ui.interact(handle, ui.id().with(("node_panel_resize", side)), egui::Sense::drag())
                    .on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
                let color = if resize.hovered() || resize.dragged() { Color32::GRAY } else { Color32::from_gray(55) };
                ui.painter().vline(handle.center().x, handle.y_range(), Stroke::new(1.0_f32, color));
                if resize.dragged() {
                    let direction = if side == 0 { 1.0 } else { -1.0 };
                    let width = (widths[side] + resize.drag_delta().x * direction).clamp(min_width, max_width);
                    view.panel_widths[side] = Some(width);
                    ui.ctx().request_repaint();
                }
            }
        }

        let auto_fit = !fit && view.zoom == 1.0 && view.offset == [0.0; 2];
        if fit || auto_fit {
            let mut bounds = Rect::NOTHING;
            for card in self.cards(tree) {
                let origin = egui::pos2(card.position[0], card.position[1]);
                bounds = bounds.union(Rect::from_min_size(origin, vec2(157.0, card.height())));
            }
            view.zoom = ((center.width() - 24.0) / bounds.width())
                .min((center.height() - 24.0) / bounds.height()).clamp(0.25, 2.5);
            let offset = center.size() * 0.5 - bounds.center().to_vec2() * view.zoom;
            view.offset = [offset.x, offset.y];
        }
        let projection = (view.zoom, view.offset);
        if library_width > 0.0 {
            egui::ScrollArea::vertical().auto_shrink([false; 2]).show(&mut library, |ui| {
                self.node_library(ui, tree, area, center, view, app);
            });
        }
        let current = self.project().trees()[&tree.id].clone();
        self.canvas(area, &current, view, &mut canvas);
        if auto_fit && self.node_drag.is_none() && (view.zoom, view.offset) == projection {
            view.zoom = 1.0;
            view.offset = [0.0; 2];
        }
        if inspector_width > 0.0 {
            inspector.heading("Inspector");
            let interface_id = canvas.id().with((tree.id, "interface_selection"));
            let selected_interface = view.selection.is_empty()
                .then(|| canvas.data(|data| data.get_temp::<&'static str>(interface_id)))
                .flatten();
            egui::ScrollArea::vertical().auto_shrink([false; 2]).show(&mut inspector, |ui| {
                let tab_id = ui.id().with("interface_tab");
                let mut interface_tab = ui.data(|data| data.get_temp::<bool>(tab_id)).unwrap_or(false);
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut interface_tab, false, "Node");
                    ui.selectable_value(&mut interface_tab, true, "Interface");
                });
                ui.data_mut(|data| data.insert_temp(tab_id, interface_tab));
                if interface_tab {
                    if let Some(current) = self.project().trees().get(&tree.id).cloned() {
                        self.group_interface(&current, ui);
                    }
                } else if let Some(interface) = selected_interface {
                    self.interface_properties(ui, tree.id, interface == OUTPUT_NODE);
                } else {
                    self.node_properties(ui, tree.id, view.selection.first().copied());
                }
            });
        }
    }

    fn node_library(
        &mut self, ui: &mut Ui, tree: &NodeTree, area: Id, canvas: Rect, view: &mut NodeView, app: &crate::App,
    ) {
        ui.heading("Nodes");
        let search_id = ui.id().with("search");
        let mut search = ui.data(|data| data.get_temp::<String>(search_id)).unwrap_or_default();
        if ui.add(egui::TextEdit::singleline(&mut search).hint_text("Search nodes").desired_width(ui.available_width())).changed() {
            ui.data_mut(|data| data.insert_temp(search_id, search.clone()));
        }
        if search.trim().is_empty() {
            self.tree_interface_controls(ui, tree.id);
            ui.separator();
        }
        let tree = self.project().trees()[&tree.id].clone();
        let query = search.trim().to_ascii_lowercase();
        let mut added = None;
        let mut row = |ui: &mut Ui, name: &str, build: &dyn Fn() -> LibraryItem| {
            if !name.to_ascii_lowercase().contains(&query) {
                return;
            }
            let response = ui.add(egui::Button::new(name).sense(egui::Sense::click_and_drag()));
            if response.drag_started() {
                response.dnd_set_drag_payload(LibraryNode { area, tree: tree.id, item: build() });
            }
            if response.double_clicked() {
                added = Some(build());
            }
            response.on_hover_text("Drag to the graph or double-click to add");
        };
        egui::CollapsingHeader::new("Fractals").default_open(true).show(ui, |ui| {
            let menger = &app.menger_parameters;
            let menger = FractalTemplate::Menger { depth: menger.depth, width: menger.tunnel_width, rotation: menger.rotation };
            for fractal in std::iter::once(menger).chain(FractalField::ALL.map(|field| FractalTemplate::from_formula(field, app))) {
                row(ui, fractal.name(), &|| LibraryItem::Fractal(fractal));
            }
        });
        row(ui, "Mutation", &|| LibraryItem::Fractal(FractalTemplate::Mutation));
        egui::CollapsingHeader::new("Reference studies").show(ui, |ui| {
            for fractal in ReferenceField::ALL.map(FractalTemplate::Reference) {
                row(ui, fractal.name(), &|| LibraryItem::Fractal(fractal));
            }
        });
        row(ui, "Constant", &|| LibraryItem::Node(new_node("Constant", NodeKind::Literal {
            output: port("Value", PortShape::Scalar),
            value: serde_json::json!(1.0),
        })));
        egui::CollapsingHeader::new("Operations").default_open(true).show(ui, |ui| {
            for &operation in Builtin::ALL {
                if matches!(operation, Builtin::IntegerZero | Builtin::NegativeRadiansPerDegree | Builtin::Mutation)
                    || FractalField::from_builtin(operation).is_some() {
                    continue;
                }
                row(ui, label(operation), &|| LibraryItem::Node(operation_node(operation)));
            }
        });
        if !tree.parameters.is_empty() {
            egui::CollapsingHeader::new("Parameter nodes").default_open(true).show(ui, |ui| {
                for parameter in &tree.parameters {
                    row(ui, &parameter.name, &|| LibraryItem::Node(new_node(&parameter.name, NodeKind::Parameter {
                        output: port("Value", parameter.shape.clone()), parameter: parameter.id,
                    })));
                }
            });
        }
        if self.project().trees().len() > 1 {
            egui::CollapsingHeader::new("Groups").default_open(true).show(ui, |ui| {
                for group in self.project().trees().values().filter(|group| self.can_reference_group(tree.id, group.id)) {
                    row(ui, &group.name, &|| LibraryItem::Node(new_node(&group.name, NodeKind::Group { tree: group.id })));
                    if let Some((state, stop)) = loop_interface(&group.interface) {
                        row(ui, &format!("Repeat {}", group.name), &|| LibraryItem::Node(new_node("Repeat", NodeKind::Iterate {
                            body: group.id, state: state.clone(), stop, max_iterations: 8,
                        })));
                    }
                }
            });
        }
        if let Some(item) = added {
            let center = canvas.size() * 0.5;
            let position = (center - vec2(view.offset[0], view.offset[1])) / view.zoom;
            self.place_library_item(tree.id, item, [position.x - 78.5, position.y - 12.0], view);
        }
    }

    pub(super) fn place_library_item(&mut self, tree: Id, item: LibraryItem, position: [f32; 2], view: &mut NodeView) {
        let Some(current) = self.project().trees().get(&tree) else { return };
        let mut edited = (**current).clone();
        let mut definitions = Vec::new();
        let node = match item {
            LibraryItem::Node(node) => node,
            LibraryItem::Fractal(fractal) => {
                let shared = self.project().trees().values().find(|candidate| {
                    candidate.metadata.tags.iter().any(|tag| tag == fractal.tag())
                        && candidate.metadata.derived_from.is_none()
                        && self.can_reference_group(tree, candidate.id)
                });
                let definition = if let Some(definition) = shared {
                    definition.as_ref()
                } else {
                    definitions = fractal.create();
                    &definitions[0]
                };
                let node = new_node(&definition.name, NodeKind::Group { tree: definition.id });
                if edited.nodes.is_empty() && edited.interface == Interface::default()
                    && let OutputContract::DistanceField { position, distance, signed, guarantee } = definition.contract
                    && guarantee != DistanceGuarantee::Unverified
                    && let Some(input) = definition.interface.inputs.iter().find(|port| port.id == position)
                    && let Some(output) = definition.interface.outputs.iter().find(|port| port.id == distance)
                {
                    let root_input = port(&input.name, input.shape.clone());
                    let root_output = port(&output.name, output.shape.clone());
                    edited.contract = OutputContract::DistanceField {
                        position: root_input.id, distance: root_output.id, signed, guarantee,
                    };
                    edited.links.extend([
                        Link { from: Endpoint::Input { port: root_input.id }, to: Endpoint::Node { node: node.id, port: position } },
                        Link { from: Endpoint::Node { node: node.id, port: distance }, to: Endpoint::Output { port: root_output.id } },
                    ]);
                    edited.interface.inputs.push(root_input);
                    edited.interface.outputs.push(root_output);
                } else if let (OutputContract::DistanceField { position: source, .. },
                    OutputContract::DistanceField { position: target, .. }) = (&edited.contract, &definition.contract)
                {
                    edited.links.push(Link {
                        from: Endpoint::Input { port: *source },
                        to: Endpoint::Node { node: node.id, port: *target },
                    });
                }
                node
            }
        };
        let id = node.id;
        edited.nodes.push(node);
        let render = self.project().render_tree().is_none()
            && matches!(edited.contract, OutputContract::DistanceField { guarantee, .. } if guarantee != DistanceGuarantee::Unverified);
        if self.apply(definitions.into_iter().flat_map(study_tree_edits).chain([
            Edit::PutTree(edited), Edit::SetNodePosition { tree, node: id, position },
        ]).chain(render.then_some(Edit::SelectRenderTree(Some(tree))))) {
            if render && let Some(scene) = &mut self.scene {
                scene.set_field(Some(tree));
            }
            view.selection = vec![id];
            self.selected_node = Some((tree, id));
        }
    }

    fn can_reference_group(&self, owner: Id, group: Id) -> bool {
        let mut pending = vec![group];
        let mut seen = std::collections::HashSet::new();
        while let Some(id) = pending.pop() {
            if id == owner {
                return false;
            }
            if seen.insert(id) && let Some(tree) = self.project().trees().get(&id) {
                pending.extend(tree.nodes.iter().filter_map(|node| subgroup(&node.kind)));
            }
        }
        true
    }

    fn tree_interface_controls(&mut self, ui: &mut Ui, tree: Id) {
        let Some(tree) = self.project().trees().get(&tree).cloned() else { return };
        let mut edited = (*tree).clone();
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(!edited.node_locks.contains(&NodeLock::Inputs), egui::Button::new("Add input")).clicked() {
                edited
                    .interface
                    .inputs
                    .push(port("Input", PortShape::Scalar));
                changed = true;
            }
            if ui.add_enabled(!edited.node_locks.contains(&NodeLock::Outputs), egui::Button::new("Add output")).clicked() {
                edited
                    .interface
                    .outputs
                    .push(port("Output", PortShape::Scalar));
                changed = true;
            }
            if ui.button("Add parameter").clicked() {
                edited.parameters.push(Parameter {
                    id: Id::new_v4(),
                    name: "Parameter".into(),
                    shape: PortShape::Scalar,
                    default: serde_json::json!(0.0),
                    description: String::new(),
                });
                changed = true;
            }
        });
        ui.collapsing("Distance field", |ui| {
            let positions = edited
                .interface
                .inputs
                .iter()
                .filter(|port| is_vec3(&port.shape))
                .collect::<Vec<_>>();
            let distances = edited
                .interface
                .outputs
                .iter()
                .filter(|port| {
                    matches!(
                        port.shape,
                        PortShape::Scalar | PortShape::Typed(MathType::Float { .. })
                    )
                })
                .collect::<Vec<_>>();
            let mut contract = edited.contract.clone();
            if !matches!(contract, OutputContract::DistanceField { .. }) {
                if let (Some(position), Some(distance)) = (positions.first(), distances.first()) {
                    if ui.button("Declare distance output").clicked() {
                        contract = OutputContract::DistanceField {
                            position: position.id,
                            distance: distance.id,
                            signed: true,
                            guarantee: DistanceGuarantee::Unverified,
                        };
                    }
                } else {
                    ui.label("Add a Vector 3 input and a scalar output.");
                }
            } else if let OutputContract::DistanceField {
                position,
                distance,
                signed,
                guarantee,
            } = &mut contract
            {
                for (label, selected, ports) in [
                    ("Position", position, &positions),
                    ("Distance", distance, &distances),
                ] {
                    egui::ComboBox::from_label(label)
                        .selected_text(
                            ports
                                .iter()
                                .find(|port| port.id == *selected)
                                .map_or("Choose port", |port| port.name.as_str()),
                        )
                        .show_ui(ui, |ui| {
                            for port in ports {
                                ui.selectable_value(selected, port.id, &port.name);
                            }
                        });
                }
                egui::ComboBox::from_label("Guarantee")
                    .selected_text(format!("{guarantee:?}"))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(guarantee, DistanceGuarantee::Unverified, "Unverified");
                        ui.selectable_value(
                            guarantee,
                            DistanceGuarantee::Conservative,
                            "Conservative bound",
                        );
                        ui.selectable_value(guarantee, DistanceGuarantee::Exact, "Exact distance");
                    });
                ui.checkbox(signed, "Signed");
                if ui.button("Clear distance contract").clicked() {
                    contract = OutputContract::Values;
                }
            }
            if contract != edited.contract {
                edited.contract = contract;
                changed = true;
            }
        });
        if changed {
            let clears_render = self.project().render_tree() == Some(edited.id)
                && !matches!(edited.contract, OutputContract::DistanceField { .. });
            self.apply([Edit::PutTree(edited)].into_iter().chain(clears_render.then_some(Edit::SelectRenderTree(None))));
        }
    }

    fn interface_properties(&mut self, ui: &mut Ui, tree: Id, output: bool) {
        let Some(current) = self.project().trees().get(&tree) else { return };
        if current.node_locks.contains(&CardTarget::Interface { output }.lock()) {
            ui.disable();
        }
        let mut edited = (**current).clone();
        let ports = if output {
            ui.label(OUTPUT_NODE);
            &mut edited.interface.outputs
        } else {
            ui.label(INPUT_NODE);
            &mut edited.interface.inputs
        };
        let mut changed = false;
        for port in ports {
            changed |= edit_port(ui, port);
        }
        if changed {
            self.apply([Edit::PutTree(edited)]);
        }
    }

    fn node_properties(&mut self, ui: &mut Ui, tree: Id, selected: Option<Id>) {
        let Some(current) = self.project().trees().get(&tree) else { return };
        if selected.is_some_and(|id| current.node_locks.contains(&NodeLock::Node(id))) {
            ui.disable();
        }
        let mut edited = (**current).clone();
        let mut changed = false;
        let mut parameter_id = None;
        let mut group_inputs = None;
        if let Some(node) = edited.nodes.iter_mut().find(|node| Some(node.id) == selected) {
            ui.label("Name");
            changed |= ui.text_edit_singleline(&mut node.name).changed();
            match &mut node.kind {
                NodeKind::Literal { output, value } => {
                    changed |= edit_port(ui, output);
                    changed |= edit_json(ui, "Value", value, &output.shape);
                }
                NodeKind::Parameter { parameter, .. } => parameter_id = Some(*parameter),
                NodeKind::Operation { interface, .. } => {
                    for port in interface.inputs.iter_mut().chain(&mut interface.outputs) {
                        changed |= edit_port(ui, port);
                    }
                }
                NodeKind::Iterate { max_iterations, .. } => {
                    changed |= crate::numeric_wheel::drag(ui, max_iterations, 0..=u32::MAX, 1.0,
                        |field| field.prefix("Maximum iterations ")).changed();
                }
                NodeKind::Group { tree } => group_inputs = Some(*tree),
            }
        } else {
            ui.label("Select a node to edit its properties.");
        }
        if let Some(id) = parameter_id
            && let Some(parameter) = edited.parameters.iter_mut().find(|parameter| parameter.id == id)
        {
            ui.label("Parameter name");
            changed |= ui.text_edit_singleline(&mut parameter.name).changed();
            if edit_shape(ui, &mut parameter.shape) {
                changed = true;
                for node in &mut edited.nodes {
                    if let NodeKind::Parameter { output, parameter: owner } = &mut node.kind
                        && *owner == id
                    {
                        output.shape = parameter.shape.clone();
                    }
                }
            }
            if ui.add_enabled(!edited.node_locks.contains(&NodeLock::Inputs), egui::Button::new("Expose as group input")).clicked() {
                self.expose_parameter(edited, id);
                return;
            }
        }
        if changed {
            self.apply([Edit::PutTree(edited)]);
        }
        if let Some(node) = selected && let Some(group) = group_inputs
            && let Some(child) = self.project().trees().get(&group).cloned()
        {
            for input in &child.interface.inputs {
                let endpoint = Endpoint::Node { node, port: input.id };
                if !self.project().trees()[&tree].links.iter().any(|link| link.to == endpoint) {
                    ui.push_id(input.id, |ui| self.inline_input(ui, tree, node, input.id, &input.name, &input.shape));
                }
            }
        }
    }

    pub(super) fn make_group(&mut self, tree: &NodeTree, view: &mut NodeView) -> bool {
        let cards = self.cards(tree);
        let sockets = cards.iter().flat_map(|card| card.inputs.iter().chain(&card.outputs))
            .map(|socket| (socket.endpoint, port(&socket.name, socket.shape.clone()))).collect();
        let positions = cards.iter().filter_map(|card| card.node.map(|id| (id, card.position))).collect();
        self.group_selection(tree, view, &sockets, &positions)
    }
}
