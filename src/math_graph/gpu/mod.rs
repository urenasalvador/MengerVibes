// SPDX-License-Identifier: GPL-3.0-only

mod ops;
mod runtime;

use std::{collections::BTreeMap, fmt::Write as _};

use super::{
    Builtin, Constant, Id, Location, MathType, Precision,
    ir::{Binding, Function, InstructionKind, ParameterInfo, Program, ValueId},
};
pub use runtime::{BatchError, Kernel, Sample, SampleError};

const MAX_LANES: u64 = 128;
const MAX_FUNCTIONS: usize = 128;
const MAX_INSTRUCTIONS: usize = 4096;
pub const DEFAULT_GPU_WORK_LIMIT: u64 = 16_384;
pub const WORKGROUP_SIZE: u32 = 64;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("GPU supports FP32 and I32 for this compiler, at {location:?}: {ty:?}")]
    UnsupportedType { location: Location, ty: MathType },
    #[error("GPU value at {location:?} exceeds {MAX_LANES} scalar lanes")]
    ValueLimit { location: Location },
    #[error("graph exceeds GPU compiler capacity")]
    ProgramLimit,
    #[error(transparent)]
    Budget(#[from] super::ir::BudgetExceeded),
    #[error("generated WGSL is invalid: {0}")]
    Shader(String),
}

#[derive(Clone, Debug)]
pub struct Slot {
    pub id: Id,
    pub ty: MathType,
    pub default: Option<Constant>,
}

#[derive(Clone, Debug)]
pub struct ParameterSlot {
    pub tree: Id,
    pub parameter: ParameterInfo,
}

/// Backend interface generated from validated IR. User identifiers stay in the
/// metadata. All WGSL symbols are generated from numeric indexes.
pub struct Shader {
    pub definitions: String,
    pub entry: String,
    pub inputs: Vec<Slot>,
    pub outputs: Vec<Slot>,
    pub parameters: Vec<ParameterSlot>,
    pub work: u64,
    pub uses_fractal_kernels: bool,
}

impl Shader {
    pub fn compute_source(&self) -> String {
        let mut source = String::new();
        if self.uses_fractal_kernels {
            source.push_str(include_str!("../../fractal_kernels.wgsl"));
        }
        source.push_str(&self.definitions);
        let parameter_count = self
            .parameters
            .iter()
            .map(|slot| lanes(&slot.parameter.ty))
            .sum::<u32>();
        let input_count: u32 = self.inputs.iter().map(|input| lanes(&input.ty)).sum();
        let output_count = 1 + self
            .outputs
            .iter()
            .map(|output| lanes(&output.ty))
            .sum::<u32>();
        source.push_str(
            "
@group(0) @binding(0) var<storage, read> mv_in: array<u32>;
@group(0) @binding(1) var<storage, read_write> mv_out: array<u32>;
fn mv_param(i: u32) -> u32 { return mv_in[i]; }
",
        );
        writeln!(source, "@compute @workgroup_size({WORKGROUP_SIZE}) fn main(@builtin(global_invocation_id) id: vec3<u32>) {{").unwrap();
        writeln!(
            source,
            "if id.x >= arrayLength(&mv_out) / {output_count}u {{ return; }}"
        )
        .unwrap();
        writeln!(source, "let row = {parameter_count}u + id.x * {input_count}u; let dst = id.x * {output_count}u; mv_fault = 0u;").unwrap();
        // Seed declarations in the same order as the function compiler.
        let mut types = Source {
            record_types: self.input_records(),
            ..Source::default()
        };
        let mut index = 0;
        let args: Vec<_> = self
            .inputs
            .iter()
            .map(|slot| {
                types
                    .read_value(&slot.ty, &mut index, &|i| format!("mv_in[row + {i}u]"))
                    .expect("validated GPU type")
            })
            .collect();
        writeln!(source, "let value = {}({});", self.entry, args.join(", ")).unwrap();
        source.push_str("mv_out[dst] = mv_fault;\n");
        let mut offset = 1;
        for (i, output) in self.outputs.iter().enumerate() {
            for (accessor, kind) in types.lanes(&output.ty, &format!("value.f{i}")) {
                let bits = match kind {
                    Kind::Bool => format!("select(0u, 1u, {accessor})"),
                    Kind::F32 | Kind::I32 => format!("bitcast<u32>({accessor})"),
                };
                writeln!(source, "mv_out[dst + {offset}u] = {bits};").unwrap();
                offset += 1;
            }
        }
        source.push_str("}\n");
        source
    }

    fn input_records(&self) -> Vec<MathType> {
        let mut types = Source::default();
        for slot in &self.inputs {
            types.ty(&slot.ty).expect("validated GPU type");
        }
        types.record_types
    }
}

pub fn compile(program: &Program, work_limit: u64) -> Result<Shader, Error> {
    program.check_budget(work_limit)?;
    if program.functions.len() > MAX_FUNCTIONS
        || program
            .functions
            .values()
            .map(|function| function.instructions.len())
            .sum::<usize>()
            > MAX_INSTRUCTIONS
    {
        return Err(Error::ProgramLimit);
    }
    let entry = program.entry();
    let mut compiler = Source::default();
    let inputs = slots(entry, &entry.inputs);
    let outputs = slots(entry, &entry.outputs);
    for function in program.functions.values() {
        for value in &function.values {
            validate_type(&value.ty, value.origin)?;
        }
        for parameter in &function.parameters {
            validate_type(
                &parameter.ty,
                Location {
                    tree: function.tree,
                    port: Some(parameter.id),
                    ..Location::default()
                },
            )?;
        }
    }
    if inputs
        .iter()
        .chain(&outputs)
        .map(|slot| slot.ty.lanes().unwrap_or(u64::MAX))
        .try_fold(0u64, u64::checked_add)
        .is_none_or(|count| count > MAX_LANES * 4)
    {
        return Err(Error::ProgramLimit);
    }
    for slot in &inputs {
        compiler.ty(&slot.ty)?;
    }

    let names: BTreeMap<_, _> = program
        .functions
        .keys()
        .enumerate()
        .map(|(i, &id)| (id, format!("mv_fn_{i}")))
        .collect();
    let mut parameters = Vec::new();
    let mut definition = String::new();
    let mut param_offset = 0;
    for (&tree, function) in &program.functions {
        compiler.function(&mut definition, function, &names, param_offset)?;
        for parameter in &function.parameters {
            parameters.push(ParameterSlot {
                tree,
                parameter: parameter.clone(),
            });
            param_offset += lanes(&parameter.ty);
            if param_offset > MAX_LANES as u32 * 4 {
                return Err(Error::ProgramLimit);
            }
        }
    }
    let uses_fractal_kernels = program.functions.values().flat_map(|function| &function.instructions)
        .any(|instruction| matches!(instruction.kind, InstructionKind::Builtin { op, .. }
            if super::FractalField::from_builtin(op).is_some()));
    let fractal_wrappers = if uses_fractal_kernels { include_str!("fractal_nodes.wgsl") } else { "" };
    let definitions = format!(
        "var<private> mv_fault: u32;\n{fractal_wrappers}\n{}\n{definition}",
        compiler.declarations
    );
    let shader = Shader {
        definitions,
        entry: names[&program.entry].clone(),
        inputs,
        outputs,
        parameters,
        work: entry.worst_case_cost,
        uses_fractal_kernels,
    };
    validate_wgsl(&shader.compute_source())?;
    Ok(shader)
}

pub fn validate_wgsl(source: &str) -> Result<(), Error> {
    let module = naga::front::wgsl::parse_str(source)
        .map_err(|e| Error::Shader(e.emit_to_string(source)))?;
    naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::empty(),
    )
    .validate(&module)
    .map_err(|e| Error::Shader(e.emit_to_string(source)))?;
    Ok(())
}

fn validate_type(ty: &MathType, location: Location) -> Result<(), Error> {
    if *ty == MathType::I64 || ty.precision() == Some(Precision::Fp64) {
        return Err(Error::UnsupportedType {
            location,
            ty: ty.clone(),
        });
    }
    if ty.lanes().is_none_or(|lanes| lanes > MAX_LANES) {
        return Err(Error::ValueLimit { location });
    }
    if let MathType::Record { fields } = ty {
        for field in fields {
            validate_type(&field.ty, location)?;
        }
    }
    Ok(())
}

fn lanes(ty: &MathType) -> u32 {
    ty.lanes().expect("bounded lanes") as u32
}

fn slots(function: &Function, bindings: &[Binding]) -> Vec<Slot> {
    bindings
        .iter()
        .map(|binding| Slot {
            id: binding.port,
            ty: function.values[binding.value.0].ty.clone(),
            default: function.input_defaults.get(&binding.port).cloned(),
        })
        .collect()
}

#[derive(Clone, Copy)]
enum Kind {
    F32,
    I32,
    Bool,
}

#[derive(Default)]
struct Source {
    record_types: Vec<MathType>,
    declarations: String,
}

impl Source {
    fn ty(&mut self, ty: &MathType) -> Result<String, Error> {
        Ok(match ty {
            MathType::Bool => "bool".into(),
            MathType::I32 => "i32".into(),
            MathType::Float {
                precision: Precision::Fp32,
            } => "f32".into(),
            MathType::Record { fields } => {
                if let Some(index) = self.record_types.iter().position(|item| item == ty) {
                    return Ok(format!("MvType_{index}"));
                }
                let index = self.record_types.len();
                self.record_types.push(ty.clone());
                let mut definition = format!("struct MvType_{index} {{\n");
                for (i, field) in fields.iter().enumerate() {
                    writeln!(definition, "f{i}: {},", self.ty(&field.ty)?).unwrap();
                }
                definition.push_str("}\n");
                self.declarations.push_str(&definition);
                format!("MvType_{index}")
            }
            _ if ty.precision() == Some(Precision::Fp32) => format!("array<f32, {}>", lanes(ty)),
            _ => {
                return Err(Error::UnsupportedType {
                    location: Location::default(),
                    ty: ty.clone(),
                });
            }
        })
    }

    fn construct(&mut self, ty: &MathType, args: &[String]) -> Result<String, Error> {
        Ok(format!("{}({})", self.ty(ty)?, args.join(", ")))
    }

    fn read_value(
        &mut self,
        ty: &MathType,
        offset: &mut u32,
        reader: &impl Fn(u32) -> String,
    ) -> Result<String, Error> {
        fn next(offset: &mut u32, reader: &impl Fn(u32) -> String) -> String {
            let index = *offset;
            *offset += 1;
            reader(index)
        }
        match ty {
            MathType::Bool => Ok(format!("({} != 0u)", next(offset, reader))),
            MathType::I32 => Ok(format!("bitcast<i32>({})", next(offset, reader))),
            MathType::Float { .. } => Ok(format!("bitcast<f32>({})", next(offset, reader))),
            MathType::Record { fields } => {
                let parts = fields
                    .iter()
                    .map(|field| self.read_value(&field.ty, offset, reader))
                    .collect::<Result<Vec<_>, _>>()?;
                self.construct(ty, &parts)
            }
            _ => {
                let words = (0..lanes(ty))
                    .map(|_| format!("bitcast<f32>({})", next(offset, reader)))
                    .collect::<Vec<_>>();
                self.construct(ty, &words)
            }
        }
    }

    fn lanes(&self, ty: &MathType, value: &str) -> Vec<(String, Kind)> {
        fn append(result: &mut Vec<(String, Kind)>, ty: &MathType, value: &str) {
            match ty {
                MathType::Bool => result.push((value.into(), Kind::Bool)),
                MathType::I32 => result.push((value.into(), Kind::I32)),
                MathType::Float { .. } => result.push((value.into(), Kind::F32)),
                MathType::Record { fields } => {
                    for (i, field) in fields.iter().enumerate() {
                        append(result, &field.ty, &format!("{value}.f{i}"));
                    }
                }
                _ => result.extend((0..lanes(ty)).map(|i| (format!("{value}[{i}]"), Kind::F32))),
            }
        }
        let mut result = Vec::new();
        append(&mut result, ty, value);
        result
    }

    fn constant(&mut self, ty: &MathType, value: &Constant) -> Result<String, Error> {
        let mut words = Vec::new();
        runtime::encode(value, &mut words);
        self.read_value(ty, &mut 0, &|index| format!("{}u", words[index as usize]))
    }

    fn function(
        &mut self,
        source: &mut String,
        function: &Function,
        names: &BTreeMap<Id, String>,
        param_offset: u32,
    ) -> Result<(), Error> {
        let name = &names[&function.tree];
        let output_name = format!("{name}_result");
        let mut values: Vec<_> = (0..function.values.len())
            .map(|index| format!("v{index}"))
            .collect();
        let ty = |id: ValueId| &function.values[id.0].ty;
        let mut out_fields = vec![];
        for (i, output) in function.outputs.iter().enumerate() {
            out_fields.push(format!("f{i}: {},", self.ty(ty(output.value))?));
        }
        if out_fields.is_empty() {
            out_fields.push("f0: u32,".into());
        }
        writeln!(
            source,
            "struct {output_name} {{ {} }}",
            out_fields.join(" ")
        )
        .unwrap();
        let args = function
            .inputs
            .iter()
            .map(|binding| {
                Ok(format!(
                    "{}: {}",
                    values[binding.value.0],
                    self.ty(ty(binding.value))?
                ))
            })
            .collect::<Result<Vec<_>, Error>>()?;
        writeln!(source, "fn {name}({}) -> {output_name} {{", args.join(", ")).unwrap();
        let mut offset = param_offset;
        let mut parameter_words = Vec::new();
        for parameter in &function.parameters {
            parameter_words.push(offset);
            offset += lanes(&parameter.ty);
        }
        for (index, instruction) in function.instructions.iter().enumerate() {
            let dst: Vec<_> = instruction
                .outputs
                .iter()
                .map(|id| values[id.0].clone())
                .collect();
            let result_types: Vec<_> = instruction
                .outputs
                .iter()
                .map(|id| ty(*id).clone())
                .collect();
            match &instruction.kind {
                InstructionKind::Literal(value) => {
                    writeln!(
                        source,
                        "let {} = {};",
                        dst[0],
                        self.constant(&result_types[0], value)?
                    )
                    .unwrap();
                }
                InstructionKind::Parameter { index } => {
                    let mut offset = parameter_words[*index];
                    let reader = self.read_value(&result_types[0], &mut offset, &|i| {
                        format!("mv_param({i}u)")
                    })?;
                    writeln!(source, "let {} = {reader};", dst[0]).unwrap();
                }
                InstructionKind::Builtin {
                    op: Builtin::Observe,
                    args,
                } => {
                    values[instruction.outputs[0].0] = values[args[0].0].clone();
                    continue;
                }
                InstructionKind::Builtin { op, args } => {
                    let arg_names = args
                        .iter()
                        .map(|id| values[id.0].clone())
                        .collect::<Vec<_>>();
                    let arg_types = args.iter().map(|id| ty(*id).clone()).collect::<Vec<_>>();
                    ops::emit(
                        self,
                        source,
                        *op,
                        &arg_names,
                        &arg_types,
                        &result_types,
                        &dst,
                    )?;
                }
                InstructionKind::Call { tree, args } => {
                    let names_list = args
                        .iter()
                        .map(|id| values[id.0].as_str())
                        .collect::<Vec<_>>();
                    let called = &names[tree];
                    writeln!(
                        source,
                        "let call_{index} = {called}({});",
                        names_list.join(", ")
                    )
                    .unwrap();
                    for (result, dst) in dst.iter().enumerate() {
                        writeln!(source, "let {dst} = call_{index}.f{result};").unwrap();
                    }
                }
                InstructionKind::Iterate(loop_ir) => {
                    let mut args = loop_ir
                        .args
                        .iter()
                        .map(|id| values[id.0].clone())
                        .collect::<Vec<_>>();
                    for (state, binding) in loop_ir.state.iter().enumerate() {
                        let name = format!("loop_{index}_state_{state}");
                        writeln!(source, "var {name} = {};", args[binding.argument]).unwrap();
                        args[binding.argument] = name;
                    }
                    if loop_ir.max_iterations > 0 {
                        let body = &names[&loop_ir.body];
                        writeln!(
                            source,
                            "for (var i_{index} = 0u; i_{index} < {}u; i_{index}++) {{",
                            loop_ir.max_iterations
                        )
                        .unwrap();
                        writeln!(source, "let next_{index} = {body}({});", args.join(", "))
                            .unwrap();
                        for binding in &loop_ir.state {
                            writeln!(
                                source,
                                "{} = next_{index}.f{};",
                                args[binding.argument], binding.result
                            )
                            .unwrap();
                        }
                        if let Some(result) = loop_ir.stop_result {
                            writeln!(source, "if next_{index}.f{result} {{ break; }}").unwrap();
                        }
                        source.push_str("}\n");
                    }
                    for (dst, binding) in dst.iter().zip(&loop_ir.state) {
                        writeln!(source, "let {dst} = {};", args[binding.argument]).unwrap();
                    }
                }
            }
            for (dst, ty) in dst.iter().zip(&result_types) {
                for (value, kind) in self.lanes(ty, dst) {
                    if matches!(kind, Kind::F32) {
                        writeln!(source, "if ((bitcast<u32>({value}) & 0x7f800000u) == 0x7f800000u) {{ mv_fault = 1u; }}").unwrap();
                    }
                }
            }
        }
        let mut outputs = function
            .outputs
            .iter()
            .map(|binding| values[binding.value.0].as_str())
            .collect::<Vec<_>>();
        if outputs.is_empty() {
            outputs.push("0u");
        }
        writeln!(source, "return {output_name}({});\n}}", outputs.join(", ")).unwrap();
        Ok(())
    }
}
