// SPDX-License-Identifier: GPL-3.0-only

use super::{
    cpu::*,
    ir_tests::{increment, repeat, tree_set},
    *,
};
use serde_json::{Value, json};

fn options(work_limit: u64) -> EvaluationOptions {
    EvaluationOptions {
        work_limit,
        trace_limit: 64,
    }
}

#[test]
fn native_menger_loop_matches_the_editable_graph() {
    for precision in [Precision::Fp32, Precision::Fp64] {
        for (depth, width, rotation) in [(0, 1.0, [0.0; 3]), (12, 1.2, [29.0, -41.0, 13.0])] {
            let [root, cube, level] = menger_study(depth, width, rotation);
            let entry = root.id;
            let position = root.interface.inputs[0].id;
            let distance = root.interface.outputs[0].id;
            let program = lower(&tree_set([root, cube, level]), entry, precision).unwrap();
            assert_eq!(super::menger_cpu::loop_bodies(&program, precision).len(), 1);
            let field = DistanceField::prepare(program.clone(), 1_000_000).unwrap();
            let mut sampler = field.sampler();
            for x in -8..=8 {
                for y in -8..=8 {
                    let point = [f64::from(x) / 8.0, f64::from(y) / 8.0, 0.368];
                    let inputs = [(position, json!(point))].into();
                    let reference = evaluate(&program, &inputs, &ParameterOverrides::new(), Target::Outputs, options(1_000_000));
                    let outputs = reference.result.unwrap();
                    let value = match *outputs[&distance] {
                        Constant::Fp32(value) => f64::from(value),
                        Constant::Fp64(value) => value,
                        _ => unreachable!("distance is a float"),
                    };
                    assert_eq!(sampler.sample(point).unwrap(), value, "{precision:?}, {point:?}");
                }
            }
        }
    }
}

#[test]
fn prepared_cpu_graph_matches_diagnostic_evaluator_for_an_edited_loop() {
    for precision in [Precision::Fp32, Precision::Fp64] {
        let [root, cube, mut level] = menger_study(9, 1.1, [15.0, -22.0, 3.0]);
        let divisor = level.nodes.iter_mut().find(|node| node.name == "Next cell divisor").unwrap();
        let NodeKind::Literal { value, .. } = &mut divisor.kind else { panic!("expected a literal") };
        *value = json!(4.0);
        let entry = root.id;
        let position = root.interface.inputs[0].id;
        let distance = root.interface.outputs[0].id;
        let program = lower(&tree_set([root, cube, level]), entry, precision).unwrap();
        let field = DistanceField::prepare(program.clone(), 1_000_000).unwrap();
        let mut sampler = field.sampler();
        assert!(!sampler.uses_native_field());
        for x in -8..=8 {
            for y in -8..=8 {
                let point = [f64::from(x) / 8.0, f64::from(y) / 8.0, 0.368];
                let reference = evaluate(&program, &[(position, json!(point))].into(),
                    &ParameterOverrides::new(), Target::Outputs, options(1_000_000));
                let outputs = reference.result.unwrap();
                let expected = match *outputs[&distance] {
                    Constant::Fp32(value) => f64::from(value),
                    Constant::Fp64(value) => value,
                    _ => unreachable!("distance is a float"),
                };
                assert_eq!(sampler.sample(point).unwrap(), expected);
            }
        }
    }
}

#[test]
fn inline_input_is_used_without_a_link_and_keeps_selected_node_outputs() {
    let mut tree = increment();
    let node = tree.nodes[0].id;
    let Endpoint::Node { port, .. } = tree.links[1].to else { panic!("operation input") };
    let link = tree.links.remove(1);
    tree.input_values.entry(node).or_default().insert(port, json!(2.0));
    let inputs = [(tree.interface.inputs[0].id, json!(3.0)), (tree.interface.inputs[1].id, json!(8.0))].into();
    for expected in [5.0, 11.0] {
        let program = lower(&tree_set([tree.clone()]), tree.id, Precision::Fp32).unwrap();
        let evaluation = evaluate(
            &program, &inputs, &ParameterOverrides::new(), Target::Node(node), options(32),
        );
        assert_eq!(**evaluation.result.unwrap().values().next().unwrap(), Constant::Fp32(expected));
        tree.links.push(link);
    }
}

#[test]
fn nested_loops_evaluate_state_and_captures_in_both_precisions() {
    let body = increment();
    let child = repeat(&body, 2);
    let parent = repeat(&child, 3);
    let entry = parent.id;
    let input = parent.interface.inputs[0].id;
    let step = parent.interface.inputs[1].id;
    let output = parent.interface.outputs[0].id;
    let trees = tree_set([body, child, parent]);
    for (precision, expected) in [
        (Precision::Fp32, Constant::Fp32(13.0)),
        (Precision::Fp64, Constant::Fp64(13.0)),
    ] {
        let program = lower(&trees, entry, precision).unwrap();
        let args = [(input, json!(1.0)), (step, json!(2.0))].into();
        let evaluation = evaluate(
            &program,
            &args,
            &ParameterOverrides::new(),
            Target::Outputs,
            options(28),
        );
        assert_eq!(*evaluation.result.unwrap()[&output], expected);
        assert_eq!(evaluation.work, 28);
        assert!(
            evaluation
                .trace
                .iter()
                .any(|event| event.scope.len() == 2 && event.scope[1].iteration == Some(1))
        );
        let limited = evaluate(
            &program,
            &args,
            &ParameterOverrides::new(),
            Target::Outputs,
            options(27),
        );
        assert_eq!(limited.result.unwrap_err().kind, FailureKind::WorkLimit);
    }
}

#[test]
fn stopping_publishes_new_state_and_avoids_spending_full_loop_budget() {
    let mut body = increment();
    let stop = Port {
        id: Id::new_v4(),
        name: "Stop".into(),
        shape: PortShape::Boolean,
    };
    let node = Id::new_v4();
    body.nodes.push(Node {
        id: node,
        name: "Stop now".into(),
        kind: NodeKind::Literal {
            output: stop.clone(),
            value: json!(true),
        },
    });
    body.interface.outputs.push(stop.clone());
    body.links.push(Link {
        from: Endpoint::Node {
            node,
            port: stop.id,
        },
        to: Endpoint::Output { port: stop.id },
    });
    let outer = repeat(&body, 100);
    let id = outer.id;
    let output = outer.interface.outputs[0].id;
    let args = [
        (outer.interface.inputs[0].id, json!(4.0)),
        (outer.interface.inputs[1].id, json!(3.0)),
    ]
    .into();
    let program = lower(&tree_set([body, outer]), id, Precision::Fp64).unwrap();
    assert!(program.check_budget(5).is_err());
    let result = evaluate(
        &program,
        &args,
        &ParameterOverrides::new(),
        Target::Outputs,
        EvaluationOptions {
            work_limit: 5,
            trace_limit: 1,
        },
    );
    assert_eq!(*result.result.unwrap()[&output], Constant::Fp64(7.0));
    assert_eq!(result.trace.len(), 1);
    assert!(result.trace_truncated);
    assert_eq!(result.work, 5);
}

#[test]
fn selected_node_skips_unrelated_math_and_unused_inputs() {
    let mut tree = increment();
    let node = Id::new_v4();
    let result = Port {
        id: Id::new_v4(),
        name: "Value".into(),
        shape: PortShape::Scalar,
    };
    tree.nodes.push(Node {
        id: node,
        name: "Independent".into(),
        kind: NodeKind::Literal {
            output: result.clone(),
            value: json!(9.0),
        },
    });
    let NodeKind::Operation { opcode, .. } = &mut tree.nodes[0].kind else {
        panic!()
    };
    *opcode = Builtin::Divide.opcode().into();
    let id = tree.id;
    let inputs: Inputs = [
        (tree.interface.inputs[0].id, json!(4)),
        (tree.interface.inputs[1].id, json!(0)),
    ]
    .into();
    let program = lower(&tree_set([tree]), id, Precision::Fp64).unwrap();
    let failure = evaluate(
        &program,
        &inputs,
        &ParameterOverrides::new(),
        Target::Outputs,
        options(64),
    )
    .result
    .unwrap_err();
    assert_eq!(
        failure.kind,
        FailureKind::Numeric(NumericError::DivisionByZero)
    );
    assert!(failure.location.node.is_some());
    let outcome = evaluate(
        &program,
        &Inputs::new(),
        &ParameterOverrides::new(),
        Target::Node(node),
        options(1),
    );
    assert_eq!(*outcome.result.unwrap()[&result.id], Constant::Fp64(9.0));
    assert_eq!(outcome.work, 1);
}

#[test]
fn saved_case_survives_reopen_and_compares_with_its_own_precision() {
    let mut tree = increment();
    let case = Id::new_v4();
    let tree_id = tree.id;
    let output = tree.interface.outputs[0].id;
    tree.tests.push(MathCase {
        id: case,
        name: "Double precision".into(),
        inputs: [
            (tree.interface.inputs[0].id, json!(16_777_216.0)),
            (tree.interface.inputs[1].id, json!(1.0)),
        ]
        .into(),
        parameters: Inputs::new(),
        expected: [(output, json!(16_777_217.0))].into(),
        precision: Some(Precision::Fp64),
        tolerance: Some(Tolerance {
            absolute: 0.0,
            relative: 0.0,
        }),
    });
    let mut session = ProjectSession::new(Project::new("Evaluation"));
    session.transact(0, [Edit::PutTree(tree.clone())]).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("cases.menger");
    session.project().save(&path).unwrap();
    let project = Project::open(path).unwrap();
    assert!(
        run_case(project.trees(), tree_id, case, Precision::Fp32, options(64))
            .unwrap()
            .passed()
    );

    tree.tests[0].expected.insert(output, json!(16_777_218.0));
    let outcome = run_case(
        &tree_set([tree]),
        tree_id,
        case,
        Precision::Fp32,
        options(64),
    )
    .unwrap();
    assert_eq!(outcome.mismatches, [output]);
    assert!(!outcome.passed());
}

#[test]
fn integer_overflow_and_unrepresentable_values_are_diagnostics() {
    use Constant::*;
    use MathType::Float;
    assert_eq!(
        super::cpu_ops::evaluate(Builtin::Add, &[&I32(i32::MAX), &I32(1)], &MathType::I32),
        Err(NumericError::IntegerOverflow)
    );
    assert_eq!(
        super::cpu_ops::evaluate(
            Builtin::Cast,
            &[&Fp64(9_223_372_036_854_775_808.0)],
            &MathType::I64
        ),
        Err(NumericError::InvalidConversion)
    );
    let float = Float {
        precision: Precision::Fp32,
    };
    assert_eq!(
        super::cpu_ops::evaluate(Builtin::Multiply, &[&Fp32(f32::MAX), &Fp32(2.0)], &float),
        Err(NumericError::NonFinite)
    );
    assert_eq!(
        super::cpu_ops::evaluate(Builtin::Sqrt, &[&Fp32(-1.0)], &float),
        Err(NumericError::NegativeSquareRoot)
    );
}

#[test]
fn complex_and_quaternion_use_their_defined_algebra() {
    let typed = |ty: &MathType, json: Value| Constant::from_json(ty, &json).unwrap();
    let complex = MathType::Complex {
        precision: Precision::Fp32,
    };
    let a = typed(&complex, json!([2.0, 3.0]));
    let b = typed(&complex, json!([2.0, 1.0]));
    let product = super::cpu_ops::evaluate(Builtin::Multiply, &[&a, &b], &complex).unwrap();
    assert_eq!(product[0], typed(&complex, json!([1.0, 8.0])));
    let quotient = super::cpu_ops::evaluate(Builtin::Divide, &[&product[0], &b], &complex).unwrap();
    assert_eq!(quotient[0], a);
    let quat = MathType::Quaternion {
        precision: Precision::Fp64,
    };
    let i = typed(&quat, json!([1.0, 0.0, 0.0, 0.0]));
    let j = typed(&quat, json!([0.0, 1.0, 0.0, 0.0]));
    assert_eq!(
        super::cpu_ops::evaluate(Builtin::Multiply, &[&i, &j], &quat).unwrap()[0],
        typed(&quat, json!([0.0, 0.0, 1.0, 0.0]))
    );
}
