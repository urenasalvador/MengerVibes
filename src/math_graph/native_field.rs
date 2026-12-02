// SPDX-License-Identifier: GPL-3.0-only

//! Specialize supported distance graphs once per render job.

use std::{
    collections::BTreeSet,
    sync::{Arc, OnceLock},
};

use super::{
    Builtin, Constant, Id, Precision,
    cpu_ops::Float,
    fractal_cpu::{evaluate_typed, mandelbox_native},
    ir::{Function, InstructionKind, Program, ValueId},
    menger_cpu::same_body,
};

#[derive(Clone)]
pub(super) enum Field {
    Cube,
    Mandelbox {
        depth: i32,
        settings: [f64; 4],
    },
    Menger {
        depth: u32,
        width: f64,
        cell: f64,
        rotation: [(f64, f64); 3],
    },
    /// Any other built-in fractal with literal settings (not Mandelbox, which has its own variant).
    Fractal {
        field: super::FractalField,
        depth: i32,
        controls: [f64; 4],
    },
    Blend(Box<Self>, Box<Self>, f64),
}

impl Field {
    pub fn sample<T: Float>(&self, point: [T; 3], detail: f32) -> T {
        match self {
            Self::Cube => cube(point),
            Self::Mandelbox { depth, settings } => {
                mandelbox_native(point, *depth, settings.map(T::literal), detail)
            }
            Self::Menger {
                depth,
                width,
                cell,
                rotation,
            } => menger(
                point,
                *depth,
                T::literal(*width),
                T::literal(*cell),
                rotation.map(|(c, s)| (T::literal(c), T::literal(s))),
            ),
            Self::Fractal {
                field,
                depth,
                controls,
            } => evaluate_typed(*field, point, *depth, controls.map(T::literal), detail),
            // A term with weight 0 or 1 cannot change the result, so it is not sampled.
            Self::Blend(a, _, weight) if *weight == 0.0 => a.sample(point, detail),
            Self::Blend(_, b, weight) if *weight == 1.0 => b.sample(point, detail),
            Self::Blend(a, b, weight) => {
                a.sample(point, detail) * (T::literal(1.0) - T::literal(*weight))
                    + b.sample(point, detail) * T::literal(*weight)
            }
        }
    }
}

#[derive(Clone)]
enum Value {
    Position,
    Constant(Constant),
    Float(f64),
    Field(Field),
}

use Value::{Constant as Literal, Float as Scalar, Position};

fn literal(value: Constant) -> Value {
    match value {
        Constant::Fp32(value) => Scalar(f64::from(value)),
        Constant::Fp64(value) => Scalar(value),
        value => Literal(value),
    }
}

pub(super) fn prepare(
    program: &Program,
    position: Id,
    output: ValueId,
    bodies: &BTreeSet<Id>,
    precision: Precision,
) -> Option<Field> {
    if program
        .functions()
        .values()
        .flat_map(|function| &function.values)
        .any(|value| {
            value
                .ty
                .precision()
                .is_some_and(|actual| actual != precision)
        })
    {
        return None;
    }
    let entry = program.entry();
    let args = entry
        .inputs
        .iter()
        .map(|input| {
            if input.port == position {
                Some(Position)
            } else {
                Some(literal(entry.input_defaults.get(&input.port)?.clone()))
            }
        })
        .collect::<Option<Vec<_>>>()?;
    match compile(program, entry, &args, &[output], bodies, precision, 0)?.pop()? {
        Value::Field(field) => Some(field),
        _ => None,
    }
}

fn compile(
    program: &Program,
    function: &Function,
    args: &[Value],
    outputs: &[ValueId],
    bodies: &BTreeSet<Id>,
    precision: Precision,
    depth: u32,
) -> Option<Vec<Value>> {
    if depth >= 64 || args.len() != function.inputs.len() {
        return None;
    }
    if let [Position] = args
        && let [output] = outputs
        && function.outputs.first()?.value == *output
        && same_body(function, cube_template(precision).entry())
    {
        return Some(vec![Value::Field(Field::Cube)]);
    }
    let mut values = vec![None; function.values.len()];
    for (binding, value) in function.inputs.iter().zip(args) {
        values[binding.value.0] = Some(value.clone());
    }
    for instruction in &function.instructions {
        let get = |id: &ValueId| values[id.0].as_ref().cloned();
        let result = match &instruction.kind {
            InstructionKind::Literal(value) => vec![Some(literal(value.clone()))],
            InstructionKind::Parameter { index } => {
                vec![Some(literal(function.parameters[*index].default.clone()))]
            }
            InstructionKind::Builtin { op, args } => {
                let args = args.iter().map(get).collect::<Option<Vec<_>>>()?;
                vec![Some(builtin(
                    *op,
                    &args,
                    &function.values[instruction.outputs[0].0].ty,
                    precision,
                )?)]
            }
            InstructionKind::Call { tree, args } => {
                let args = args.iter().map(get).collect::<Option<Vec<_>>>()?;
                let called = &program.functions()[tree];
                let outputs: Vec<_> = called.outputs.iter().map(|binding| binding.value).collect();
                compile(
                    program,
                    called,
                    &args,
                    &outputs,
                    bodies,
                    precision,
                    depth + 1,
                )?
                .into_iter()
                .map(Some)
                .collect()
            }
            InstructionKind::Iterate(iteration) => {
                let args = iteration.args.iter().map(get).collect::<Option<Vec<_>>>()?;
                let [
                    Position,
                    Scalar(cell),
                    Value::Field(Field::Cube),
                    Scalar(width),
                    Scalar(cz),
                    Scalar(sz),
                    Scalar(cy),
                    Scalar(sy),
                    Scalar(cx),
                    Scalar(sx),
                    Literal(Constant::I32(0)),
                    Literal(Constant::I32(depth)),
                ] = args.as_slice()
                else {
                    return None;
                };
                if !bodies.contains(&iteration.body)
                    || iteration.stop_result != Some(3)
                    || !(1..=14).contains(&iteration.max_iterations)
                    || !iteration.state.iter().map(|s| (s.argument, s.result)).eq([
                        (0, 0),
                        (1, 1),
                        (2, 2),
                        (10, 4),
                    ])
                    || !(0.0001..=1e4).contains(cell)
                    || !(0.0..=1e4).contains(width)
                {
                    return None;
                }
                let rotation = [(*cz, *sz), (*cy, *sy), (*cx, *sx)];
                if rotation
                    .iter()
                    .any(|(c, s)| !(c.abs() <= 1.0 && s.abs() <= 1.0))
                {
                    return None;
                }
                vec![
                    None,
                    None,
                    Some(Value::Field(Field::Menger {
                        depth: ((*depth).max(1) as u32).min(iteration.max_iterations),
                        width: *width,
                        cell: *cell,
                        rotation,
                    })),
                    None,
                ]
            }
        };
        if result.len() != instruction.outputs.len() {
            return None;
        }
        for (id, value) in instruction.outputs.iter().zip(result) {
            values[id.0] = value;
        }
    }
    outputs.iter().map(|id| values[id.0].take()).collect()
}

fn builtin(
    op: Builtin,
    args: &[Value],
    ty: &super::MathType,
    precision: Precision,
) -> Option<Value> {
    use Value::Field as Distance;
    if let Some(field) = super::FractalField::from_builtin(op)
        && field != super::FractalField::Mandelbox
        && let [Position, Literal(Constant::I32(depth)), controls @ ..] = args
        && controls.len() == field.control_count()
    {
        let mut settings = [0.0; 4];
        for (slot, value) in settings.iter_mut().zip(controls) {
            let Scalar(value) = value else { return None };
            *slot = *value;
        }
        return Some(Distance(Field::Fractal {
            field,
            depth: *depth,
            controls: settings,
        }));
    }
    match (op, args) {
        (
            Builtin::Mandelbox,
            [
                Position,
                Literal(Constant::I32(depth)),
                Scalar(ratio),
                Scalar(limit),
                Scalar(inner),
                Scalar(outer),
            ],
        ) => Some(Distance(Field::Mandelbox {
            depth: *depth,
            settings: [*ratio, *limit, *inner, *outer],
        })),
        (Builtin::Mutation, [Distance(a), Distance(b), Scalar(weight)]) => {
            Some(Distance(Field::Blend(
                Box::new(a.clone()),
                Box::new(b.clone()),
                weight.clamp(0.0, 1.0),
            )))
        }
        (Builtin::Select, [Literal(Constant::Bool(condition)), yes, no]) => {
            Some(if *condition { yes } else { no }.clone())
        }
        _ if super::FractalField::from_builtin(op).is_some_and(super::FractalField::supports_adaptive_detail) => None,
        _ => {
            let literals = args
                .iter()
                .map(|value| match value {
                    Literal(c) => Some(c.clone()),
                    Scalar(value) => Some(match precision {
                        Precision::Fp32 => Constant::Fp32(*value as f32),
                        Precision::Fp64 => Constant::Fp64(*value),
                    }),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()?;
            let result =
                super::cpu_ops::evaluate(op, &literals.iter().collect::<Vec<_>>(), ty).ok()?;
            (result.len() == 1).then(|| literal(result[0].clone()))
        }
    }
}

fn cube_template(precision: Precision) -> &'static Program {
    static FP32: OnceLock<Program> = OnceLock::new();
    static FP64: OnceLock<Program> = OnceLock::new();
    let template = match precision {
        Precision::Fp32 => &FP32,
        Precision::Fp64 => &FP64,
    };
    template.get_or_init(|| {
        let [_, cube, _] = super::menger_study(1, 1.0, [0.0; 3]);
        let entry = cube.id;
        super::lower(&[(entry, Arc::new(cube))].into(), entry, precision)
            .expect("valid cube template")
    })
}

fn cube<T: Float>(point: [T; 3]) -> T {
    let [x, y, z] = point.map(|axis| axis.abs() - T::literal(1.0));
    [x, y, z]
        .into_iter()
        .map(|axis| axis.max(T::ZERO))
        .fold(T::ZERO, T::hypot)
        + x.max(y.max(z)).min(T::ZERO)
}

fn menger<T: Float>(
    mut point: [T; 3],
    depth: u32,
    width: T,
    mut cell: T,
    rotation: [(T, T); 3],
) -> T {
    let mut distance = cube(point);
    for _ in 0..depth {
        let radius = cell * width / T::literal(6.0);
        if distance >= radius {
            break;
        }
        let [x, y, z] = point.map(|axis| {
            let shifted = axis / cell + T::literal(0.5);
            cell * (shifted - shifted.floor() - T::literal(0.5)).abs() - radius
        });
        distance = distance.max(-x.max(y).min(x.max(z).min(y.max(z))));
        for ((a, b), (c, s)) in [(0, 1), (2, 0), (1, 2)].into_iter().zip(rotation) {
            let (x, y) = (point[a], point[b]);
            point[a] = x * c - y * s;
            point[b] = x * s + y * c;
        }
        cell = cell / T::literal(3.0);
    }
    distance
}
