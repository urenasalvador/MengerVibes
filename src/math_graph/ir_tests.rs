// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;

use super::{
    ir::{InstructionKind, StateBinding},
    *,
};

fn port(name: &str, shape: PortShape) -> Port {
    Port {
        id: Id::new_v4(),
        name: name.into(),
        shape,
    }
}

fn operation(op: Builtin, inputs: &[Port], outputs: &[Port]) -> Node {
    Node {
        id: Id::new_v4(),
        name: op.opcode().into(),
        kind: NodeKind::Operation {
            opcode: op.opcode().into(),
            interface: Interface {
                inputs: inputs.to_vec(),
                outputs: outputs.to_vec(),
            },
        },
    }
}

fn link(from: Endpoint, to: Endpoint) -> Link {
    Link { from, to }
}
fn input(port: &Port) -> Endpoint {
    Endpoint::Input { port: port.id }
}
fn output(port: &Port) -> Endpoint {
    Endpoint::Output { port: port.id }
}
fn socket(node: &Node, port: &Port) -> Endpoint {
    Endpoint::Node {
        node: node.id,
        port: port.id,
    }
}

pub(super) fn tree_set(trees: impl IntoIterator<Item = NodeTree>) -> TreeSet {
    trees
        .into_iter()
        .map(|tree| (tree.id, Arc::new(tree)))
        .collect()
}

pub(super) fn increment() -> NodeTree {
    let mut body = NodeTree::new("Increment");
    let x = port("State", PortShape::Scalar);
    let step = port("Step", PortShape::Scalar);
    let next = port("Next state", PortShape::Scalar);
    let a = port("A", PortShape::Scalar);
    let b = port("B", PortShape::Scalar);
    let sum = port("Sum", PortShape::Scalar);
    let add = operation(
        Builtin::Add,
        &[a.clone(), b.clone()],
        std::slice::from_ref(&sum),
    );
    body.links.extend([
        link(input(&x), socket(&add, &a)),
        link(input(&step), socket(&add, &b)),
        link(socket(&add, &sum), output(&next)),
    ]);
    body.interface = Interface {
        inputs: vec![x, step],
        outputs: vec![next],
    };
    body.nodes.push(add);
    body
}

pub(super) fn repeat(body: &NodeTree, limit: u32) -> NodeTree {
    let mut caller = NodeTree::new("Repeat");
    let start = port("Outer state", PortShape::Scalar);
    let fixed = port("Outer step", PortShape::Scalar);
    let result = port("Result", PortShape::Scalar);
    let initial = &body.interface.inputs[0];
    let capture = &body.interface.inputs[1];
    let next = &body.interface.outputs[0];
    let stop = body.interface.outputs.get(1).map(|port| port.id);
    let node = Node {
        id: Id::new_v4(),
        name: "Loop".into(),
        kind: NodeKind::Iterate {
            body: body.id,
            state: vec![LoopState {
                input: initial.id,
                next: next.id,
            }],
            stop,
            max_iterations: limit,
        },
    };
    caller.links.extend([
        link(input(&start), socket(&node, initial)),
        link(input(&fixed), socket(&node, capture)),
        link(socket(&node, next), output(&result)),
    ]);
    caller.nodes.push(node);
    caller.interface = Interface {
        inputs: vec![start, fixed],
        outputs: vec![result],
    };
    caller
}

#[test]
fn nested_iterations_keep_captures_and_multiply_worst_case_cost() {
    let body = increment();
    let inner = repeat(&body, 2);
    let outer = repeat(&inner, 3);
    let (body_id, inner_id, outer_id) = (body.id, inner.id, outer.id);
    let mut session = ProjectSession::new(Project::new("Nested loops"));
    session
        .transact(
            0,
            [
                Edit::PutTree(body),
                Edit::PutTree(inner),
                Edit::PutTree(outer),
            ],
        )
        .unwrap();
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("loops.menger");
    session.project().save(&path).unwrap();
    let project = Project::open(path).unwrap();

    let program = lower(project.trees(), outer_id, Precision::Fp64).unwrap();
    assert_eq!(program.functions().len(), 3);
    assert_eq!(program.functions()[&body_id].worst_case_cost, 1);
    assert_eq!(program.functions()[&inner_id].worst_case_cost, 7);
    assert_eq!(program.entry().worst_case_cost, 28);
    assert_eq!(program.check_budget(27).unwrap_err().required, 28);
    program.check_budget(28).unwrap();

    let instruction = &program.entry().instructions[0];
    let InstructionKind::Iterate(loop_ir) = &instruction.kind else {
        panic!("expected loop")
    };
    assert_eq!(loop_ir.body, inner_id);
    assert_eq!(
        loop_ir.state,
        [StateBinding {
            argument: 0,
            result: 0
        }]
    );
    assert_eq!(loop_ir.args[1], program.entry().inputs[1].value);
    assert_eq!(
        program.entry().values[instruction.outputs[0].0].origin.port,
        Some(project.trees()[&inner_id].interface.outputs[0].id)
    );
}

#[test]
fn stop_condition_is_boolean_and_zero_iterations_cost_only_dispatch() {
    let mut body = increment();
    let stop = port("Stop", PortShape::Boolean);
    let literal = Node {
        id: Id::new_v4(),
        name: "Always stop".into(),
        kind: NodeKind::Literal {
            output: stop.clone(),
            value: serde_json::json!(true),
        },
    };
    let condition = port("Break", PortShape::Boolean);
    body.links
        .push(link(socket(&literal, &stop), output(&condition)));
    body.interface.outputs.push(condition.clone());
    body.nodes.push(literal);
    let outer = repeat(&body, 0);
    let outer_id = outer.id;
    let program = lower(
        &tree_set([body.clone(), outer.clone()]),
        outer_id,
        Precision::Fp32,
    )
    .unwrap();
    assert_eq!(program.entry().worst_case_cost, 1);
    let InstructionKind::Iterate(ir) = &program.entry().instructions[0].kind else {
        panic!("expected loop")
    };
    assert_eq!(ir.stop_result, Some(1));
    assert_eq!(ir.max_iterations, 0);

    body.interface.outputs[1].shape = PortShape::Scalar;
    body.nodes.pop();
    body.links.pop();
    body.links
        .push(link(input(&body.interface.inputs[0]), output(&condition)));
    let failure = lower(&tree_set([body, outer]), outer_id, Precision::Fp32).unwrap_err();
    assert_eq!(failure[0].code, ErrorCode::InvalidIteration);
    assert_eq!(failure[0].location.port, Some(condition.id));
}

#[test]
fn groups_share_ir_and_legacy_sockets_specialize_in_both_precisions() {
    let core = CoreLibrary::default();
    let function = core.trees().values().next().unwrap();
    assert_eq!(function.schema_version, 1);
    let mut caller = NodeTree::new("Two shared calls");
    caller.interface = function.interface.clone();
    for _ in 0..2 {
        let node = Node {
            id: Id::new_v4(),
            name: "Add".into(),
            kind: NodeKind::Group { tree: function.id },
        };
        for port in &caller.interface.inputs {
            caller.links.push(link(input(port), socket(&node, port)));
        }
        caller.nodes.push(node);
    }
    let result = &caller.interface.outputs[0];
    caller
        .links
        .push(link(socket(&caller.nodes[1], result), output(result)));
    let entry = caller.id;
    let mut trees = core.trees().clone();
    trees.insert(entry, Arc::new(caller));
    for precision in [Precision::Fp32, Precision::Fp64] {
        let program = lower(&trees, entry, precision).unwrap();
        assert_eq!(program.functions().len(), 2);
        let entry = program.entry();
        assert_eq!(entry.instructions.len(), 2);
        assert_eq!(entry.worst_case_cost, 4);
        assert_eq!(
            entry.values[entry.outputs[0].value.0].ty,
            MathType::Float { precision }
        );
    }
}

#[test]
fn arithmetic_requires_explicit_precision_conversion() {
    let mut tree = NodeTree::new("Cast");
    let src = port("Input", PortShape::Scalar);
    let target = port(
        "Output",
        PortShape::Typed(MathType::Float {
            precision: Precision::Fp64,
        }),
    );
    let id = tree.id;
    tree.interface = Interface {
        inputs: vec![src.clone()],
        outputs: vec![target.clone()],
    };
    tree.links.push(link(input(&src), output(&target)));
    let error = lower(&tree_set([tree.clone()]), id, Precision::Fp32).unwrap_err();
    assert_eq!(error[0].code, ErrorCode::IncompatiblePorts);
    assert_eq!(error[0].location.link, Some(0));

    let cast_input = port(
        "From FP32",
        PortShape::Typed(MathType::Float {
            precision: Precision::Fp32,
        }),
    );
    let cast_output = port("To FP64", target.shape.clone());
    let cast = operation(
        Builtin::Cast,
        std::slice::from_ref(&cast_input),
        std::slice::from_ref(&cast_output),
    );
    tree.links = vec![
        link(input(&src), socket(&cast, &cast_input)),
        link(socket(&cast, &cast_output), output(&target)),
    ];
    tree.nodes.push(cast);
    let program = lower(&tree_set([tree]), id, Precision::Fp32).unwrap();
    assert!(matches!(
        program.entry().instructions[0].kind,
        InstructionKind::Builtin {
            op: Builtin::Cast,
            ..
        }
    ));
    assert_eq!(
        program.entry().values.last().unwrap().ty,
        MathType::Float {
            precision: Precision::Fp64
        }
    );
}

#[test]
fn record_literals_validate_nested_shapes_and_numeric_ranges() {
    let wide = MathType::Vector {
        size: 7,
        precision: Precision::Fp64,
    };
    let matrix = MathType::Matrix {
        rows: 2,
        columns: 5,
        precision: Precision::Fp32,
    };
    let quaternion = MathType::Quaternion {
        precision: Precision::Fp64,
    };
    let complex = MathType::Complex {
        precision: Precision::Fp32,
    };
    let ty = MathType::Record {
        fields: vec![
            RecordField {
                name: "wide".into(),
                ty: wide,
            },
            RecordField {
                name: "matrix".into(),
                ty: matrix,
            },
            RecordField {
                name: "quaternion".into(),
                ty: quaternion,
            },
            RecordField {
                name: "complex".into(),
                ty: complex,
            },
            RecordField {
                name: "index".into(),
                ty: MathType::I64,
            },
        ],
    };
    let mut json = serde_json::json!({
        "wide": [0, 1, 2, 3, 4, 5, 6], "matrix": [[0, 1, 2, 3, 4], [5, 6, 7, 8, 9]],
        "quaternion": [1, 2, 3, 4], "complex": [2, 3], "index": 2147483648_i64
    });
    let shape = PortShape::Typed(ty.clone());
    let p = port("Literal", shape.clone());
    let out = port("Output", shape);
    let mut tree = NodeTree::new("Record literal");
    let literal = Node {
        id: Id::new_v4(),
        name: "Value".into(),
        kind: NodeKind::Literal {
            output: p.clone(),
            value: json.clone(),
        },
    };
    tree.links.push(link(socket(&literal, &p), output(&out)));
    tree.nodes.push(literal);
    tree.interface.outputs.push(out);
    let id = tree.id;
    let program = lower(&tree_set([tree]), id, Precision::Fp32).unwrap();
    assert_eq!(program.entry().worst_case_cost, 24);
    assert!(ty.is_well_formed());
    assert!(Constant::from_json(&ty, &json).is_some());
    json["complex"][1] = serde_json::json!(1e80);
    assert!(Constant::from_json(&ty, &json).is_none());
    json["wide"] = serde_json::json!([0, 1]);
    assert!(Constant::from_json(&ty, &json).is_none());
}

#[test]
fn nested_iteration_cost_overflow_is_a_located_diagnostic() {
    let body = increment();
    let inner = repeat(&body, u32::MAX);
    let outer = repeat(&inner, u32::MAX);
    let (entry, node) = (outer.id, outer.nodes[0].id);
    let errors = lower(&tree_set([body, inner, outer]), entry, Precision::Fp32).unwrap_err();
    assert_eq!(errors[0].code, ErrorCode::CostOverflow);
    assert_eq!(errors[0].location.node, Some(node));
}

#[test]
fn parameter_reads_are_local_to_the_current_tree() {
    let mut body = increment();
    let output = port("Parameter", PortShape::Scalar);
    let parameter = Id::new_v4();
    body.parameters.push(Parameter {
        id: parameter,
        name: "Local".into(),
        shape: PortShape::Scalar,
        default: serde_json::json!(0.5),
        description: String::new(),
    });
    let mut call = repeat(&body, 2);
    let misplaced = Node {
        id: Id::new_v4(),
        name: "Misplaced".into(),
        kind: NodeKind::Parameter { output, parameter },
    };
    call.nodes.push(misplaced.clone());
    let id = call.id;
    let failures = lower(&tree_set([body.clone(), call.clone()]), id, Precision::Fp32).unwrap_err();
    assert_eq!(failures[0].code, ErrorCode::UnknownParameter);
    assert_eq!(failures[0].location.node, Some(misplaced.id));
    call.nodes.pop();
    let body_id = body.id;
    body.nodes.push(misplaced);
    let program = lower(&tree_set([body, call]), id, Precision::Fp64).unwrap();
    let child = &program.functions()[&body_id];
    assert_eq!(child.parameters[0].default, Constant::Fp64(0.5));
    assert!(matches!(
        child.instructions[1].kind,
        InstructionKind::Parameter { index: 0 }
    ));
}

#[test]
fn loop_bodies_are_catalog_dependencies_and_can_be_made_single_user() {
    let body = increment();
    let entry = repeat(&body, 3);
    let (body_id, entry_id, node) = (body.id, entry.id, entry.nodes[0].id);
    let mut source = ProjectSession::new(Project::new("Source"));
    source
        .transact(0, [Edit::PutTree(body), Edit::PutTree(entry)])
        .unwrap();
    let mut user = UserLibrary::default();
    user.add(
        Catalog::Project(source.project()),
        entry_id,
        CollisionPolicy::Reject,
    )
    .unwrap();
    let mut project = ProjectSession::new(Project::new("Reuse"));
    project
        .transact(
            0,
            [Edit::ImportTree {
                source: Catalog::User(&user),
                root: entry_id,
                collision: CollisionPolicy::Reject,
            }],
        )
        .unwrap();
    assert!(project.project().trees().contains_key(&body_id));
    let single = project
        .transact(
            1,
            [Edit::MakeSingleUser {
                owner: entry_id,
                node,
            }],
        )
        .unwrap()
        .tree_results[0];
    let result = lower(project.project().trees(), entry_id, Precision::Fp32).unwrap();
    assert!(result.functions().contains_key(&single));
    assert!(!result.functions().contains_key(&body_id));
}

#[test]
fn v1_projects_keep_their_ids_and_upgrade_when_a_typed_node_is_added() {
    let mut tree = increment();
    tree.schema_version = 1;
    let id = tree.id;
    let first_output = tree.interface.outputs[0].id;
    let mut session = ProjectSession::new(Project::new("Existing project"));
    session.transact(0, [Edit::PutTree(tree.clone())]).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("existing.menger");
    session.project().save(&path).unwrap();

    let snapshot = Project::open(&path).unwrap();
    assert_eq!(snapshot.trees()[&id].schema_version, 1);
    let original = lower(snapshot.trees(), id, Precision::Fp32).unwrap();
    assert_eq!(original.entry().outputs[0].port, first_output);
    let NodeKind::Operation { interface, .. } = &tree.nodes[0].kind else {
        panic!("expected add")
    };
    let p = port("Literal", PortShape::Scalar);
    let source = Node {
        id: Id::new_v4(),
        name: "One".into(),
        kind: NodeKind::Literal {
            output: p.clone(),
            value: serde_json::json!(1.0),
        },
    };
    // Source is authored after its consumer, but must be emitted first.
    tree.links[1] = link(
        socket(&source, &p),
        socket(&tree.nodes[0], &interface.inputs[1]),
    );
    tree.nodes.push(source);
    assert_eq!(
        validate_trees(&tree_set([tree.clone()]))[0].code,
        ErrorCode::TreeVersion
    );

    let mut edit = ProjectSession::new(snapshot);
    edit.transact(0, [Edit::PutTree(tree)]).unwrap();
    edit.project().save(&path).unwrap();
    let edited = Project::open(path).unwrap();
    assert_eq!(edited.trees()[&id].schema_version, TREE_SCHEMA_VERSION);
    let upgraded = lower(edited.trees(), id, Precision::Fp32).unwrap();
    assert_eq!(upgraded.entry().outputs[0].port, first_output);
    assert!(matches!(
        upgraded.entry().instructions[0].kind,
        InstructionKind::Literal(Constant::Fp32(1.0))
    ));
    assert!(matches!(
        upgraded.entry().instructions[1].kind,
        InstructionKind::Builtin {
            op: Builtin::Add,
            ..
        }
    ));
}
