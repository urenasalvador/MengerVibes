// SPDX-License-Identifier: GPL-3.0-only

use std::{collections::BTreeSet, sync::{Arc, OnceLock}};

use super::{Constant, Id, Precision, cpu_ops::Float, ir::{Function, InstructionKind, Iteration, Program}};
use smallvec::{SmallVec, smallvec};

pub(super) fn loop_bodies(program: &Program, precision: Precision) -> BTreeSet<Id> {
    static FP32: OnceLock<Program> = OnceLock::new();
    static FP64: OnceLock<Program> = OnceLock::new();
    let template = match precision { Precision::Fp32 => &FP32, Precision::Fp64 => &FP64 };
    let template = template.get_or_init(|| {
        let [_, _, level] = super::reference_fields::menger_study(12, 1.0, [0.0; 3]);
        let entry = level.id;
        super::lower(&[(entry, Arc::new(level))].into(), entry, precision)
            .expect("valid Menger tunnel level")
    });
    program.functions().iter().filter_map(|(&id, body)| {
        same_body(body, template.entry()).then_some(id)
    }).collect()
}

// Match the lowered operations and wiring, independent of graph identifiers.
// Any edited tunnel formula continues through the general evaluator.
pub(super) fn same_body(a: &Function, b: &Function) -> bool {
    a.instructions.len() == b.instructions.len()
        && a.values.iter().map(|v| &v.ty).eq(b.values.iter().map(|v| &v.ty))
        && a.inputs.iter().map(|v| v.value).eq(b.inputs.iter().map(|v| v.value))
        && a.outputs.iter().map(|v| v.value).eq(b.outputs.iter().map(|v| v.value))
        && a.instructions.iter().zip(&b.instructions).all(|(a, b)| {
            a.outputs == b.outputs && match (&a.kind, &b.kind) {
                (InstructionKind::Literal(a), InstructionKind::Literal(b)) => a == b,
                (InstructionKind::Builtin { op: a, args: x }, InstructionKind::Builtin { op: b, args: y }) => a == b && x == y,
                _ => false,
            }
        })
}

pub(super) fn evaluate_loop(
    iteration: &Iteration,
    args: &[&Constant],
) -> Option<SmallVec<[Constant; 4]>> {
    if iteration.stop_result != Some(3)
        || iteration.max_iterations > super::reference_fields::MAX_MENGER_DEPTH
        || !iteration.state.iter().map(|s| (s.argument, s.result)).eq([(0, 0), (1, 1), (2, 2), (10, 4)])
    {
        return None;
    }
    let [Constant::Aggregate(point), cell, distance, width, cz, sz, cy, sy, cx, sx, Constant::I32(first), Constant::I32(depth)] = args else {
        return None;
    };
    let [x, y, z] = point.as_slice() else { return None };
    let values = [x, y, z, cell, distance, width, cz, sz, cy, sy, cx, sx];
    match cell {
        Constant::Fp32(_) => levels::<f32>(values, *first, *depth, iteration.max_iterations),
        Constant::Fp64(_) => levels::<f64>(values, *first, *depth, iteration.max_iterations),
        _ => None,
    }
}

fn levels<T: Float>(
    values: [&Constant; 12], first: i32, depth: i32, limit: u32,
) -> Option<SmallVec<[Constant; 4]>> {
    let [x, y, z, mut cell, mut distance, width, cz, sz, cy, sy, cx, sx] = values.map(T::from_constant);
    let mut point = [x, y, z];
    let rotation = [(cz, sz), (cy, sy), (cx, sx)];
    if !(T::literal(1e-4)..=T::literal(1e4)).contains(&cell)
        || !(T::ZERO..=T::literal(1e4)).contains(&width)
        || point.iter().any(|x| !(x.abs() <= T::literal(1e8)))
        || rotation.iter().any(|(c, s)| !(c.abs() <= T::literal(1.0) && s.abs() <= T::literal(1.0)))
    {
        return None;
    }
    let half = T::literal(0.5);
    let count = depth.saturating_sub(first).max(1) as u32;
    let mut index = first;
    for _ in 0..count.min(limit) {
        let radius = cell * width / T::literal(6.0);
        let done = distance >= radius;
        if !done {
            let [x, y, z] = point.map(|x| {
                let shifted = x / cell + half;
                cell * (shifted - shifted.floor() - half).abs() - radius
            });
            distance = distance.max(-x.max(y).min(x.max(z).min(y.max(z))));
        }
        for ((a, b), (c, s)) in [(0, 1), (2, 0), (1, 2)].into_iter().zip(rotation) {
            let (x, y) = (point[a], point[b]);
            point[a] = x * c - y * s;
            point[b] = x * s + y * c;
        }
        cell = cell / T::literal(3.0);
        index = index.checked_add(1)?;
        if done { break }
    }
    let coordinates = point.into_iter().map(T::checked).collect::<Result<_, _>>().ok()?;
    Some(smallvec![Constant::Aggregate(coordinates), cell.checked().ok()?, distance.checked().ok()?, Constant::I32(index)])
}
