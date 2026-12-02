// SPDX-License-Identifier: GPL-3.0-only

use std::{collections::HashMap, sync::Arc};

use egui::{Color32, Pos2, Rect, Stroke, Ui, Vec2, vec2};
use winit::{dpi::PhysicalPosition, window::{CursorGrabMode, Window}};
use mengervibes::math_graph::{
    Area, Builtin, DistanceGuarantee, Edit, Endpoint, FractalField, Id, Interface, Link, LoopState, MathType,
    Node, NodeKind, NodeLock, NodeTree, NodeView, OutputContract, Parameter, Port, PortShape, Precision, ReferenceField,
};

use super::{GraphWorkspace, ItemAction};

enum TreeMenuAction {
    Add,
    Reset,
    Dialog(ItemAction),
}

const INPUT_NODE: &str = "Tree inputs";
const OUTPUT_NODE: &str = "Tree outputs";
struct Socket {
    endpoint: Endpoint,
    name: String,
    shape: PortShape,
}

impl Socket {
    fn from_port(endpoint: Endpoint, port: &Port) -> Self {
        Self { endpoint, name: port.name.clone(), shape: port.shape.clone() }
    }
}

pub(super) struct NodeDrag {
    area: Id,
    tree: Id,
    target: CardTarget,
    start: [f32; 2],
    position: [f32; 2],
    zoom: f32,
    continuous: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum CardTarget {
    Node(Id),
    Interface { output: bool },
}

impl CardTarget {
    fn lock(self) -> NodeLock {
        match self {
            Self::Node(id) => NodeLock::Node(id),
            Self::Interface { output: false } => NodeLock::Inputs,
            Self::Interface { output: true } => NodeLock::Outputs,
        }
    }
}

#[derive(Clone)]
struct LibraryNode {
    area: Id,
    tree: Id,
    item: LibraryItem,
}

#[derive(Clone)]
enum LibraryItem {
    Node(Node),
    Fractal(FractalTemplate),
}

#[derive(Clone, Copy)]
pub(super) enum FractalTemplate {
    Menger { depth: u32, width: f32, rotation: [f32; 3] },
    Field { field: FractalField, depth: i32, settings: [f32; 4] },
    Reference(ReferenceField),
    Mutation,
}

impl FractalTemplate {
    fn from_formula(field: FractalField, app: &crate::App) -> Self {
        Self::field_settings(field, app, None)
    }

    fn field_settings(field: FractalField, app: &crate::App, stage: Option<&crate::MutationStage>) -> Self {
        use crate::Fractal;
        let orbit = stage.map_or(&app.orbit_depths, |stage| &stage.orbit_depths);
        let folds = stage.map_or(&app.fold_parameters, |stage| &stage.fold_parameters);
        let depth = |formula| orbit.0[crate::OrbitDepths::index(formula).unwrap()] as i32;
        let (depth, settings) = match field {
            FractalField::Mandelbulb => {
                let [polar, twist, seed] = stage.map_or(&app.mandelbulb_parameters, |stage| &stage.bulb_parameters).values();
                (depth(Fractal::Mandelbulb), [stage.map_or(app.power, |stage| stage.bulb_power), polar, twist, seed])
            }
            FractalField::Mandelbox => (depth(Fractal::Mandelbox), stage.map_or(&app.mandelbox_parameters, |stage| &stage.box_parameters).values()),
            FractalField::Kifs => {
                let [depth, scale, angle, radius] = folds.kifs;
                (depth as i32, [scale, angle, radius, 0.0])
            }
            FractalField::AmazingSurface => (depth(Fractal::AmazingSurface), folds.amazing_surface),
            FractalField::PseudoKleinian => (depth(Fractal::PseudoKleinian), folds.pseudo_kleinian),
            FractalField::Sierpinski => (stage.map_or(&app.sierpinski, |stage| &stage.sierpinski).depth as i32, [0.0; 4]),
            FractalField::FourBranch => {
                let [depth, thickness, spread, twist] = stage.map_or(app.four_branch, |stage| stage.four_branch).values();
                (depth as i32, [thickness, spread, twist, 0.0])
            }
        };
        Self::Field { field, depth, settings }
    }

    pub(super) fn legacy_definition(formula: crate::Fractal, app: &crate::App, stage: Option<&crate::MutationStage>) -> Vec<NodeTree> {
        use crate::Fractal;
        let field = match formula {
            Fractal::Menger => {
                let menger = stage.map_or(&app.menger_parameters, |stage| &stage.menger_parameters);
                return Self::Menger { depth: menger.depth, width: menger.tunnel_width, rotation: menger.rotation }.create();
            }
            Fractal::Mandelbulb => FractalField::Mandelbulb,
            Fractal::Mandelbox => FractalField::Mandelbox,
            Fractal::Kifs => FractalField::Kifs,
            Fractal::AmazingSurface => FractalField::AmazingSurface,
            Fractal::PseudoKleinian => FractalField::PseudoKleinian,
            Fractal::Sierpinski => FractalField::Sierpinski,
            Fractal::FourBranch => FractalField::FourBranch,
        };
        Self::field_settings(field, app, stage).create()
    }

    fn name(self) -> &'static str {
        match self {
            Self::Menger { .. } => "Menger",
            Self::Field { field, .. } => field.name(),
            Self::Reference(field) => field.label(),
            Self::Mutation => "Mutation",
        }
    }

    fn tag(self) -> &'static str {
        match self {
            Self::Menger { .. } => "library-menger",
            Self::Field { field, .. } => field.builtin().opcode(),
            Self::Reference(ReferenceField::AmazingSurface) => "library-amazing-surface",
            Self::Reference(ReferenceField::PseudoKleinian) => "library-pseudo-kleinian",
            Self::Mutation => Builtin::Mutation.opcode(),
        }
    }

    fn create(self) -> Vec<NodeTree> {
        let mut trees: Vec<NodeTree> = match self {
            Self::Menger { depth, width, rotation } => mengervibes::math_graph::menger_study(depth, width, rotation).into(),
            Self::Field { field, depth, settings } => vec![field.create(Some((depth, &settings)))],
            Self::Reference(field) => field.create().into(),
            Self::Mutation => vec![mengervibes::math_graph::mutation_group()],
        };
        let root = &mut trees[0];
        root.name = self.name().into();
        root.metadata.tags.push(self.tag().into());
        let parameters: Vec<_> = root.parameters.iter().filter(|parameter| {
            !root.nodes.iter().any(|node| root.node_locks.contains(&NodeLock::Node(node.id))
                && matches!(node.kind, NodeKind::Parameter { parameter: id, .. } if id == parameter.id))
        }).map(|parameter| parameter.id).collect();
        for id in parameters {
            super::groups::expose_group_parameter(root, id);
        }
        trees
    }
}

#[derive(Clone, Copy)]
pub(super) struct SocketDrag {
    pub(super) tree: Id,
    from: Endpoint,
    original_input: Option<Endpoint>,
}

pub(super) struct CanvasGrab {
    area: Id,
    origin: PhysicalPosition<f64>,
    confined: bool,
    mode: GrabMode,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GrabMode { Pan, Node, Wire }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selecting_and_dragging_only_saves_on_release() {
        let ctx = egui::Context::default();
        let mut workspace = GraphWorkspace::default();
        workspace.ensure_project();
        let tree = workspace.project().trees()[&workspace.active_tree.unwrap()].clone();
        let node = tree.nodes[0].id;
        let area = Id::new_v4();
        let mut view = NodeView::default();
        let mut draw = |events| {
            let mut header = Pos2::ZERO;
            let mut interface_selection = None;
            let _ = ctx.run(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0))),
                events,
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    header = ui.available_rect_before_wrap().min + vec2(220.0, 49.0);
                    workspace.canvas(area, &tree, &mut view, ui);
                    interface_selection = ui.data(|data| {
                        data.get_temp::<&'static str>(ui.id().with((tree.id, "interface_selection")))
                    });
                });
            });
            (header, workspace.project().node_position(tree.id, node), view.selection.clone(), interface_selection)
        };
        let (start, _, _, _) = draw(vec![]);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        draw(vec![egui::Event::PointerMoved(start), button(start, true)]);
        let (_, saved, selection, _) = draw(vec![button(start, false)]);
        assert_eq!(selection, [node]);
        assert_eq!(saved, None);

        let body = start + vec2(55.0, 25.0);
        draw(vec![egui::Event::PointerMoved(body), button(body, true)]);
        let next = body + vec2(25.0, 14.0);
        assert_eq!(draw(vec![egui::Event::PointerMoved(next)]).1, None);
        let end = next + vec2(9.0, 4.0);
        assert_eq!(draw(vec![egui::Event::PointerMoved(end)]).1, None);
        assert_eq!(draw(vec![button(end, false)]).1, Some([235.0, 56.0]));

        for (title, offset) in [(INPUT_NODE, -184.0), (OUTPUT_NODE, 379.0)] {
            let pos = start + vec2(offset + 55.0, 25.0);
            draw(vec![egui::Event::PointerMoved(pos), button(pos, true)]);
            let (_, _, selection, interface_selection) = draw(vec![button(pos, false)]);
            assert!(selection.is_empty());
            assert_eq!(interface_selection, Some(title));
            let end = pos + vec2(20.0, 30.0);
            draw(vec![button(pos, true)]);
            draw(vec![egui::Event::PointerMoved(end)]);
            draw(vec![button(end, false)]);
        }
        assert_eq!(workspace.project().interface_position(tree.id, false), Some([34.0, 68.0]));
        assert_eq!(workspace.project().interface_position(tree.id, true), Some([599.0, 68.0]));
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("interface.menger");
        workspace.project().save(&path).unwrap();
        assert_eq!(super::super::Project::open(&path).unwrap().interface_position(tree.id, true), Some([599.0, 68.0]));
    }

    #[test]
    fn canvas_selects_on_press_and_finishes_every_wire_on_release() {
        let ctx = egui::Context::default();
        let mut workspace = GraphWorkspace::default();
        workspace.ensure_project();
        let tree = workspace.project().trees()[&workspace.active_tree.unwrap()].clone();
        let area = Id::new_v4();
        let source = tree.links[1].from;
        let input_a = tree.links[1].to;
        let input_b = tree.links[2].to;
        let other_source = tree.links[2].from;
        let removable = tree.nodes[2].id;
        let mut view = NodeView::default();
        let mut origin = Pos2::ZERO;
        let mut draw = |events| {
            let _ = ctx.run(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0))),
                events,
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    origin = ui.available_rect_before_wrap().min;
                    let current = workspace.project().trees()[&tree.id].clone();
                    workspace.canvas(area, &current, &mut view, ui);
                });
            });
            (origin, workspace.project().trees()[&tree.id].clone(), workspace.links.contains_key(&area), view.selection.clone())
        };
        let (origin, ..) = draw(vec![]);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        let cursor = |pos| egui::Event::PointerMoved(pos);
        let source_pos = origin + vec2(358.0, 38.0 + port_y(0));
        let other_source_pos = origin + vec2(358.0, 153.0 + port_y(0));
        let a_pos = origin + vec2(391.0, 38.0 + port_y(0));
        let b_pos = origin + vec2(391.0, 38.0 + port_y(1));
        let air = origin + vec2(500.0, 330.0);
        let link = |tree: &NodeTree, from, to| tree.links.contains(&Link { from, to });

        assert!(draw(vec![cursor(a_pos), button(a_pos, true)]).2);
        let during = draw(vec![cursor(b_pos)]);
        assert!(link(&during.1, source, input_a));
        let (_, moved, pending, _) = draw(vec![button(b_pos, false)]);
        assert!(!pending);
        assert!(!link(&moved, source, input_a));
        assert!(link(&moved, source, input_b));

        draw(vec![cursor(other_source_pos), button(other_source_pos, true)]);
        let (_, reconnected, pending, _) = draw(vec![cursor(a_pos), button(a_pos, false)]);
        assert!(!pending);
        assert!(link(&reconnected, other_source, input_a));
        draw(vec![cursor(b_pos), button(b_pos, true)]);
        let (_, removed, pending, _) = draw(vec![cursor(air), button(air, false)]);
        assert!(!pending);
        assert!(!link(&removed, source, input_b));

        draw(vec![cursor(source_pos), button(source_pos, true)]);
        assert!(!draw(vec![cursor(air), button(air, false)]).2);
        draw(vec![cursor(source_pos), button(source_pos, true)]);
        let outside = Pos2::new(950.0, 650.0);
        assert!(!draw(vec![cursor(outside), button(outside, false)]).2);
        assert!(draw(vec![cursor(source_pos), button(source_pos, true)]).2);
        assert!(!draw(vec![egui::Event::PointerGone]).2);
        assert!(!draw(vec![cursor(source_pos), button(source_pos, false)]).2);

        let (_, same_frame, pending, _) = draw(vec![
            cursor(source_pos), button(source_pos, true), cursor(b_pos), button(b_pos, false),
        ]);
        assert!(!pending);
        assert!(link(&same_frame, source, input_b));
        let (_, reassigned, pending, _) = draw(vec![
            cursor(b_pos), button(b_pos, true), cursor(other_source_pos), button(other_source_pos, false),
        ]);
        assert!(!pending);
        assert!(link(&reassigned, other_source, input_b));

        let body = origin + vec2(265.0, 153.0 + 30.0);
        assert_eq!(draw(vec![cursor(body), button(body, true)]).3, [removable]);
        draw(vec![button(body, false)]);
        let (_, deleted, _, selection) = draw(vec![egui::Event::Key {
            key: egui::Key::Delete, physical_key: None, pressed: true,
            repeat: false, modifiers: egui::Modifiers::NONE,
        }]);
        assert!(deleted.nodes.iter().all(|node| node.id != removable));
        assert!(selection.is_empty());
    }

    #[test]
    fn wheel_zooms_over_a_node_after_focus_returns_without_a_click() {
        let ctx = egui::Context::default();
        let mut workspace = GraphWorkspace::default();
        workspace.ensure_project();
        let tree = workspace.project().trees()[&workspace.active_tree.unwrap()].clone();
        let area = Id::new_v4();
        let mut view = NodeView::default();
        let mut draw = |events, focused| {
            let mut origin = Pos2::ZERO;
            let _ = ctx.run(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0))),
                events,
                focused,
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    origin = ui.available_rect_before_wrap().min;
                    workspace.canvas(area, &tree, &mut view, ui);
                });
            });
            (origin, view.zoom, vec2(view.offset[0], view.offset[1]))
        };
        let (origin, _, _) = draw(vec![], true);
        let anchor = vec2(250.0, 56.0);
        let point = origin + anchor;
        draw(vec![egui::Event::PointerMoved(point)], true);
        draw(vec![egui::Event::WindowFocused(false), egui::Event::PointerGone], false);
        let wheel = || egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, 80.0), modifiers: egui::Modifiers::NONE,
        };
        let (_, zoom, offset) = draw(vec![
            egui::Event::WindowFocused(true), egui::Event::PointerMoved(point), wheel(),
        ], true);
        assert!(zoom > 1.0);
        assert!((offset + anchor * zoom - anchor).length() < 0.001);
        assert_eq!(draw(vec![egui::Event::PointerMoved(Pos2::new(960.0, 60.0)), wheel()], true).1, zoom);
    }

    #[test]
    fn wheel_over_inline_parameter_changes_its_value_without_zooming() {
        let ctx = egui::Context::default();
        let mut workspace = GraphWorkspace::default();
        workspace.ensure_project();
        let id = workspace.active_tree.unwrap();
        let mut view = NodeView::default();
        let area = Id::new_v4();
        let mut draw = |events| {
            let mut origin = Pos2::ZERO;
            let _ = ctx.run(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0))),
                events,
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    origin = ui.available_rect_before_wrap().min;
                    let tree = workspace.project().trees()[&id].clone();
                    workspace.canvas(area, &tree, &mut view, ui);
                });
            });
            (origin, workspace.project().trees()[&id].parameters[0].default.clone(), view.zoom)
        };
        let (origin, previous, _) = draw(vec![]);
        assert_eq!(previous, serde_json::json!(0.75));
        let pointer = origin + vec2(255.0, 216.0);
        let (_, current, zoom) = draw(vec![
            egui::Event::PointerMoved(pointer),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line, delta: vec2(0.0, 1.0), modifiers: egui::Modifiers::SHIFT,
            },
        ]);
        assert_eq!(current, serde_json::json!(0.76));
        assert_eq!(zoom, 1.0);
    }

    #[test]
    fn node_header_locks_values_and_group_shortcuts_navigate_the_canvas() {
        let ctx = egui::Context::default();
        let mut workspace = GraphWorkspace::default();
        workspace.ensure_project();
        let id = workspace.active_tree.unwrap();
        let radius = workspace.project().trees()[&id].nodes[2].id;
        let area = Id::new_v4();
        let mut view = NodeView::default();
        let mut draw = |events| {
            let mut origin = Pos2::ZERO;
            let _ = ctx.run(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0))),
                events, ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    origin = ui.available_rect_before_wrap().min;
                    let id = view.retain_valid_nodes(workspace.project().trees(), Some(id)).unwrap();
                    let tree = workspace.project().trees()[&id].clone();
                    workspace.canvas(area, &tree, &mut view, ui);
                });
            });
            let root = workspace.project().trees()[&id].clone();
            (origin, root, view.clone())
        };
        let (origin, _, _) = draw(vec![]);
        let lock = origin + vec2(346.0, 165.0);
        let pointer = origin + vec2(255.0, 216.0);
        let input_lock = origin + vec2(159.0, 50.0);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        let key = |key, modifiers| egui::Event::Key {
            key, physical_key: None, pressed: true, repeat: false, modifiers,
        };
        draw(vec![egui::Event::PointerMoved(input_lock), button(input_lock, true)]);
        assert!(draw(vec![button(input_lock, false)]).1.node_locks.contains(&NodeLock::Inputs));
        draw(vec![egui::Event::PointerMoved(lock), button(lock, true)]);
        assert!(draw(vec![button(lock, false)]).1.node_locks.contains(&NodeLock::Node(radius)));
        let (_, tree, view) = draw(vec![egui::Event::PointerMoved(pointer), egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line, delta: vec2(0.0, 1.0), modifiers: egui::Modifiers::NONE,
        }]);
        assert_eq!(tree.parameters[0].default, serde_json::json!(0.75));
        let updated_lock = origin + vec2(view.offset[0], view.offset[1]) + vec2(346.0, 165.0) * view.zoom;
        draw(vec![egui::Event::PointerMoved(updated_lock), button(updated_lock, true)]);
        assert!(!draw(vec![button(updated_lock, false)]).1.node_locks.contains(&NodeLock::Node(radius)));
        let (_, grouped, view) = draw(vec![key(egui::Key::G, egui::Modifiers::CTRL)]);
        let group = view.selection[0];
        assert!(grouped.nodes.iter().any(|node| node.id == group && matches!(node.kind, NodeKind::Group { .. })));
        assert_eq!(draw(vec![key(egui::Key::Tab, egui::Modifiers::NONE)]).2.group_path, [group]);
        assert!(draw(vec![key(egui::Key::Tab, egui::Modifiers::CTRL)]).2.group_path.is_empty());
    }

    #[test]
    fn exposed_group_defaults_and_instance_values_are_live_in_the_render_shader() {
        let mut workspace = GraphWorkspace::default();
        workspace.ensure_project();
        let original = workspace.project().trees()[&workspace.active_tree.unwrap()].clone();
        let parameter = original.parameters[0].id;
        assert!(workspace.expose_parameter((*original).clone(), parameter));
        let child = workspace.project().trees()[&original.id].clone();
        let radius = child.interface.inputs[1].id;
        let mut parent = NodeTree::new("Two spheres");
        let position = port("Position", PortShape::Vector(3));
        let distance = port("Distance", PortShape::Scalar);
        parent.interface.inputs.push(position.clone());
        parent.interface.outputs.push(distance.clone());
        parent.contract = OutputContract::DistanceField {
            position: position.id, distance: distance.id, signed: true, guarantee: DistanceGuarantee::Exact,
        };
        let min = operation_node(Builtin::Min);
        let NodeKind::Operation { interface, .. } = &min.kind else { unreachable!() };
        let instances = [new_node("A", NodeKind::Group { tree: child.id }), new_node("B", NodeKind::Group { tree: child.id })];
        for (index, node) in instances.iter().enumerate() {
            parent.links.extend([
                Link { from: Endpoint::Input { port: position.id }, to: Endpoint::Node { node: node.id, port: child.interface.inputs[0].id } },
                Link { from: Endpoint::Node { node: node.id, port: child.interface.outputs[0].id }, to: Endpoint::Node { node: min.id, port: interface.inputs[index].id } },
            ]);
        }
        parent.links.push(Link { from: Endpoint::Node { node: min.id, port: interface.outputs[0].id }, to: Endpoint::Output { port: distance.id } });
        let instance = instances[0].id;
        parent.nodes.extend(instances);
        parent.nodes.push(min);
        assert!(workspace.apply([Edit::PutTree(parent.clone()), Edit::SelectRenderTree(Some(parent.id))]));
        let original = workspace.project().clone();
        let mut recipe = crate::graph_render::Recipe::compile(&original, parent.id).unwrap();
        assert_eq!(recipe.parameters[..2], [0.75, 0.75]);
        parent.input_values.entry(instance).or_default().insert(radius, serde_json::json!(1.25));
        assert!(workspace.apply([Edit::PutTree(parent.clone())]));
        let edited = workspace.project();
        assert!(original.has_same_render_structure(edited));
        assert_eq!(recipe.refresh_parameters(edited), Some(true));
        assert!(recipe.parameters[..2].contains(&0.75));
        assert!(recipe.parameters[..2].contains(&1.25));
        let rebuilt = crate::graph_render::Recipe::compile(edited, parent.id).unwrap();
        assert_eq!(recipe.source, rebuilt.source);
        let program = mengervibes::math_graph::lower(edited.trees(), parent.id, Precision::Fp32).unwrap();
        let field = mengervibes::math_graph::cpu::DistanceField::prepare(program, 4096).unwrap();
        assert!((field.sample([3.0, 0.0, 0.0]).unwrap() - 1.75).abs() < 0.0001);
    }

    #[test]
    fn mutation_factor_wheel_stops_at_both_bounds() {
        let ctx = egui::Context::default();
        let mut workspace = GraphWorkspace::default();
        workspace.ensure_project();
        let id = workspace.active_tree.unwrap();
        let mut view = NodeView::default();
        workspace.place_library_item(id, LibraryItem::Fractal(FractalTemplate::Mutation), [200.0, 100.0], &mut view);
        let node = view.selection[0];
        let parent = &workspace.project().trees()[&id];
        let group = parent.nodes.iter().find(|entry| entry.id == node).unwrap();
        let definition = &workspace.project().trees()[&subgroup(&group.kind).unwrap()];
        let factor = definition.interface.inputs[2].clone();
        let mut draw = |events| {
            let _ = ctx.run(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(320.0, 140.0))),
                events,
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    workspace.inline_input(ui, id, node, factor.id, &factor.name, &factor.shape);
                });
            });
            workspace.project().trees()[&id].input_values.get(&node)
                .and_then(|values| values.get(&factor.id)).and_then(serde_json::Value::as_f64).unwrap_or(0.5)
        };
        draw(vec![]);
        let pointer = egui::pos2(100.0, 16.0);
        for (delta, expected) in [(1.0, 1.0), (1.0, 1.0), (-1.0, 0.0), (-1.0, 0.0)] {
            assert_eq!(draw(vec![
                egui::Event::PointerMoved(pointer),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: vec2(0.0, delta),
                    modifiers: egui::Modifiers::CTRL,
                },
            ]), expected);
        }
    }

    #[test]
    fn library_menger_is_a_reusable_group_with_exposed_controls() {
        let mut workspace = GraphWorkspace::default();
        workspace.ensure_project();
        let root = NodeTree::new("Fractal");
        let id = root.id;
        assert!(workspace.apply([Edit::PutTree(root)]));
        let mut view = NodeView::default();
        let preset = FractalTemplate::Menger { depth: 6, width: 0.9, rotation: [3.0, 0.0, 0.0] };
        workspace.place_library_item(id, LibraryItem::Fractal(preset), [220.0, 60.0], &mut view);
        let parent = &workspace.project().trees()[&id];
        assert_eq!(parent.links.len(), 2);
        let NodeKind::Group { tree: child } = parent.nodes[0].kind else { panic!("Menger group") };
        let definition = &workspace.project().trees()[&child];
        assert!(definition.interface.inputs.iter().any(|port| port.name == "Initial cell size"));
        let depth = definition.interface.inputs.iter().find(|port| port.name == "Depth").unwrap();
        assert_eq!(definition.input_defaults[&depth.id], serde_json::json!(6));
        assert_eq!(definition.node_locks.len(), 2);
        let recipe = crate::graph_render::Recipe::compile(workspace.project(), id).unwrap();
        assert!(recipe.parameters.iter().any(|word| word.to_bits() == 6));
        let original_count = workspace.project().trees().len();
        workspace.place_library_item(id, LibraryItem::Fractal(preset), [430.0, 60.0], &mut view);
        assert_eq!(workspace.project().trees().len(), original_count);
        assert!(matches!(workspace.project().trees()[&id].nodes[1].kind, NodeKind::Group { tree } if tree == child));
    }

    #[test]
    fn sidebar_can_resize_hide_and_reopen_without_losing_its_width() {
        let ctx = egui::Context::default();
        let mut workspace = GraphWorkspace::default();
        workspace.ensure_project();
        let tree = workspace.project().trees()[&workspace.active_tree.unwrap()].clone();
        let area = Id::new_v4();
        let mut view = NodeView::default();
        let mut draw = |events| {
            workspace.canvas_rects.clear();
            let _ = ctx.run(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 700.0))),
                events,
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    workspace.editor_columns(area, &tree, &mut view, ui, false, &crate::App::default());
                });
            });
            (workspace.canvas_rects[0].1, view.panel_widths, view.hidden_panels)
        };
        let (initial, ..) = draw(vec![]);
        let click = |pos, pressed| egui::Event::PointerButton {
            pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        let gutter = initial.left() - 9.0;
        let handle = egui::pos2(gutter, initial.top() + 110.0);
        draw(vec![egui::Event::PointerMoved(handle), click(handle, true)]);
        let end = handle + vec2(44.0, 0.0);
        draw(vec![egui::Event::PointerMoved(end)]);
        let (resized, widths, _) = draw(vec![click(end, false)]);
        assert_eq!(widths[0], Some(229.0));
        assert_eq!(resized.left() - initial.left(), 44.0);

        let toggle = egui::pos2(resized.left() - 9.0, resized.top() + 10.0);
        draw(vec![egui::Event::PointerMoved(toggle), click(toggle, true)]);
        let (_, _, hidden) = draw(vec![click(toggle, false)]);
        assert!(hidden[0]);
        let (closed, ..) = draw(vec![]);
        let toggle = egui::pos2(closed.left() - 9.0, closed.top() + 10.0);
        draw(vec![egui::Event::PointerMoved(toggle), click(toggle, true)]);
        let (_, _, hidden) = draw(vec![click(toggle, false)]);
        assert!(!hidden[0]);
        assert_eq!(draw(vec![]).0, resized);
    }

    #[test]
    fn continuous_motion_pans_for_middle_drag_and_only_outward_at_wire_edges() {
        let area = Id::new_v4();
        let rect = Rect::from_min_max(egui::pos2(10.0, 10.0), egui::pos2(150.0, 120.0));
        let mut workspace = GraphWorkspace::default();
        workspace.canvas_rects.push((area, rect));
        let edge = PhysicalPosition::new(294.0, 100.0);
        workspace.canvas_grab = Some(CanvasGrab { area, origin: edge, confined: false, mode: GrabMode::Pan });
        assert!(workspace.canvas_motion((80.0, -30.0), 2.0));
        assert_eq!(workspace.pending_pan.take(), Some((area, vec2(40.0, -15.0))));
        workspace.canvas_grab.as_mut().unwrap().mode = GrabMode::Wire;
        workspace.cursor_position = Some(edge);
        assert!(workspace.canvas_motion((80.0, -30.0), 2.0));
        assert_eq!(workspace.pending_pan.take(), Some((area, vec2(-40.0, 0.0))));
        assert!(workspace.canvas_motion((-80.0, -30.0), 2.0));
        assert_eq!(workspace.pending_pan.take(), Some((area, Vec2::ZERO)));
    }

    #[test]
    fn library_drag_places_a_constant_on_the_canvas() {
        let ctx = egui::Context::default();
        let mut workspace = GraphWorkspace::default();
        workspace.ensure_project();
        let tree = workspace.project().trees()[&workspace.active_tree.unwrap()].clone();
        let area = Id::new_v4();
        let mut view = NodeView::default();
        let mut draw = |events| ctx.run(egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 700.0))),
            events,
            ..Default::default()
        }, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                workspace.editor_columns(area, &tree, &mut view, ui, false, &crate::App::default());
            });
        });
        draw(vec![]);
        let frame = draw(vec![]);
        let labels: Vec<_> = frame.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some(text.galley.text()),
            _ => None,
        }).collect();
        for label in ["Nodes", "Add input", "Add output", "Add parameter", "Distance field"] {
            assert!(labels.contains(&label), "Missing Nodes control: {label}");
        }
        assert!(!labels.contains(&"Tree settings"));
        let socket_colors: Vec<_> = frame.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Circle(circle) => Some(circle.fill),
            _ => None,
        }).collect();
        let vector = socket_color(&PortShape::Vector(3));
        let scalar = socket_color(&PortShape::Scalar);
        assert_ne!(vector, scalar);
        assert!(socket_colors.contains(&vector));
        assert!(socket_colors.contains(&scalar));
        let start = frame.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == "Constant" => Some(text.visual_bounding_rect().center()),
            _ => None,
        }).unwrap();
        let button = |pos, pressed| egui::Event::PointerButton {
            pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        draw(vec![egui::Event::PointerMoved(start), button(start, true)]);
        let dest = egui::pos2(490.0, 260.0);
        draw(vec![egui::Event::PointerMoved(dest)]);
        draw(vec![button(dest, false)]);
        let placed = workspace.project().trees()[&tree.id].nodes.last().unwrap();
        assert_eq!(placed.name, "Constant");
        assert_eq!(view.selection, [placed.id]);
        assert!(workspace.project().node_position(tree.id, placed.id).is_some());
    }
}

impl GraphWorkspace {
    pub(crate) fn track_cursor(
        &mut self, window: &Window, mut position: PhysicalPosition<f64>, scale: f32,
    ) -> PhysicalPosition<f64> {
        if let Some(grab) = &self.canvas_grab
            && grab.mode == GrabMode::Wire
            && let Some((_, bounds)) = self.canvas_rects.iter().find(|(area, _)| *area == grab.area)
        {
            let bounds = bounds.shrink((bounds.width().min(bounds.height()) * 0.1).min(3.0));
            let scale = f64::from(scale);
            let clamp_axis = |value: f64, min: f32, max: f32| {
                let min = (f64::from(min) * scale).ceil();
                let max = (f64::from(max) * scale).floor();
                if min <= max { value.clamp(min, max) } else { value }
            };
            let clamped = PhysicalPosition::new(clamp_axis(position.x, bounds.left(), bounds.right()),
                clamp_axis(position.y, bounds.top(), bounds.bottom()));
            if clamped != position && window.set_cursor_position(clamped).is_ok() {
                position = clamped;
            }
        }
        self.cursor_position = Some(position);
        position
    }

    pub(crate) fn begin_canvas_grab(&mut self, window: &Window, ctx: &egui::Context) -> bool {
        if self.canvas_grab.is_some() {
            return false;
        }
        let Some(origin) = self.cursor_position else { return false };
        let point = origin.to_logical::<f32>(f64::from(ctx.pixels_per_point()));
        let point = egui::pos2(point.x, point.y);
        if !ctx.layer_id_at(point).is_none_or(|layer| layer.order == egui::Order::Background) {
            return false;
        }
        let Some(&(area, _)) = self.canvas_rects.iter().find(|(_, rect)| rect.contains(point)) else {
            return false;
        };
        self.grab_cursor(window, area, origin, GrabMode::Pan);
        true
    }

    fn grab_cursor(&mut self, window: &Window, area: Id, origin: PhysicalPosition<f64>, mode: GrabMode) {
        let confined = (mode != GrabMode::Wire && window.set_cursor_grab(CursorGrabMode::Locked).is_ok())
            || window.set_cursor_grab(CursorGrabMode::Confined).is_ok();
        if mode != GrabMode::Wire {
            window.set_cursor_visible(false);
        }
        self.canvas_grab = Some(CanvasGrab { area, origin, confined, mode });
    }

    pub(crate) fn begin_graph_drag(&mut self, window: &Window) {
        if self.canvas_grab.is_some() {
            return;
        }
        if let (Some(drag), Some(origin)) = (&mut self.node_drag, self.cursor_position)
            && !drag.continuous
        {
            drag.continuous = true;
            let area = drag.area;
            self.grab_cursor(window, area, origin, GrabMode::Node);
        } else if let Some(origin) = self.cursor_position
            && let Some(area) = self.links.keys().next().copied().or(self.scene_view.wire_area)
        {
            self.grab_cursor(window, area, origin, GrabMode::Wire);
        }
    }

    pub(crate) fn canvas_grabbing(&self) -> bool {
        self.canvas_grab.is_some()
    }

    pub(crate) fn hide_grab_cursor(&self) -> bool {
        self.canvas_grab.as_ref().is_some_and(|grab| grab.mode != GrabMode::Wire)
    }

    pub(crate) fn end_graph_drag(&mut self, window: &Window) {
        if let Some(grab) = &self.canvas_grab
            && grab.mode != GrabMode::Pan
        {
            let restore = grab.mode == GrabMode::Node;
            self.end_canvas_grab(window, restore);
        }
    }

    pub(crate) fn end_pan_grab(&mut self, window: &Window) -> bool {
        self.canvas_grab.as_ref().is_some_and(|grab| grab.mode == GrabMode::Pan)
            && self.end_canvas_grab(window, true)
    }

    pub(crate) fn end_canvas_grab(&mut self, window: &Window, restore_cursor: bool) -> bool {
        let Some(grab) = self.canvas_grab.take() else { return false };
        if grab.confined {
            let _ = window.set_cursor_grab(CursorGrabMode::None);
        }
        if restore_cursor {
            let _ = window.set_cursor_position(grab.origin);
            self.cursor_position = Some(grab.origin);
        }
        window.set_cursor_visible(true);
        true
    }

    pub(crate) fn forget_cursor(&mut self, window: &Window) {
        self.cursor_position = None;
        if self.canvas_grab.as_ref().is_some_and(|grab| !grab.confined) {
            self.end_canvas_grab(window, false);
        }
    }

    pub(crate) fn canvas_motion(&mut self, delta: (f64, f64), pixels_per_point: f32) -> bool {
        let Some(grab) = &self.canvas_grab else { return false };
        let mut delta = vec2(delta.0 as f32, delta.1 as f32) / pixels_per_point;
        if grab.mode == GrabMode::Node {
            if let Some(drag) = &mut self.node_drag {
                let movement = delta / drag.zoom;
                drag.position[0] += movement.x;
                drag.position[1] += movement.y;
            }
            return true;
        }
        if grab.mode == GrabMode::Wire {
            let Some(position) = self.cursor_position else { return true };
            let Some((_, rect)) = self.canvas_rects.iter().find(|(area, _)| *area == grab.area) else { return true };
            let point = position.to_logical::<f32>(f64::from(pixels_per_point));
            let edge = 6.0;
            let outward = |position: f32, delta: f32, min: f32, max: f32| {
                if position <= min + edge && delta < 0.0 || position >= max - edge && delta > 0.0 {
                    -delta
                } else {
                    0.0
                }
            };
            delta = vec2(
                outward(point.x, delta.x, rect.left(), rect.right()),
                outward(point.y, delta.y, rect.top(), rect.bottom()),
            );
        }
        let pending = self.pending_pan.get_or_insert((grab.area, Vec2::ZERO));
        if pending.0 != grab.area {
            *pending = (grab.area, Vec2::ZERO);
        }
        pending.1 += delta;
        true
    }

    pub(super) fn node_panel(&mut self, area: &Area, ui: &mut Ui, app: &crate::App) {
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

    pub(super) fn remove_node(&mut self, tree: &NodeTree, node: Id) -> bool {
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

    pub(super) fn tree_selector(&self, ui: &mut Ui, salt: &str, current: &mut Option<Id>) {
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

    fn editor_columns(&mut self, area: Id, tree: &Arc<NodeTree>, view: &mut NodeView, ui: &mut Ui, fit: bool, app: &crate::App) {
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

    fn place_library_item(&mut self, tree: Id, item: LibraryItem, position: [f32; 2], view: &mut NodeView) {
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

    fn make_group(&mut self, tree: &NodeTree, view: &mut NodeView) -> bool {
        let cards = self.cards(tree);
        let sockets = cards.iter().flat_map(|card| card.inputs.iter().chain(&card.outputs))
            .map(|socket| (socket.endpoint, port(&socket.name, socket.shape.clone()))).collect();
        let positions = cards.iter().filter_map(|card| card.node.map(|id| (id, card.position))).collect();
        self.group_selection(tree, view, &sockets, &positions)
    }

    fn canvas(&mut self, area: Id, tree: &Arc<NodeTree>, view: &mut NodeView, ui: &mut Ui) {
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

    fn inline_input(&mut self, ui: &mut Ui, tree: Id, node: Id, port: Id, name: &str, shape: &PortShape) {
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

    fn cards(&self, tree: &NodeTree) -> Vec<Card> {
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

pub(super) fn study_tree_edits(tree: NodeTree) -> Vec<Edit<'static>> {
    let mut columns = HashMap::new();
    let mut rows = HashMap::new();
    let mut positions = Vec::new();
    for node in &tree.nodes {
        let column = tree.links.iter().filter_map(|link| {
            match (link.from, link.to) {
                (Endpoint::Node { node: from, .. }, Endpoint::Node { node: to, .. }) if to == node.id => {
                    columns.get(&from).map(|column| *column + 1)
                }
                _ => None,
            }
        }).max().unwrap_or(0);
        columns.insert(node.id, column);
        let row = rows.entry(column).or_insert(0);
        positions.push(Edit::SetNodePosition {
            tree: tree.id,
            node: node.id,
            position: [215.0 + column as f32 * 205.0, 38.0 + *row as f32 * 128.0],
        });
        *row += 1;
    }
    let next = columns.values().max().map_or(0, |column| *column + 1);
    positions.push(Edit::SetInterfacePosition {
        tree: tree.id, output: true, position: [215.0 + next as f32 * 205.0, 38.0],
    });
    let mut edits = vec![Edit::PutTree(tree)];
    edits.extend(positions);
    edits
}

fn socket_color(shape: &PortShape) -> Color32 {
    use MathType as Typed;
    let [red, green, blue] = match shape {
        PortShape::Boolean | PortShape::Typed(Typed::Bool) => [242, 127, 121],
        PortShape::Integer | PortShape::Typed(Typed::I32 | Typed::I64) => [121, 214, 126],
        PortShape::Scalar | PortShape::Typed(Typed::Float { .. }) => [111, 174, 242],
        PortShape::Vector(_) | PortShape::Typed(Typed::Vector { .. }) => [182, 148, 246],
        PortShape::Matrix { .. } | PortShape::Typed(Typed::Matrix { .. }) => [235, 140, 207],
        PortShape::Typed(Typed::Complex { .. }) => [247, 180, 100],
        PortShape::Typed(Typed::Quaternion { .. }) => [101, 219, 213],
        PortShape::Typed(Typed::Record { .. }) => [224, 213, 121],
        PortShape::Named(_) => [178, 182, 190],
    };
    Color32::from_rgb(red, green, blue)
}

pub(super) fn edit_json(ui: &mut Ui, label: &str, value: &mut serde_json::Value, shape: &PortShape) -> bool {
    let id = ui.id().with(label);
    if !ui.is_enabled() {
        ui.data_mut(|data| data.remove::<String>(id));
        ui.text_edit_singleline(&mut value.to_string());
        return false;
    }
    let mut draft = ui
        .data_mut(|state| state.get_temp::<String>(id))
        .unwrap_or_else(|| value.to_string());
    let response = ui.text_edit_singleline(&mut draft).on_hover_text(label);
    let wheel = crate::numeric_wheel::json_step(ui, &response, &mut draft, shape, None);
    if response.changed() {
        ui.data_mut(|state| state.insert_temp(id, draft.clone()));
    }
    if wheel || response.lost_focus()
        || (response.has_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)))
    {
        if let Ok(candidate) = serde_json::from_str(&draft) {
            ui.data_mut(|state| state.remove::<String>(id));
            *value = candidate;
            return true;
        }
        ui.label("Enter a JSON value.");
    }
    false
}

pub(super) fn edit_port(ui: &mut Ui, port: &mut Port) -> bool {
    ui.push_id(port.id, |ui| {
        let edited = ui.text_edit_singleline(&mut port.name).changed();
        edit_shape(ui, &mut port.shape) || edited
    })
    .inner
}

fn edit_shape(ui: &mut Ui, shape: &mut PortShape) -> bool {
    let previous = shape.clone();
    egui::ComboBox::from_id_salt("shape")
        .selected_text(format!("{shape:?}"))
        .show_ui(ui, |ui| {
            for (label, ty) in [
                ("Scalar", PortShape::Scalar),
                ("Boolean", PortShape::Boolean),
                ("Integer", PortShape::Integer),
                ("Vector", PortShape::Vector(3)),
                (
                    "Matrix",
                    PortShape::Matrix {
                        rows: 3,
                        columns: 3,
                    },
                ),
                (
                    "FP32",
                    PortShape::Typed(MathType::Float {
                        precision: Precision::Fp32,
                    }),
                ),
                (
                    "FP64",
                    PortShape::Typed(MathType::Float {
                        precision: Precision::Fp64,
                    }),
                ),
            ] {
                ui.selectable_value(shape, ty, label);
            }
        });
    match shape {
        PortShape::Vector(n) => {
            crate::numeric_wheel::drag(ui, n, 1..=u32::MAX, 1.0, |field| field.prefix("Size "));
        }
        PortShape::Matrix { rows, columns } => {
            crate::numeric_wheel::drag(ui, rows, 1..=u32::MAX, 1.0, |field| field.prefix("Rows "));
            crate::numeric_wheel::drag(ui, columns, 1..=u32::MAX, 1.0, |field| field.prefix("Columns "));
        }
        _ => {}
    }
    *shape != previous
}

fn port_y(index: usize) -> f32 {
    31.0 + index as f32 * 20.0
}
fn draw_lock(painter: &egui::Painter, center: Pos2, zoom: f32, locked: bool, color: Color32) {
    let point = |x, y| center + vec2(x, y) * zoom;
    let stroke = Stroke::new(zoom.max(0.7), color);
    let shackle = vec![point(-2.8, 0.0), point(-2.8, -2.8), point(-1.6, -4.3),
        point(1.6, -4.3), point(2.8, -2.8), point(2.8, if locked { 0.0 } else { -1.6 })];
    painter.add(egui::Shape::line(shackle, stroke));
    let body = Rect::from_min_max(point(-4.5, -0.25), point(4.5, 5.0));
    painter.rect_stroke(body, zoom, stroke, egui::StrokeKind::Inside);
}

fn wire(painter: &egui::Painter, a: Pos2, b: Pos2, color: Color32) {
    let bend = (b.x - a.x).abs().mul_add(0.40, 12.0);
    painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
        [a, a + vec2(bend, 0.0), b - vec2(bend, 0.0), b],
        false,
        Color32::TRANSPARENT,
        Stroke::new(1.7_f32, color),
    ));
}

struct Card {
    node: Option<Id>,
    position: [f32; 2],
    title: String,
    inline: bool,
    open_inputs: Vec<(Id, String, PortShape)>,
    inputs: Vec<Socket>,
    outputs: Vec<Socket>,
}

impl Card {
    fn target(&self) -> CardTarget {
        self.node.map_or(CardTarget::Interface { output: self.title == OUTPUT_NODE }, CardTarget::Node)
    }

    fn height(&self) -> f32 {
        38.0 + self.inputs.len().max(self.outputs.len()) as f32 * 20.0
            + self.footer_height()
    }

    fn footer_height(&self) -> f32 {
        (usize::from(self.inline) + self.open_inputs.len()) as f32 * 26.0
    }
}

enum InlineValue {
    Literal(serde_json::Value),
    Parameter(Id, serde_json::Value),
    Iterations(u32),
}

pub(super) fn subgroup(kind: &NodeKind) -> Option<Id> {
    match *kind {
        NodeKind::Group { tree } => Some(tree),
        NodeKind::Iterate { body, .. } => Some(body),
        _ => None,
    }
}

pub(super) fn is_mutation_factor(tree: &NodeTree, socket: Endpoint) -> bool {
    let is_factor_input = |socket| {
        let Endpoint::Node { node, port } = socket else { return false };
        tree.nodes.iter().find(|entry| entry.id == node).is_some_and(|entry| {
            matches!(&entry.kind, NodeKind::Operation { opcode, interface }
                if opcode == Builtin::Mutation.opcode()
                    && interface.inputs.get(2).is_some_and(|input| input.id == port))
        })
    };
    match socket {
        Endpoint::Input { .. } => tree.links.iter().any(|link| link.from == socket && is_factor_input(link.to)),
        _ => is_factor_input(socket),
    }
}

pub(super) fn clamp_mutation_factor(value: serde_json::Value) -> serde_json::Value {
    match value.as_f64() {
        Some(number) if !(0.0..=1.0).contains(&number) => serde_json::json!(number.clamp(0.0, 1.0)),
        _ => value,
    }
}

fn loop_interface(interface: &Interface) -> Option<(Vec<LoopState>, Option<Id>)> {
    let next = interface.outputs.first()?;
    let input = interface.inputs.first()?;
    if next.shape != input.shape {
        return None;
    }
    let stop = match &interface.outputs[1..] {
        [] => None,
        [port]
            if matches!(
                port.shape,
                PortShape::Boolean | PortShape::Typed(MathType::Bool)
            ) =>
        {
            Some(port.id)
        }
        _ => return None,
    };
    Some((
        vec![LoopState {
            input: input.id,
            next: next.id,
        }],
        stop,
    ))
}

pub(super) fn port(name: &str, shape: PortShape) -> Port {
    Port {
        id: Id::new_v4(),
        name: name.into(),
        shape,
    }
}
fn new_node(name: &str, kind: NodeKind) -> Node {
    Node {
        id: Id::new_v4(),
        name: name.into(),
        kind,
    }
}
fn label(op: Builtin) -> &'static str {
    if op == Builtin::Observe {
        return "Evaluation probe";
    }
    if op == Builtin::NegativeRadiansPerDegree {
        return "Inverse radians per degree";
    }
    if op == Builtin::IntegerZero {
        return "Integer zero";
    }
    op.opcode().strip_prefix("math.").unwrap_or(op.opcode())
}

fn operation_node(op: Builtin) -> Node {
    use Builtin::*;
    use PortShape::{Boolean as B, Scalar as S, Vector as V};
    let (inputs, outputs) = match op {
        Add | Subtract | Multiply | Divide | Min | Max => (vec![S, S], vec![S]),
        Negate | Abs | Sqrt | Sin | Cos | Floor | Observe => (vec![S], vec![S]),
        NegativeRadiansPerDegree => (vec![], vec![S]),
        IntegerZero => (vec![], vec![PortShape::Integer]),
        Equal | Less => (vec![S, S], vec![B]),
        And | Or => (vec![B, B], vec![B]),
        Not => (vec![B], vec![B]),
        Select => (vec![B, S, S], vec![S]),
        Dot => (vec![V(3), V(3)], vec![S]),
        Length => (vec![V(3)], vec![S]),
        Scale => (vec![V(3), S], vec![V(3)]),
        Cast => (
            vec![PortShape::Typed(MathType::Float {
                precision: Precision::Fp32,
            })],
            vec![PortShape::Typed(MathType::Float {
                precision: Precision::Fp64,
            })],
        ),
        Construct => (vec![S, S, S], vec![V(3)]),
        Decompose => (vec![V(3)], vec![S, S, S]),
        Mutation | Mandelbulb | Mandelbox | Kifs | AmazingSurface | PseudoKleinian | Sierpinski | FourBranch => {
            unreachable!("fractal and mutation nodes use preset group definitions");
        }
    };
    let names = if op == Builtin::Select {
        ["Condition", "True", "False"]
    } else {
        ["A", "B", "C"]
    };
    let interface = Interface {
        inputs: inputs
            .into_iter()
            .enumerate()
            .map(|(i, shape)| port(names[i], shape))
            .collect(),
        outputs: outputs
            .into_iter()
            .enumerate()
            .map(|(i, shape)| port(["Value", "Y", "Z"][i], shape))
            .collect(),
    };
    new_node(
        label(op),
        NodeKind::Operation {
            opcode: op.opcode().into(),
            interface,
        },
    )
}

pub(super) fn is_vec3(shape: &PortShape) -> bool {
    matches!(
        shape,
        PortShape::Vector(3) | PortShape::Typed(MathType::Vector { size: 3, .. })
    )
}

pub(crate) fn demo_tree() -> NodeTree {
    let mut tree = NodeTree::new("Sphere distance");
    let point = port("Position", PortShape::Vector(3));
    let distance = port("Distance", PortShape::Scalar);
    let radius = Parameter {
        id: Id::new_v4(),
        name: "Radius".into(),
        shape: PortShape::Scalar,
        default: serde_json::json!(0.75),
        description: "Radius in world units.".into(),
    };
    let radius_port = port("Radius", PortShape::Scalar);
    let radius_node = new_node(
        "Radius",
        NodeKind::Parameter {
            output: radius_port.clone(),
            parameter: radius.id,
        },
    );
    let length = operation_node(Builtin::Length);
    let subtract = operation_node(Builtin::Subtract);
    let socket = |node: &Node, port: &Port| Endpoint::Node {
        node: node.id,
        port: port.id,
    };
    let NodeKind::Operation { interface: len, .. } = &length.kind else {
        unreachable!()
    };
    let NodeKind::Operation { interface: sub, .. } = &subtract.kind else {
        unreachable!()
    };
    tree.links = vec![
        Link {
            from: Endpoint::Input { port: point.id },
            to: socket(&length, &len.inputs[0]),
        },
        Link {
            from: socket(&length, &len.outputs[0]),
            to: socket(&subtract, &sub.inputs[0]),
        },
        Link {
            from: socket(&radius_node, &radius_port),
            to: socket(&subtract, &sub.inputs[1]),
        },
        Link {
            from: socket(&subtract, &sub.outputs[0]),
            to: Endpoint::Output { port: distance.id },
        },
    ];
    tree.contract = OutputContract::DistanceField {
        position: point.id,
        distance: distance.id,
        signed: true,
        guarantee: DistanceGuarantee::Exact,
    };
    tree.interface = Interface {
        inputs: vec![point],
        outputs: vec![distance],
    };
    tree.parameters.push(radius);
    tree.nodes.extend([length, subtract, radius_node]);
    tree
}
