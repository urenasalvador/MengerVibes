// SPDX-License-Identifier: GPL-3.0-only

//! Persistent node trees, catalog imports and project revisions.
//!
//! Use [`ProjectSession`] to edit the domain and [`Project`] for I/O.
//! Links and group instances refer to stable IDs, and stored workspaces carry
//! editor view state. Operation semantics and evaluation are separate layers.

mod builtin;
mod catalog;
pub mod cpu;
mod cpu_ops;
mod fractal_nodes;
mod fractal_cpu;
pub mod gpu;
pub mod ir;
mod menger_cpu;
mod native_field;
mod legacy;
mod lower;
pub mod mcp;
mod model;
mod project;
mod reference_fields;
mod storage;
mod types;
mod validation;

pub use builtin::Builtin;
#[doc(hidden)]
pub use fractal_cpu::mandelbox_fp32;
pub use fractal_nodes::{FractalField, mutation_group};
pub use catalog::{Catalog, CollisionPolicy, CoreLibrary, UserLibrary};
pub use legacy::{ImportWarning, LegacyImport};
pub use lower::lower;
pub use model::*;
pub use project::*;
pub use reference_fields::{MAX_MENGER_DEPTH, ReferenceField, menger_study};
pub use types::{Constant, MathType, Precision, RecordField};
pub use validation::{Diagnostic, ErrorCode, Location, validate_trees};

#[cfg(test)]
mod cpu_tests;
#[cfg(test)]
mod gpu_tests;
#[cfg(test)]
mod ir_tests;
#[cfg(test)]
mod tests;
