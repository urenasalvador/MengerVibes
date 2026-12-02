// SPDX-License-Identifier: GPL-3.0-only

use super::{
    cpu::{self, Inputs, ParameterOverrides},
    gpu::{self, BatchError, Error, Kernel, SampleError},
    ir_tests::{increment, repeat, tree_set},
    *,
};
use serde_json::json;

fn adapter_test(test: impl FnOnce(&wgpu::Device, &wgpu::Queue)) {
    let instance = wgpu::Instance::default();
    let Some(adapter) =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
    else {
        eprintln!("No GPU adapter; GPU execution test skipped");
        return;
    };
    println!("Math graph GPU: {:?}", adapter.get_info());
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default(), None))
            .unwrap();
    test(&device, &queue);
}

fn scalar_op(op: Builtin, shape: PortShape, arity: usize) -> NodeTree {
    let socket = || Port {
        id: Id::new_v4(),
        name: "Value".into(),
        shape: shape.clone(),
    };
    let mut tree = NodeTree::new(op.opcode());
    let node = Id::new_v4();
    let argument_ports: Vec<_> = (0..arity).map(|_| socket()).collect();
    let node_output = socket();
    tree.interface = Interface {
        inputs: (0..arity).map(|_| socket()).collect(),
        outputs: vec![socket()],
    };
    let result = &tree.interface.outputs[0];
    tree.links = tree
        .interface
        .inputs
        .iter()
        .zip(&argument_ports)
        .map(|(external, internal)| Link {
            from: Endpoint::Input { port: external.id },
            to: Endpoint::Node {
                node,
                port: internal.id,
            },
        })
        .collect();
    tree.links.push(Link {
        from: Endpoint::Node {
            node,
            port: node_output.id,
        },
        to: Endpoint::Output { port: result.id },
    });
    tree.nodes.push(Node {
        id: node,
        name: op.opcode().into(),
        kind: NodeKind::Operation {
            opcode: op.opcode().into(),
            interface: Interface {
                inputs: argument_ports,
                outputs: vec![node_output],
            },
        },
    });
    tree
}

#[test]
fn gpu_nested_loops_match_cpu_and_respect_capacity() {
    let body = increment();
    let inner = repeat(&body, 2);
    let outer = repeat(&inner, 3);
    let entry = outer.id;
    let out = outer.interface.outputs[0].id;
    let a = outer.interface.inputs[0].id;
    let b = outer.interface.inputs[1].id;
    let trees = tree_set([body, inner, outer]);
    let program = lower(&trees, entry, Precision::Fp32).unwrap();
    assert!(matches!(gpu::compile(&program, 27), Err(Error::Budget(_))));
    let double = lower(&trees, entry, Precision::Fp64).unwrap();
    assert!(matches!(
        gpu::compile(&double, 28),
        Err(Error::UnsupportedType { .. })
    ));
    let shader = gpu::compile(&program, 28).unwrap();
    assert!(matches!(
        gpu::validate_wgsl("not WGSL"),
        Err(Error::Shader(_))
    ));
    adapter_test(|device, queue| {
        let kernel = Kernel::new(device, shader).unwrap();
        let input = [[1.0, 2.0], [0.25, -0.125], [8.25, 1.75]];
        let rows: Vec<_> = input
            .iter()
            .map(|[x, y]| [(a, json!(x)), (b, json!(y))].into())
            .collect();
        let gpu = kernel
            .run(device, queue, &rows, &ParameterOverrides::new())
            .unwrap();
        for (row, gpu) in rows.iter().zip(gpu) {
            let cpu = cpu::evaluate(
                &program,
                row,
                &ParameterOverrides::new(),
                cpu::Target::Outputs,
                cpu::EvaluationOptions::default(),
            )
            .result
            .unwrap();
            let Constant::Fp32(cpu) = *cpu[&out] else {
                panic!()
            };
            let Constant::Fp32(gpu) = *gpu.unwrap()[&out] else {
                panic!()
            };
            assert!((cpu - gpu).abs() <= 1e-6);
        }
        assert!(matches!(
            kernel.run(
                device,
                queue,
                &vec![Inputs::new(); 4097],
                &ParameterOverrides::new()
            ),
            Err(BatchError::Budget)
        ));
    });
}

#[test]
fn gpu_reports_nonfinite_float_and_integer_failures_per_sample() {
    adapter_test(|device, queue| {
        for (op, shape, valid, invalid) in [
            (
                Builtin::Divide,
                PortShape::Scalar,
                [json!(6.0), json!(2.0)],
                [json!(1.0), json!(0.0)],
            ),
            (
                Builtin::Multiply,
                PortShape::Scalar,
                [json!(2.0), json!(3.0)],
                [json!(f32::MAX), json!(2.0)],
            ),
            (
                Builtin::Subtract,
                PortShape::Integer,
                [json!(4), json!(5)],
                [json!(i32::MIN), json!(1)],
            ),
            (
                Builtin::Multiply,
                PortShape::Integer,
                [json!(2), json!(3)],
                [json!(i32::MAX), json!(2)],
            ),
            (
                Builtin::Divide,
                PortShape::Integer,
                [json!(8), json!(4)],
                [json!(i32::MIN), json!(-1)],
            ),
        ] {
            let tree = scalar_op(op, shape, 2);
            let entry = tree.id;
            let inputs: Vec<_> = tree.interface.inputs.iter().map(|port| port.id).collect();
            let program = lower(&tree_set([tree]), entry, Precision::Fp32).unwrap();
            let shader = gpu::compile(&program, 16).unwrap();
            let kernel = Kernel::new(device, shader).unwrap();
            let rows: Vec<Inputs> = [valid, invalid]
                .into_iter()
                .map(|row| inputs.iter().copied().zip(row).collect())
                .collect();
            let result = kernel
                .run(device, queue, &rows, &ParameterOverrides::new())
                .unwrap();
            let cpu = cpu::evaluate(
                &program,
                &rows[0],
                &ParameterOverrides::new(),
                cpu::Target::Outputs,
                cpu::EvaluationOptions::default(),
            );
            assert_eq!(result[0].as_ref().unwrap(), &cpu.result.unwrap());
            assert_eq!(result[1], Err(SampleError::Numeric), "{op:?}");
        }
    });
}

#[test]
fn gpu_uses_parameter_words_without_recompilation_and_handles_a_constant_kernel() {
    let mut tree = NodeTree::new("Parameter and literal");
    let entry = tree.id;
    let parameter = Id::new_v4();
    let port = Port {
        id: Id::new_v4(),
        name: "Value".into(),
        shape: PortShape::Scalar,
    };
    let output = port.id;
    let extra = Port {
        id: Id::new_v4(),
        ..port.clone()
    };
    let node = Id::new_v4();
    let literal = Id::new_v4();
    tree.parameters.push(Parameter {
        id: parameter,
        name: "Value".into(),
        description: String::new(),
        shape: PortShape::Scalar,
        default: json!(1.25),
    });
    tree.nodes.push(Node {
        id: node,
        name: "Parameter".into(),
        kind: NodeKind::Parameter {
            parameter,
            output: port.clone(),
        },
    });
    tree.nodes.push(Node {
        id: literal,
        name: "Literal".into(),
        kind: NodeKind::Literal {
            output: extra.clone(),
            value: json!(6.0),
        },
    });
    tree.links.push(Link {
        from: Endpoint::Node {
            node,
            port: port.id,
        },
        to: Endpoint::Output { port: port.id },
    });
    tree.links.push(Link {
        from: Endpoint::Node {
            node: literal,
            port: extra.id,
        },
        to: Endpoint::Output { port: extra.id },
    });
    tree.interface.outputs.extend([port, extra]);
    let compiled = |tree| {
        gpu::compile(
            &lower(&tree_set([tree]), entry, Precision::Fp32).unwrap(),
            16,
        )
        .unwrap()
    };
    let shader = compiled(tree.clone());
    adapter_test(|device, queue| {
        let kernel = Kernel::new(device, shader).unwrap();
        let result = kernel
            .run(device, queue, &[Inputs::new()], &ParameterOverrides::new())
            .unwrap();
        assert_eq!(*result[0].as_ref().unwrap()[&output], Constant::Fp32(1.25));
        let overrides = [(entry, [(parameter, json!(7.0))].into())].into();
        let result = kernel
            .run(device, queue, &[Inputs::new()], &overrides)
            .unwrap();
        assert_eq!(*result[0].as_ref().unwrap()[&output], Constant::Fp32(7.0));
        tree.nodes.remove(0);
        tree.links.remove(0);
        tree.interface.outputs.remove(0);
        tree.parameters.clear();
        let kernel = Kernel::new(device, compiled(tree)).unwrap();
        assert!(
            kernel
                .run(device, queue, &[Inputs::new()], &ParameterOverrides::new())
                .unwrap()[0]
                .is_ok()
        );
    });
}
