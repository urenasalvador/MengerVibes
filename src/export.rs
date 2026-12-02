// SPDX-License-Identifier: GPL-3.0-only

use std::{path::{Path, PathBuf}, sync::{Arc, OnceLock, atomic::{AtomicBool, Ordering}, mpsc::Sender}};

use mengervibes::{math_graph::{Id, Project}, render_engine::{self, CpuDirect, PngTarget}};
use crate::{denoise, gpu_render::still::{GpuStill, Pipelines, Request}};

pub enum Update {
    Compiling(f32),
    Progress(f32),
    Denoising(denoise::Backend),
    Finished(Result<PathBuf, String>),
}

pub fn spawn_gpu(project: Arc<Project>, tree: Id, device: wgpu::Device, queue: wgpu::Queue, pipelines: Arc<OnceLock<Pipelines>>, source: Arc<str>, request: Request, cancel: Arc<AtomicBool>, updates: Sender<Update>, window: Arc<winit::window::Window>) {
    std::thread::spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if cancel.load(Ordering::Relaxed) { return Err("Render cancelled".into()); }
            let pipelines = pipelines.get_or_init(|| {
                Pipelines::with_progress(&device, &queue, source, |fraction| {
                    let _ = updates.send(Update::Compiling(fraction));
                    window.request_redraw();
                })
            });
            let _ = updates.send(Update::Progress(0.0));
            window.request_redraw();
            let backend = GpuStill { device: &device, queue: &queue, pipelines, tree, options: &request };
            render_engine::render_png(&backend, &project, &request.shared(),
                PngTarget::Directory(Path::new("renders")), &cancel, |fraction| {
                let update = match request.denoise {
                    Some(backend) if fraction == 1.0 => Update::Denoising(backend),
                    _ => Update::Progress(fraction),
                };
                let _ = updates.send(update);
                window.request_redraw();
            })
        })).unwrap_or_else(|_| Err("Render failed unexpectedly".into()));
        let _ = updates.send(Update::Finished(outcome));
        window.request_redraw();
    });
}

pub(super) fn spawn_cpu(
    project: Arc<mengervibes::math_graph::Project>, request: render_engine::Request,
    threads: Option<usize>,
    cancel: Arc<AtomicBool>, updates: Sender<Update>, window: Arc<winit::window::Window>,
) {
    std::thread::spawn(move || {
        let result = render_engine::render_png(&CpuDirect { threads, ..Default::default() }, &project, &request,
            PngTarget::Directory(Path::new("renders")), &cancel, |fraction| {
            let _ = updates.send(Update::Progress(fraction));
            window.request_redraw();
        });
        let _ = updates.send(Update::Finished(result));
        window.request_redraw();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{gpu_render::still::{Captured, RenderWatchdog, capture_pixels, render_pixels}, noise_sampling};
    use std::time::{Duration, Instant};

    #[test]
    #[ignore = "Compares the preset 1 node evaluator and typed formulas on identical points"]
    fn benchmark_preset_1_field_dispatch() {
        use crate::{App, Fractal, OrbitDepths};
        use render_engine::camera::*;
        let path = "presets/slot_1.txt";
        let mut legacy = App::default();
        assert!(legacy.load_preset(path));
        assert!(matches!(legacy.fractal, Fractal::Mandelbox));
        assert!(matches!(legacy.mutation.formula, Some(Fractal::Menger)));
        assert!(legacy.extra_mutations.is_empty());
        let depth = legacy.orbit_depths.0[OrbitDepths::index(Fractal::Mandelbox).unwrap()] as i32;
        let box_settings = legacy.mandelbox_parameters.values();
        let menger = legacy.mutation.menger_parameters;
        let weight = (f64::from(legacy.mutation.weight) / (f64::from(legacy.base_weight) + f64::from(legacy.mutation.weight))) as f32;
        let rotation = [2, 1, 0].map(|axis| {
            let angle = menger.rotation[axis] * (-std::f32::consts::PI / 180.0);
            (angle.cos(), angle.sin())
        });
        let direct = |point: [f64; 3]| {
            let point = point.map(|v| v as f32);
            let a = mengervibes::math_graph::mandelbox_fp32(point, depth, box_settings);
            let mut grid = point;
            let [x, y, z] = point.map(|v| v.abs() - 1.0);
            let mut b = [x, y, z].into_iter().map(|v| v.max(0.0)).fold(0.0_f32, f32::hypot) + x.max(y.max(z)).min(0.0);
            let mut cell = 2.0_f32;
            for _ in 0..menger.depth {
                let radius = cell * menger.tunnel_width / 6.0;
                if b >= radius { break; }
                let [x, y, z] = grid.map(|v| {
                    let shifted = v / cell + 0.5;
                    cell * (shifted - shifted.floor() - 0.5).abs() - radius
                });
                b = b.max(-x.max(y).min(x.max(z).min(y.max(z))));
                for ((i, j), (c, s)) in [(0, 1), (2, 0), (1, 2)].into_iter().zip(rotation) {
                    let (x, y) = (grid[i], grid[j]);
                    grid[i] = x * c - y * s;
                    grid[j] = x * s + y * c;
                }
                cell /= 3.0;
            }
            f64::from(a * (1.0 - weight) + b * weight)
        };
        let mut app = App::default();
        let mut workspace = std::mem::take(&mut app.graph_workspace);
        workspace.load_for_render(&mut app, path.into()).unwrap();
        let project = workspace.snapshot().unwrap();
        let mut request = app.still_request([1280, 512], 1).shared();
        request.uniforms[SCENE_OPTIONS_UNIFORM + 3] = 1.0;
        render_engine::cpu::profile_primary_rays(&project, &request, |points, sampler| {
            assert!(sampler.uses_native_field(), "Preset 1 should use the prepared FP32 field");
            let start = Instant::now();
            let distances: Vec<_> = points.iter().map(|&point| std::hint::black_box(direct(std::hint::black_box(point)))).collect();
            let native = start.elapsed();
            let start = Instant::now();
            let interpreted: Vec<_> = points.iter().map(|&point| std::hint::black_box(sampler.sample_interpreted(std::hint::black_box(point)).unwrap())).collect();
            let graph = start.elapsed();
            let start = Instant::now();
            for (&point, &expected) in points.iter().zip(&interpreted) {
                assert_eq!(sampler.sample(std::hint::black_box(point)).unwrap(), expected);
            }
            let optimized = start.elapsed();
            let mut max_error = 0.0_f64;
            let mut different = 0;
            for (expected, actual) in interpreted.into_iter().zip(distances) {
                max_error = max_error.max((expected - actual).abs());
                different += usize::from(expected != actual);
            }
            println!("{} points: graph {:.3} ms, direct {:.3} ms, {:.1}x, {different} differing distances, max error {max_error:.9e}", points.len(), graph.as_secs_f64() * 1000.0, native.as_secs_f64() * 1000.0, graph.as_secs_f64() / native.as_secs_f64());
            println!("Prepared render field including equality checks: {:.3} ms, {:.1}x vs graph", optimized.as_secs_f64() * 1e3, graph.as_secs_f64() / optimized.as_secs_f64());
            assert!(max_error < 1e-7, "Distances must match at FP32 precision");
        }).unwrap();
        request.uniforms[SCENE_OPTIONS_UNIFORM + 3] = 0.0;
        render_engine::cpu::profile_primary_rays(&project, &request, |points, sampler| {
            assert!(sampler.uses_native_field(), "The default CPU precision should also use the prepared field");
            for &point in points {
                assert_eq!(sampler.sample(point).unwrap(), sampler.sample_interpreted(point).unwrap());
            }
            println!("FP64 parity verified on {} points", points.len());
        }).unwrap();
    }

    #[test]
    #[ignore = "Profiles the local preset 1"]
    fn profile_preset_1_cpu_primary_rays() {
        use mengervibes::render_engine::camera::*;
        let mut app = crate::App::default();
        let mut workspace = std::mem::take(&mut app.graph_workspace);
        workspace.load_for_render(&mut app, "presets/slot_1.txt".into()).unwrap();
        let project = workspace.snapshot().unwrap();
        let mut request = app.still_request([1280, 512], 1).shared();
        request.uniforms[PATH_UNIFORM_OFFSET] = 0.0;
        request.uniforms[SCENE_OPTIONS_UNIFORM + 3] = 1.0;
        request.uniforms[PIXEL_SAMPLING_UNIFORM] = 0.0;
        for quality in [request.uniforms[18], 1.0] {
            request.uniforms[18] = quality;
            for refined in [1.0, 0.0] {
                request.uniforms[23] = refined;
                println!("Quality {quality}, refined {refined}");
                render_engine::cpu::profile_primary_rays(&project, &request, |_, _| {}).unwrap();
            }
        }
        let recipe = crate::graph_render::Recipe::compile(&project, project.render_tree().unwrap()).unwrap();
        let loop_header = "for (var i = 0; i < step_budget; i++) {";
        let exit = "(*guide).valid = select(1.0, 0.0, exhausted);";
        assert_eq!(recipe.source.matches(loop_header).count(), 1);
        assert_eq!(recipe.source.matches(exit).count(), 1);
        let source = recipe.source.replace(loop_header, &format!("var steps = 0u; {loop_header} steps += 1u;"))
            .replace(exit, &format!("{exit} if (camera.filtering.w > 0.5) {{ return vec4<f32>(f32(steps), f32(select(0u, 1u, signed_field)), f32(select(0u, 1u, hit)), 1.0); }}"));
        let mut gpu = app.still_request([1280, 512], 1);
        gpu.uniforms[PATH_UNIFORM_OFFSET] = 0.0;
        gpu.uniforms[PIXEL_SAMPLING_UNIFORM] = 0.0;
        gpu.uniforms[SCENE_OPTIONS_UNIFORM + 1] = 0.0;
        gpu.uniforms[9] = crate::graph_render::GRAPH_ID;
        gpu.uniforms[GRAPH_PARAMETER_OFFSET..].copy_from_slice(&recipe.parameters);
        gpu.denoise = Some(denoise::Backend::Cpu);
        gpu.noise = noise_sampling::Settings::new(0.01);
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).expect("GPU adapter");
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default(), None)).unwrap();
        let pipelines = Pipelines::with_progress(&device, &queue, source.into(), |_| {});
        let Captured::Hdr(frame) = capture_pixels(&device, &queue, &pipelines, &gpu, &AtomicBool::new(false), 128, |_| {}).unwrap() else {
            panic!("Expected linear diagnostic output");
        };
        let mut counts = Vec::new();
        let mut hits = 0;
        for y in (4..gpu.height).step_by(8) {
            for x in (4..gpu.width).step_by(8) {
                let [steps, signed_check, hit] = frame.color_pixels()[(y * gpu.width + x) as usize];
                assert!(steps >= 1.0 && (0.0..=1.0).contains(&signed_check) && (0.0..=1.0).contains(&hit));
                counts.push((steps + signed_check) as usize);
                hits += hit as usize;
            }
        }
        counts.sort_unstable();
        let rays = counts.len();
        println!("GPU quality {} refined: {rays} primary rays, {hits} hits, mean {:.2}, median {}, p95 {}, max {} field calls",
            gpu.uniforms[18], counts.iter().sum::<usize>() as f64 / rays as f64, counts[rays / 2], counts[rays * 95 / 100], counts[rays - 1]);
    }

    #[test]
    #[ignore = "Local CPU/GPU benchmark with preset 1 and a graphics adapter"]
    fn benchmark_preset_1_cpu_gpu_and_navigation() {
        use mengervibes::render_engine::{ViewportEvent, ViewportMode, ViewportRenderer, ViewportRequest, camera::*};

        let mut app = crate::App::default();
        let mut workspace = std::mem::take(&mut app.graph_workspace);
        workspace.load_for_render(&mut app, "presets/slot_1.txt".into()).unwrap();
        let project = workspace.snapshot().unwrap();
        let tree = project.render_tree().unwrap();
        let recipe = crate::graph_render::Recipe::compile(&project, tree).unwrap();
        let mut request = app.still_request([1280, 512], 1);
        assert!(request.environment.is_some(), "Preset 1 HDRI is required");
        request.denoise = None;
        request.noise = noise_sampling::Settings::new(0.01);
        request.uniforms[PATH_UNIFORM_OFFSET] = 0.0;
        request.uniforms[SCENE_OPTIONS_UNIFORM + 3] = 1.0;
        request.uniforms[9] = crate::graph_render::GRAPH_ID;
        request.uniforms[GRAPH_PARAMETER_OFFSET..].copy_from_slice(&recipe.parameters);
        let cancel = AtomicBool::new(false);
        let shared = request.shared();
        let cpu = CpuDirect::default();
        let mut default_precision = shared.clone();
        default_precision.uniforms[SCENE_OPTIONS_UNIFORM + 3] = 0.0;
        let start = Instant::now();
        let image = render_engine::StillRenderer::render(&cpu, &project, tree, &default_precision, &cancel, &mut |_| {}).unwrap();
        assert_eq!(image.dimensions(), (1280, 512));
        println!("CPU still FP64 1280 x 512, 1 sample: {:.3} s", start.elapsed().as_secs_f64());
        let start = Instant::now();
        let image = render_engine::StillRenderer::render(&cpu, &project, tree, &shared, &cancel, &mut |_| {}).unwrap();
        let cpu_time = start.elapsed().as_secs_f64();
        assert_eq!(image.dimensions(), (1280, 512));
        println!("CPU still 1280 x 512, 1 sample: {cpu_time:.3} s");

        let mut navigation = ViewportRequest { project, image: shared, projection: [0.0, 0.0, 1.0, 0.0], mode: ViewportMode::Navigation };
        navigation.image.uniforms[18] = app.quality;
        let start = Instant::now();
        let mut frames = 0;
        for _ in 0..8 {
            navigation.image.uniforms[4] += 0.0125;
            cpu.render_viewport(&navigation, &cancel, &mut |event| {
                if let ViewportEvent::Frame(frame) = event {
                    frames += 1;
                    println!("CPU navigation frame {frames}: {} x {}, {:.3} s cumulative", frame.image.width(), frame.image.height(), start.elapsed().as_secs_f64());
                }
            }).unwrap();
        }
        assert_eq!(frames, 8);
        println!("CPU navigation throughput: {:.2} fps", f64::from(frames) / start.elapsed().as_secs_f64());

        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).expect("GPU adapter");
        println!("GPU adapter: {}", adapter.get_info().name);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default(), None)).unwrap();
        let pipelines = Pipelines::with_progress(&device, &queue, recipe.source, |_| {});
        let _ = render_pixels(&device, &queue, &pipelines, &request, &cancel, 128, |_| {}).unwrap();
        for _ in 0..3 {
            let start = Instant::now();
            let image = render_pixels(&device, &queue, &pipelines, &request, &cancel, 128, |_| {}).unwrap();
            let gpu_time = start.elapsed().as_secs_f64();
            assert_eq!(image.dimensions(), (1280, 512));
            println!("GPU still 1280 x 512, 1 sample: {gpu_time:.3} s, CPU/GPU: {:.1}x", cpu_time / gpu_time);
        }
    }

    #[test]
    #[ignore = "Measures primary-ray depth on the current GPU using preset 1"]
    fn compare_preset_1_cpu_gpu_depth() {
        use mengervibes::render_engine::camera::*;

        let mut app = crate::App::default();
        app.load_benchmark_preset("presets/slot_1.mvpreset");
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| app.ui(ctx));
        assert_eq!(app.preset_status, "Preset loaded");
        let project = app.graph_workspace.snapshot().unwrap();
        let tree = project.render_tree().unwrap();
        let recipe = crate::graph_render::Recipe::compile(&project, tree).unwrap();
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).unwrap();
        println!("Adapter: {}", adapter.get_info().name);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default(), None)).unwrap();
        let camera = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Preset depth comparison"),
            size: crate::CAMERA_UNIFORM_BYTES,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let prepared = crate::graph_render::CompileOnDevice {
            device: device.clone(), queue: queue.clone(), format: wgpu::TextureFormat::Rgba8UnormSrgb,
            layout: crate::hdri::layout(&device, false), camera: camera.clone(),
            background: crate::hdri::from_rgb(1, 1, &[0.0; 3]),
            blue_noise: crate::pixel_sampling::blue_noise_view(&device, &queue),
        }.prepare(recipe, || {}).unwrap();
        let mut uniforms = app.camera_uniforms([1280.0, 720.0], Some(0), [0.0; 4], false);
        uniforms[9] = crate::graph_render::GRAPH_ID;
        uniforms[SCENE_OPTIONS_UNIFORM + 3] = 1.0;
        uniforms[GRAPH_PARAMETER_OFFSET..].copy_from_slice(&prepared.recipe.parameters);
        let mut fp64 = uniforms;
        fp64[SCENE_OPTIONS_UNIFORM + 3] = 0.0;
        let mut mismatches = [0; 2];
        let mut depth_errors = [Vec::new(), Vec::new()];
        let mut probes = Vec::new();
        const GRID: [u32; 2] = [16, 9];
        const OFFSETS: [[f32; 2]; 4] = [[0.25, 0.25], [0.75, 0.25], [0.25, 0.75], [0.75, 0.75]];
        for y in 0..GRID[1] {
            for x in 0..GRID[0] {
                for [dx, dy] in OFFSETS {
                    let uv = [
                        2.0 * (x as f32 + dx) / GRID[0] as f32 - 1.0,
                        1.0 - 2.0 * (y as f32 + dy) / GRID[1] as f32,
                    ];
                    let gpu = crate::GpuViewport::pick_focus(
                        &device, &queue, &camera, &prepared.focus, &prepared.focus_bind, uniforms, uv,
                    );
                    for (index, settings) in [&uniforms, &fp64].into_iter().enumerate() {
                        let cpu = render_engine::cpu::focus(&project, settings, uv);
                        match (cpu, gpu) {
                            (Some(a), Some(b)) => {
                                depth_errors[index].push((a - b).abs());
                                if index == 0 {
                                    probes.push((uv, a, b));
                                }
                            }
                            (None, None) => {}
                            _ => mismatches[index] += 1,
                        }
                    }
                }
            }
        }
        for (index, errors) in depth_errors.iter_mut().enumerate() {
            assert!(!errors.is_empty(), "No matching surface hits");
            errors.sort_by(f32::total_cmp);
            let p95 = errors[(errors.len() - 1) * 95 / 100];
            let max = errors.last().unwrap();
            println!("CPU {} vs GPU: {} both hit, {} disagreed on hit, abs depth p95 {p95:.6}, max {max:.6}",
                ["FP32", "FP64"][index], errors.len(), mismatches[index]);
        }
        use mengervibes::math_graph::{Precision, cpu::DistanceField, lower};
        let field = DistanceField::prepare(lower(project.trees(), tree, Precision::Fp32).unwrap(), 16_384).unwrap();
        let mut sampler = field.sampler();
        let shader_source = prepared.recipe.source.replace(
            "    return trace(camera.render_region.xy, vec2<f32>(0.0), true,",
            "    if camera.render_region.w > 0.0 {
        let p = camera.render_region.xyz;
        return 1.0 + select(distance_estimate(p, 11.0), distance_at_level(p, 11.0), camera.render_region.w > 1.5);
    }
    return trace(camera.render_region.xy, vec2<f32>(0.0), true,",
        );
        assert_ne!(shader_source.as_str(), prepared.recipe.source.as_ref());
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Preset 1 point probes"), source: wgpu::ShaderSource::Wgsl(shader_source.into()),
        });
        let environment = crate::hdri::from_rgb(1, 1, &[0.0; 3]);
        let blue_noise = crate::pixel_sampling::blue_noise_view(&device, &queue);
        let (probe_pipeline, probe_bind) = crate::GpuViewport::create_focus_pipeline(
            &device, &queue, &shader, &camera, &environment, &blue_noise,
        );
        probes.sort_by(|a, b| (b.1 - b.2).abs().total_cmp(&(a.1 - a.2).abs()));
        let camera_position = [uniforms[0], uniforms[1], uniforms[2]].map(f64::from);
        let mut max_errors = [0.0_f64; 4];
        for (uv, cpu_depth, gpu_depth) in probes.into_iter().take(12) {
            for depth in [0.0, gpu_depth.min(cpu_depth) * 0.5, cpu_depth, gpu_depth] {
                let [x, y, z] = world_point_at_depth(&uniforms, uv, depth);
                let point = [x, y, z].map(f64::from);
                let cpu = sampler.sample(point).unwrap();
                let detail = sampler.detail_at(point, camera_position, false);
                let cpu_adaptive = sampler.sample_with_detail(point, detail).unwrap();
                let interpreted = sampler.sample_interpreted(point).unwrap();
                let gpu_at_level = |mode| {
                    let mut settings = uniforms;
                    settings[38] = z;
                    settings[39] = mode;
                    f64::from(crate::GpuViewport::pick_focus(
                        &device, &queue, &camera, &probe_pipeline, &probe_bind, settings, [x, y],
                    ).unwrap()) - 1.0
                };
                let gpu = gpu_at_level(1.0);
                let fixed = gpu_at_level(2.0);
                for (max_error, error) in max_errors.iter_mut().zip([
                    (cpu - gpu).abs(), (cpu - fixed).abs(), (cpu - interpreted).abs(),
                    (cpu_adaptive - gpu).abs(),
                ]) {
                    *max_error = max_error.max(error);
                }
                if depth == cpu_depth || depth == gpu_depth {
                    println!("UV {uv:?}, depth {depth:.6}: CPU adaptive {cpu_adaptive:.8}, GPU adaptive {gpu:.8}");
                }
            }
        }
        println!("Point SDF max absolute error: base CPU vs GPU adaptive {:.8}, vs GPU fixed {:.8}, vs CPU interpreter {:.8}; adaptive CPU vs adaptive GPU {:.8}",
            max_errors[0], max_errors[1], max_errors[2], max_errors[3]);
        let mut request = app.still_request([128, 72], 4);
        request.denoise = None;
        request.noise.enabled = false;
        request.time_limit = Duration::ZERO;
        request.uniforms[9] = crate::graph_render::GRAPH_ID;
        request.uniforms[PATH_UNIFORM_OFFSET] = 1.0;
        request.uniforms[SCENE_OPTIONS_UNIFORM + 3] = 1.0;
        request.uniforms[GRAPH_PARAMETER_OFFSET..].copy_from_slice(&prepared.recipe.parameters);
        let cancel = AtomicBool::new(false);
        let cpu = render_engine::cpu::render(&project, tree, &request.shared(), None, &cancel, |_| {}).unwrap();
        let pipelines = Pipelines::with_progress(&device, &queue, prepared.recipe.source, |_| {});
        let gpu = render_pixels(&device, &queue, &pipelines, &request, &cancel, 128, |_| {}).unwrap();
        let mean_rgb_error = cpu.pixels().zip(gpu.pixels())
            .flat_map(|(a, b)| (0..3).map(move |channel| u64::from(a[channel].abs_diff(b[channel]))))
            .sum::<u64>() as f64 / (f64::from(request.width) * f64::from(request.height) * 3.0);
        println!("Path traced, 128×72, 4 spp: mean RGB error {mean_rgb_error:.2}/255");
    }

    #[test]
    fn node_distance_field_drives_viewport_focus_and_png_with_live_parameters() {
        use mengervibes::math_graph::{Edit, Project, ProjectSession};
        let tree = crate::graph_workspace::demo_tree();
        let id = tree.id;
        let mut project = ProjectSession::new(Project::new("Sphere"));
        project.transact(0, [Edit::PutTree(tree.clone()), Edit::SelectRenderTree(Some(id))]).unwrap();
        let mut recipe = crate::graph_render::Recipe::compile(project.project(), id).unwrap();
        let original = project.project().clone();

        let mut edited = tree;
        edited.parameters[0].default = serde_json::json!(1.0);
        project.transact(1, [Edit::PutTree(edited.clone())]).unwrap();
        let larger = crate::graph_render::Recipe::compile(project.project(), id).unwrap();
        assert_eq!(recipe.source, larger.source);
        assert_ne!(recipe.parameters, larger.parameters);
        assert!(!original.has_same_render_graph(project.project()));
        assert!(original.has_same_render_structure(project.project()));
        assert_eq!(recipe.refresh_parameters(project.project()), Some(true));
        assert_eq!(recipe.parameters, larger.parameters);
        recipe.refresh_parameters(&original).unwrap();
        let mut contract = edited.contract.clone();
        if let mengervibes::math_graph::OutputContract::DistanceField { signed, .. } = &mut contract {
            *signed = !*signed;
        }
        edited.contract = contract;
        project.transact(2, [Edit::PutTree(edited)]).unwrap();
        assert!(!original.has_same_render_structure(project.project()));

        let instance = wgpu::Instance::default();
        let Some(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else {
            eprintln!("No GPU adapter; node distance-field render skipped");
            return;
        };
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default(), None)).unwrap();
        let camera = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Graph test camera"), size: crate::CAMERA_UNIFORM_BYTES,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false,
        });
        let hardware = crate::graph_render::CompileOnDevice {
            device: device.clone(), queue: queue.clone(), format: wgpu::TextureFormat::Rgba8UnormSrgb,
            layout: crate::hdri::layout(&device, false), camera: camera.clone(),
            background: crate::hdri::from_rgb(1, 1, &[0.0; 3]),
            blue_noise: crate::pixel_sampling::blue_noise_view(&device, &queue),
        };
        let mut shader_stages = 0;
        let prepared = hardware.prepare(recipe, || shader_stages += 1).unwrap();
        assert_eq!(shader_stages, 4);
        let mut app = crate::App::default();
        app.camera.position = [0.0, 0.0, 3.2];
        app.camera.yaw = 0.0;
        app.camera.pitch = 0.0;
        app.camera.roll = 0.0;
        let mut uniforms = app.camera_uniforms([64.0; 2], Some(0), [0.0; 4], true);
        uniforms[9] = crate::graph_render::GRAPH_ID;
        uniforms[crate::GRAPH_PARAMETER_OFFSET..].copy_from_slice(&prepared.recipe.parameters);
        let mut request = Request { width: 64, height: 64, samples: 1, time_limit: Duration::ZERO,
            denoise: None, uniforms, environment: None, noise: noise_sampling::Settings::new(0.01) };
        let focus = |uniforms| crate::GpuViewport::pick_focus(
            &device, &queue, &camera, &prepared.focus, &prepared.focus_bind, uniforms, [0.0; 2],
        ).unwrap();
        assert!((focus(request.uniforms) - 2.45).abs() < 0.004);
        let mut baseline = ProjectSession::new(Project::new("CPU comparison"));
        let sphere = crate::graph_workspace::demo_tree();
        let baseline_id = sphere.id;
        baseline.transact(0, [Edit::PutTree(sphere), Edit::SelectRenderTree(Some(baseline_id))]).unwrap();
        let cpu_request = request.shared();
        let cpu_focus = |uv| render_engine::cpu::focus(baseline.project(), &cpu_request.uniforms, uv);
        assert!((cpu_focus([0.0; 2]).unwrap() - focus(request.uniforms)).abs() < 0.004);
        assert!(cpu_focus([1.0; 2]).is_none());
        let cpu_image = render_engine::cpu::render(baseline.project(), baseline_id, &cpu_request, Some(1), &AtomicBool::new(false), |_| {}).unwrap();
        let cpu_auto = render_engine::cpu::render(baseline.project(), baseline_id, &cpu_request, None, &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(cpu_image, cpu_auto);
        assert_ne!(cpu_image.get_pixel(0, 0), cpu_image.get_pixel(32, 32));
        assert!(render_engine::cpu::render(baseline.project(), baseline_id, &cpu_request, Some(1), &AtomicBool::new(true), |_| {}).is_err());
        let cancel = AtomicBool::new(false);
        assert!(prepared.export.get().is_none());
        let mut compilation = Vec::new();
        let pipelines = prepared.export.get_or_init(|| {
            Pipelines::with_progress(&device, &queue, prepared.recipe.source.clone(), |fraction| compilation.push(fraction))
        });
        assert_eq!(compilation, [0.5, 1.0]);
        let image = render_pixels(&device, &queue, pipelines, &request, &cancel, 64, |_| {}).unwrap();
        assert_ne!(image.get_pixel(32, 32), image.get_pixel(0, 0));
        let output = tempfile::tempdir().unwrap();
        let path = output.path().join("gpu.png");
        let backend = GpuStill { device: &device, queue: &queue, pipelines, tree: id, options: &request };
        render_engine::render_png(&backend, project.project(), &request.shared(), PngTarget::File(&path), &cancel, |_| {}).unwrap();
        assert_eq!(image::open(path).unwrap().into_rgba8(), image);
        request.uniforms[crate::GRAPH_PARAMETER_OFFSET..].copy_from_slice(&larger.parameters);
        assert!((focus(request.uniforms) - 2.2).abs() < 0.004);
        assert_ne!(image, render_pixels(&device, &queue, pipelines, &request, &cancel, 64, |_| {}).unwrap());
    }

    #[test]
    fn compare_menger_node_and_builtin_renders() {
        use mengervibes::math_graph::{Edit, Project, ProjectSession, menger_study};
        let instance = wgpu::Instance::default();
        let Some(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else {
            eprintln!("No GPU adapter; Menger render comparison skipped");
            return;
        };
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default(), None)).unwrap();
        let mut app = crate::App::default();
        app.lighting.path_traced = false;
        let trees = menger_study(5, 1.0, [0.0; 3]);
        let id = trees[0].id;
        let mut session = ProjectSession::new(Project::new("Menger comparison"));
        session.transact(0, trees.into_iter().map(Edit::PutTree)).unwrap();
        let recipe = crate::graph_render::Recipe::compile(session.project(), id).unwrap();
        let built_in = Pipelines::new(&device, &queue);
        let nodes = Pipelines::with_source(&device, &queue, recipe.source.clone());
        let cancel = AtomicBool::new(false);
        let render = |mixed, use_nodes, settings: &mut crate::App| {
            settings.mutation.formula = if mixed { Some(crate::Fractal::Mandelbox) } else { None };
            settings.mutation.weight = 0.65;
            let mut uniforms = settings.camera_uniforms([64.0; 2], None, [0.0; 4], true);
            if use_nodes {
                uniforms[9] = crate::graph_render::GRAPH_ID;
                uniforms[crate::GRAPH_PARAMETER_OFFSET..].copy_from_slice(&recipe.parameters);
            }
            let request = Request { width: 64, height: 64, samples: 1, time_limit: Duration::ZERO,
                denoise: None, uniforms, environment: None, noise: noise_sampling::Settings::new(0.01) };
            let pipelines = if use_nodes { &nodes } else { &built_in };
            let start = Instant::now();
            let image = render_pixels(&device, &queue, pipelines, &request, &cancel, 64, |_| {}).unwrap();
            (image, start.elapsed().as_secs_f64() * 1000.0)
        };
        // Warm both GPU pipelines before timing the render and readback.
        render(false, false, &mut app);
        render(false, true, &mut app);
        for mixed in [false, true] {
            let (legacy, legacy_ms) = render(mixed, false, &mut app);
            let (graph, graph_ms) = render(mixed, true, &mut app);
            assert!(legacy.pixels().any(|pixel| pixel != legacy.get_pixel(0, 0)));
            let difference = legacy.as_raw().iter().zip(graph.as_raw())
                .map(|(&a, &b)| u64::from(a.abs_diff(b))).sum::<u64>();
            let mean = difference as f64 / legacy.as_raw().len() as f64;
            println!("{}; Mandelbox {mixed}: built-in {legacy_ms:.2} ms, nodes {graph_ms:.2} ms, mean pixel error {mean:.3}",
                adapter.get_info().name);
            assert!(mean < 2.0, "Mandelbox {mixed}: mean pixel error {mean}");
        }
        compare_menger_viewport(&device, &queue, &recipe, &mut app);

        app.mutation.formula = None;
        app.material = crate::DIFFUSE_GRAY_MATERIAL;
        app.lighting.shadows = false;
        let mut uniforms = app.camera_uniforms([64.0; 2], None, [0.0; 4], true);
        uniforms[9] = crate::graph_render::GRAPH_ID;
        uniforms[crate::SCENE_OPTIONS_UNIFORM + 3] = 1.0;
        uniforms[crate::GRAPH_PARAMETER_OFFSET..].copy_from_slice(&recipe.parameters);
        let request = Request {
            width: 64, height: 64, samples: 1, time_limit: Duration::ZERO, denoise: None,
            uniforms, environment: None, noise: noise_sampling::Settings::new(0.01),
        };
        let gpu = render_pixels(&device, &queue, &nodes, &request, &cancel, 64, |_| {}).unwrap();
        let cpu = render_engine::cpu::render(session.project(), id, &request.shared(), None, &cancel, |_| {}).unwrap();
        let error: u32 = gpu.pixels().zip(cpu.pixels()).map(|(gpu, cpu)| {
            (0..3).map(|channel| u32::from(gpu[channel].abs_diff(cpu[channel]))).sum::<u32>()
        }).sum();
        let mean = f64::from(error) / f64::from(request.width * request.height * 3);
        println!("CPU/GPU diffuse Menger mean RGB error: {mean:.3} / 255");
        assert!(mean < 2.0, "CPU/GPU diffuse Menger mean RGB error {mean:.3}");
    }

    fn compare_menger_viewport(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        recipe: &crate::graph_render::Recipe,
        app: &mut crate::App,
    ) {
        let [width, height] = [320, 180];
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let layout = crate::hdri::layout(device, false);
        let pipelines = [crate::FRACTAL_SHADER, &recipe.source].map(|source| {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("Menger viewport comparison"),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            });
            crate::GpuViewport::create_viewport_pipelines(device, &shader, &layout, format, || {}).0
        });
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format, usage: wgpu::TextureUsages::RENDER_ATTACHMENT, view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let camera = device.create_buffer(&wgpu::BufferDescriptor {
            label: None, size: crate::CAMERA_UNIFORM_BYTES,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false,
        });
        let environment = crate::hdri::from_rgb(1, 1, &[0.0; 3]);
        let noise = crate::pixel_sampling::blue_noise_view(device, queue);
        let bind = crate::hdri::bind(device, queue, &layout, &camera, &environment, &noise);
        let frame = |index: usize, app: &crate::App| {
            let mut uniforms = app.camera_uniforms([width as f32, height as f32], None, [0.0; 4], false);
            if index == 1 {
                uniforms[9] = crate::graph_render::GRAPH_ID;
                uniforms[crate::GRAPH_PARAMETER_OFFSET..].copy_from_slice(&recipe.parameters);
            }
            let bytes: Vec<u8> = uniforms.iter().flat_map(|value| value.to_le_bytes()).collect();
            queue.write_buffer(&camera, 0, &bytes);
            let mut encoder = device.create_command_encoder(&Default::default());
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: None,
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view, resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None, timestamp_writes: None, occlusion_query_set: None,
                });
                pass.set_pipeline(&pipelines[index]);
                pass.set_bind_group(0, &bind, &[]);
                pass.draw(0..3, 0..1);
            }
            let start = Instant::now();
            let submission = queue.submit([encoder.finish()]);
            let _ = device.poll(wgpu::Maintain::WaitForSubmissionIndex(submission));
            start.elapsed().as_secs_f64() * 1000.0
        };
        let yaw = app.camera.yaw;
        for mixed in [false, true] {
            app.mutation.formula = mixed.then_some(crate::Fractal::Mandelbox);
            let mut times = [0.0; 2];
            for (index, time) in times.iter_mut().enumerate() {
                frame(index, app);
                for angle in [-0.08, 0.0, 0.08] {
                    app.camera.yaw = yaw + angle;
                    *time += frame(index, app) / 3.0;
                }
                app.camera.yaw = yaw;
            }
            println!("Offscreen viewport {width}×{height}; Mandelbox {mixed}: built-in {:.2} ms, nodes {:.2} ms",
                times[0], times[1]);
        }
    }

    #[test]
    #[ignore = "GPU render comparison of HDRI sampling convergence"]
    fn compare_hdri_importance_sampling() {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).expect("GPU");
        println!("GPU: {}", adapter.get_info().name);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default(), None)).unwrap();
        let pipelines = Pipelines::new(&device, &queue);
        let mut app = crate::App::default();
        app.lighting.path_traced = true;
        app.lighting.enabled = false;
        app.lighting.environment = crate::HDRI_ENVIRONMENT;
        app.lighting.environment_color = [1.0; 3];
        app.lighting.environment_rotation = 20.0;
        app.lighting.bounces = 3;
        let (width, height) = (64, 32);
        let mut rgb = vec![0.04; (width * height * 3) as usize];
        for y in 7..10 {
            for x in 53..56 {
                let start = ((y * width + x) * 3) as usize;
                rgb[start..start + 3].copy_from_slice(&[36.0, 28.0, 20.0]);
            }
        }
        let fallback = crate::hdri::from_rgb(1, 1, &[0.0; 3]);
        let hdri = crate::hdri::from_rgb(width, height, &rgb);
        app.hdri = Some(crate::hdri::Panorama { path: "synthetic.hdr".into(), texture: hdri.clone(), embedded: false, bytes: std::sync::Arc::from([]) });
        let bsdf = hdri.without_importance(&fallback);
        let cancel = AtomicBool::new(false);
        let mut request = Request {
            width: 64, height: 64, samples: 1,
            noise: noise_sampling::Settings::new(0.01), time_limit: Duration::ZERO, denoise: None,
            uniforms: app.camera_uniforms([64.0, 64.0], None, [0.0; 4], true),
            environment: None,
        };
        let mut measure = |samples, environment: &crate::hdri::Environment, tile_size| {
            request.samples = samples;
            request.environment = Some(environment.clone());
            let start = Instant::now();
            let pixels = render_pixels(&device, &queue, &pipelines, &request, &cancel, tile_size, |_| {}).unwrap();
            (pixels, start.elapsed().as_secs_f64() * 1e3)
        };
        measure(1, &hdri, 64);
        let (reference, _) = measure(512, &hdri, 64);
        let error = |image: &image::RgbaImage| {
            let mut square = 0.0;
            let mut bias = 0.0;
            let mut count = 0;
            let background = reference.get_pixel(0, 0);
            for (actual, expected) in image.pixels().zip(reference.pixels()) {
                if expected == background { continue; }
                for channel in 0..3 {
                    let difference = f64::from(actual[channel]) - f64::from(expected[channel]);
                    square += difference * difference;
                    bias += difference;
                    count += 1;
                }
            }
            assert!(count > 0);
            ((square / f64::from(count)).sqrt(), bias / f64::from(count))
        };
        for samples in [8, 32] {
            let mut bsdf_times = Vec::new();
            let mut mis_times = Vec::new();
            let mut previous = None;
            let mut combined = None;
            for run in 0..10 {
                let (a, b) = if run % 2 == 0 {
                    (measure(samples, &bsdf, 64), measure(samples, &hdri, 64))
                } else {
                    let b = measure(samples, &hdri, 64);
                    (measure(samples, &bsdf, 64), b)
                };
                bsdf_times.push(a.1);
                mis_times.push(b.1);
                previous = Some(a.0);
                combined = Some(b.0);
            }
            bsdf_times.sort_by(f64::total_cmp);
            mis_times.sort_by(f64::total_cmp);
            let bsdf_ms = (bsdf_times[4] + bsdf_times[5]) * 0.5;
            let mis_ms = (mis_times[4] + mis_times[5]) * 0.5;
            let (previous, combined) = (previous.unwrap(), combined.unwrap());
            let (bsdf_error, bsdf_bias) = error(&previous);
            let (mis_error, _) = error(&combined);
            println!("{samples} spp: BSDF RMSE {bsdf_error:.2}, bias {bsdf_bias:.2}, {bsdf_ms:.1} ms; MIS RMSE {mis_error:.2}, {mis_ms:.1} ms");
            assert!(mis_error < bsdf_error);
        }
        let (previous, _) = measure(512, &bsdf, 64);
        let (bsdf_error, bsdf_bias) = error(&previous);
        println!("512 spp: BSDF RMSE {bsdf_error:.2}, bias {bsdf_bias:.2} relative to MIS");
        assert!(bsdf_bias.abs() < 3.0);
        let (whole, _) = measure(8, &hdri, 64);
        let (tiled, _) = measure(8, &hdri, 32);
        assert!(whole.as_raw().iter().zip(tiled.as_raw()).all(|(a, b)| a.abs_diff(*b) <= 2));
    }

    #[test]
    fn watchdog_stops_sustained_or_severe_delays() {
        let mut watch = RenderWatchdog::default();
        assert!(watch.observe(Duration::from_millis(450)).is_ok());
        assert!(watch.observe(Duration::from_millis(30)).is_ok());
        assert!(watch.observe(Duration::from_millis(450)).is_ok());
        assert!(watch.observe(Duration::from_millis(450)).is_err());
        assert!(RenderWatchdog::default().observe(Duration::from_millis(1000)).is_err());
    }

    #[test]
    fn export_tiles_match_single_tile_and_cancel() {
        let instance = wgpu::Instance::default();
        let Some(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else { return; };
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default(), None)).unwrap();
        let pipelines = Pipelines::new(&device, &queue);
        let mut uniforms = [0.0f32; crate::CAMERA_UNIFORM_FLOATS];
        uniforms[80..83].copy_from_slice(&crate::DEFAULT_BACKGROUND);
        uniforms[2] = 3.2; uniforms[8] = 8.0; uniforms[17] = 0.002; uniforms[18] = 1.0; uniforms[20] = 2.0;
        uniforms[24..28].copy_from_slice(&[0.18, 0.48, 0.62, 0.5]);
        uniforms[28..36].copy_from_slice(&[1.0, 1.0, 1.0, 0.0, 0.6, 0.8, 1.0, 0.0]);
        uniforms[40..48].copy_from_slice(&[1.8, 1.5, 0.035, 0.4, 0.16, 0.20, 0.25, 1.0]);
        let mut request = Request { width: 130, height: 130, samples: 4, noise: noise_sampling::Settings::new(0.01),
            time_limit: Duration::ZERO, denoise: None, uniforms, environment: None };
        let cancel = AtomicBool::new(false);
        let tiled = render_pixels(&device, &queue, &pipelines, &request, &cancel, 128, |_| {}).unwrap();
        let whole = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert_eq!(tiled.dimensions(), (130, 130));
        let colors: std::collections::HashSet<_> = tiled.pixels().map(|p| p.0).collect();
        assert!(colors.len() > 8, "render did not contain a varied image");
        let max_difference = tiled.as_raw().iter().zip(whole.as_raw()).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(max_difference <= 2, "tile mismatch: {max_difference}");
        request.samples = 1;
        let first = render_pixels(&device, &queue, &pipelines, &request, &cancel, 128, |_| {}).unwrap();
        request.samples = 32;
        request.time_limit = Duration::from_nanos(1);
        let limited = render_pixels(&device, &queue, &pipelines, &request, &cancel, 128, |_| {}).unwrap();
        assert_eq!(limited, first, "a small time limit must still cover every tile");
        request.time_limit = Duration::ZERO;
        request.samples = 8;
        request.noise = noise_sampling::Settings { enabled: true, threshold: 0.1, min_samples: 2 };
        let adaptive = render_pixels(&device, &queue, &pipelines, &request, &cancel, 128, |_| {}).unwrap();
        assert_eq!(adaptive.dimensions(), (130, 130));
        assert!(adaptive.pixels().all(|pixel| pixel[3] == 255));
        request.denoise = Some(denoise::Backend::Cpu);
        let Captured::Hdr(adaptive_hdr) = capture_pixels(&device, &queue, &pipelines, &request, &cancel, 128, |_| {}).unwrap()
            else { panic!("Expected adaptive denoising guides"); };
        assert!(adaptive_hdr.guides()[0].iter().any(|rgb| rgb[0] > 0.0));
        request.denoise = None;
        request.noise.enabled = false;
        request.samples = 4;
        let mut compared = vec![tiled.clone()];
        for mode in [crate::pixel_sampling::PixelSampling::Sobol, crate::pixel_sampling::PixelSampling::Stbn] {
            request.uniforms[crate::PIXEL_SAMPLING_UNIFORM] = mode.uniform();
            let tiles = render_pixels(&device, &queue, &pipelines, &request, &cancel, 128, |_| {}).unwrap();
            let full = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
            let max_difference = tiles.as_raw().iter().zip(full.as_raw()).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(max_difference <= 2, "{} tile mismatch: {max_difference}", mode.label());
            assert!(!compared.contains(&full), "{} must change the sampling", mode.label());
            compared.push(full);
        }
        request.uniforms[crate::PIXEL_SAMPLING_UNIFORM] = 0.0;
        request.denoise = Some(denoise::Backend::Cpu);
        let Captured::Hdr(hdr) = capture_pixels(&device, &queue, &pipelines, &request, &cancel, 128, |_| {}).unwrap()
            else { panic!("Expected linear render passes"); };
        let [albedo, normal] = hdr.guides();
        assert!(albedo.iter().any(|rgb| rgb[0] > 0.0));
        assert!(normal.iter().any(|rgb| rgb.iter().any(|channel| *channel < -0.01)));
        let linear_export = hdr.into_png(request.uniforms[51], &request.uniforms).unwrap();
        let conversion_error = linear_export.as_raw().iter().zip(tiled.as_raw()).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(conversion_error <= 2, "HDR display conversion mismatch: {conversion_error}");
        request.uniforms[crate::SCENE_OPTIONS_UNIFORM + 2] = 2.0;
        request.uniforms[crate::SCENE_COLOR_UNIFORM + 3] = 0.2;
        let Captured::Hdr(hdr) = capture_pixels(&device, &queue, &pipelines, &request, &cancel, 128, |_| {}).unwrap()
            else { panic!("Expected HDR samples for color management"); };
        let cpu_grade = hdr.into_png(request.uniforms[51], &request.uniforms).unwrap();
        request.denoise = None;
        let gpu_grade = render_pixels(&device, &queue, &pipelines, &request, &cancel, 128, |_| {}).unwrap();
        assert_ne!(tiled, gpu_grade);
        assert!(cpu_grade.as_raw().iter().zip(gpu_grade.as_raw()).all(|(a, b)| a.abs_diff(*b) <= 2));
        request.uniforms[crate::SCENE_OPTIONS_UNIFORM + 2] = 0.0;
        request.uniforms[crate::SCENE_COLOR_UNIFORM + 3] = 0.0;
        for backend in [denoise::Backend::Cpu, denoise::Backend::Gpu].into_iter().filter(|backend| backend.available()) {
            request.denoise = Some(backend);
            let filtered = render_pixels(&device, &queue, &pipelines, &request, &cancel, 128, |_| {}).unwrap();
            assert_eq!(filtered.dimensions(), tiled.dimensions());
            assert_ne!(filtered, tiled, "OIDN should filter the PNG render");
        }
        request.denoise = None;
        request.uniforms[51] = 1.25;
        let contrasted = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert_ne!(whole, contrasted, "contrast should change the composited image");
        request.uniforms[51] = 1.0;
        request.uniforms[crate::BOKEH_UNIFORM_OFFSET] = 3.0;
        let polygon = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert_ne!(whole, polygon, "aperture blades should change the bokeh");
        request.uniforms[crate::BOKEH_UNIFORM_OFFSET + 1] = 0.6;
        let rotated_polygon = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert_ne!(polygon, rotated_polygon, "aperture rotation should change the bokeh");
        request.uniforms[crate::BOKEH_UNIFORM_OFFSET..crate::BOKEH_UNIFORM_OFFSET + 2].fill(0.0);
        request.uniforms[42] = 0.0;
        let pinhole = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert_ne!(whole, pinhole, "aperture should change the rendered image");
        request.uniforms[crate::SCENE_OPTIONS_UNIFORM + 1] = 1.0;
        let transparent = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert!(transparent.pixels().any(|pixel| pixel[3] == 0));
        assert!(transparent.pixels().any(|pixel| pixel[3] == 255));
        assert!(transparent.pixels().any(|pixel| (1..255).contains(&pixel[3])));
        request.uniforms[crate::SCENE_OPTIONS_UNIFORM + 1] = 0.0;
        request.uniforms[51] = 0.7;
        let flat = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert_ne!(pinhole, flat, "contrast should also work without DOF");
        request.uniforms[51] = 1.0;
        request.uniforms[43] = 0.0;
        let clear = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert_ne!(pinhole, clear, "fog density should change the rendered image");
        let mut pearl = crate::App::default();
        let mut legacy_material = pearl.preset_values();
        legacy_material[11] = 1.0; // Pearl in legacy presets.
        let directory = tempfile::tempdir().unwrap();
        let preset_path = directory.path().join("slot_1.txt");
        let legacy_text = legacy_material[..crate::PRESET_SURFACE_FIELDS]
            .iter()
            .map(f32::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&preset_path, legacy_text).unwrap();
        pearl.load_preset(&preset_path);
        assert_eq!(pearl.preset_status, "Preset loaded");
        assert_eq!(pearl.material, crate::STANDARD_MATERIAL);
        assert_eq!(pearl.lighting.color, [0.55, 0.61, 0.69]);
        let pearl_uniforms = pearl.camera_uniforms([130.0, 130.0], None, [0.0; 4], true);
        request.uniforms[24..36].copy_from_slice(&pearl_uniforms[24..36]);
        let lit_pearl = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        let finish = crate::SURFACE_UNIFORM_OFFSET;
        request.uniforms[finish..finish + 4].copy_from_slice(&[2.3, 0.8, 0.0, 0.3]);
        let higher_ior = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert_ne!(lit_pearl, higher_ior, "the dielectric specular settings should affect preset materials");
        request.uniforms[finish + 2] = 1.0;
        let coated = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert_ne!(higher_ior, coated, "the coat should change the material response");
        request.uniforms[finish..finish + 4].fill(0.0);
        request.uniforms[34] = 0.0;
        let unlit_pearl = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert_ne!(lit_pearl, unlit_pearl, "the migrated material should respond to the directional light");
        request.uniforms[finish + 4] = 1.0;
        for path_traced in [0.0, 1.0] {
            request.uniforms[crate::PATH_UNIFORM_OFFSET] = path_traced;
            let emissive = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
            assert!(emissive.pixels().any(|pixel| pixel[0] > 240 && pixel[1] < 10),
                "emission should remain visible with the directional light off");
        }
        request.uniforms[finish + 4] = 0.0;
        request.uniforms[crate::PATH_UNIFORM_OFFSET] = 0.0;
        request.uniforms[34] = pearl_uniforms[34];
        request.uniforms[9] = 1.0;
        let mut parameters = crate::MandelboxParameters::default();
        request.uniforms[56..60].copy_from_slice(&parameters.uniforms());
        let mandelbox = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        parameters.scale = -1.7;
        request.uniforms[56..60].copy_from_slice(&parameters.uniforms());
        let mutated = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert_ne!(mandelbox, mutated, "Mandelbox scale should change the rendered image");
        request.uniforms[9] = 0.0;
        request.uniforms[2] = 0.0;
        let inside = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        request.uniforms[60..63].copy_from_slice(&[0.4, 0.6, 0.25]);
        let mutated_inside = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert_ne!(inside, mutated_inside, "Mandelbulb mutations should change its interior render");
        request.uniforms[2] = 3.2;
        request.uniforms[9] = crate::Fractal::Menger.value();
        let mut parameters = crate::MengerParameters::default();
        request.uniforms[64..80].copy_from_slice(&parameters.uniforms());
        let menger = render_pixels(&device, &queue, &pipelines, &request, &cancel, 128, |_| {}).unwrap();
        let previous_uniforms = request.uniforms;
        request.uniforms[12] = 1.0; // Original matcap, enabled.
        let corner_view = crate::App::default().camera_uniforms([130.0; 2], None, [0.0; 4], true);
        request.uniforms[..6].copy_from_slice(&corner_view[..6]);
        request.denoise = Some(denoise::Backend::Cpu);
        let Captured::Hdr(matcap) = capture_pixels(&device, &queue, &pipelines, &request, &cancel, 128, |_| {}).unwrap()
            else { panic!("Expected a matcap albedo pass"); };
        let [albedo, _] = matcap.guides();
        let (min, max) = albedo.iter().filter(|rgb| rgb[2] > 0.05).map(|rgb| rgb[0] / rgb[2])
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(min, max), ratio| (min.min(ratio), max.max(ratio)));
        assert!(max - min > 0.10, "matcap hue should vary across faces: {min}–{max}");
        request.denoise = None;
        request.uniforms[crate::PATH_UNIFORM_OFFSET] = 1.0;
        request.uniforms[34] = 1.0;
        let lit_matcap = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        request.uniforms[34] = 0.0;
        let unlit_matcap = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert_ne!(lit_matcap, unlit_matcap, "the path tracer should light the matcap material");
        request.uniforms = previous_uniforms;
        request.uniforms[24..28].copy_from_slice(&[0.5, 0.5, 0.5, 1.0]);
        request.uniforms[28..36].copy_from_slice(&[1.0, 1.0, 1.0, 0.0, 0.6, 0.8, 1.0, 0.0]);
        request.uniforms[80..83].fill(0.02);
        let diffuse_without_ao = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        request.uniforms[19] = 1.0; // Directional shadows
        let shadowed = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert_ne!(diffuse_without_ao, shadowed, "geometry should block the directional light with AO off");
        assert!(shadowed.pixels().zip(diffuse_without_ao.pixels()).all(|(shadow, lit)| shadow[0] <= lit[0]));
        assert!(shadowed.pixels().zip(diffuse_without_ao.pixels()).any(|(shadow, lit)| shadow[0] == lit[0] && lit[0] > 100));
        let lighting = crate::LIGHTING_UNIFORM_OFFSET;
        request.uniforms[lighting + 3] = 1.0 - 12.0_f32.to_radians().cos();
        let soft_shadows = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        let tiled_soft_shadows = render_pixels(&device, &queue, &pipelines, &request, &cancel, 128, |_| {}).unwrap();
        assert!(soft_shadows.pixels().zip(shadowed.pixels()).any(|(soft, hard)| soft[0] > hard[0].saturating_add(10)));
        let soft_tile_difference = soft_shadows.as_raw().iter().zip(tiled_soft_shadows.as_raw())
            .map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(soft_tile_difference <= 2, "soft shadow tile mismatch: {soft_tile_difference}");
        request.uniforms[lighting + 3] = 0.0;
        request.uniforms[19] = 0.0;
        request.uniforms[13..16].copy_from_slice(&[1.0, 1.0, 0.75]);
        let ray_traced_ao = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        let tiled_ao = render_pixels(&device, &queue, &pipelines, &request, &cancel, 128, |_| {}).unwrap();
        assert_ne!(diffuse_without_ao, ray_traced_ao, "ray-traced AO must shade the fractal");
        assert!(ray_traced_ao.pixels().all(|p| p[0] == p[1] && p[1] == p[2]), "white light on diffuse gray must stay neutral");
        let max_ao_difference = tiled_ao.as_raw().iter().zip(ray_traced_ao.as_raw())
            .map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(max_ao_difference <= 2, "ray-traced AO tile mismatch: {max_ao_difference}");
        request.uniforms[13..16].fill(0.0);
        request.uniforms[34] = 0.0; // Directional light off
        let unlit = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        request.uniforms[lighting..lighting + 3].copy_from_slice(&[0.35, 0.16, 0.06]);
        let environment = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert!(environment.pixels().zip(unlit.pixels()).any(|(lit, dark)| lit[0] > lit[1] && lit[1] > lit[2] && lit[0] > dark[0]));
        assert_eq!(environment.get_pixel(0, 0), unlit.get_pixel(0, 0));
        request.uniforms[13..16].copy_from_slice(&[1.0, 1.0, 0.75]);
        let occluded_environment = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert!(occluded_environment.pixels().zip(environment.pixels()).any(|(occluded, lit)| occluded[0] < lit[0]));

        let path = crate::PATH_UNIFORM_OFFSET;
        request.uniforms[23] = 1.0; // Refined march and multiple bounces
        request.uniforms[path..path + 5].copy_from_slice(&[1.0, 0.0, 0.0, 1.0, 0.0]);
        let one_bounce = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert_ne!(unlit, one_bounce, "the path tracer must receive light when a ray escapes to the environment");
        request.uniforms[13..16].fill(0.0);
        assert_eq!(one_bounce, render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap(),
            "the legacy AO controls must not affect paths");
        request.uniforms[path + 3] = 3.0;
        let bounced = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert!(bounced.pixels().zip(one_bounce.pixels()).any(|(multi, one)| multi[0] > one[0].saturating_add(5)),
            "additional bounces should carry light to some surfaces");
        let tiled_paths = render_pixels(&device, &queue, &pipelines, &request, &cancel, 128, |_| {}).unwrap();
        let tile_difference = tiled_paths.as_raw().iter().zip(bounced.as_raw()).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(tile_difference <= 2, "path-traced tile mismatch: {tile_difference}");

        request.uniforms[path + 1] = 3.0; // Copper environment
        let copper = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert_ne!(copper, bounced, "studio presets should change the environment radiance");
        request.uniforms[path + 1] = crate::HDRI_ENVIRONMENT as f32;
        request.uniforms[lighting..lighting + 3].fill(0.5);
        let hdri_path = std::env::temp_dir().join(format!("mengervibes-test-{}.hdr", std::process::id()));
        image::codecs::hdr::HdrEncoder::new(std::fs::File::create(&hdri_path).unwrap())
            .encode(&[image::Rgb([0.125, 2.0, 0.25]); 8], 4, 2).unwrap();
        let panorama = crate::hdri::Panorama::load(&hdri_path);
        std::fs::remove_file(hdri_path).unwrap();
        request.environment = Some(panorama.unwrap().texture);
        let hdri = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert!(hdri.pixels().any(|pixel| pixel[1] > pixel[0].saturating_add(50) && pixel[1] > pixel[2].saturating_add(50)),
            "HDRI radiance must light the surface");
        request.uniforms[path] = 0.0; // Ambient + AO
        let ambient_hdri = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert!(ambient_hdri.pixels().zip(unlit.pixels()).any(|(lit, dark)|
            lit[1] > dark[1].saturating_add(30) && lit[1] > lit[0].saturating_add(30)));
        assert_eq!(ambient_hdri.get_pixel(0, 0), unlit.get_pixel(0, 0));
        request.uniforms[13..16].copy_from_slice(&[1.0, 1.0, 0.75]);
        let occluded_hdri = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert!(ambient_hdri.pixels().zip(occluded_hdri.pixels()).any(|(unoccluded, occluded)|
            unoccluded[1] > occluded[1].saturating_add(5)));
        let stripes = (0..32).flat_map(|i| if i % 8 < 4 { [1.0, 0.02, 0.02] } else { [0.02, 0.02, 1.0] }).collect::<Vec<_>>();
        request.environment = Some(crate::hdri::from_rgb(8, 4, &stripes));
        let rotated = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        request.uniforms[path + 2] = std::f32::consts::PI;
        let opposite = render_pixels(&device, &queue, &pipelines, &request, &cancel, 256, |_| {}).unwrap();
        assert!(rotated.pixels().zip(opposite.pixels()).any(|(first, second)| first[0].abs_diff(second[0]) > 10));
        request.environment = None;
        request.uniforms = previous_uniforms;
        parameters.depth = 14;
        parameters.rotation = [18.0, -27.0, 138.0];
        parameters.tunnel_width = 1.2;
        request.uniforms[64..80].copy_from_slice(&parameters.uniforms());
        let mutated = render_pixels(&device, &queue, &pipelines, &request, &cancel, 128, |_| {}).unwrap();
        use crate::Fractal::{AmazingSurface, Kifs, Mandelbox, Mandelbulb, Menger, PseudoKleinian, Sierpinski};
        let mut folded = crate::App::default();
        folded.lighting.shadows = false;
        let render_formula = |app: &crate::App| {
            let request = Request {
                width: 64,
                height: 64,
                samples: 1,
                noise: noise_sampling::Settings::new(0.01),
                time_limit: Duration::ZERO,
                denoise: None,
                uniforms: app.camera_uniforms([64.0, 64.0], None, [0.0; 4], true),
                environment: None,
            };
            render_pixels(&device, &queue, &pipelines, &request, &cancel, 64, |_| {}).unwrap()
        };
        folded.fractal = Sierpinski;
        folded.sierpinski.depth = 0;
        let solid = render_formula(&folded);
        folded.sierpinski.depth = 5;
        let subdivided = render_formula(&folded);
        let background = solid.get_pixel(0, 0);
        assert!(subdivided.pixels().any(|pixel| pixel != background), "Sierpinski should contain visible geometry");
        assert!(solid.pixels().zip(subdivided.pixels()).any(|(before, after)| before != background && after == background),
            "subdivision should open holes in the solid tetrahedron");
        for (base, secondary) in [
            (Kifs, AmazingSurface), (AmazingSurface, Kifs), (Mandelbulb, Kifs),
            (Mandelbox, AmazingSurface), (Menger, Kifs), (Mandelbox, Menger),
            (PseudoKleinian, AmazingSurface), (AmazingSurface, PseudoKleinian),
            (Menger, Sierpinski),
        ] {
            folded.fractal = base;
            folded.base_weight = 1.0;
            folded.mutation.formula = Some(secondary);
            folded.mutation.weight = 0.0;
            let base_image = render_formula(&folded);
            let colors: std::collections::HashSet<_> = base_image.pixels().map(|pixel| pixel.0).collect();
            assert!(colors.len() > 8, "{} should contain visible geometry", base.name());
            folded.mutation.weight = 0.5;
            let blended_image = render_formula(&folded);
            assert_ne!(base_image, blended_image, "{} should blend with {}", base.name(), secondary.name());
            folded.base_weight = 0.0;
            folded.mutation.weight = 1.0;
            let full_weight = render_formula(&folded);
            folded.fractal = secondary;
            folded.mutation.formula = None;
            assert_eq!(full_weight, render_formula(&folded), "full weight should render {}", secondary.name());
        }
        folded.fractal = Mandelbox;
        folded.base_weight = 1.0;
        folded.mutation.formula = Some(Mandelbulb);
        folded.mutation.weight = 0.6;
        let blend = render_formula(&folded);
        folded.mutation.bulb_power = 5.0;
        assert_ne!(blend, render_formula(&folded), "the mutation should use its own formula parameters");

        folded.fractal = Kifs;
        folded.mutation.formula = None;
        let base = render_formula(&folded);
        folded.mutation.formula = Some(AmazingSurface);
        folded.mutation.weight = 1.0;
        folded.extra_mutations.push(crate::MutationStage {
            formula: Some(PseudoKleinian), weight: 1.0, ..Default::default()
        });
        let equal_weights = render_formula(&folded);
        std::mem::swap(&mut folded.mutation, &mut folded.extra_mutations[0]);
        assert_eq!(equal_weights, render_formula(&folded), "relative weights ignore mutation order");
        folded.extra_mutations[0].weight = 0.0;
        assert_ne!(equal_weights, render_formula(&folded), "a weight of 1 must not hide another active formula");
        folded.base_weight = 0.0;
        let without_base = render_formula(&folded);
        folded.mutation.weight = 0.0;
        assert_eq!(base, render_formula(&folded), "all weights at zero should show the base");
        folded.fractal = PseudoKleinian;
        assert_eq!(without_base, render_formula(&folded));

        assert_ne!(menger, mutated, "rotating or widening Menger tunnels should change the render");
        request.uniforms[80..83].copy_from_slice(&[1.0, 0.0, 0.0]);
        let red_background = render_pixels(&device, &queue, &pipelines, &request, &cancel, 128, |_| {}).unwrap();
        assert_eq!(red_background.get_pixel(0, 0).0, [255, 0, 0, 255]);
        let mut encoded = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(tiled).write_to(&mut encoded, image::ImageFormat::Png).unwrap();
        let decoded = image::load_from_memory(&encoded.into_inner()).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (130, 130));
        cancel.store(true, Ordering::Relaxed);
        assert!(matches!(render_pixels(&device, &queue, &pipelines, &request, &cancel, 128, |_| {}), Err(ref e) if e == "Render cancelled"));
    }
}
