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
    pub owns_mutation: bool,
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
        let program = mengervibes::math_graph::lower(project.trees(), tree, Precision::Fp32)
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
            owns_mutation,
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
            GpuViewport::create_viewport_pipelines(device, &shader, &self.layout, self.format, &mut stage_ready);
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

#[cfg(test)]
mod studies {
    use super::*;
    use mengervibes::math_graph::{
        Constant, ReferenceField, TreeSet,
        cpu::{Inputs, ParameterOverrides},
    };
    use serde_json::json;
    use std::time::Instant;
    use wgpu::util::DeviceExt;

    const SIZE: u32 = 64;
    const PLANE: f32 = 0.42;

    #[test]
    fn all_fractal_nodes_match_the_legacy_gpu_fields_and_have_cpu_evaluators() {
        use mengervibes::math_graph::{Edit, FractalField, ProjectSession, lower};
        let instance = wgpu::Instance::default();
        let Some(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else {
            return;
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default(), None)).unwrap();
        let formulas = [
            crate::Fractal::Mandelbulb, crate::Fractal::Mandelbox, crate::Fractal::Kifs,
            crate::Fractal::AmazingSurface, crate::Fractal::PseudoKleinian,
            crate::Fractal::Sierpinski, crate::Fractal::FourBranch,
        ];
        for (field, formula) in FractalField::ALL.into_iter().zip(formulas) {
            let mut app = crate::App::default();
            app.fractal = formula;
            app.camera.position = [0.0, 0.0, 3.2];
            let tree = field.create(None);
            let id = tree.id;
            let mut session = ProjectSession::new(Project::new(field.name()));
            session.transact(0, [Edit::PutTree(tree)]).unwrap();
            let recipe = Recipe::compile(session.project(), id).unwrap();
            let mut uniforms = app.camera_uniforms([512.0; 2], None, [0.0; 4], true);
            let expected = field_probe(&device, &queue, crate::FRACTAL_SHADER, uniforms);
            uniforms[9] = GRAPH_ID;
            uniforms[crate::GRAPH_PARAMETER_OFFSET..].copy_from_slice(&recipe.parameters);
            let actual = field_probe(&device, &queue, recipe.source.as_ref(), uniforms);
            let maximum = expected.iter().zip(&actual)
                .map(|(a, b)| (a - b).abs()).fold(0.0_f32, f32::max);
            assert!(actual.iter().all(|value| value.is_finite()));
            assert!(maximum < 2.0e-6, "{} GPU difference {maximum}", field.name());
            for precision in [Precision::Fp32, Precision::Fp64] {
                let program = lower(session.project().trees(), id, precision).unwrap();
                let cpu = mengervibes::math_graph::cpu::DistanceField::prepare(program, MAX_FIELD_WORK).unwrap();
                let samples = [0, (SIZE - 1) as usize, SIZE as usize * (SIZE as usize - 1), (SIZE * SIZE - 1) as usize];
                for index in samples {
                    let axis = |i: usize| i as f64 / f64::from(SIZE - 1) * 4.0 - 2.0;
                    let point = [axis(index % SIZE as usize), axis(index / SIZE as usize), PLANE as f64];
                    let delta = (cpu.sample(point).unwrap() - f64::from(expected[index])).abs();
                    assert!(delta < 1.0e-4, "{} {precision:?} CPU difference {delta}", field.name());
                }
            }
        }
    }

    #[test]
    fn mutation_group_uses_the_existing_relative_mix_and_updates_factor_live() {
        use mengervibes::math_graph::{Edit, Endpoint, FractalField, Link, Node, NodeKind, NodeTree, ProjectSession, menger_study, mutation_group};
        let [menger, cube, level] = menger_study(5, 1.0, [0.0; 3]);
        let mandelbox = FractalField::Mandelbox.create(None);
        let mutation = mutation_group();
        let mut root = NodeTree::new("Mixed field");
        root.interface = menger.interface.clone();
        root.contract = menger.contract.clone();
        let base = root.interface.inputs[0].id;
        let distance = root.interface.outputs[0].id;
        let ids = [Id::new_v4(), Id::new_v4(), Id::new_v4()];
        for (node, def) in ids.into_iter().zip([&menger, &mandelbox, &mutation]) {
            root.nodes.push(Node { id: node, name: def.name.clone(), kind: NodeKind::Group { tree: def.id } });
        }
        for (i, def) in [&menger, &mandelbox].into_iter().enumerate() {
            root.links.extend([
                Link { from: Endpoint::Input { port: base }, to: Endpoint::Node { node: ids[i], port: def.interface.inputs[0].id } },
                Link { from: Endpoint::Node { node: ids[i], port: def.interface.outputs[0].id },
                    to: Endpoint::Node { node: ids[2], port: mutation.interface.inputs[i].id } },
            ]);
        }
        root.links.push(Link {
            from: Endpoint::Node { node: ids[2], port: mutation.interface.outputs[0].id },
            to: Endpoint::Output { port: distance },
        });
        let factor = mutation.interface.inputs[2].id;
        let id = root.id;
        let mut session = ProjectSession::new(Project::new("Mixed field"));
        session.transact(0, [root.clone(), menger, cube, level, mandelbox, mutation].into_iter()
            .map(Edit::PutTree).chain([Edit::SelectRenderTree(Some(id))])).unwrap();
        let original = session.project().clone();
        let mut recipe = Recipe::compile(&original, id).unwrap();
        root.input_values.entry(ids[2]).or_default().insert(factor, json!(1.0 / 3.0));
        session.transact(1, [Edit::PutTree(root)]).unwrap();
        assert!(original.has_same_render_structure(session.project()));
        assert_eq!(recipe.refresh_parameters(session.project()), Some(true));
        assert_eq!(recipe.source, Recipe::compile(session.project(), id).unwrap().source);

        let instance = wgpu::Instance::default();
        let Some(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else {
            return;
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default(), None)).unwrap();
        let mut app = crate::App::default();
        app.fractal = crate::Fractal::Menger;
        app.camera.position = [0.0, 0.0, 3.2];
        app.mutation.formula = Some(crate::Fractal::Mandelbox);
        app.mutation.weight = 0.5;
        let uniforms = app.camera_uniforms([512.0; 2], None, [0.0; 4], true);
        let expected = field_probe(&device, &queue, crate::FRACTAL_SHADER, uniforms);
        app.mutation.formula = None;
        let mut uniforms = app.camera_uniforms([512.0; 2], None, [0.0; 4], true);
        uniforms[9] = GRAPH_ID;
        uniforms[crate::GRAPH_PARAMETER_OFFSET..].copy_from_slice(&recipe.parameters);
        let actual = field_probe(&device, &queue, &recipe.source, uniforms);
        let maximum = expected.iter().zip(&actual)
            .map(|(a, b)| (a - b).abs()).fold(0.0_f32, f32::max);
        assert!(maximum < 2.0e-6, "mixed field difference {maximum}");
    }

    #[test]
    fn menger_depth_and_cell_size_are_live_shader_parameters() {
        use mengervibes::math_graph::{Edit, ProjectSession, menger_study};

        let [mut root, cube, level] = menger_study(5, 1.0, [0.0; 3]);
        let id = root.id;
        let mut session = ProjectSession::new(Project::new("Menger"));
        session.transact(0, [
            Edit::PutTree(root.clone()), Edit::PutTree(cube), Edit::PutTree(level),
            Edit::SelectRenderTree(Some(id)),
        ]).unwrap();
        let original = session.project().clone();
        let mut recipe = Recipe::compile(&original, id).unwrap();
        for parameter in &mut root.parameters {
            match parameter.name.as_str() {
                "Depth" => parameter.default = json!(14),
                "Initial cell size" => parameter.default = json!(2.4),
                _ => {}
            }
        }
        session.transact(1, [Edit::PutTree(root)]).unwrap();
        let edited = session.project();
        assert!(original.has_same_render_structure(edited));
        let rebuilt = Recipe::compile(edited, id).unwrap();
        assert_eq!(recipe.source, rebuilt.source);
        assert_eq!(recipe.refresh_parameters(edited), Some(true));
        assert_eq!(recipe.parameters.map(f32::to_bits), rebuilt.parameters.map(f32::to_bits));
        assert!(recipe.parameters.iter().any(|value| value.to_bits() == 14));
        assert!(recipe.parameters.contains(&2.4));
    }

    #[test]
    fn menger_node_field_matches_builtin_with_and_without_mandelbox() {
        use mengervibes::math_graph::{Edit, ProjectSession, menger_study};
        let instance = wgpu::Instance::default();
        let Some(adapter) =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
        else {
            eprintln!("No GPU adapter; Menger GPU comparison skipped");
            return;
        };
        println!("GPU: {}", adapter.get_info().name);
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default(), None))
                .unwrap();
        let mut app = crate::App::default();
        for (depth, width, rotation) in [(5, 1.0, [0.0; 3]), (8, 1.28, [19.0, -31.0, 42.0])] {
            app.menger_parameters = crate::MengerParameters { depth, tunnel_width: width, rotation };
            let trees = menger_study(depth, width, rotation);
            let id = trees[0].id;
            let mut project = ProjectSession::new(Project::new("Menger comparison"));
            project.transact(0, trees.into_iter().map(Edit::PutTree)).unwrap();
            let recipe = Recipe::compile(project.project(), id).unwrap();
            for mixed in [false, true] {
                app.mutation.formula = mixed.then_some(crate::Fractal::Mandelbox);
                app.mutation.weight = 0.65;
                let uniforms = app.camera_uniforms([512.0; 2], None, [0.0; 4], true);
                let legacy = field_probe(&device, &queue, crate::FRACTAL_SHADER, uniforms);
                let mut graph_uniforms = uniforms;
                graph_uniforms[9] = GRAPH_ID;
                graph_uniforms[crate::GRAPH_PARAMETER_OFFSET..].copy_from_slice(&recipe.parameters);
                let graph = field_probe(&device, &queue, &recipe.source, graph_uniforms);
                let max = legacy.iter().zip(&graph).map(|(a, b)| (a - b).abs()).fold(0.0_f32, f32::max);
                assert!(graph.iter().all(|value| value.is_finite()));
                println!("Depth {depth}, Mandelbox {mixed}, {} points, max distance error {max:.8}", graph.len());
                assert!(max < 2.0e-5, "depth {depth}, Mandelbox {mixed}: error {max}");
            }
        }
    }

    #[test]
    fn independent_studies_compare_with_legacy_without_switching_the_formulas() {
        let instance = wgpu::Instance::default();
        let Some(adapter) =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
        else {
            eprintln!("No GPU adapter; legacy reference probes skipped");
            return;
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default(), None))
                .unwrap();
        let mut mosaic = image::RgbaImage::new(SIZE * 2, SIZE * 2);
        let points: Vec<_> = (0..SIZE * SIZE).map(point).collect();
        for (row, (study, formula)) in [
            (
                ReferenceField::AmazingSurface,
                crate::Fractal::AmazingSurface,
            ),
            (
                ReferenceField::PseudoKleinian,
                crate::Fractal::PseudoKleinian,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let [tree, scope] = study.create();
            let input = tree.interface.inputs[0].id;
            let output = tree.interface.outputs[0].id;
            let id = tree.id;
            let trees: TreeSet = [tree, scope]
                .into_iter()
                .map(|tree| (tree.id, Arc::new(tree)))
                .collect();
            let program = mengervibes::math_graph::lower(&trees, id, Precision::Fp32).unwrap();
            let kernel = gpu::Kernel::new(
                &device,
                gpu::compile(&program, gpu::DEFAULT_GPU_WORK_LIMIT).unwrap(),
            )
            .unwrap();
            let inputs: Vec<Inputs> = points.iter().map(|p| [(input, json!(p))].into()).collect();
            let start = Instant::now();
            let graph = kernel
                .run(&device, &queue, &inputs, &ParameterOverrides::new())
                .unwrap();
            let graph_ms = start.elapsed().as_secs_f64() * 1000.0;
            let graph: Vec<_> = graph
                .into_iter()
                .map(|value| {
                    let Constant::Fp32(d) = *value.unwrap()[&output] else {
                        panic!()
                    };
                    d
                })
                .collect();

            let legacy = legacy_probe(&device, &queue, formula);
            let mean = legacy
                .iter()
                .zip(&graph)
                .map(|(&old, &new)| f64::from((old - new).abs()))
                .sum::<f64>()
                / graph.len() as f64;
            let differing = legacy
                .iter()
                .zip(&graph)
                .filter(|&(&old, &new)| (old < 0.0) != (new < 0.0))
                .count();
            println!(
                "{}: {} points, {} sign differences, mean absolute difference {:.6}, graph dispatch + readback {:.2} ms",
                study.label(),
                graph.len(),
                differing,
                mean,
                graph_ms
            );
            assert!(mean.is_finite());
            for (col, values) in [&legacy, &graph].into_iter().enumerate() {
                for (index, &value) in values.iter().enumerate() {
                    let x = index as u32 % SIZE + SIZE * col as u32;
                    let y = index as u32 / SIZE + SIZE * row as u32;
                    let intensity = ((1.0 / (1.0 + value.abs() * 36.0)) * 190.0) as u8;
                    let color = if value >= 0.0 {
                        [22, 36 + intensity, 53 + intensity, 255]
                    } else {
                        [45 + intensity, 27 + intensity / 2, 20, 255]
                    };
                    mosaic.put_pixel(x, y, image::Rgba(color));
                }
            }
        }
        if let Some(path) = std::env::var_os("MENGERVIBES_COMPARISON_PNG") {
            image::imageops::resize(
                &mosaic,
                SIZE * 8,
                SIZE * 8,
                image::imageops::FilterType::Nearest,
            )
            .save(path)
            .unwrap();
        }
    }

    fn point(index: u32) -> [f32; 3] {
        let axis = |i| (i as f32 / (SIZE - 1) as f32) * 4.0 - 2.0;
        [axis(index % SIZE), axis(index / SIZE), PLANE]
    }

    fn legacy_probe(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        fractal: crate::Fractal,
    ) -> Vec<f32> {
        let mut app = crate::App::default();
        app.fractal = fractal;
        app.camera.position = [0.0, 0.0, 3.2];
        let uniforms = app.camera_uniforms([512.0; 2], None, [0.0; 4], true);
        field_probe(device, queue, crate::FRACTAL_SHADER, uniforms)
    }

    fn field_probe(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        shader_source: &str,
        uniforms: [f32; crate::CAMERA_UNIFORM_FLOATS],
    ) -> Vec<f32> {
        let bytes: Vec<_> = uniforms.into_iter().flat_map(f32::to_le_bytes).collect();
        let camera = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Legacy formula probe camera"),
            contents: &bytes,
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let source = format!(
            "{}
@group(0) @binding(4) var<storage, read_write> probe: array<f32>;
@compute @workgroup_size(64) fn probe_field(@builtin(global_invocation_id) id: vec3<u32>) {{
    if id.x >= {SIZE}u * {SIZE}u {{ return; }}
    let x = f32(id.x % {SIZE}u) / f32({SIZE}u - 1u) * 4.0 - 2.0;
    let y = f32(id.x / {SIZE}u) / f32({SIZE}u - 1u) * 4.0 - 2.0;
    probe[id.x] = distance_estimate(vec3<f32>(x, y, {PLANE}), 11.0);
}}
",
            shader_source
        );
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Legacy formula probe"),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("Legacy formula probe"),
            layout: None,
            module: &shader,
            entry_point: Some("probe_field"),
            compilation_options: Default::default(),
            cache: None,
        });
        let size = u64::from(SIZE * SIZE) * 4;
        let buffer = |usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Legacy field values"),
                size,
                usage,
                mapped_at_creation: false,
            })
        };
        let output = buffer(wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::STORAGE);
        let readback = buffer(wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ);
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Legacy field probe inputs"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: camera.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: output.as_entire_binding(),
                },
            ],
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups(SIZE * SIZE / 64, 1, 1);
        }
        encoder.copy_buffer_to_buffer(&output, 0, &readback, 0, size);
        let submission = queue.submit(Some(encoder.finish()));
        let slice = readback.slice(..);
        let (sender, receive) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
        let _ = device.poll(wgpu::Maintain::WaitForSubmissionIndex(submission));
        receive.try_recv().unwrap().unwrap();
        slice
            .get_mapped_range()
            .chunks_exact(4)
            .map(|bytes| f32::from_le_bytes(bytes.try_into().unwrap()))
            .collect()
    }
}
