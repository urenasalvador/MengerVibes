// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;

use super::{Builtin, Constant, Id, Location, MathType, OutputContract};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ValueId(pub usize);

#[derive(Clone, Debug)]
pub struct ValueInfo {
    pub ty: MathType,
    pub origin: Location,
}

#[derive(Clone, Copy, Debug)]
pub struct Binding {
    pub port: Id,
    pub value: ValueId,
}

#[derive(Clone, Debug)]
pub struct ParameterInfo {
    pub id: Id,
    pub ty: MathType,
    pub default: Constant,
    pub instance_input: Option<(Id, Id)>,
}

#[derive(Clone, Debug)]
pub enum InstructionKind {
    Literal(Constant),
    Parameter { index: usize },
    Builtin { op: Builtin, args: Vec<ValueId> },
    Call { tree: Id, args: Vec<ValueId> },
    Iterate(Iteration),
}

#[derive(Clone, Debug)]
pub struct Instruction {
    pub origin: Location,
    pub outputs: Vec<ValueId>,
    pub kind: InstructionKind,
    pub local_cost: u64,
}

#[derive(Clone, Debug)]
pub struct Iteration {
    pub body: Id,
    /// Initial state and immutable captures in body input order.
    pub args: Vec<ValueId>,
    /// Returned state in the authoring node's declared order.
    pub state: Vec<StateBinding>,
    /// Test after publishing the next state. True exits the loop.
    pub stop_result: Option<usize>,
    pub max_iterations: u32,
    pub update_cost: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StateBinding {
    pub argument: usize,
    pub result: usize,
}

#[derive(Clone, Debug)]
pub struct Function {
    pub tree: Id,
    pub contract: OutputContract,
    pub inputs: Vec<Binding>,
    pub input_defaults: BTreeMap<Id, Constant>,
    pub outputs: Vec<Binding>,
    pub parameters: Vec<ParameterInfo>,
    /// An index is valid only inside this function.
    pub values: Vec<ValueInfo>,
    pub instructions: Vec<Instruction>,
    /// Estimated lane work including the maximum cost of called scopes.
    pub worst_case_cost: u64,
}

#[derive(Clone, Debug)]
pub struct Program {
    pub(crate) entry: Id,
    pub(crate) functions: BTreeMap<Id, Function>,
}

impl Program {
    pub fn entry(&self) -> &Function {
        &self.functions[&self.entry]
    }

    pub fn functions(&self) -> &BTreeMap<Id, Function> {
        &self.functions
    }

    pub fn uses_builtin(&self, builtin: Builtin) -> bool {
        self.functions.values().flat_map(|function| &function.instructions).any(|instruction| {
            matches!(instruction.kind, InstructionKind::Builtin { op, .. } if op == builtin)
        })
    }

    pub fn check_budget(&self, limit: u64) -> Result<(), BudgetExceeded> {
        let required = self.entry().worst_case_cost;
        if required > limit {
            return Err(BudgetExceeded {
                tree: self.entry,
                required,
                limit,
            });
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("tree {tree} requires up to {required} work units, exceeding the limit of {limit}")]
pub struct BudgetExceeded {
    pub tree: Id,
    pub required: u64,
    pub limit: u64,
}
