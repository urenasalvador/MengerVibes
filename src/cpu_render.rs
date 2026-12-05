// SPDX-License-Identifier: GPL-3.0-only

pub(super) use mengervibes::render_engine::cpu::{Device, available_threads, focus, sample_color};

#[cfg(windows)]
#[test]
#[ignore = "Renders an edited graph in the CPU viewport and saves the frames"]
fn benchmark_edited_cpu_viewport_frame() {
    use mengervibes::{math_graph::{Edit, NodeKind, Project, ProjectSession, menger_study}, render_engine::camera::*};
    use std::path::Path;

    let fallback = tempfile::tempdir().unwrap();
    let path = std::env::var_os("MENGERVIBES_BENCHMARK_FRAME_DIR").unwrap_or_else(|| fallback.path().into());
    {
        let [mut root, cube, mut level] = menger_study(9, 1.1, [15.0, -22.0, 3.0]);
        let node = level.nodes.iter_mut().find(|node| node.name == "Next cell divisor").unwrap();
        let NodeKind::Literal { value, .. } = &mut node.kind else { panic!("Expected divisor literal") };
        *value = serde_json::json!(4.0);
        let id = root.id;
        let mut session = ProjectSession::new(Project::new("Edited viewport benchmark"));
        session.transact(0, [root.clone(), cube, level].into_iter().map(Edit::PutTree)
            .chain([Edit::SelectRenderTree(Some(id))])).unwrap();
        let mut app = crate::App::default();
        app.camera.position = [1.6, 1.11, 3.2];
        app.camera.yaw = -0.42;
        app.camera.pitch = -0.23;
        let mut request = app.still_request([320, 128], 2).shared();
        request.uniforms[SCENE_OPTIONS_UNIFORM + 3] = 0.0;
        request.uniforms[PATH_UNIFORM_OFFSET] = 0.0;
        let cpu = CpuDirect { reuse_navigation_frame: true, ..Default::default() };
        for changed in [false, true] {
            if changed {
                root.parameters.iter_mut().find(|p| p.name == "Tunnel width").unwrap().default = serde_json::json!(1.35);
                session.transact(1, [Edit::PutTree(root.clone())]).unwrap();
            }
            let view = ViewportRequest { project: session.snapshot(), image: request.clone(), projection: [0.0, 0.0, 1.0, 0.0], mode: ViewportMode::Refine };
            let mut last = Instant::now();
            cpu.render_viewport(&view, &AtomicBool::new(false), &mut |event| {
                if let ViewportEvent::Frame(frame) = event {
                    println!("changed={changed}, sample {}: {:.3} ms", frame.completed_samples, last.elapsed().as_secs_f64() * 1000.0);
                    last = Instant::now();
                    assert_eq!(frame.image.dimensions(), (320, 128));
                    frame.image.save(Path::new(&path).join(format!("{changed}-{}.png", frame.completed_samples))).unwrap();
                    last = Instant::now();
                }
            }).unwrap();
        }
    }
}

#[test]
fn cpu_path_tracing_adds_light_at_a_second_surface() {
    use mengervibes::{math_graph::{Edit, Project, ProjectSession}, render_engine::camera::*};
    let tree = crate::graph_workspace::demo_tree();
    let id = tree.id;
    let mut project = ProjectSession::new(Project::new("Interior bounce"));
    project.transact(0, [Edit::PutTree(tree), Edit::SelectRenderTree(Some(id))]).unwrap();
    let mut app = crate::App::default();
    app.camera.position = [0.0; 3];
    let mut request = app.still_request([16, 16], 1).shared();
    request.uniforms[PATH_UNIFORM_OFFSET] = 1.0;
    request.uniforms[23] = 1.0;
    request.uniforms[19] = 0.0;
    request.uniforms[34] = 1.0;
    request.uniforms[12] = 0.0;
    request.uniforms[24..27].fill(0.5);
    request.uniforms[PATH_UNIFORM_OFFSET + 3] = 1.0;
    let cancel = AtomicBool::new(false);
    let first = render(project.project(), id, &request, Some(1), &cancel, |_| {}).unwrap();
    request.uniforms[PATH_UNIFORM_OFFSET + 3] = 2.0;
    let second = render(project.project(), id, &request, Some(1), &cancel, |_| {}).unwrap();
    assert!(first.pixels().zip(second.pixels()).any(|(a, b)| b[0] > a[0]));
    assert_eq!(second, render(project.project(), id, &request, None, &cancel, |_| {}).unwrap());
}

#[test]
fn cpu_ambient_occlusion_darkens_occluded_surfaces() {
    use mengervibes::{math_graph::{Edit, Project, ProjectSession, menger_study}, render_engine::camera::*};
    // The AO rays need geometry within the radius, so the scene needs crevices. A smooth sphere
    // reads as unoccluded; a Menger sponge does not.
    let [root, cube, level] = menger_study(9, 1.1, [15.0, -22.0, 3.0]);
    let id = root.id;
    let mut project = ProjectSession::new(Project::new("CPU ambient occlusion"));
    project.transact(0, [root, cube, level].into_iter().map(Edit::PutTree)
        .chain([Edit::SelectRenderTree(Some(id))])).unwrap();
    let mut app = crate::App::default();
    app.camera.position = [1.6, 1.11, 3.2];
    app.camera.yaw = -0.42;
    app.camera.pitch = -0.23;
    let mut request = app.still_request([37, 21], 4).shared();
    request.uniforms[PATH_UNIFORM_OFFSET] = 0.0;
    request.uniforms[34] = 0.0;
    request.uniforms[LIGHTING_UNIFORM_OFFSET..LIGHTING_UNIFORM_OFFSET + 3].fill(0.5);
    request.uniforms[13..16].copy_from_slice(&[0.0, 4.0, 2.0]);
    let cancel = AtomicBool::new(false);
    let without = render(project.project(), id, &request, Some(1), &cancel, |_| {}).unwrap();
    request.uniforms[13] = 1.0;
    let with = render(project.project(), id, &request, None, &cancel, |_| {}).unwrap();
    assert!(without.pixels().zip(with.pixels()).any(|(a, b)| b[0] < a[0]));
    assert_eq!(with, render(project.project(), id, &request, Some(1), &cancel, |_| {}).unwrap());
}

#[test]
fn cpu_refinement_carries_denoising_guides_only_when_asked() {
    use mengervibes::math_graph::{Edit, Project, ProjectSession, menger_study};

    // The framing of the ambient occlusion test, which is known to hit the surface.
    let [root, cube, level] = menger_study(9, 1.1, [15.0, -22.0, 3.0]);
    let id = root.id;
    let mut project = ProjectSession::new(Project::new("CPU guides"));
    project.transact(0, [root, cube, level].into_iter().map(Edit::PutTree)
        .chain([Edit::SelectRenderTree(Some(id))])).unwrap();
    let mut app = crate::App::default();
    app.camera.position = [1.6, 1.11, 3.2];
    app.camera.yaw = -0.42;
    app.camera.pitch = -0.23;
    let request = Request {
        width: 32, height: 24, samples: 2, time_limit: Duration::ZERO,
        uniforms: app.camera_uniforms([32.0, 24.0], Some(0), [0.0; 4], false),
        environment: None,
    };
    let viewport = ViewportRequest {
        project: project.snapshot(), image: request, projection: [0.0, 0.0, 1.0, 0.0], mode: ViewportMode::Refine,
    };
    for guides in [false, true] {
        let mut last = None;
        CpuDirect { threads: Some(1), guides, ..Default::default() }
            .render_viewport(&viewport, &AtomicBool::new(false), &mut |event| {
                if let ViewportEvent::Frame(frame) = event && frame.latest_bucket.is_none() && frame.completed_samples > 0 {
                    last = Some(frame);
                }
            }).unwrap();
        let hdr = last.expect("a refinement frame").hdr;
        if !guides {
            assert!(hdr.is_none());
            continue;
        }
        let hdr = hdr.expect("guides were requested");
        let pixels = 32 * 24;
        assert_eq!((hdr.width, hdr.height), (32, 24));
        assert!([&hdr.color, &hdr.albedo, &hdr.normal].iter().all(|plane| plane.len() == pixels));
        let hits = hdr.normal.iter().filter(|rgb| rgb.iter().any(|channel| *channel != 0.0)).count();
        assert!(hits > 0, "no pixel hit the surface ({hits} of {pixels}): check the test framing");
        let coloured = hdr.albedo.iter().filter(|rgb| rgb.iter().any(|channel| *channel > 0.0)).count();
        assert!(coloured > 0, "{hits} pixels hit the surface but none has albedo");
        assert!(hdr.normal.iter().any(|rgb| rgb.iter().any(|channel| *channel < -0.01)), "no normal points away from +axes");
        assert_eq!(hdr.encode(&hdr.color).dimensions(), (32, 24));
    }
}

#[test]
fn viewport_publishes_navigation_and_still_frames_on_cpu() {
    use mengervibes::math_graph::{Edit, Project, ProjectSession};

    let mut project = ProjectSession::new(Project::new("CPU viewport"));
    let tree = crate::graph_workspace::demo_tree();
    let id = tree.id;
    project.transact(0, [Edit::PutTree(tree), Edit::SelectRenderTree(Some(id))]).unwrap();
    let mut app = crate::App::default();
    app.camera.position = [0.0, 0.0, 3.2];
    app.camera.yaw = 0.0;
    app.camera.pitch = 0.0;
    let request = Request {
        width: 32,
        height: 24,
        samples: 2,
        time_limit: Duration::ZERO,
        uniforms: app.camera_uniforms([32.0, 24.0], Some(0), [0.0; 4], false),
        environment: None,
    };
    let mut sizes = Vec::new();
    let mut progress = Vec::new();
    let project = project.snapshot();
    for mode in [ViewportMode::Navigation, ViewportMode::Refine] {
        let viewport = ViewportRequest { project: project.clone(), image: request.clone(), projection: [0.0, 0.0, 1.0, 0.0], mode };
        CpuDirect { threads: Some(1), ..Default::default() }.render_viewport(&viewport, &AtomicBool::new(false), &mut |event| match event {
            ViewportEvent::Frame(frame) => {
                if frame.latest_bucket.is_some() {
                    return;
                }
                assert!(frame.image.pixels().any(|pixel| pixel != frame.image.get_pixel(0, 0)));
                sizes.push((frame.completed_samples, frame.image.dimensions()));
            }
            ViewportEvent::Progress(value) => progress.push((value.mode, value.fraction)),
        }).unwrap();
    }
    assert_eq!(sizes, [(0, (8, 6)), (0, (8, 6)), (1, (32, 24)), (2, (32, 24))]);
    assert!(progress.contains(&(ViewportMode::Navigation, 1.0)));
    assert!(progress.contains(&(ViewportMode::Refine, 0.0)));
    assert!(progress.contains(&(ViewportMode::Refine, 1.0)));
}

#[test]
#[ignore = "Measures CPU distance sampling and a full frame"]
fn benchmark_cpu_render() {
    for (preset, load_hdr) in [(false, false), (true, false), (true, true)] {
        let mut app = crate::App::default();
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| app.ui(ctx));
        if preset {
            app.load_benchmark_preset("presets/slot_1.mvpreset");
            if !load_hdr {
                app.set_hdri(None);
            }
            let _ = ctx.run(egui::RawInput::default(), |ctx| app.ui(ctx));
        }
        let project = app.graph_workspace.snapshot().unwrap();
        let tree = project.render_tree().unwrap();
        let program = mengervibes::math_graph::lower(project.trees(), tree, Precision::Fp64).unwrap();
        assert_eq!(program.uses_builtin(mengervibes::math_graph::Builtin::Mutation), preset);
        let still = app.still_request([96, 54], 1);
        let request = still.shared();
        assert_eq!(still.environment.is_some(), load_hdr);
        assert!(still.environment.as_ref().is_none_or(|environment| !environment.has_gpu_textures()));
        let start = Instant::now();
        let image = render(&project, tree, &request, None, &AtomicBool::new(false), |_| {}).unwrap();
        assert!(still.environment.as_ref().is_none_or(|environment| !environment.has_gpu_textures()));
        let checksum = image.as_raw().iter().fold(0u64, |hash, value| hash.wrapping_mul(31).wrapping_add(u64::from(*value)));
        let colors = image.pixels().map(|pixel| pixel.0).collect::<std::collections::BTreeSet<_>>().len();
        println!("CPU preset {preset}, HDRI {load_hdr}: {:.3}s, {colors} colors, checksum {checksum:016x}", start.elapsed().as_secs_f64());
        assert!(image.pixels().any(|pixel| pixel.0[..3] != [255; 3]), "The image is entirely clipped to white");
        if load_hdr || !preset {
            assert!(colors > 1, "The fractal must be visible");
        }
        if load_hdr {
            let mut viewport = request;
            [viewport.width, viewport.height] = [1280, 512];
            viewport.uniforms = app.camera_uniforms([1280.0, 512.0], Some(0), [0.0; 4], false);
            let start = Instant::now();
            let view = ViewportRequest { project, image: viewport, projection: [0.0, 0.0, 1.0, 0.0], mode: ViewportMode::Refine };
            CpuDirect::default().render_viewport(&view, &AtomicBool::new(false), &mut |event| {
                if let ViewportEvent::Frame(frame) = event {
                    println!("CPU viewport {} × {}, pass {}: {:.3}s", frame.image.width(), frame.image.height(), frame.completed_samples, start.elapsed().as_secs_f64());
                }
            }).unwrap();
        }
    }
}

