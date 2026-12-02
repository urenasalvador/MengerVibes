// SPDX-License-Identifier: GPL-3.0-only

use super::types::MathType;

/// Stable operation names stored by editable trees.
macro_rules! builtins {
    ($($variant:ident => $opcode:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum Builtin { $($variant),+ }

        impl Builtin {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            pub fn from_opcode(opcode: &str) -> Option<Self> {
                match opcode {
                    $($opcode => Some(Self::$variant),)+
                    _ => None,
                }
            }

            pub const fn opcode(self) -> &'static str {
                match self { $(Self::$variant => $opcode,)+ }
            }
        }
    };
}

builtins! {
    Add => "math.add", Subtract => "math.subtract", Multiply => "math.multiply",
    Divide => "math.divide", Negate => "math.negate", Abs => "math.abs",
    Min => "math.min", Max => "math.max", Sqrt => "math.sqrt",
    Sin => "math.sin", Cos => "math.cos", Floor => "math.floor",
    NegativeRadiansPerDegree => "math.negative_radians_per_degree",
    IntegerZero => "math.integer_zero",
    Dot => "math.dot", Length => "math.length", Scale => "math.scale",
    Equal => "math.equal", Less => "math.less", And => "math.and",
    Or => "math.or", Not => "math.not", Select => "math.select",
    Cast => "math.cast", Construct => "math.construct", Decompose => "math.decompose",
    Observe => "math.observe",
    Mutation => "math.mutation",
    Mandelbulb => "fractal.mandelbulb", Mandelbox => "fractal.mandelbox",
    Kifs => "fractal.kifs", AmazingSurface => "fractal.amazing_surface",
    PseudoKleinian => "fractal.pseudo_kleinian", Sierpinski => "fractal.sierpinski",
    FourBranch => "fractal.four_branch",
}

pub(super) const NEGATIVE_RADIANS_PER_DEGREE: f32 = -std::f32::consts::PI / 180.0;

impl Builtin {
    pub fn accepts(self, inputs: &[MathType], outputs: &[MathType]) -> bool {
        use Builtin::*;
        use MathType::*;

        if let Some(field) = super::FractalField::from_builtin(self) {
            return field.accepts(inputs, outputs);
        }
        match (self, inputs, outputs) {
            (Add | Subtract, [a, b], [out]) => a == b && a == out && numeric(a),
            (Multiply, [a, b], [out]) => {
                a == b
                    && a == out
                    && (ordered(a) || matches!(a, Complex { .. } | Quaternion { .. }))
            }
            (Divide, [a, b], [out]) => {
                a == b && a == out && (ordered(a) || matches!(a, Complex { .. }))
            }
            (Min | Max, [a, b], [out]) => a == b && a == out && ordered(a),
            (Negate, [a], [out]) => a == out && numeric(a),
            (Abs, [a], [out]) => a == out && ordered(a),
            (Sqrt | Sin | Cos | Floor, [a @ Float { .. }], [out]) => a == out,
            (NegativeRadiansPerDegree, [], [Float { .. }]) => true,
            (IntegerZero, [], [I32 | I64]) => true,
            (Dot, [a @ Vector { precision, .. }, b], [Float { precision: out }]) => {
                a == b && precision == out
            }
            (Length, [Vector { precision, .. }], [Float { precision: out }]) => precision == out,
            (Scale, [aggregate, Float { precision }], [out]) => {
                aggregate == out
                    && !matches!(aggregate, Float { .. })
                    && aggregate.precision() == Some(*precision)
            }
            (Less, [a, b], [Bool]) => a == b && ordered(a),
            (Equal, [a, b], [Bool]) => a == b && (ordered(a) || *a == Bool),
            (And | Or, [Bool, Bool], [Bool]) | (Not, [Bool], [Bool]) => true,
            (Select, [Bool, yes, no], [out]) => yes == no && yes == out,
            (Observe, [value], [out]) => value == out,
            (Mutation, [a @ Float { .. }, b, factor], [out]) => a == b && a == factor && a == out,
            (Cast, [a], [out]) => {
                a != out
                    && ((ordered(a) && ordered(out))
                        || out
                            .precision()
                            .and_then(|precision| a.with_precision(precision))
                            .as_ref()
                            == Some(out))
            }
            (Construct, components, [aggregate]) | (Decompose, [aggregate], components) => {
                members(aggregate, components)
            }
            _ => false,
        }
    }
}

fn ordered(ty: &MathType) -> bool {
    matches!(ty, MathType::I32 | MathType::I64 | MathType::Float { .. })
}

fn numeric(ty: &MathType) -> bool {
    ordered(ty) || ty.precision().is_some()
}

fn members(aggregate: &MathType, members: &[MathType]) -> bool {
    match aggregate {
        MathType::Record { fields } => {
            fields.len() == members.len()
                && fields
                    .iter()
                    .zip(members)
                    .all(|(field, ty)| field.ty == *ty)
        }
        MathType::Vector { precision, .. }
        | MathType::Matrix { precision, .. }
        | MathType::Complex { precision }
        | MathType::Quaternion { precision } => {
            aggregate.lanes() == Some(members.len() as u64)
                && members.iter().all(|ty| {
                    *ty == MathType::Float {
                        precision: *precision,
                    }
                })
        }
        _ => false,
    }
}
