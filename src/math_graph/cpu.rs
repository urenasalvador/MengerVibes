// SPDX-License-Identifier: GPL-3.0-only

use std::{borrow::Cow, collections::{BTreeMap, BTreeSet}, sync::Arc};
use smallvec::{SmallVec, smallvec};

use super::{
    Constant, Diagnostic, Id, Location, MathType, Precision, Tolerance, TreeSet, cpu_ops,
    ir::{Binding, Function, InstructionKind, Iteration, Program, ValueId},
    menger_cpu,
};

pub use super::cpu_ops::NumericError;

pub type Inputs = BTreeMap<Id, serde_json::Value>;
pub type ParameterOverrides = BTreeMap<Id, Inputs>;
pub type Values = BTreeMap<Id, Arc<Constant>>;

const MAX_SCOPE_DEPTH: usize = 64;

#[derive(Clone)]
enum EvalValue {
    Scalar(Constant),
    Aggregate(Arc<Constant>),
}

impl EvalValue {
    fn new(value: Constant) -> Self {
        match value {
            Constant::Aggregate(_) => Self::Aggregate(Arc::new(value)),
            value => Self::Scalar(value),
        }
    }

    fn as_ref(&self) -> &Constant {
        match self {
            Self::Scalar(value) => value,
            Self::Aggregate(value) => value,
        }
    }

    fn shared(self) -> Arc<Constant> {
        match self {
            Self::Scalar(value) => Arc::new(value),
            Self::Aggregate(value) => value,
        }
    }
}

type Arguments = SmallVec<[Option<EvalValue>; 8]>;
type Results = SmallVec<[EvalValue; 4]>;
type ValuesFrame = Vec<Option<EvalValue>>;

#[derive(Clone, Copy, Debug)]
pub struct EvaluationOptions {
    pub work_limit: u64,
    pub trace_limit: usize,
}

impl Default for EvaluationOptions {
    fn default() -> Self {
        Self {
            work_limit: 1_000_000,
            trace_limit: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Target {
    #[default]
    Outputs,
    Node(Id),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct ScopeStep {
    pub caller: Location,
    pub tree: Id,
    /// Zero-based index when the scope is an iteration body.
    pub iteration: Option<u32>,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct TraceEvent {
    pub scope: Vec<ScopeStep>,
    pub location: Location,
    pub values: Values,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error, serde::Serialize)]
pub enum FailureKind {
    #[error("required input is missing")]
    MissingInput,
    #[error("input port or parameter is unknown")]
    UnknownValue,
    #[error("value does not match the declared type or range")]
    InvalidValue,
    #[error("node is absent from the entry tree")]
    UnknownNode,
    #[error("evaluation work limit exceeded")]
    WorkLimit,
    #[error("nested scope limit exceeded")]
    ScopeLimit,
    #[error(transparent)]
    Numeric(#[from] NumericError),
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error, serde::Serialize)]
#[error("{kind} at {location:?}")]
pub struct Failure {
    pub kind: FailureKind,
    pub location: Location,
    pub scope: Vec<ScopeStep>,
}

#[derive(Debug, serde::Serialize)]
pub struct Evaluation {
    pub result: Result<Values, Failure>,
    pub work: u64,
    pub trace: Vec<TraceEvent>,
    pub trace_truncated: bool,
}

/// Run a validated program on the CPU. Inputs and parameter overrides are keyed
/// by persistent IDs. A diagnostic includes the call/iteration path to the fault.
pub fn evaluate(
    program: &Program,
    inputs: &Inputs,
    overrides: &ParameterOverrides,
    target: Target,
    options: EvaluationOptions,
) -> Evaluation {
    let mut evaluator = Evaluator {
        program,
        options,
        work: 0,
        parameters: Cow::Owned(BTreeMap::new()),
        scopes: Vec::new(),
        frames: Vec::new(),
        trace: Vec::new(),
        trace_truncated: false,
        menger: None,
        prepared: None,
        detail: 0.0,
    };
    let result = evaluator.run(inputs, overrides, target);
    Evaluation {
        result,
        work: evaluator.work,
        trace: evaluator.trace,
        trace_truncated: evaluator.trace_truncated,
    }
}

struct Evaluator<'a> {
    program: &'a Program,
    menger: Option<&'a BTreeSet<Id>>,
    prepared: Option<&'a BTreeMap<Id, PreparedFrame>>,
    detail: f32,
    options: EvaluationOptions,
    work: u64,
    parameters: Cow<'a, BTreeMap<Id, Vec<EvalValue>>>,
    scopes: Vec<ScopeStep>,
    frames: Vec<ValuesFrame>,
    trace: Vec<TraceEvent>,
    trace_truncated: bool,
}

impl Evaluator<'_> {
    fn run(
        &mut self,
        inputs: &Inputs,
        overrides: &ParameterOverrides,
        target: Target,
    ) -> Result<Values, Failure> {
        let entry = self.program.entry();
        for (&tree, values) in overrides {
            let function = self
                .program
                .functions
                .get(&tree)
                .ok_or_else(|| self.fail(at(tree, None), FailureKind::UnknownValue))?;
            for &id in values.keys() {
                if !function
                    .parameters
                    .iter()
                    .any(|parameter| parameter.id == id)
                {
                    return Err(self.fail(at(tree, Some(id)), FailureKind::UnknownValue));
                }
            }
        }
        for (&tree, function) in &self.program.functions {
            let provided = overrides.get(&tree);
            let stored = function
                .parameters
                .iter()
                .map(|parameter| {
                    if let Some(value) = provided.and_then(|items| items.get(&parameter.id)) {
                        let location = at(tree, Some(parameter.id));
                        Ok(EvalValue::new(self.parse(&parameter.ty, value, location)?))
                    } else {
                        Ok(EvalValue::new(parameter.default.clone()))
                    }
                })
                .collect::<Result<Vec<_>, Failure>>()?;
            self.parameters.to_mut().insert(tree, stored);
        }
        for &id in inputs.keys() {
            if !entry.inputs.iter().any(|binding| binding.port == id) {
                return Err(self.fail(at(entry.tree, Some(id)), FailureKind::UnknownValue));
            }
        }
        let (outputs, selected) = select(entry, target)
            .ok_or_else(|| self.fail(at(entry.tree, None), FailureKind::UnknownNode))?;
        let values = entry
            .inputs
            .iter()
            .map(|binding| {
                let info = &entry.values[binding.value.0];
                match inputs.get(&binding.port) {
                    Some(json) => Ok(Some(EvalValue::new(self.parse(&info.ty, json, info.origin)?))),
                    None if selected
                        .as_ref()
                        .is_some_and(|selection| !selection.values[binding.value.0]) =>
                    {
                        Ok(None)
                    }
                    None => entry.input_defaults.get(&binding.port).cloned()
                        .map(|value| Some(EvalValue::new(value)))
                        .ok_or_else(|| self.fail(info.origin, FailureKind::MissingInput)),
                }
            })
            .collect::<Result<Arguments, Failure>>()?;
        let result = self.execute(entry, values, &outputs, selected.as_ref())?;
        Ok(outputs
            .into_iter()
            .map(|binding| binding.port)
            .zip(result.into_iter().map(EvalValue::shared))
            .collect())
    }

    fn execute(
        &mut self,
        function: &Function,
        args: Arguments,
        outputs: &[Binding],
        selected: Option<&Selection>,
    ) -> Result<Results, Failure> {
        let mut values = self.frames.pop().unwrap_or_default();
        values.resize_with(function.values.len(), || None);
        let prepared = self.prepared.map(|plans| &plans[&function.tree]);
        if let Some(plan) = prepared {
            for (slot, value) in &plan.constants {
                values[slot.0] = Some(value.clone());
            }
        }
        for (binding, value) in function.inputs.iter().zip(args) {
            values[binding.value.0] = value;
        }
        let result = self.execute_frame(function, &mut values, outputs, selected, prepared);
        values.clear();
        self.frames.push(values);
        result
    }

    fn execute_frame(
        &mut self,
        function: &Function,
        values: &mut [Option<EvalValue>],
        outputs: &[Binding],
        selected: Option<&Selection>,
        prepared: Option<&PreparedFrame>,
    ) -> Result<Results, Failure> {
        if self.options.trace_limit != 0 {
            self.record(
                at(function.tree, None),
                function
                    .inputs
                    .iter()
                    .filter_map(|binding| Some((binding.port, values[binding.value.0].clone()?.shared()))),
            );
        }
        let indices = prepared.map(|plan| plan.instructions.as_slice());
        for offset in 0..indices.map_or(function.instructions.len(), <[_]>::len) {
            let idx = indices.map_or(offset, |items| items[offset]);
            let instruction = &function.instructions[idx];
            if selected.is_some_and(|selection| !selection.instructions[idx]) {
                continue;
            }
            if prepared.is_none() {
                self.charge(instruction.local_cost, instruction.origin)?;
            }
            let computed = match &instruction.kind {
                InstructionKind::Literal(value) => smallvec![EvalValue::new(value.clone())],
                InstructionKind::Parameter { index } => {
                    smallvec![self.parameters[&function.tree][*index].clone()]
                }
                InstructionKind::Builtin { op, args } => {
                    let args: SmallVec<[&Constant; 8]> = args.iter().map(|id| get(values, *id).as_ref()).collect();
                    let ty = &function.values[instruction.outputs[0].0].ty;
                    cpu_ops::evaluate_with_detail(*op, &args, ty, self.detail)
                        .map_err(|error| self.fail(instruction.origin, error.into()))?
                        .into_iter()
                        .map(EvalValue::new)
                        .collect()
                }
                InstructionKind::Call { tree, args } => self.call(
                    ScopeStep {
                        caller: instruction.origin,
                        tree: *tree,
                        iteration: None,
                    },
                    args.iter().map(|id| Some(get(values, *id).clone())).collect(),
                )?,
                InstructionKind::Iterate(iteration) => {
                    self.iterate(iteration, instruction.origin, values)?
                }
            };
            for (id, value) in instruction.outputs.iter().zip(computed) {
                values[id.0] = Some(value);
            }
            if self.options.trace_limit != 0 {
                self.record(
                    instruction.origin,
                    instruction.outputs.iter().map(|&id| {
                        (
                            function.values[id.0]
                                .origin
                                .port
                                .expect("output has a port"),
                            get(values, id).clone().shared(),
                        )
                    }),
                );
            }
        }
        Ok(outputs
            .iter()
            .map(|binding| get(values, binding.value).clone())
            .collect())
    }

    fn call(
        &mut self,
        step: ScopeStep,
        args: Arguments,
    ) -> Result<Results, Failure> {
        if self.scopes.len() == MAX_SCOPE_DEPTH {
            return Err(self.fail(step.caller, FailureKind::ScopeLimit));
        }
        let function = &self.program.functions[&step.tree];
        self.scopes.push(step);
        let result = self.execute(
            function,
            args,
            &function.outputs,
            None,
        );
        self.scopes.pop();
        result
    }

    fn iterate(
        &mut self,
        loop_ir: &Iteration,
        origin: Location,
        values: &[Option<EvalValue>],
    ) -> Result<Results, Failure> {
        if self.menger.is_some_and(|bodies| bodies.contains(&loop_ir.body)) {
            let inputs: SmallVec<[&Constant; 12]> = loop_ir.args.iter().map(|id| get(values, *id).as_ref()).collect();
            if let Some(result) = menger_cpu::evaluate_loop(loop_ir, &inputs) {
                return Ok(result.into_iter().map(EvalValue::new).collect());
            }
        }
        let mut args: Arguments = loop_ir
            .args
            .iter()
            .map(|id| Some(get(values, *id).clone()))
            .collect();
        for index in 0..loop_ir.max_iterations {
            if self.prepared.is_none() {
                self.charge(loop_ir.update_cost, origin)?;
            }
            let outputs = self.call(
                ScopeStep {
                    caller: origin,
                    tree: loop_ir.body,
                    iteration: Some(index),
                },
                args.clone(),
            )?;
            for state in &loop_ir.state {
                args[state.argument] = Some(outputs[state.result].clone());
            }
            if loop_ir
                .stop_result
                .is_some_and(|i| matches!(outputs[i].as_ref(), Constant::Bool(true)))
            {
                break;
            }
        }
        Ok(loop_ir
            .state
            .iter()
            .map(|state| args[state.argument].clone().expect("validated loop state"))
            .collect())
    }

    fn charge(&mut self, cost: u64, location: Location) -> Result<(), Failure> {
        if cost > self.options.work_limit - self.work {
            return Err(self.fail(location, FailureKind::WorkLimit));
        }
        self.work += cost;
        Ok(())
    }

    fn record(&mut self, location: Location, values: impl Iterator<Item = (Id, Arc<Constant>)>) {
        if self.trace.len() == self.options.trace_limit {
            self.trace_truncated = true;
            return;
        }
        self.trace.push(TraceEvent {
            scope: self.scopes.clone(),
            location,
            values: values.collect(),
        });
    }

    fn parse(
        &self,
        ty: &MathType,
        json: &serde_json::Value,
        location: Location,
    ) -> Result<Constant, Failure> {
        Constant::from_json(ty, json).ok_or_else(|| self.fail(location, FailureKind::InvalidValue))
    }

    fn fail(&self, location: Location, kind: FailureKind) -> Failure {
        Failure {
            kind,
            location,
            scope: self.scopes.clone(),
        }
    }
}

struct Selection {
    values: Vec<bool>,
    instructions: Vec<bool>,
}

fn select(function: &Function, target: Target) -> Option<(Vec<Binding>, Option<Selection>)> {
    let Target::Node(node) = target else {
        return Some((function.outputs.clone(), None));
    };
    let index = function
        .instructions
        .iter()
        .position(|instruction| instruction.origin.node == Some(node))?;
    let outputs: Vec<_> = function.instructions[index]
        .outputs
        .iter()
        .map(|&value| Binding {
            port: function.values[value.0]
                .origin
                .port
                .expect("node output has a port"),
            value,
        })
        .collect();
    let mut selection = Selection {
        values: vec![false; function.values.len()],
        instructions: vec![false; function.instructions.len()],
    };
    selection.instructions[index] = true;
    for i in (0..=index).rev() {
        let instruction = &function.instructions[i];
        if i != index && !instruction.outputs.iter().any(|id| selection.values[id.0]) {
            continue;
        }
        selection.instructions[i] = true;
        let args = match &instruction.kind {
            InstructionKind::Literal(_) | InstructionKind::Parameter { .. } => continue,
            InstructionKind::Builtin { args, .. } | InstructionKind::Call { args, .. } => args,
            InstructionKind::Iterate(body) => &body.args,
        };
        for arg in args {
            selection.values[arg.0] = true;
        }
    }
    Some((outputs, Some(selection)))
}

fn get(values: &[Option<EvalValue>], id: ValueId) -> &EvalValue {
    values[id.0].as_ref().expect("validated SSA producer")
}

fn at(tree: Id, port: Option<Id>) -> Location {
    Location {
        tree,
        port,
        ..Location::default()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CaseError {
    #[error("saved case was not found")]
    MissingCase,
    #[error("case cannot be lowered")]
    Diagnostics(Vec<Diagnostic>),
}

#[derive(Debug, serde::Serialize)]
pub struct CaseResult {
    pub precision: Precision,
    pub evaluation: Evaluation,
    /// Expected output ports outside tolerance. Empty when execution failed.
    pub mismatches: Vec<Id>,
}

impl CaseResult {
    pub fn passed(&self) -> bool {
        self.evaluation.result.is_ok() && self.mismatches.is_empty()
    }
}

pub fn run_case(
    trees: &TreeSet,
    tree: Id,
    case: Id,
    default_precision: Precision,
    options: EvaluationOptions,
) -> Result<CaseResult, CaseError> {
    let case = trees
        .get(&tree)
        .and_then(|tree| tree.tests.iter().find(|item| item.id == case))
        .ok_or(CaseError::MissingCase)?;
    let precision = case.precision.unwrap_or(default_precision);
    let program = super::lower(trees, tree, precision).map_err(CaseError::Diagnostics)?;
    let parameters = [(tree, case.parameters.clone())].into();
    let evaluation = evaluate(
        &program,
        &case.inputs,
        &parameters,
        Target::Outputs,
        options,
    );
    let default = match precision {
        Precision::Fp32 => 1e-6,
        Precision::Fp64 => 1e-12,
    };
    let tolerance = case.tolerance.unwrap_or(Tolerance {
        absolute: default,
        relative: default,
    });
    let mismatches = if let Ok(outputs) = &evaluation.result {
        let entry = program.entry();
        entry
            .outputs
            .iter()
            .filter_map(|binding| {
                let expected = case.expected.get(&binding.port)?;
                let ty = &entry.values[binding.value.0].ty;
                let expected = Constant::from_json(ty, expected).expect("validated case output");
                (!within(&outputs[&binding.port], &expected, tolerance)).then_some(binding.port)
            })
            .collect()
    } else {
        Vec::new()
    };
    Ok(CaseResult {
        precision,
        evaluation,
        mismatches,
    })
}

fn within(a: &Constant, b: &Constant, tolerance: Tolerance) -> bool {
    match (a, b) {
        (Constant::Fp32(a), Constant::Fp32(b)) => close(f64::from(*a), f64::from(*b), tolerance),
        (Constant::Fp64(a), Constant::Fp64(b)) => close(*a, *b, tolerance),
        (Constant::Aggregate(a), Constant::Aggregate(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| within(a, b, tolerance))
        }
        _ => a == b,
    }
}

fn close(a: f64, b: f64, tolerance: Tolerance) -> bool {
    let scale = a.abs().max(b.abs());
    (a - b).abs() <= tolerance.absolute || (a / scale - b / scale).abs() <= tolerance.relative
}

/// A prepared SDF scope for the still renderer. Sample coordinates stay typed
/// from the camera ray through the CPU evaluator.
struct PreparedFrame {
    constants: Vec<(ValueId, EvalValue)>,
    instructions: Vec<usize>,
}

impl PreparedFrame {
    fn compile(function: &Function) -> Self {
        let mut known = vec![None; function.values.len()];
        let mut instructions = Vec::new();
        for (index, instruction) in function.instructions.iter().enumerate() {
            let folded = match &instruction.kind {
                InstructionKind::Literal(value) => Some(smallvec![value.clone()]),
                InstructionKind::Parameter { index } => Some(smallvec![function.parameters[*index].default.clone()]),
                InstructionKind::Builtin { op, .. }
                    if super::FractalField::from_builtin(*op).is_some_and(super::FractalField::supports_adaptive_detail) => None,
                InstructionKind::Builtin { op, args } => args.iter().map(|id| known[id.0].as_ref())
                    .collect::<Option<SmallVec<[&Constant; 8]>>>()
                    .and_then(|args| cpu_ops::evaluate(*op, &args, &function.values[instruction.outputs[0].0].ty).ok()),
                InstructionKind::Call { .. } | InstructionKind::Iterate(_) => None,
            };
            if let Some(values) = folded {
                for (slot, value) in instruction.outputs.iter().zip(values) {
                    known[slot.0] = Some(value);
                }
            } else {
                instructions.push(index);
            }
        }
        let constants = known.into_iter().enumerate().filter_map(|(index, value)| {
            Some((ValueId(index), EvalValue::new(value?)))
        }).collect();
        Self { constants, instructions }
    }
}

pub struct DistanceField {
    program: Program,
    native: Option<super::native_field::Field>,
    prepared: BTreeMap<Id, PreparedFrame>,
    menger: BTreeSet<Id>,
    parameters: BTreeMap<Id, Vec<EvalValue>>,
    precision: Precision,
    position: Id,
    inputs: Arguments,
    output: Binding,
    pub signed: bool,
    adaptive_detail: bool,
}

impl DistanceField {
    pub fn prepare(program: Program, limit: u64) -> Result<Self, String> {
        use super::{DistanceGuarantee, OutputContract};
        let entry = program.entry();
        let OutputContract::DistanceField {
            position,
            distance,
            signed,
            guarantee,
        } = entry.contract
        else {
            return Err("The selected tree does not declare a distance field".into());
        };
        if guarantee == DistanceGuarantee::Unverified {
            return Err(
                "The CPU marcher requires an exact distance or a conservative bound".into(),
            );
        }
        let input = entry.inputs.iter().find(|input| input.port == position)
            .ok_or("The declared position input is missing")?;
        let MathType::Vector { size: 3, precision } = entry.values[input.value.0].ty else {
            return Err("The position input must be a three-component vector".into());
        };
        let inputs = entry.inputs.iter().map(|input| {
            if input.port == position {
                Ok(None)
            } else {
                entry.input_defaults.get(&input.port).cloned().map(|value| Some(EvalValue::new(value)))
                    .ok_or("Every render input besides Position needs a default")
            }
        }).collect::<Result<_, _>>()?;
        let output = *entry
            .outputs
            .iter()
            .find(|binding| binding.port == distance)
            .ok_or("The declared distance output is missing")?;
        if !matches!(entry.values[output.value.0].ty, MathType::Float { .. }) {
            return Err("The declared distance must be a scalar".into());
        }
        program
            .check_budget(limit)
            .map_err(|error| error.to_string())?;
        let parameters = program
            .functions()
            .iter()
            .map(|(&id, function)| {
                (
                    id,
                    function
                        .parameters
                        .iter()
                        .map(|parameter| EvalValue::new(parameter.default.clone()))
                        .collect(),
                )
            })
            .collect();
        let signed = signed || program.uses_builtin(super::Builtin::Mutation);
        let adaptive_detail = super::FractalField::ALL.into_iter()
            .any(|field| field.supports_adaptive_detail() && program.uses_builtin(field.builtin()));
        let menger = menger_cpu::loop_bodies(&program, precision);
        let native = super::native_field::prepare(&program, position, output.value, &menger, precision);
        // The validated worst-case cost already bounds every possible sample.
        let prepared = program.functions().iter().map(|(&id, function)| (id, PreparedFrame::compile(function))).collect();
        Ok(Self {
            program,
            adaptive_detail,
            native,
            prepared,
            menger,
            parameters,
            precision,
            position,
            inputs,
            output,
            signed,
        })
    }

    pub fn sample(&self, point: [f64; 3]) -> Result<f64, Failure> {
        self.sampler().sample(point)
    }

    /// Each render worker keeps one sampler and reuses its execution frames.
    pub fn sampler(&self) -> DistanceSampler<'_> {
        let entry = self.program.entry();
        DistanceSampler {
            field: self,
            coordinates: Arc::new(Constant::Aggregate(vec![Constant::Fp64(0.0); 3])),
            evaluator: Evaluator {
                program: &self.program,
                menger: (!self.menger.is_empty()).then_some(&self.menger),
                prepared: Some(&self.prepared),
                detail: 0.0,
                options: EvaluationOptions {
                    work_limit: entry.worst_case_cost,
                    trace_limit: 0,
                },
                work: 0,
                parameters: Cow::Borrowed(&self.parameters),
                scopes: Vec::new(),
                frames: Vec::new(),
                trace: Vec::new(),
                trace_truncated: false,
            },
        }
    }
}

pub struct DistanceSampler<'a> {
    field: &'a DistanceField,
    evaluator: Evaluator<'a>,
    coordinates: Arc<Constant>,
}

impl DistanceSampler<'_> {
    pub fn is_signed(&self) -> bool {
        self.field.signed
    }

    pub fn sample(&mut self, point: [f64; 3]) -> Result<f64, Failure> {
        self.sample_with_detail(point, 0.0)
    }

    pub fn detail_at(&self, point: [f64; 3], camera: [f64; 3], reduced: bool) -> f32 {
        if !self.field.adaptive_detail {
            return 0.0;
        }
        let delta = std::array::from_fn::<_, 3, _>(|i| point[i] as f32 - camera[i] as f32);
        let distance = (delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2]).sqrt();
        let extra = (-distance.max(0.0001).log2() - 2.0).max(0.0);
        if reduced { extra.min(4.0).round_ties_even() } else { extra.min(11.0) }
    }

    pub fn sample_with_detail(&mut self, point: [f64; 3], detail: f32) -> Result<f64, Failure> {
        let detail = if self.field.adaptive_detail { detail.clamp(0.0, 11.0) } else { 0.0 };
        if let Some(native) = &self.field.native
            && point.iter().all(|value| value.abs() <= 1e8)
        {
            let distance = match self.field.precision {
                Precision::Fp32 => f64::from(native.sample(point.map(|value| value as f32), detail)),
                Precision::Fp64 => native.sample(point, detail),
            };
            if distance.is_finite() {
                return Ok(distance);
            }
        }
        self.evaluator.detail = detail;
        let result = self.sample_graph(point);
        self.evaluator.detail = 0.0;
        result
    }

    #[doc(hidden)]
    pub fn uses_native_field(&self) -> bool {
        self.field.native.is_some()
    }

    #[doc(hidden)]
    pub fn sample_interpreted(&mut self, point: [f64; 3]) -> Result<f64, Failure> {
        let prepared = self.evaluator.prepared.take();
        let result = self.sample_graph(point);
        self.evaluator.prepared = prepared;
        result
    }

    fn sample_graph(&mut self, point: [f64; 3]) -> Result<f64, Failure> {
        let values = point.map(|value| match self.field.precision {
            Precision::Fp32 => Constant::Fp32(value as f32),
            Precision::Fp64 => Constant::Fp64(value),
        });
        let entry = self.field.program.entry();
        if values.iter().any(|value| match value {
            Constant::Fp32(value) => !value.is_finite(),
            Constant::Fp64(value) => !value.is_finite(),
            _ => false,
        }) {
            return Err(self.evaluator.fail(
                at(entry.tree, Some(self.field.position)),
                FailureKind::InvalidValue,
            ));
        }
        let Constant::Aggregate(coordinates) = Arc::make_mut(&mut self.coordinates) else {
            unreachable!("position is always a vector")
        };
        for (coordinate, value) in coordinates.iter_mut().zip(values) {
            *coordinate = value;
        }
        let point = EvalValue::Aggregate(self.coordinates.clone());
        let inputs = self.field.inputs.iter().map(|value| Some(value.as_ref().unwrap_or(&point).clone())).collect();
        self.evaluator.work = 0;
        let result = self.evaluator.execute(entry, inputs, &[self.field.output], None)?;
        match result[0].as_ref() {
            Constant::Fp32(value) => Ok(f64::from(*value)),
            Constant::Fp64(value) => Ok(*value),
            _ => unreachable!("validated distance type"),
        }
    }
}
