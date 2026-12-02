// SPDX-License-Identifier: GPL-3.0-only

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

use super::model::PortShape;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Precision {
    #[default]
    Fp32,
    Fp64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MathType {
    Bool,
    I32,
    I64,
    Float {
        precision: Precision,
    },
    Vector {
        size: u32,
        precision: Precision,
    },
    Matrix {
        rows: u32,
        columns: u32,
        precision: Precision,
    },
    Complex {
        precision: Precision,
    },
    Quaternion {
        precision: Precision,
    },
    Record {
        fields: Vec<RecordField>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RecordField {
    pub name: String,
    pub ty: MathType,
}

impl MathType {
    pub(crate) fn from_shape(shape: &PortShape, precision: Precision) -> Option<Self> {
        Some(match shape {
            PortShape::Boolean => Self::Bool,
            PortShape::Integer => Self::I32,
            PortShape::Scalar => Self::Float { precision },
            PortShape::Vector(size) => Self::Vector {
                size: *size,
                precision,
            },
            PortShape::Matrix { rows, columns } => Self::Matrix {
                rows: *rows,
                columns: *columns,
                precision,
            },
            PortShape::Typed(ty) => ty.clone(),
            PortShape::Named(_) => return None,
        })
    }

    pub(crate) fn is_well_formed(&self) -> bool {
        match self {
            Self::Vector { size, .. } => *size != 0,
            Self::Matrix { rows, columns, .. } => *rows != 0 && *columns != 0,
            Self::Record { fields } => {
                let mut names = HashSet::new();
                !fields.is_empty()
                    && fields.iter().all(|field| {
                        !field.name.trim().is_empty()
                            && names.insert(&field.name)
                            && field.ty.is_well_formed()
                    })
            }
            _ => true,
        }
    }

    /// Scalar lanes used by the backend-independent cost model.
    pub fn lanes(&self) -> Option<u64> {
        match self {
            Self::Vector { size, .. } => Some(u64::from(*size)),
            Self::Matrix { rows, columns, .. } => Some(u64::from(*rows) * u64::from(*columns)),
            Self::Complex { .. } => Some(2),
            Self::Quaternion { .. } => Some(4),
            Self::Record { fields } => fields
                .iter()
                .try_fold(0u64, |total, field| total.checked_add(field.ty.lanes()?)),
            _ => Some(1),
        }
    }

    pub(crate) fn precision(&self) -> Option<Precision> {
        match *self {
            Self::Float { precision }
            | Self::Vector { precision, .. }
            | Self::Matrix { precision, .. }
            | Self::Complex { precision }
            | Self::Quaternion { precision } => Some(precision),
            _ => None,
        }
    }

    pub(crate) fn with_precision(&self, new: Precision) -> Option<Self> {
        Some(match *self {
            Self::Float { .. } => Self::Float { precision: new },
            Self::Vector { size, .. } => Self::Vector {
                size,
                precision: new,
            },
            Self::Matrix { rows, columns, .. } => Self::Matrix {
                rows,
                columns,
                precision: new,
            },
            Self::Complex { .. } => Self::Complex { precision: new },
            Self::Quaternion { .. } => Self::Quaternion { precision: new },
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum Constant {
    Bool(bool),
    I32(i32),
    I64(i64),
    Fp32(f32),
    Fp64(f64),
    /// In declared order. Matrices use row-major order.
    Aggregate(Vec<Constant>),
}

impl Constant {
    pub fn from_json(ty: &MathType, value: &serde_json::Value) -> Option<Self> {
        match ty {
            MathType::Bool => Some(Self::Bool(value.as_bool()?)),
            MathType::I32 => Some(Self::I32(value.as_i64()?.try_into().ok()?)),
            MathType::I64 => Some(Self::I64(value.as_i64()?)),
            MathType::Float { precision } => Self::float(*precision, value),
            MathType::Vector { size, precision } => Self::components(*precision, *size, value),
            MathType::Complex { precision } => Self::components(*precision, 2, value),
            MathType::Quaternion { precision } => Self::components(*precision, 4, value),
            MathType::Matrix {
                rows,
                columns,
                precision,
            } => {
                let rows = array(value, *rows)?;
                let mut values = Vec::new();
                for row in rows {
                    for entry in array(row, *columns)? {
                        values.push(Self::float(*precision, entry)?);
                    }
                }
                Some(Self::Aggregate(values))
            }
            MathType::Record { fields } => {
                let object = value.as_object()?;
                if object.len() != fields.len() {
                    return None;
                }
                let fields = fields
                    .iter()
                    .map(|field| Self::from_json(&field.ty, object.get(&field.name)?))
                    .collect::<Option<Vec<_>>>()?;
                Some(Self::Aggregate(fields))
            }
        }
    }

    fn components(precision: Precision, count: u32, value: &serde_json::Value) -> Option<Self> {
        let values = array(value, count)?
            .iter()
            .map(|item| Self::float(precision, item))
            .collect::<Option<Vec<_>>>()?;
        Some(Self::Aggregate(values))
    }

    fn float(precision: Precision, value: &serde_json::Value) -> Option<Self> {
        let value = value.as_f64()?;
        match precision {
            Precision::Fp32 => {
                let rounded = value as f32;
                rounded.is_finite().then_some(Self::Fp32(rounded))
            }
            Precision::Fp64 => value.is_finite().then_some(Self::Fp64(value)),
        }
    }
}

fn array(value: &serde_json::Value, count: u32) -> Option<&[serde_json::Value]> {
    let items = value.as_array()?;
    (items.len() == count as usize).then_some(items)
}
