// SPDX-License-Identifier: GPL-3.0-only

use std::sync::{Arc, OnceLock};

use mengervibes::math_graph::{
    Constant, DistanceGuarantee, Id, MathType, NodeKind, OutputContract, Precision, Project, gpu,
};

use super::{GpuViewport, gpu_render::still};

pub(super) const GRAPH_ID: f32 = 8.0;
pub(super) use mengervibes::render_engine::camera::GRAPH_PARAMETER_WORDS as PARAMETER_WORDS;
const MAX_FIELD_WORK: u64 = gpu::DEFAULT_GPU_WORK_LIMIT;

pub(super) struct Recipe {
    pub tree: Id,
    pub name: String,
    pub source: Arc<str>,
    pub parameters: [f32; PARAMETER_WORDS],
    parameter_slots: Vec<(Id, ParameterSource, MathType)>,
}

enum ParameterSource {
    Parameter(Id),
    InstanceInput(Id, Id),
    InterfaceInput(Id),
}

fn parameter_word(value: &Constant) -> Option<f32> {
    match value {
        Constant::Fp32(value) => Some(*value),
        // Camera uniforms are uploaded as bytes and the shader reads these words as u32.
        Constant::I32(value) => Some(f32::from_bits(*value as u32)),
        _ => None,
    }
}

impl Recipe {
    pub fn refresh_parameters(&mut self, project: &Project) -> Option<bool> {
        let name = &project.trees().get(&self.tree)?.name;
        let mut parameters = [0.0; PARAMETER_WORDS];
        for (slot, (tree, source, ty)) in parameters.iter_mut().zip(&self.parameter_slots) {
            let tree = project.trees().get(tree)?;
            let json = match *source {
                ParameterSource::Parameter(id) => &tree.parameters.iter().find(|parameter| parameter.id == id)?.default,
                ParameterSource::InterfaceInput(port) => tree.input_defaults.get(&port)?,
                ParameterSource::InstanceInput(node, port) => {
                    if let Some(value) = tree.input_values.get(&node).and_then(|values| values.get(&port)) {
                        value
                    } else {
                        let node = tree.nodes.iter().find(|entry| entry.id == node)?;
                        let group = match node.kind {
                            NodeKind::Group { tree } | NodeKind::Iterate { body: tree, .. } => tree,
                            _ => return None,
                        };
                        project.trees().get(&group)?.input_defaults.get(&port)?
                    }
                }
            };
            *slot = parameter_word(&Constant::from_json(ty, json)?)?;
        }
        let changed = self.parameters.map(f32::to_bits) != parameters.map(f32::to_bits);
        self.name.clone_from(name);
        self.parameters = parameters;
        Some(changed)
    }

    pub fn compile(project: &Project, tree: Id) -> Result<Self, String> {
        Self::compile_with(project, tree, true)
    }

    fn compile_with(project: &Project, tree: Id, lean: bool) -> Result<Self, String> {
        let authoring = project
            .trees()
            .get(&tree)
            .ok_or("The render tree is missing")?;
        let OutputContract::DistanceField {
            position,
            distance,
            signed,
            guarantee,
        } = authoring.contract
        else {
            return Err("The tree must declare a distance-field output".into());
        };
        if guarantee == DistanceGuarantee::Unverified {
            return Err(
                "The ray marcher requires an exact distance or a conservative bound".into(),
            );
        }
        let program = mengervibes::math_graph::lower(&project.render_trees(tree), tree, Precision::Fp32)
            .map_err(|errors| format!("Graph: {errors:?}"))?;
        let owns_mutation = program.uses_builtin(mengervibes::math_graph::Builtin::Mutation);
        let shader = gpu::compile(&program, MAX_FIELD_WORK).map_err(|error| error.to_string())?;
        if !shader.inputs.iter().any(|input| input.id == position && input.ty == (MathType::Vector { size: 3, precision: Precision::Fp32 }))
        {
            return Err("Rendering requires one FP32 Vector 3 position input".into());
        }
        let output = shader
            .outputs
            .iter()
            .position(|out| {
                out.id == distance
                    && out.ty
                        == (MathType::Float {
                            precision: Precision::Fp32,
                        })
            })
            .ok_or("Rendering requires a scalar FP32 distance")?;
        let mut parameters = [0.0; PARAMETER_WORDS];
        if shader.parameters.len() + shader.inputs.len() - 1 > parameters.len() {
            return Err(format!(
                "The render shader supports {PARAMETER_WORDS} scalar parameters"
            ));
        }
        let mut parameter_slots = Vec::new();
        for (index, slot) in shader.parameters.iter().enumerate() {
            parameters[index] = parameter_word(&slot.parameter.default)
                .ok_or("The render shader requires FP32 or I32 scalar parameters")?;
            let source = slot.parameter.instance_input.map_or(
                ParameterSource::Parameter(slot.parameter.id),
                |(node, port)| ParameterSource::InstanceInput(node, port),
            );
            parameter_slots.push((slot.tree, source, slot.parameter.ty.clone()));
        }
        let mut arguments = Vec::new();
        for input in &shader.inputs {
            if input.id == position {
                arguments.push("array<f32, 3>(position.x, position.y, position.z)".into());
                continue;
            }
            let index = parameter_slots.len();
            let default = input.default.as_ref().ok_or("Every render input besides Position needs a default")?;
            parameters[index] = parameter_word(default).ok_or("Additional render inputs must be FP32 or I32 scalars")?;
            let ty = if input.ty == MathType::I32 { "i32" } else { "f32" };
            arguments.push(format!("bitcast<{ty}>(mv_param({index}u))"));
            parameter_slots.push((tree, ParameterSource::InterfaceInput(input.id), input.ty.clone()));
        }
        let arguments = arguments.join(", ");

        let mut source = super::FRACTAL_SHADER
            .replace("    scene_curves: array<vec4<f32>, 9>,", &format!("    scene_curves: array<vec4<f32>, 9>,\n    graph_params: array<vec4<u32>, {}>,", PARAMETER_WORDS / 4))
            .replace("fn primary_distance_at_level(p: vec3<f32>, level: f32) -> f32 {",
                "fn primary_distance_at_level(p: vec3<f32>, level: f32) -> f32 {\n    if camera.parameters.y == 8.0 { return mv_field(p, level); }")
            .replace("let folded = camera.parameters.y >= KIFS;", "let folded = camera.parameters.y >= KIFS && camera.parameters.y != 8.0;");
        // The graph route never evaluates the legacy fractal kernels or the legacy mutation
        // stack (the uniforms zero it), so keep them out of what the driver has to compile.
        // The old bodies stay in the text as unreachable functions.
        if lean {
            source = source
            .replace("fn distance_at_level(p: vec3<f32>, level: f32) -> f32 {",
                "fn distance_at_level(p: vec3<f32>, level: f32) -> f32 {\n    return mv_field(p, level);\n}\nfn unused_legacy_distance_at_level(p: vec3<f32>, level: f32) -> f32 {")
            .replace("fn primary_distance_at_level(p: vec3<f32>, level: f32) -> f32 {\n    if camera.parameters.y == 8.0 { return mv_field(p, level); }",
                "fn primary_distance_at_level(p: vec3<f32>, level: f32) -> f32 {\n    return mv_field(p, level);\n}\nfn unused_legacy_primary_distance(p: vec3<f32>, level: f32) -> f32 {");
        }
        if signed || owns_mutation {
            source = source.replace(
                "let signed_field = camera.mutation_stack.y > 0.0",
                "let signed_field = camera.parameters.y == 8.0 || camera.mutation_stack.y > 0.0",
            );
        }
        source.push_str(&shader.definitions);
        let graph_detail = if shader.uses_fractal_kernels {
            "mv_detail_offset = clamp(level - 11.0, 0.0, 11.0);"
        } else {
            ""
        };
        source.push_str(&format!(
            "
fn mv_param(index: u32) -> u32 {{ return camera.graph_params[index / 4u][index % 4u]; }}
fn mv_field(position: vec3<f32>, level: f32) -> f32 {{
    mv_fault = 0u;
    {graph_detail}
    let r = {}({arguments});
    if mv_fault != 0u {{ return 1e20; }}
    return r.f{output};
}}
",
            shader.entry
        ));
        gpu::validate_wgsl(&source).map_err(|error| error.to_string())?;
        Ok(Self {
            tree,
            name: authoring.name.clone(),
            source: source.into(),
            parameters,
            parameter_slots,
        })
    }
}

pub(super) struct Prepared {
    pub recipe: Recipe,
    pub main: wgpu::RenderPipeline,
    pub progressive: wgpu::RenderPipeline,
    pub focus: wgpu::RenderPipeline,
    pub focus_bind: wgpu::BindGroup,
    pub export: Arc<OnceLock<still::Pipelines>>,
}

pub(super) struct CompileOnDevice {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub format: wgpu::TextureFormat,
    pub layout: wgpu::BindGroupLayout,
    pub camera: wgpu::Buffer,
    pub background: super::hdri::Environment,
    pub blue_noise: wgpu::TextureView,
}

impl CompileOnDevice {
    pub fn prepare(
        self,
        recipe: Recipe,
        mut stage_ready: impl FnMut(),
    ) -> Result<Prepared, String> {
        let device = &self.device;
        device.push_error_scope(wgpu::ErrorFilter::Validation);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Node distance field"),
            source: wgpu::ShaderSource::Wgsl(recipe.source.as_ref().into()),
        });
        stage_ready();
        let (main, progressive) =
            GpuViewport::create_viewport_pipelines_in_parallel(device, &shader, &self.layout, self.format)
                .inspect_err(|_| {
                    let _ = pollster::block_on(device.pop_error_scope());
                })?;
        stage_ready();
        stage_ready();
        let (focus, focus_bind) = GpuViewport::create_focus_pipeline(
            device,
            &self.queue,
            &shader,
            &self.camera,
            &self.background,
            &self.blue_noise,
        );
        if let Some(error) = pollster::block_on(device.pop_error_scope()) {
            return Err(error.to_string());
        }
        stage_ready();
        Ok(Prepared {
            recipe,
            main,
            progressive,
            focus,
            focus_bind,
            export: Arc::default(),
        })
    }
}

