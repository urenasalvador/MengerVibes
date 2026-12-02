// SPDX-License-Identifier: GPL-3.0-only

use super::*;
use crate::math_graph::{NodeLock, TreeSet, builtin::NEGATIVE_RADIANS_PER_DEGREE};
use std::sync::Arc;

pub const MAX_MENGER_DEPTH: u32 = 14;
const LEGACY_DESCRIPTION: &str = "Centered Menger tunnel grids. Edit depth on the Menger depth node, or edit tunnel width and per-level rotation on their parameter nodes.";
const DESCRIPTION: &str = "Centered Menger tunnel grids. Edit Depth, Initial cell size, Tunnel width, and Rotation on their parameter nodes.";

/// Editable version of MengerVibes' centered-grid Menger distance field.
pub fn menger_study(depth: u32, width: f32, rotation: [f32; 3]) -> [NodeTree; 3] {
    use Builtin::*;
    use PortShape::{Boolean, Scalar, Vector};

    let mut root = Graph::new("Menger (nodes)");
    let p = root.input("Position", Vector(3));
    let tunnel_width = root.parameter("Tunnel width", Scalar, json!(width));
    let cell = root.parameter("Initial cell size", Scalar, json!(2.0));
    let radians_per_degree = locked_parameter(
        &mut root,
        "Inverse radians per degree",
        Scalar,
        json!(NEGATIVE_RADIANS_PER_DEGREE),
    );

    let mut cube = Graph::new("Menger · Outer cube");
    let cube_position = cube.input("Position", Vector(3));
    let one = cube.literal("Cube half extent", Scalar, json!(1.0));
    let zero = cube.literal("Zero", Scalar, json!(0.0));
    let coordinates = cube.operation(Decompose, &[&cube_position], &[Scalar, Scalar, Scalar]);
    let q: Vec<_> = coordinates
        .iter()
        .map(|axis| {
            let absolute = cube.unary(Abs, axis, Scalar);
            cube.binary(Subtract, &absolute, &one)
        })
        .collect();
    let outside: Vec<_> = q.iter().map(|axis| cube.binary(Max, axis, &zero)).collect();
    let outside = cube.unary_list(Construct, &outside, Vector(3));
    let outside = cube.unary(Length, &outside, Scalar);
    let yz = cube.binary(Max, &q[1], &q[2]);
    let largest = cube.binary(Max, &q[0], &yz);
    let inside = cube.binary(Min, &largest, &zero);
    let distance = cube.binary(Add, &outside, &inside);
    let cube_distance = cube.finish("Distance", &distance);
    let cube_node = Id::new_v4();
    root.tree.nodes.push(Node {
        id: cube_node,
        name: "Outer cube".into(),
        kind: NodeKind::Group { tree: cube.tree.id },
    });
    root.connect(
        &p,
        Endpoint::Node {
            node: cube_node,
            port: port_id(&cube_position),
        },
    );

    let mut level = Graph::new("Menger · Tunnel level");
    let point = level.input("Grid position", Vector(3));
    let size = level.input("Cell size", Scalar);
    let previous = level.input("Distance so far", Scalar);
    let width = level.input("Tunnel width", Scalar);
    let six = level.literal("Six", Scalar, json!(6.0));
    let half = level.literal("Half", Scalar, json!(0.5));
    let three = level.literal("Next cell divisor", Scalar, json!(3.0));
    let diameter_factor = level.binary(Multiply, &size, &width);
    let radius = level.binary(Divide, &diameter_factor, &six);
    let cut_can_improve = level.output(Less, &[&previous, &radius], Boolean);
    let done = level.unary(Not, &cut_can_improve, Boolean);
    let coordinates = level.operation(Decompose, &[&point], &[Scalar, Scalar, Scalar]);
    let q: Vec<_> = coordinates
        .iter()
        .map(|axis| {
            let normalized = level.binary(Divide, axis, &size);
            let shifted = level.binary(Add, &normalized, &half);
            let whole = level.unary(Floor, &shifted, Scalar);
            let fractional = level.binary(Subtract, &shifted, &whole);
            let centered = level.binary(Subtract, &fractional, &half);
            let unsigned = level.unary(Abs, &centered, Scalar);
            let offset = level.binary(Multiply, &size, &unsigned);
            level.binary(Subtract, &offset, &radius)
        })
        .collect();
    let xy = level.binary(Max, &q[0], &q[1]);
    let xz = level.binary(Max, &q[0], &q[2]);
    let yz = level.binary(Max, &q[1], &q[2]);
    let either = level.binary(Min, &xz, &yz);
    let cross = level.binary(Min, &xy, &either);
    let cut = level.unary(Negate, &cross, Scalar);
    let candidate = level.binary(Max, &previous, &cut);
    let distance = level.output(Select, &[&cut_can_improve, &candidate, &previous], Scalar);
    let next_cell = level.binary(Divide, &size, &three);

    let repeat = Id::new_v4();
    let mut rotated: [Pin; 3] = coordinates.try_into().ok().unwrap();
    // The built-in field samples in the inverse of the user's X/Y/Z grid rotation.
    for (index, axis, a, b) in [(2, "Z", 0, 1), (1, "Y", 2, 0), (0, "X", 1, 2)] {
        let angle = root.parameter(
            &format!("Rotation {axis} (degrees)"),
            Scalar,
            json!(rotation[index]),
        );
        let radians = root.binary(Multiply, &angle, &radians_per_degree);
        let c = root.unary(Cos, &radians, Scalar);
        let s = root.unary(Sin, &radians, Scalar);
        let c_input = level.input(&format!("Cosine {axis}"), Scalar);
        let s_input = level.input(&format!("Sine {axis}"), Scalar);
        for (value, input) in [(&c, &c_input), (&s, &s_input)] {
            root.connect(
                value,
                Endpoint::Node {
                    node: repeat,
                    port: port_id(input),
                },
            );
        }
        let ac = level.binary(Multiply, &rotated[a], &c_input);
        let bs = level.binary(Multiply, &rotated[b], &s_input);
        let as_ = level.binary(Multiply, &rotated[a], &s_input);
        let bc = level.binary(Multiply, &rotated[b], &c_input);
        rotated[a] = level.binary(Subtract, &ac, &bs);
        rotated[b] = level.binary(Add, &as_, &bc);
    }
    let next_point = level.unary_list(Construct, &rotated, Vector(3));
    let position_result = level.finish("Next grid position", &next_point);
    let cell_result = level.finish("Next cell size", &next_cell);
    let distance_result = level.finish("Distance", &distance);
    let stop = level.finish("Done", &done);
    root.tree.nodes.push(Node {
        id: repeat,
        name: "Menger tunnel loop".into(),
        kind: NodeKind::Iterate {
            body: level.tree.id,
            state: [
                (&point, position_result),
                (&size, cell_result),
                (&previous, distance_result),
            ]
            .map(|(input, next)| LoopState {
                input: port_id(input),
                next,
            })
            .into(),
            stop: Some(stop),
            max_iterations: depth,
        },
    });
    let base_distance = Pin {
        endpoint: Endpoint::Node {
            node: cube_node,
            port: cube_distance,
        },
        shape: Scalar,
    };
    for (value, input) in [
        (&p, &point),
        (&cell, &size),
        (&base_distance, &previous),
        (&tunnel_width, &width),
    ] {
        root.connect(
            value,
            Endpoint::Node {
                node: repeat,
                port: port_id(input),
            },
        );
    }
    let distance = root.finish(
        "Distance",
        &Pin {
            endpoint: Endpoint::Node {
                node: repeat,
                port: distance_result,
            },
            shape: Scalar,
        },
    );
    root.tree.contract = OutputContract::DistanceField {
        position: port_id(&p),
        distance,
        signed: true,
        guarantee: DistanceGuarantee::Conservative,
    };
    live_depth(&mut root, &mut level, repeat, depth, stop, distance);
    root.tree.description = DESCRIPTION.into();
    [root.tree, cube.tree, level.tree]
}

fn locked_parameter(graph: &mut Graph, name: &str, shape: PortShape, value: Value) -> Pin {
    let pin = graph.parameter(name, shape, value);
    graph
        .tree
        .node_locks
        .insert(NodeLock::Node(graph.tree.nodes.last().unwrap().id));
    pin
}

fn live_depth(root: &mut Graph, level: &mut Graph, repeat: Id, depth: u32, stop: Id, distance: Id) {
    use Builtin::*;
    use PortShape::{Boolean, Integer, Scalar};

    let requested = root.parameter("Depth", Integer, json!(depth.min(i32::MAX as u32)));
    let zero = locked_parameter(root, "First level", Integer, json!(0));
    let iteration = level.input("Iteration", Integer);
    let depth_input = level.input("Depth", Integer);
    let one = level.literal("One iteration", Integer, json!(1));
    let next = level.binary(Add, &iteration, &one);
    let next_iteration = level.finish("Next iteration", &next);
    let has_next = level.output(Less, &[&next, &depth_input], Boolean);
    let depth_reached = level.unary(Not, &has_next, Boolean);
    let stop_socket = Endpoint::Output { port: stop };
    let stop_link = level
        .tree
        .links
        .iter()
        .position(|link| link.to == stop_socket);
    let existing = stop_link.map(|index| Pin {
        endpoint: level.tree.links.remove(index).from,
        shape: Boolean,
    });
    let done = existing.map_or(depth_reached.clone(), |existing| {
        level.binary(Or, &existing, &depth_reached)
    });
    level.connect(&done, stop_socket);

    let loop_node = root
        .tree
        .nodes
        .iter_mut()
        .find(|node| node.id == repeat)
        .unwrap();
    let NodeKind::Iterate {
        state,
        max_iterations,
        ..
    } = &mut loop_node.kind
    else {
        unreachable!("Menger tunnel loop");
    };
    let distance_input = state[2].input;
    state.push(LoopState {
        input: port_id(&iteration),
        next: next_iteration,
    });
    *max_iterations = depth.max(MAX_MENGER_DEPTH);
    for (value, input) in [(&zero, &iteration), (&requested, &depth_input)] {
        root.connect(
            value,
            Endpoint::Node {
                node: repeat,
                port: port_id(input),
            },
        );
    }

    // A saved tree can request zero levels, which returns the outer cube field.
    let distance_socket = Endpoint::Output { port: distance };
    let initial_socket = Endpoint::Node {
        node: repeat,
        port: distance_input,
    };
    let initial = root
        .tree
        .links
        .iter()
        .find(|link| link.to == initial_socket)
        .unwrap()
        .from;
    let result = root
        .tree
        .links
        .iter()
        .position(|link| link.to == distance_socket)
        .unwrap();
    let result = root.tree.links.remove(result).from;
    let has_levels = root.output(Less, &[&zero, &requested], Boolean);
    let field = root.output(
        Select,
        &[
            &has_levels,
            &Pin {
                endpoint: result,
                shape: Scalar,
            },
            &Pin {
                endpoint: initial,
                shape: Scalar,
            },
        ],
        Scalar,
    );
    root.connect(&field, distance_socket);
}

pub(crate) fn upgrade_saved_menger(trees: &mut TreeSet) -> bool {
    let candidates: Vec<_> = trees
        .values()
        .filter(|tree| tree.description == LEGACY_DESCRIPTION)
        .map(|tree| tree.id)
        .collect();
    let mut changed = false;
    for id in candidates {
        let tree = &trees[&id];
        let OutputContract::DistanceField { distance, .. } = tree.contract else {
            continue;
        };
        let Some((repeat, body, stop, depth, last_state)) = tree.nodes.iter().find_map(|node| {
            let NodeKind::Iterate {
                body,
                stop: Some(stop),
                max_iterations,
                state,
            } = &node.kind
            else {
                return None;
            };
            (node.name == "Menger depth" && state.len() == 3)
                .then(|| (node.id, *body, *stop, *max_iterations, state[2]))
        }) else {
            continue;
        };
        let loop_distance = Endpoint::Node {
            node: repeat,
            port: last_state.next,
        };
        let initial_distance = Endpoint::Node {
            node: repeat,
            port: last_state.input,
        };
        let is_linked = tree.links.iter().any(|link| link.to == initial_distance)
            && tree.links.iter().any(|link| {
                link.from == loop_distance && link.to == (Endpoint::Output { port: distance })
            });
        if !is_linked
            || !trees[&body].tests.is_empty()
            || trees
                .values()
                .flat_map(|tree| tree.dependencies())
                .filter(|&dependency| dependency == body)
                .count()
                != 1
        {
            continue;
        }

        let mut root = Graph {
            tree: (**tree).clone(),
        };
        let mut level = Graph {
            tree: (*trees[&body]).clone(),
        };
        for node in &mut root.tree.nodes {
            let NodeKind::Literal { output, value } = &node.kind else {
                continue;
            };
            if output.shape != PortShape::Scalar {
                continue;
            }
            match node.name.as_str() {
                "Initial cell size" if value.is_number() => {
                    let parameter = Id::new_v4();
                    root.tree.parameters.push(Parameter {
                        id: parameter,
                        name: node.name.clone(),
                        shape: output.shape.clone(),
                        default: value.clone(),
                        description: String::new(),
                    });
                    node.kind = NodeKind::Parameter {
                        output: output.clone(),
                        parameter,
                    };
                }
                _ => {}
            }
        }
        live_depth(&mut root, &mut level, repeat, depth, stop, distance);
        root.tree.description = DESCRIPTION.into();
        root.tree
            .nodes
            .iter_mut()
            .find(|node| node.id == repeat)
            .unwrap()
            .name = "Menger tunnel loop".into();
        trees.insert(id, Arc::new(root.tree));
        trees.insert(body, Arc::new(level.tree));
        changed = true;
    }
    for tree in trees
        .values_mut()
        .filter(|tree| tree.description == DESCRIPTION)
    {
        let parameters: Vec<_> = tree
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(index, node)| {
                previous_parameter(node).map(|parameter| (index, parameter))
            })
            .collect();
        if parameters.is_empty() {
            continue;
        }
        let tree = Arc::make_mut(tree);
        for (index, (name, output, value, locked)) in parameters {
            let node = &mut tree.nodes[index];
            let id = Id::new_v4();
            tree.parameters.push(Parameter {
                id,
                name: name.into(),
                shape: output.shape.clone(),
                default: value,
                description: String::new(),
            });
            node.name = name.into();
            node.kind = NodeKind::Parameter {
                output,
                parameter: id,
            };
            if locked {
                tree.node_locks.insert(NodeLock::Node(node.id));
            }
        }
        changed = true;
    }
    changed
}

fn previous_parameter(node: &Node) -> Option<(&'static str, Port, Value, bool)> {
    const FIRST: &str = "First level";
    const INVERSE: &str = "Inverse radians per degree";
    match &node.kind {
        NodeKind::Operation { opcode, interface } => {
            let output = interface.outputs.first()?.clone();
            match (node.name.as_str(), Builtin::from_opcode(opcode)?) {
                ("First level (0)", Builtin::IntegerZero) => Some((FIRST, output, json!(0), true)),
                (INVERSE, Builtin::NegativeRadiansPerDegree) => {
                    Some((INVERSE, output, json!(NEGATIVE_RADIANS_PER_DEGREE), true))
                }
                _ => None,
            }
        }
        NodeKind::Literal { output, value } => match node.name.as_str() {
            FIRST if output.shape == PortShape::Integer && value.as_i64().is_some() => Some((
                FIRST,
                output.clone(),
                value.clone(),
                value.as_i64() == Some(0),
            )),
            INVERSE if output.shape == PortShape::Scalar && value.is_number() => Some((
                INVERSE,
                output.clone(),
                value.clone(),
                *value == json!(NEGATIVE_RADIANS_PER_DEGREE),
            )),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math_graph::{Edit, Precision, Project, ProjectSession, gpu, lower};

    #[test]
    fn saved_menger_counter_becomes_a_parameter_and_preserves_a_custom_value() {
        for seed in [0, 2] {
            let [mut root, cube, level] = menger_study(5, 1.0, [0.0; 3]);
            let counter = root
                .nodes
                .iter_mut()
                .find(|node| node.name == "First level")
                .unwrap();
            let NodeKind::Parameter { output, parameter } = &counter.kind else {
                panic!("counter parameter")
            };
            let parameter = *parameter;
            let output = output.clone();
            counter.kind = if seed == 0 {
                counter.name = "First level (0)".into();
                NodeKind::Operation {
                    opcode: Builtin::IntegerZero.opcode().into(),
                    interface: Interface {
                        inputs: vec![],
                        outputs: vec![output],
                    },
                }
            } else {
                NodeKind::Literal {
                    output,
                    value: json!(seed),
                }
            };
            let counter_id = counter.id;
            root.parameters.retain(|entry| entry.id != parameter);
            root.node_locks.remove(&NodeLock::Node(counter_id));
            let root_id = root.id;
            let mut trees: TreeSet = [root, cube, level]
                .into_iter()
                .map(|tree| (tree.id, Arc::new(tree)))
                .collect();
            assert!(upgrade_saved_menger(&mut trees));
            assert!(!upgrade_saved_menger(&mut trees));
            let root = &trees[&root_id];
            let counter = root
                .nodes
                .iter()
                .find(|node| node.id == counter_id)
                .unwrap();
            let NodeKind::Parameter { parameter, .. } = counter.kind else {
                panic!("counter parameter")
            };
            assert!(
                root.parameters
                    .iter()
                    .any(|entry| entry.id == parameter && entry.default == json!(seed))
            );
            assert_eq!(
                root.node_locks.contains(&NodeLock::Node(counter_id)),
                seed == 0
            );
            let program = lower(&trees, root_id, Precision::Fp32).unwrap();
            gpu::compile(&program, gpu::DEFAULT_GPU_WORK_LIMIT).unwrap();
        }
    }

    #[test]
    fn opening_legacy_menger_preserves_its_cell_size_and_depth() {
        use PortShape::{Boolean, Scalar, Vector};

        let mut level = Graph::new("Menger tunnel level");
        let p = level.input("Grid position", Vector(3));
        let size = level.input("Cell size", Scalar);
        let distance = level.input("Distance so far", Scalar);
        let done = level.literal("Done", Boolean, json!(false));
        let stop = level.finish("Done", &done);
        let state = [&p, &size, &distance].map(|input| LoopState {
            input: port_id(input),
            next: level.finish("Next", input),
        });

        let mut root = Graph::new("Renamed Menger");
        root.tree.description = LEGACY_DESCRIPTION.into();
        let position = root.input("Position", Vector(3));
        let cell = root.literal("Initial cell size", Scalar, json!(2.75));
        let angle = root.literal(
            "Inverse radians per degree",
            Scalar,
            json!(NEGATIVE_RADIANS_PER_DEGREE),
        );
        let node = Id::new_v4();
        root.tree.nodes.push(Node {
            id: node,
            name: "Menger depth".into(),
            kind: NodeKind::Iterate {
                body: level.tree.id,
                state: state.into(),
                stop: Some(stop),
                max_iterations: 9,
            },
        });
        for (pin, state) in [position.clone(), cell.clone(), angle.clone()]
            .iter()
            .zip(state)
        {
            root.connect(
                pin,
                Endpoint::Node {
                    node,
                    port: state.input,
                },
            );
        }
        let result = Pin {
            endpoint: Endpoint::Node {
                node,
                port: state[2].next,
            },
            shape: Scalar,
        };
        let distance = root.finish("Distance", &result);
        root.tree.contract = OutputContract::DistanceField {
            position: port_id(&position),
            distance,
            signed: true,
            guarantee: DistanceGuarantee::Conservative,
        };
        let id = root.tree.id;
        let mut session = ProjectSession::new(Project::new("Legacy Menger"));
        session
            .transact(0, [Edit::PutTree(root.tree), Edit::PutTree(level.tree)])
            .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("Legacy.menger");
        session.project().save(&path).unwrap();

        let upgraded = Project::open(path).unwrap();
        let tree = &upgraded.trees()[&id];
        assert_eq!(tree.name, "Renamed Menger");
        assert!(
            tree.parameters
                .iter()
                .any(|parameter| parameter.name == "Depth" && parameter.default == json!(9))
        );
        assert!(
            tree.parameters
                .iter()
                .any(|parameter| parameter.name == "Initial cell size"
                    && parameter.default == json!(2.75))
        );
        assert!(tree.nodes.iter().any(|node| {
            angle.endpoint
                == (Endpoint::Node {
                    node: node.id,
                    port: port_id(&angle),
                })
                && matches!(&node.kind, NodeKind::Parameter { .. })
                && tree.node_locks.contains(&NodeLock::Node(node.id))
        }));
        let program = lower(upgraded.trees(), id, Precision::Fp32).unwrap();
        gpu::compile(&program, gpu::DEFAULT_GPU_WORK_LIMIT).unwrap();
    }
}
