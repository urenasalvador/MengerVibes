// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{HashMap, HashSet};

use egui::Ui;
use mengervibes::math_graph::{
    Builtin, Edit, Endpoint, Id, Interface, Link, Node, NodeKind, NodeLock, NodeTree, NodeView,
    OutputContract, Port,
};

use super::{
    GraphWorkspace,
    canvas::{clamp_mutation_factor, edit_json, edit_port, is_mutation_factor, port, subgroup},
    evaluation::input_default,
};

impl GraphWorkspace {
    pub(super) fn group_path(&mut self, ui: &mut Ui, view: &mut NodeView) -> bool {
        let mut names = Vec::new();
        if let Some(id) = view.pinned_tree.or(self.active_tree)
            && let Some(mut tree) = self.project().trees().get(&id)
        {
            names.push(tree.name.clone());
            for node in &view.group_path {
                let Some(group) = tree
                    .nodes
                    .iter()
                    .find(|item| item.id == *node)
                    .and_then(|item| subgroup(&item.kind))
                    .and_then(|id| self.project().trees().get(&id))
                else {
                    break;
                };
                names.push(group.name.clone());
                tree = group;
            }
        }
        let mut parent = None;
        ui.horizontal_wrapped(|ui| {
            for (index, name) in names.iter().enumerate() {
                if index != 0 {
                    ui.label("›");
                }
                if index + 1 == names.len() {
                    ui.strong(name);
                } else if ui.button(name).on_hover_text("Open this tree").clicked() {
                    parent = Some(index);
                }
            }
        });
        if let Some(level) = parent {
            view.group_path.truncate(level);
            view.selection.clear();
            self.selected_node = None;
            return true;
        }
        false
    }

    pub(super) fn group_interface(&mut self, tree: &NodeTree, ui: &mut Ui) {
        let mut edited = tree.clone();
        let mut removed = None;
        for output in [false, true] {
            let lock = if output {
                NodeLock::Outputs
            } else {
                NodeLock::Inputs
            };
            let ports = if output {
                &mut edited.interface.outputs
            } else {
                &mut edited.interface.inputs
            };
            let title = if output { "Outputs" } else { "Inputs" };
            ui.add_enabled_ui(!tree.node_locks.contains(&lock), |ui| {
                ui.collapsing(title, |ui| {
                    let mut selection =
                        ui.data(|data| data.get_temp::<Id>(ui.id().with("selected_port")));
                    for item in ports.iter() {
                        ui.push_id(item.id, |ui| {
                            if ui
                                .selectable_label(selection == Some(item.id), &item.name)
                                .clicked()
                            {
                                selection = Some(item.id);
                            }
                        });
                    }
                    let index =
                        selection.and_then(|id| ports.iter().position(|item| item.id == id));
                    let mut movement = None;
                    ui.horizontal(|ui| {
                        if ui
                            .button(if output { "Add output" } else { "Add input" })
                            .clicked()
                        {
                            let item = port(
                                if output { "Output" } else { "Input" },
                                mengervibes::math_graph::PortShape::Scalar,
                            );
                            selection = Some(item.id);
                            ports.push(item);
                        }
                        if let Some(index) = index {
                            if ui
                                .add_enabled(index > 0, egui::Button::new("↑"))
                                .on_hover_text("Move up")
                                .clicked()
                            {
                                movement = Some((index, index - 1));
                            }
                            if ui
                                .add_enabled(index + 1 < ports.len(), egui::Button::new("↓"))
                                .on_hover_text("Move down")
                                .clicked()
                            {
                                movement = Some((index, index + 1));
                            }
                            let id = ports[index].id;
                            if ui
                                .add_enabled(
                                    self.can_remove_group_port(tree, id),
                                    egui::Button::new("Remove"),
                                )
                                .on_hover_text("Remove this socket and its connections")
                                .clicked()
                            {
                                ports.remove(index);
                                edited.input_defaults.remove(&id);
                                removed = Some((id, output));
                                selection = None;
                            }
                        }
                    });
                    if let Some((from, to)) = movement {
                        ports.swap(from, to);
                    }
                    ui.data_mut(|data| {
                        let id = ui.id().with("selected_port");
                        if let Some(selection) = selection {
                            data.insert_temp(id, selection);
                        } else {
                            data.remove::<Id>(id);
                        }
                    });
                    if let Some(item) = ports.iter_mut().find(|item| Some(item.id) == selection) {
                        ui.push_id(item.id, |ui| {
                            let old_shape = item.shape.clone();
                            edit_port(ui, item);
                            if old_shape != item.shape
                                && edited.input_defaults.contains_key(&item.id)
                            {
                                edited
                                    .input_defaults
                                    .insert(item.id, input_default(&item.shape));
                            }
                            if !output {
                                let mut enabled = edited.input_defaults.contains_key(&item.id);
                                if ui.checkbox(&mut enabled, "Default value").changed() {
                                    if enabled {
                                        edited
                                            .input_defaults
                                            .insert(item.id, input_default(&item.shape));
                                    } else {
                                        edited.input_defaults.remove(&item.id);
                                    }
                                }
                                if let Some(value) = edited.input_defaults.get_mut(&item.id) {
                                    if is_mutation_factor(tree, Endpoint::Input { port: item.id }) {
                                        let mut draft = clamp_mutation_factor(value.clone());
                                        if edit_json(ui, "Group input default", &mut draft, &item.shape) {
                                            *value = clamp_mutation_factor(draft);
                                        }
                                    } else {
                                        edit_json(ui, "Group input default", value, &item.shape);
                                    }
                                }
                            }
                        });
                    }
                });
            });
        }
        if let Some((id, output)) = removed {
            let boundary = if output {
                Endpoint::Output { port: id }
            } else {
                Endpoint::Input { port: id }
            };
            edited
                .links
                .retain(|edge| edge.from != boundary && edge.to != boundary);
            for case in &mut edited.tests {
                case.inputs.remove(&id);
                case.expected.remove(&id);
            }
            let mut edits = vec![Edit::PutTree(edited)];
            for owner in self
                .project()
                .trees()
                .values()
                .filter(|owner| owner.id != tree.id)
            {
                let instances: HashSet<_> = owner
                    .nodes
                    .iter()
                    .filter(|node| subgroup(&node.kind) == Some(tree.id))
                    .map(|node| node.id)
                    .collect();
                if instances.is_empty() {
                    continue;
                }
                let affected = |end| matches!(end, Endpoint::Node { node, port } if port == id && instances.contains(&node));
                let mut owner = (**owner).clone();
                owner
                    .links
                    .retain(|edge| !affected(edge.from) && !affected(edge.to));
                for node in instances {
                    if let Some(values) = owner.input_values.get_mut(&node) {
                        values.remove(&id);
                    }
                }
                owner.input_values.retain(|_, values| !values.is_empty());
                edits.push(Edit::PutTree(owner));
            }
            self.apply(edits);
        } else if edited != *tree {
            self.apply([Edit::PutTree(edited)]);
        }
    }

    fn can_remove_group_port(&self, tree: &NodeTree, id: Id) -> bool {
        if matches!(tree.contract, OutputContract::DistanceField { position, distance, .. } if id == position || id == distance)
        {
            return false;
        }
        !self.project().trees().values().flat_map(|tree| &tree.nodes).any(|node| {
            matches!(&node.kind, NodeKind::Iterate { body, state, stop, .. } if *body == tree.id
                && (*stop == Some(id) || state.iter().any(|slot| slot.input == id || slot.next == id)))
        })
    }

    pub(super) fn expose_parameter(&mut self, mut tree: NodeTree, id: Id) -> bool {
        expose_group_parameter(&mut tree, id) && self.apply([Edit::PutTree(tree)])
    }

    pub(super) fn group_selection(
        &mut self,
        current: &NodeTree,
        view: &mut NodeView,
        sockets: &HashMap<Endpoint, Port>,
        positions: &HashMap<Id, [f32; 2]>,
    ) -> bool {
        let selection: HashSet<_> = view.selection.iter().copied().collect();
        if selection.is_empty() {
            return false;
        }
        let mut main = current.clone();
        let mut group = NodeTree::new("Node group");
        let node = Id::new_v4();
        group.nodes = main
            .nodes
            .extract_if(.., |item| selection.contains(&item.id))
            .collect();
        let mut parameter_links = Vec::new();
        let mut captured = HashMap::new();
        let mut capture_nodes = Vec::new();
        for internal in &mut group.nodes {
            let NodeKind::Parameter { parameter, output } = &internal.kind else {
                continue;
            };
            let parameter = *parameter;
            let output = output.clone();
            let Some(definition) = main.parameters.iter().find(|entry| entry.id == parameter)
            else {
                return false;
            };
            let input = *captured.entry(parameter).or_insert_with(|| {
                let interface = port(&definition.name, definition.shape.clone());
                let capture = Id::new_v4();
                let value = port("Value", definition.shape.clone());
                parameter_links.push(Link {
                    from: Endpoint::Node {
                        node: capture,
                        port: value.id,
                    },
                    to: Endpoint::Node {
                        node,
                        port: interface.id,
                    },
                });
                main.nodes.push(Node {
                    id: capture,
                    name: definition.name.clone(),
                    kind: NodeKind::Parameter {
                        output: value,
                        parameter,
                    },
                });
                capture_nodes.push(capture);
                let id = interface.id;
                group.input_defaults.insert(id, definition.default.clone());
                group.interface.inputs.push(interface);
                id
            });
            let socket = port("Value", definition.shape.clone());
            group.links.push(Link {
                from: Endpoint::Input { port: input },
                to: Endpoint::Node {
                    node: internal.id,
                    port: socket.id,
                },
            });
            internal.kind = NodeKind::Operation {
                opcode: Builtin::Observe.opcode().into(),
                interface: Interface {
                    inputs: vec![socket],
                    outputs: vec![output],
                },
            };
        }
        for id in &selection {
            if let Some(values) = main.input_values.remove(id) {
                group.input_values.insert(*id, values);
            }
            let lock = NodeLock::Node(*id);
            if main.node_locks.remove(&lock) {
                group.node_locks.insert(lock);
            }
        }
        let is_inside =
            |endpoint| matches!(endpoint, Endpoint::Node { node, .. } if selection.contains(&node));
        let mut inputs = HashMap::new();
        let mut outputs = HashMap::new();
        for edge in std::mem::take(&mut main.links) {
            match (is_inside(edge.from), is_inside(edge.to)) {
                (true, true) => group.links.push(edge),
                (false, false) => main.links.push(edge),
                (false, true) => {
                    let Some(socket) = sockets.get(&edge.to) else {
                        return false;
                    };
                    let boundary = *inputs.entry(edge.from).or_insert_with(|| {
                        let input = port(&socket.name, socket.shape.clone());
                        let id = input.id;
                        group.interface.inputs.push(input);
                        main.links.push(Link {
                            from: edge.from,
                            to: Endpoint::Node { node, port: id },
                        });
                        id
                    });
                    group.links.push(Link {
                        from: Endpoint::Input { port: boundary },
                        to: edge.to,
                    });
                }
                (true, false) => {
                    let Some(socket) = sockets.get(&edge.from) else {
                        return false;
                    };
                    let boundary = *outputs.entry(edge.from).or_insert_with(|| {
                        let output = port(&socket.name, socket.shape.clone());
                        let id = output.id;
                        group.interface.outputs.push(output);
                        group.links.push(Link {
                            from: edge.from,
                            to: Endpoint::Output { port: id },
                        });
                        id
                    });
                    main.links.push(Link {
                        from: Endpoint::Node {
                            node,
                            port: boundary,
                        },
                        to: edge.to,
                    });
                }
            }
        }
        main.links.extend(parameter_links);
        let base = selection
            .iter()
            .filter_map(|id| positions.get(id))
            .fold([f32::INFINITY; 2], |base, p| {
                [base[0].min(p[0]), base[1].min(p[1])]
            });
        let group_id = group.id;
        main.nodes.push(Node {
            id: node,
            name: group.name.clone(),
            kind: NodeKind::Group { tree: group_id },
        });
        let moves = selection.iter().filter_map(|&node| {
            positions.get(&node).map(|p| Edit::SetNodePosition {
                tree: group_id,
                node,
                position: [201.0 + p[0] - base[0], 38.0 + p[1] - base[1]],
            })
        });
        let captures =
            capture_nodes
                .into_iter()
                .enumerate()
                .map(|(index, node)| Edit::SetNodePosition {
                    tree: current.id,
                    node,
                    position: [base[0] - 200.0, base[1] + index as f32 * 105.0],
                });
        if !self.apply(
            [
                Edit::PutTree(group),
                Edit::PutTree(main),
                Edit::SetNodePosition {
                    tree: current.id,
                    node,
                    position: base,
                },
            ]
            .into_iter()
            .chain(moves)
            .chain(captures),
        ) {
            return false;
        }
        view.selection = vec![node];
        self.selected_node = Some((current.id, node));
        true
    }
}

pub(super) fn expose_group_parameter(tree: &mut NodeTree, id: Id) -> bool {
    let Some(parameter) = tree
        .parameters
        .iter()
        .find(|parameter| parameter.id == id)
        .cloned()
    else {
        return false;
    };
    let input = port(&parameter.name, parameter.shape);
    let endpoint = Endpoint::Input { port: input.id };
    let nodes: HashSet<_> = tree
        .nodes
        .iter()
        .filter_map(|node| {
            matches!(node.kind, NodeKind::Parameter { parameter, .. } if parameter == id)
                .then_some(node.id)
        })
        .collect();
    for link in &mut tree.links {
        if matches!(link.from, Endpoint::Node { node, .. } if nodes.contains(&node)) {
            link.from = endpoint;
        }
    }
    for case in &mut tree.tests {
        if let Some(value) = case.parameters.remove(&id) {
            case.inputs.insert(input.id, value);
        }
    }
    tree.nodes.retain(|node| !nodes.contains(&node.id));
    tree.node_locks
        .retain(|lock| !matches!(lock, NodeLock::Node(id) if nodes.contains(id)));
    tree.parameters.retain(|parameter| parameter.id != id);
    tree.input_defaults.insert(input.id, parameter.default);
    tree.interface.inputs.push(input);
    true
}
