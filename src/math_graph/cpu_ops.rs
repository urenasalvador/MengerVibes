// SPDX-License-Identifier: GPL-3.0-only

use super::{Builtin, Constant, MathType, Precision};

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error, serde::Serialize)]
pub enum NumericError {
    #[error("division by zero")]
    DivisionByZero,
    #[error("square root requires a nonnegative input")]
    NegativeSquareRoot,
    #[error("integer result is outside its representable range")]
    IntegerOverflow,
    #[error("conversion is outside the destination type's range")]
    InvalidConversion,
    #[error("operation produced a non-finite value")]
    NonFinite,
}

type Number<T> = Result<T, NumericError>;

pub(super) fn evaluate(
    op: Builtin,
    args: &[&Constant],
    output: &MathType,
) -> Number<smallvec::SmallVec<[Constant; 4]>> {
    evaluate_with_detail(op, args, output, 0.0)
}

pub(super) fn evaluate_with_detail(
    op: Builtin,
    args: &[&Constant],
    output: &MathType,
    detail: f32,
) -> Number<smallvec::SmallVec<[Constant; 4]>> {
    use Builtin::*;
    use Constant::*;

    let value = match op {
        op if super::FractalField::from_builtin(op).is_some() => {
            super::fractal_cpu::evaluate(super::FractalField::from_builtin(op).unwrap(), args, output, detail)?
        }
        Mutation => match output.precision().unwrap() {
            Precision::Fp32 => mutate::<f32>(args).checked()?,
            Precision::Fp64 => mutate::<f64>(args).checked()?,
        },
        IntegerZero if *output == MathType::I64 => I64(0),
        IntegerZero => I32(0),
        NegativeRadiansPerDegree => match output.precision().unwrap() {
            Precision::Fp32 => Fp32(super::builtin::NEGATIVE_RADIANS_PER_DEGREE),
            Precision::Fp64 => Fp64(f64::from(super::builtin::NEGATIVE_RADIANS_PER_DEGREE)),
        },
        Construct => Aggregate(args.iter().map(|item| (*item).clone()).collect()),
        Decompose => return Ok(parts(args[0]).iter().cloned().collect()),
        Select => args[if boolean(args[0]) { 1 } else { 2 }].clone(),
        Observe => args[0].clone(),
        And => Bool(boolean(args[0]) && boolean(args[1])),
        Or => Bool(boolean(args[0]) || boolean(args[1])),
        Not => Bool(!boolean(args[0])),
        Equal => Bool(args[0] == args[1]),
        Less => Bool(match (args[0], args[1]) {
            (I32(a), I32(b)) => a < b,
            (I64(a), I64(b)) => a < b,
            (Fp32(a), Fp32(b)) => a < b,
            (Fp64(a), Fp64(b)) => a < b,
            _ => unreachable!("typed comparison"),
        }),
        Cast => cast(args[0], output)?,
        Multiply | Divide
            if matches!(
                output,
                MathType::Complex { .. } | MathType::Quaternion { .. }
            ) =>
        {
            match output.precision().unwrap() {
                Precision::Fp32 => product::<f32>(op, args, output)?,
                Precision::Fp64 => product::<f64>(op, args, output)?,
            }
        }
        Dot | Length => match output.precision().unwrap() {
            Precision::Fp32 => fold_vector::<f32>(op, args)?,
            Precision::Fp64 => fold_vector::<f64>(op, args)?,
        },
        Scale => Aggregate(
            parts(args[0])
                .iter()
                .map(|left| arithmetic(Multiply, left, Some(args[1])))
                .collect::<Number<_>>()?,
        ),
        Add | Subtract | Negate if matches!(args[0], Aggregate(_)) => {
            let values = parts(args[0]);
            let right = args.get(1).map(|value| parts(value));
            Aggregate(
                values
                    .iter()
                    .enumerate()
                    .map(|(index, left)| arithmetic(op, left, right.map(|items| &items[index])))
                    .collect::<Number<_>>()?,
            )
        }
        _ => arithmetic(op, args[0], args.get(1).copied())?,
    };
    Ok(smallvec::smallvec![value])
}

fn boolean(value: &Constant) -> bool {
    let Constant::Bool(value) = value else {
        unreachable!("typed Boolean")
    };
    *value
}

pub(super) fn parts(value: &Constant) -> &[Constant] {
    let Constant::Aggregate(values) = value else {
        unreachable!("typed aggregate")
    };
    values
}

fn arithmetic(op: Builtin, left: &Constant, right: Option<&Constant>) -> Number<Constant> {
    use Builtin::*;
    use Constant::*;

    macro_rules! integer {
        ($variant:ident, $a:expr) => {{
            let b = || match right {
                Some($variant(b)) => *b,
                _ => unreachable!("typed integer operands"),
            };
            let a = $a;
            let value = match op {
                Add => a.checked_add(b()),
                Subtract => a.checked_sub(b()),
                Multiply => a.checked_mul(b()),
                Divide => {
                    if b() == 0 {
                        return Err(NumericError::DivisionByZero);
                    }
                    a.checked_div(b())
                }
                Negate => a.checked_neg(),
                Abs => a.checked_abs(),
                Min => Some(a.min(b())),
                Max => Some(a.max(b())),
                _ => unreachable!("typed integer arithmetic"),
            };
            value.map($variant).ok_or(NumericError::IntegerOverflow)
        }};
    }

    match left {
        I32(a) => integer!(I32, *a),
        I64(a) => integer!(I64, *a),
        Fp32(a) => float_arithmetic(op, *a, right),
        Fp64(a) => float_arithmetic(op, *a, right),
        _ => unreachable!("typed arithmetic"),
    }
}

pub(super) trait Float:
    Copy
    + PartialOrd
    + std::ops::Add<Output = Self>
    + std::ops::Sub<Output = Self>
    + std::ops::Mul<Output = Self>
    + std::ops::Div<Output = Self>
    + std::ops::Neg<Output = Self>
{
    const ZERO: Self;
    fn from_constant(value: &Constant) -> Self;
    fn literal(value: f64) -> Self;
    fn checked(self) -> Number<Constant>;
    fn abs(self) -> Self;
    fn sqrt(self) -> Self;
    fn sin(self) -> Self;
    fn cos(self) -> Self;
    fn floor(self) -> Self;
    fn min(self, other: Self) -> Self;
    fn max(self, other: Self) -> Self;
    fn hypot(self, other: Self) -> Self;
    fn pow(self, exponent: Self) -> Self;
    fn ln(self) -> Self;
    fn atan2(self, other: Self) -> Self;
    fn acos(self) -> Self;
}

fn mutate<T: Float>(args: &[&Constant]) -> T {
    let factor = T::from_constant(args[2]).max(T::ZERO).min(T::literal(1.0));
    T::from_constant(args[0]) * (T::literal(1.0) - factor) + T::from_constant(args[1]) * factor
}

macro_rules! impl_float {
    ($ty:ty, $variant:ident) => {
        impl Float for $ty {
            const ZERO: Self = 0.0;
            fn literal(value: f64) -> Self { value as Self }
            fn from_constant(value: &Constant) -> Self {
                let Constant::$variant(value) = value else {
                    unreachable!("typed float")
                };
                *value
            }
            fn checked(self) -> Number<Constant> {
                self.is_finite()
                    .then_some(Constant::$variant(self))
                    .ok_or(NumericError::NonFinite)
            }
            fn abs(self) -> Self {
                self.abs()
            }
            fn sqrt(self) -> Self {
                self.sqrt()
            }
            fn sin(self) -> Self {
                self.sin()
            }
            fn cos(self) -> Self {
                self.cos()
            }
            fn floor(self) -> Self {
                self.floor()
            }
            fn min(self, other: Self) -> Self {
                self.min(other)
            }
            fn max(self, other: Self) -> Self {
                self.max(other)
            }
            fn hypot(self, other: Self) -> Self {
                self.hypot(other)
            }
            fn pow(self, exponent: Self) -> Self { self.powf(exponent) }
            fn ln(self) -> Self { self.ln() }
            fn atan2(self, other: Self) -> Self { self.atan2(other) }
            fn acos(self) -> Self { self.acos() }
        }
    };
}

impl_float!(f32, Fp32);
impl_float!(f64, Fp64);

fn float_arithmetic<T: Float>(op: Builtin, a: T, right: Option<&Constant>) -> Number<Constant> {
    use Builtin::*;
    let b = || T::from_constant(right.expect("binary float operation"));
    match op {
        Add => a + b(),
        Subtract => a - b(),
        Multiply => a * b(),
        Divide => {
            let b = b();
            if b == T::ZERO {
                return Err(NumericError::DivisionByZero);
            }
            a / b
        }
        Negate => -a,
        Abs => a.abs(),
        Min => a.min(b()),
        Max => a.max(b()),
        Sin => a.sin(),
        Cos => a.cos(),
        Floor => a.floor(),
        Sqrt => {
            if a < T::ZERO {
                return Err(NumericError::NegativeSquareRoot);
            }
            a.sqrt()
        }
        _ => unreachable!("typed float operation"),
    }
    .checked()
}

fn fold_vector<T: Float>(op: Builtin, args: &[&Constant]) -> Number<Constant> {
    let a = parts(args[0]).iter().map(T::from_constant);
    match op {
        Builtin::Dot => {
            let b = parts(args[1]).iter().map(T::from_constant);
            a.zip(b).fold(T::ZERO, |sum, (a, b)| sum + a * b)
        }
        Builtin::Length => a.fold(T::ZERO, T::hypot),
        _ => unreachable!("typed reduction"),
    }
    .checked()
}

fn components<T: Float, const N: usize>(value: &Constant) -> [T; N] {
    let array: &[Constant; N] = parts(value).try_into().expect("typed component count");
    std::array::from_fn(|i| T::from_constant(&array[i]))
}

fn product<T: Float>(op: Builtin, args: &[&Constant], output: &MathType) -> Number<Constant> {
    let values = if matches!(output, MathType::Complex { .. }) {
        let [a, b] = components::<T, 2>(args[0]);
        let [c, d] = components::<T, 2>(args[1]);
        if op == Builtin::Multiply {
            [a * c - b * d, a * d + b * c]
        } else {
            let scale = c.abs().max(d.abs());
            if scale == T::ZERO {
                return Err(NumericError::DivisionByZero);
            }
            let (c, d) = (c / scale, d / scale);
            let norm = c * c + d * d;
            let (c, d) = (c / norm, d / norm);
            [(a * c + b * d) / scale, (b * c - a * d) / scale]
        }
        .into_iter()
        .map(T::checked)
        .collect::<Number<Vec<_>>>()?
    } else {
        // Hamilton product. Quaternion lanes are x, y, z, w.
        let [x, y, z, w] = components::<T, 4>(args[0]);
        let [a, b, c, d] = components::<T, 4>(args[1]);
        [
            w * a + x * d + y * c - z * b,
            w * b - x * c + y * d + z * a,
            w * c + x * b - y * a + z * d,
            w * d - x * a - y * b - z * c,
        ]
        .into_iter()
        .map(T::checked)
        .collect::<Number<Vec<_>>>()?
    };
    Ok(Constant::Aggregate(values))
}

fn cast(value: &Constant, output: &MathType) -> Number<Constant> {
    use Constant::*;
    let invalid = NumericError::InvalidConversion;
    match output {
        MathType::I32 => match *value {
            I64(value) => i32::try_from(value).map(I32).map_err(|_| invalid),
            Fp32(value) => {
                checked_integer(f64::from(value), 2f64.powi(31)).map(|value| I32(value as i32))
            }
            Fp64(value) => checked_integer(value, 2f64.powi(31)).map(|value| I32(value as i32)),
            _ => unreachable!("typed cast"),
        },
        MathType::I64 => match *value {
            I32(value) => Ok(I64(i64::from(value))),
            Fp32(value) => checked_integer(f64::from(value), 2f64.powi(63)).map(I64),
            Fp64(value) => checked_integer(value, 2f64.powi(63)).map(I64),
            _ => unreachable!("typed cast"),
        },
        MathType::Float {
            precision: Precision::Fp32,
        } => match *value {
            I32(value) => Ok(Fp32(value as f32)),
            I64(value) => Ok(Fp32(value as f32)),
            Fp64(value) => (value as f32).checked().map_err(|_| invalid),
            _ => unreachable!("typed cast"),
        },
        MathType::Float {
            precision: Precision::Fp64,
        } => match *value {
            I32(value) => Ok(Fp64(f64::from(value))),
            I64(value) => Ok(Fp64(value as f64)),
            Fp32(value) => Ok(Fp64(f64::from(value))),
            _ => unreachable!("typed cast"),
        },
        _ => {
            let scalar = MathType::Float {
                precision: output.precision().expect("typed aggregate cast"),
            };
            parts(value)
                .iter()
                .map(|entry| cast(entry, &scalar))
                .collect::<Number<_>>()
                .map(Aggregate)
        }
    }
}

fn checked_integer(value: f64, limit: f64) -> Number<i64> {
    let value = value.trunc();
    if (-limit..limit).contains(&value) {
        Ok(value as i64)
    } else {
        Err(NumericError::InvalidConversion)
    }
}
