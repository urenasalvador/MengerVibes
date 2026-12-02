// SPDX-License-Identifier: GPL-3.0-only

use std::{collections::BTreeMap, sync::Arc};
use wgpu::util::DeviceExt;

use super::{Shader, WORKGROUP_SIZE, lanes};
use crate::math_graph::{
    Constant, Id, MathType,
    cpu::{Inputs, ParameterOverrides, Values},
};

const MAX_SAMPLES: usize = 4096;
const MAX_BATCH_WORK: u64 = 4_194_304;

#[derive(Debug, thiserror::Error)]
pub enum BatchError {
    #[error("GPU batch exceeds the sample or work limit")]
    Budget,
    #[error("unknown or invalid GPU parameter {parameter} on tree {tree}")]
    Parameter { tree: Id, parameter: Id },
    #[error("GPU validation failed: {0}")]
    Validation(String),
    #[error("could not read GPU results: {0}")]
    Readback(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SampleError {
    #[error("missing input {0}")]
    MissingInput(Id),
    #[error("unknown or invalid input {0}")]
    Input(Id),
    #[error("the graph produced an invalid or non-finite GPU result")]
    Numeric,
}

pub type Sample = Result<Values, SampleError>;

pub struct Kernel {
    shader: Shader,
    pipeline: wgpu::ComputePipeline,
}

impl Kernel {
    pub fn new(device: &wgpu::Device, shader: Shader) -> Result<Self, BatchError> {
        device.push_error_scope(wgpu::ErrorFilter::Validation);
        let binding = |binding, read_only| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Math graph buffers"),
            entries: &[binding(0, true), binding(1, false)],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Math graph kernel layout"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let source = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Math graph kernel"),
            source: wgpu::ShaderSource::Wgsl(shader.compute_source().into()),
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("Math graph evaluation"),
            layout: Some(&pipeline_layout),
            module: &source,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        if let Some(error) = pollster::block_on(device.pop_error_scope()) {
            return Err(BatchError::Validation(error.to_string()));
        }
        Ok(Self { shader, pipeline })
    }

    pub fn run(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        rows: &[Inputs],
        parameters: &ParameterOverrides,
    ) -> Result<Vec<Sample>, BatchError> {
        if rows.len() > MAX_SAMPLES
            || self.shader.work.saturating_mul(rows.len() as u64) > MAX_BATCH_WORK
        {
            return Err(BatchError::Budget);
        }
        let mut words = self.parameter_words(parameters)?;
        let mut outcomes = Vec::with_capacity(rows.len());
        let mut valid = 0;
        for row in rows {
            match self.input_words(row) {
                Ok(row) => {
                    words.extend(row);
                    outcomes.push(Ok(valid));
                    valid += 1;
                }
                Err(error) => outcomes.push(Err(error)),
            }
        }
        if valid == 0 {
            return Ok(outcomes
                .into_iter()
                .map(|outcome| Err(outcome.unwrap_err()))
                .collect());
        }
        if words.is_empty() {
            words.push(0);
        }
        let input: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let stride = 1 + self
            .shader
            .outputs
            .iter()
            .map(|slot| lanes(&slot.ty) as usize)
            .sum::<usize>();
        let bytes = (stride * valid * 4) as u64;
        if bytes > u64::from(device.limits().max_storage_buffer_binding_size)
            || bytes > device.limits().max_buffer_size
            || input.len() as u64 > u64::from(device.limits().max_storage_buffer_binding_size)
        {
            return Err(BatchError::Budget);
        }
        let input = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Math graph inputs"),
            contents: &input,
            usage: wgpu::BufferUsages::STORAGE,
        });
        let create = |label, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: bytes,
                usage,
                mapped_at_creation: false,
            })
        };
        let output = create(
            "Math graph outputs",
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        );
        let readback = create(
            "Math graph readback",
            wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        );
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Math graph buffers"),
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: input.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: output.as_entire_binding(),
                },
            ],
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Evaluate math graph"),
        });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("Evaluate math graph"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups((valid as u32).div_ceil(WORKGROUP_SIZE), 1, 1);
        }
        encoder.copy_buffer_to_buffer(&output, 0, &readback, 0, bytes);
        let submission = queue.submit(Some(encoder.finish()));
        let slice = readback.slice(..);
        let (sender, receiver) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |outcome| {
            let _ = sender.send(outcome);
        });
        let _ = device.poll(wgpu::Maintain::WaitForSubmissionIndex(submission));
        receiver
            .try_recv()
            .map_err(|error| BatchError::Readback(error.to_string()))?
            .map_err(|error| BatchError::Readback(error.to_string()))?;
        let view = slice.get_mapped_range();
        let decoded = view
            .chunks_exact(stride * 4)
            .map(|row| self.decode_row(row))
            .collect::<Vec<_>>();
        Ok(outcomes
            .into_iter()
            .map(|entry| entry.and_then(|idx| decoded[idx].clone()))
            .collect())
    }

    fn parameter_words(&self, overrides: &ParameterOverrides) -> Result<Vec<u32>, BatchError> {
        for (&tree, items) in overrides {
            for &id in items.keys() {
                if !self
                    .shader
                    .parameters
                    .iter()
                    .any(|slot| slot.tree == tree && slot.parameter.id == id)
                {
                    return Err(BatchError::Parameter {
                        tree,
                        parameter: id,
                    });
                }
            }
        }
        let mut words = Vec::new();
        for slot in &self.shader.parameters {
            let parameter = &slot.parameter;
            if let Some(value) = overrides
                .get(&slot.tree)
                .and_then(|items| items.get(&parameter.id))
            {
                let value =
                    Constant::from_json(&parameter.ty, value).ok_or(BatchError::Parameter {
                        tree: slot.tree,
                        parameter: parameter.id,
                    })?;
                encode(&value, &mut words);
            } else {
                encode(&parameter.default, &mut words);
            }
        }
        Ok(words)
    }

    fn input_words(&self, values: &Inputs) -> Result<Vec<u32>, SampleError> {
        for &id in values.keys() {
            if !self.shader.inputs.iter().any(|input| input.id == id) {
                return Err(SampleError::Input(id));
            }
        }
        let mut words = Vec::new();
        for input in &self.shader.inputs {
            if let Some(json) = values.get(&input.id) {
                let value = Constant::from_json(&input.ty, json).ok_or(SampleError::Input(input.id))?;
                encode(&value, &mut words);
            } else {
                let value = input.default.as_ref().ok_or(SampleError::MissingInput(input.id))?;
                encode(value, &mut words);
            }
        }
        Ok(words)
    }

    fn decode_row(&self, row: &[u8]) -> Sample {
        let mut words = row
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes);
        if words.next() != Some(0) {
            return Err(SampleError::Numeric);
        }
        let mut returned = BTreeMap::new();
        for output in &self.shader.outputs {
            returned.insert(output.id, Arc::new(decode(&output.ty, &mut words)?));
        }
        Ok(returned)
    }
}

pub(super) fn encode(value: &Constant, out: &mut Vec<u32>) {
    match value {
        Constant::Bool(value) => out.push(u32::from(*value)),
        Constant::I32(value) => out.push(*value as u32),
        Constant::Fp32(value) => out.push(value.to_bits()),
        Constant::Aggregate(values) => values.iter().for_each(|value| encode(value, out)),
        _ => unreachable!("validated GPU value"),
    }
}

fn decode(ty: &MathType, words: &mut impl Iterator<Item = u32>) -> Result<Constant, SampleError> {
    match ty {
        MathType::Bool => Ok(Constant::Bool(
            words.next().ok_or(SampleError::Numeric)? != 0,
        )),
        MathType::I32 => Ok(Constant::I32(
            words.next().ok_or(SampleError::Numeric)? as i32
        )),
        MathType::Float { .. } => {
            let value = f32::from_bits(words.next().ok_or(SampleError::Numeric)?);
            value
                .is_finite()
                .then_some(Constant::Fp32(value))
                .ok_or(SampleError::Numeric)
        }
        MathType::Record { fields } => fields
            .iter()
            .map(|field| decode(&field.ty, words))
            .collect::<Result<_, _>>()
            .map(Constant::Aggregate),
        _ => {
            let scalar = MathType::Float {
                precision: crate::math_graph::Precision::Fp32,
            };
            (0..lanes(ty))
                .map(|_| decode(&scalar, words))
                .collect::<Result<_, _>>()
                .map(Constant::Aggregate)
        }
    }
}
