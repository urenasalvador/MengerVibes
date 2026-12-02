// SPDX-License-Identifier: GPL-3.0-only

use std::fmt::Write as _;

use super::{Error, Source};
use crate::math_graph::{Builtin, MathType};

pub(super) fn emit(
    source: &mut Source,
    body: &mut String,
    op: Builtin,
    args: &[String],
    inputs: &[MathType],
    outputs: &[MathType],
    names: &[String],
) -> Result<(), Error> {
    let a = args.first().map_or("", String::as_str);
    let b = args.get(1).map_or("", String::as_str);
    let ty = &outputs[0];
    let temporary = &names[0];
    use Builtin::*;
    let expression = match op {
        Observe => a.to_owned(),
        Select => choose(ty, &args[2], b, a, source)?,
        Construct => source.construct(ty, args)?,
        Decompose => {
            for (i, name) in names.iter().enumerate() {
                let field = if matches!(inputs[0], MathType::Record { .. }) {
                    format!("{a}.f{i}")
                } else {
                    format!("{a}[{i}]")
                };
                writeln!(body, "let {name} = {field};").unwrap();
            }
            return Ok(());
        }
        Equal => format!("({a} == {b})"),
        Less => format!("({a} < {b})"),
        And => format!("({a} && {b})"),
        Or => format!("({a} || {b})"),
        Not => format!("(!{a})"),
        Cast if *ty == MathType::I32 => {
            writeln!(
                body,
                "if ({a} < -2147483648.0 || {a} >= 2147483648.0) {{ mv_fault = 1u; }}"
            )
            .unwrap();
            format!("i32({a})")
        }
        Cast => format!("f32({a})"),
        Multiply | Divide
            if matches!(ty, MathType::Complex { .. } | MathType::Quaternion { .. }) =>
        {
            product(ty, op, a, b, source, body, temporary)?
        }
        Dot => {
            let count = inputs[0].lanes().unwrap();
            (0..count).fold("0.0".to_owned(), |sum, i| {
                format!("({sum} + {a}[{i}] * {b}[{i}])")
            })
        }
        Length => {
            let count = inputs[0].lanes().unwrap();
            let scale = (0..count).fold("0.0".to_owned(), |max, i| {
                format!("max({max}, abs({a}[{i}]))")
            });
            writeln!(body, "let {temporary}_scale = {scale}; var {temporary}_length = 0.0; if {temporary}_scale != 0.0 {{").unwrap();
            for i in 0..count {
                writeln!(body, "let {temporary}_n{i} = {a}[{i}] / {temporary}_scale; {temporary}_length += {temporary}_n{i} * {temporary}_n{i};").unwrap();
            }
            writeln!(
                body,
                "{temporary}_length = sqrt({temporary}_length) * {temporary}_scale; }}"
            )
            .unwrap();
            format!("{temporary}_length")
        }
        Add | Subtract | Negate | Scale if ty.lanes().unwrap() > 1 => {
            let parts: Vec<_> = (0..ty.lanes().unwrap())
                .map(|i| match op {
                    Add => format!("{a}[{i}] + {b}[{i}]"),
                    Subtract => format!("{a}[{i}] - {b}[{i}]"),
                    Negate => format!("-{a}[{i}]"),
                    Scale => format!("{a}[{i}] * {b}"),
                    _ => unreachable!(),
                })
                .collect();
            source.construct(ty, &parts)?
        }
        Scale => {
            let ty_name = source.ty(ty)?;
            format!("{ty_name}({a}[0] * {b})")
        }
        Add | Subtract | Multiply | Divide | Negate | Abs if *ty == MathType::I32 => {
            checked_integer(op, a, b, temporary, body)
        }
        Add | Subtract | Negate
            if matches!(ty, MathType::Vector { .. } | MathType::Matrix { .. }) =>
        {
            let expr = match op {
                Add => format!("{a}[0] + {b}[0]"),
                Subtract => format!("{a}[0] - {b}[0]"),
                _ => format!("-{a}[0]"),
            };
            source.construct(ty, &[expr])?
        }
        Add => format!("{a} + {b}"),
        Subtract => format!("{a} - {b}"),
        Multiply => format!("{a} * {b}"),
        Divide => {
            writeln!(body, "if {b} == 0.0 {{ mv_fault = 1u; }}").unwrap();
            format!("{a} / {b}")
        }
        Negate => format!("-{a}"),
        Abs => format!("abs({a})"),
        Min => format!("min({a}, {b})"),
        Max => format!("max({a}, {b})"),
        Sqrt => {
            writeln!(body, "if {a} < 0.0 {{ mv_fault = 1u; }}").unwrap();
            format!("sqrt({a})")
        }
        Sin => format!("sin({a})"),
        Cos => format!("cos({a})"),
        Floor => format!("floor({a})"),
        Mutation => format!("mix({a}, {b}, clamp({}, 0.0, 1.0))", args[2]),
        Mandelbulb | Mandelbox | Kifs | AmazingSurface | PseudoKleinian | Sierpinski | FourBranch => {
            let kernel = super::super::FractalField::from_builtin(op).unwrap().kernel_name();
            let p = format!("vec3<f32>({a}[0], {a}[1], {a}[2])");
            format!("mv_fractal_{kernel}({p}, {})", args[1..].join(", "))
        }
        IntegerZero => "0i".into(),
        NegativeRadiansPerDegree => format!(
            "bitcast<f32>({}u)",
            super::super::builtin::NEGATIVE_RADIANS_PER_DEGREE.to_bits()
        ),
    };
    writeln!(body, "let {temporary} = {expression};").unwrap();
    Ok(())
}

fn choose(
    ty: &MathType,
    no: &str,
    yes: &str,
    test: &str,
    source: &mut Source,
) -> Result<String, Error> {
    match ty {
        MathType::Bool | MathType::I32 | MathType::Float { .. } => {
            Ok(format!("select({no}, {yes}, {test})"))
        }
        MathType::Record { fields } => {
            let parts = fields
                .iter()
                .enumerate()
                .map(|(i, field)| {
                    choose(
                        &field.ty,
                        &format!("{no}.f{i}"),
                        &format!("{yes}.f{i}"),
                        test,
                        source,
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            source.construct(ty, &parts)
        }
        _ => {
            let parts = (0..ty.lanes().unwrap())
                .map(|i| format!("select({no}[{i}], {yes}[{i}], {test})"))
                .collect::<Vec<_>>();
            source.construct(ty, &parts)
        }
    }
}

fn product(
    ty: &MathType,
    op: Builtin,
    a: &str,
    b: &str,
    source: &mut Source,
    body: &mut String,
    name: &str,
) -> Result<String, Error> {
    let parts = if matches!(ty, MathType::Complex { .. }) {
        if op == Builtin::Multiply {
            vec![
                format!("{a}[0] * {b}[0] - {a}[1] * {b}[1]"),
                format!("{a}[0] * {b}[1] + {a}[1] * {b}[0]"),
            ]
        } else {
            writeln!(body, "let {name}_scale = max(abs({b}[0]), abs({b}[1])); if {name}_scale == 0.0 {{ mv_fault = 1u; }}").unwrap();
            writeln!(body, "let {name}_c = {b}[0] / {name}_scale; let {name}_d = {b}[1] / {name}_scale; let {name}_norm = {name}_c * {name}_c + {name}_d * {name}_d;").unwrap();
            vec![
                format!(
                    "({a}[0] * ({name}_c / {name}_norm) + {a}[1] * ({name}_d / {name}_norm)) / {name}_scale"
                ),
                format!(
                    "({a}[1] * ({name}_c / {name}_norm) - {a}[0] * ({name}_d / {name}_norm)) / {name}_scale"
                ),
            ]
        }
    } else {
        vec![
            format!("{a}[3] * {b}[0] + {a}[0] * {b}[3] + {a}[1] * {b}[2] - {a}[2] * {b}[1]"),
            format!("{a}[3] * {b}[1] - {a}[0] * {b}[2] + {a}[1] * {b}[3] + {a}[2] * {b}[0]"),
            format!("{a}[3] * {b}[2] + {a}[0] * {b}[1] - {a}[1] * {b}[0] + {a}[2] * {b}[3]"),
            format!("{a}[3] * {b}[3] - {a}[0] * {b}[0] - {a}[1] * {b}[1] - {a}[2] * {b}[2]"),
        ]
    };
    source.construct(ty, &parts)
}

fn checked_integer(op: Builtin, a: &str, b: &str, name: &str, body: &mut String) -> String {
    use Builtin::*;
    let min = "bitcast<i32>(0x80000000u)";
    match op {
        Add | Subtract => {
            let (operator, condition) = if op == Add {
                ("+", format!("(({a} ^ {name}_r) & ({b} ^ {name}_r))"))
            } else {
                ("-", format!("(({a} ^ {b}) & ({a} ^ {name}_r))"))
            };
            writeln!(
                body,
                "let {name}_r = {a} {operator} {b}; if {condition} < 0 {{ mv_fault = 1u; }}"
            )
            .unwrap();
            format!("{name}_r")
        }
        Multiply => {
            writeln!(body, "let {name}_r = {a} * {b}; if ({a} == {min} && {b} == -1) || ({b} == {min} && {a} == -1) {{ mv_fault = 1u; }} else if {b} != 0 && {name}_r / {b} != {a} {{ mv_fault = 1u; }}").unwrap();
            format!("{name}_r")
        }
        Divide => {
            writeln!(body, "var {name}_r = 0; if {b} == 0 || ({a} == {min} && {b} == -1) {{ mv_fault = 1u; }} else {{ {name}_r = {a} / {b}; }}").unwrap();
            format!("{name}_r")
        }
        Negate | Abs => {
            writeln!(body, "if {a} == {min} {{ mv_fault = 1u; }}").unwrap();
            if op == Negate {
                format!("-{a}")
            } else {
                format!("abs({a})")
            }
        }
        _ => unreachable!(),
    }
}
