use super::*;

pub(in crate::graph_workspace) fn study_tree_edits(tree: NodeTree) -> Vec<Edit<'static>> {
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

pub(super) fn socket_color(shape: &PortShape) -> Color32 {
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

pub(in crate::graph_workspace) fn edit_json(ui: &mut Ui, label: &str, value: &mut serde_json::Value, shape: &PortShape) -> bool {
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

pub(in crate::graph_workspace) fn edit_port(ui: &mut Ui, port: &mut Port) -> bool {
    ui.push_id(port.id, |ui| {
        let edited = ui.text_edit_singleline(&mut port.name).changed();
        edit_shape(ui, &mut port.shape) || edited
    })
    .inner
}

pub(super) fn edit_shape(ui: &mut Ui, shape: &mut PortShape) -> bool {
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

pub(super) fn port_y(index: usize) -> f32 {
    31.0 + index as f32 * 20.0
}
pub(super) fn draw_lock(painter: &egui::Painter, center: Pos2, zoom: f32, locked: bool, color: Color32) {
    let point = |x, y| center + vec2(x, y) * zoom;
    let stroke = Stroke::new(zoom.max(0.7), color);
    let shackle = vec![point(-2.8, 0.0), point(-2.8, -2.8), point(-1.6, -4.3),
        point(1.6, -4.3), point(2.8, -2.8), point(2.8, if locked { 0.0 } else { -1.6 })];
    painter.add(egui::Shape::line(shackle, stroke));
    let body = Rect::from_min_max(point(-4.5, -0.25), point(4.5, 5.0));
    painter.rect_stroke(body, zoom, stroke, egui::StrokeKind::Inside);
}

pub(super) fn wire(painter: &egui::Painter, a: Pos2, b: Pos2, color: Color32) {
    let bend = (b.x - a.x).abs().mul_add(0.40, 12.0);
    painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
        [a, a + vec2(bend, 0.0), b - vec2(bend, 0.0), b],
        false,
        Color32::TRANSPARENT,
        Stroke::new(1.7_f32, color),
    ));
}

pub(super) struct Card {
    pub(super) node: Option<Id>,
    pub(super) position: [f32; 2],
    pub(super) title: String,
    pub(super) inline: bool,
    pub(super) open_inputs: Vec<(Id, String, PortShape)>,
    pub(super) inputs: Vec<Socket>,
    pub(super) outputs: Vec<Socket>,
}

impl Card {
    pub(super) fn target(&self) -> CardTarget {
        self.node.map_or(CardTarget::Interface { output: self.title == OUTPUT_NODE }, CardTarget::Node)
    }

    pub(super) fn height(&self) -> f32 {
        38.0 + self.inputs.len().max(self.outputs.len()) as f32 * 20.0
            + self.footer_height()
    }

    pub(super) fn footer_height(&self) -> f32 {
        (usize::from(self.inline) + self.open_inputs.len()) as f32 * 26.0
    }
}

pub(super) enum InlineValue {
    Literal(serde_json::Value),
    Parameter(Id, serde_json::Value),
    Iterations(u32),
}

pub(in crate::graph_workspace) fn subgroup(kind: &NodeKind) -> Option<Id> {
    match *kind {
        NodeKind::Group { tree } => Some(tree),
        NodeKind::Iterate { body, .. } => Some(body),
        _ => None,
    }
}

pub(in crate::graph_workspace) fn is_mutation_factor(tree: &NodeTree, socket: Endpoint) -> bool {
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

pub(in crate::graph_workspace) fn clamp_mutation_factor(value: serde_json::Value) -> serde_json::Value {
    match value.as_f64() {
        Some(number) if !(0.0..=1.0).contains(&number) => serde_json::json!(number.clamp(0.0, 1.0)),
        _ => value,
    }
}

pub(super) fn loop_interface(interface: &Interface) -> Option<(Vec<LoopState>, Option<Id>)> {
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

pub(in crate::graph_workspace) fn port(name: &str, shape: PortShape) -> Port {
    Port {
        id: Id::new_v4(),
        name: name.into(),
        shape,
    }
}
pub(super) fn new_node(name: &str, kind: NodeKind) -> Node {
    Node {
        id: Id::new_v4(),
        name: name.into(),
        kind,
    }
}
pub(super) fn label(op: Builtin) -> &'static str {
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

pub(super) fn operation_node(op: Builtin) -> Node {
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

pub(in crate::graph_workspace) fn is_vec3(shape: &PortShape) -> bool {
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
