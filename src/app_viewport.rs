// SPDX-License-Identifier: GPL-3.0-only

use super::*;

impl App {
    pub(crate) fn ray_traced_ao_preview(&self) -> bool {
        !self.lighting.path_traced && self.ao && self.ao_strength > 0.0 && !self.diagnostic && !self.section_active()
    }

    pub(crate) fn path_traced_preview(&self) -> bool {
        self.lighting.path_traced && !self.diagnostic && !self.section_active()
    }

    pub(crate) fn has_directional_shadows(&self) -> bool {
        self.lighting.enabled && self.lighting.shadows && self.lighting.intensity > 0.0
    }

    pub(crate) fn viewport_scene(&self, size: winit::dpi::PhysicalSize<u32>, projection: [f32; 4]) -> Vec<f32> {
        let mut scene = vec![self.camera.position[0], self.camera.position[1], self.camera.position[2], self.camera.yaw, self.camera.pitch, self.camera.roll, self.slice.is_some() as u8 as f32, self.slice.unwrap_or(0.0), self.power, self.fractal.value(), self.diagnostic as u8 as f32, self.material as f32, self.ao as u8 as f32, self.ao_strength, self.ao_radius, self.exposure, self.normal_smoothing, self.quality, self.distant_filter, self.lighting.color[0], self.lighting.color[1], self.lighting.color[2], self.lighting.roughness, self.lighting.metallic, self.lighting.light_color[0], self.lighting.light_color[1], self.lighting.light_color[2], self.lighting.azimuth, self.lighting.elevation, self.lighting.intensity, size.width as f32, size.height as f32];
        scene.extend(self.lighting.environment_color);
        scene.extend([self.lighting.environment_strength, self.lighting.angular_radius, self.lighting.environment_saturation]);
        scene.extend(self.lighting.path_preset());
        scene.extend([
            flag(self.scene_frame.view_camera), self.scene_frame.grade.code(),
            self.scene_frame.background_studio as f32, self.scene_frame.background_rotation,
            self.scene_frame.background_gain,
            flag(self.scene_frame.background_display_color),
        ]);
        scene.extend(self.scene_frame.grade.uniforms());
        if let Some(film) = &self.scene_frame.film {
            scene.extend(film.crop);
        }
        if self.scene_frame.view_camera && let Some(shot) = &self.scene_frame.camera {
            scene.extend(shot.camera.position);
            scene.extend([shot.camera.yaw, shot.camera.pitch, shot.camera.view_roll(), shot.ortho_scale.unwrap_or(0.0)]);
        }
        scene.extend([flag(self.lighting.enabled), flag(self.lighting.shadows)]);
        scene.extend(self.effects.preset());
        scene.extend(self.effects.bokeh());
        scene.extend(self.material_settings);
        scene.extend(self.material_finish.values());
        scene.extend(self.custom_finish.values());
        scene.extend(self.matcap.values());
        scene.push(self.camera.look_roll);
        scene.extend(self.mandelbox_parameters.values());
        scene.extend(self.mandelbulb_parameters.values());
        scene.extend(self.menger_parameters.values());
        scene.extend(self.background_color);
        scene.extend(self.mutation.values());
        scene.extend(self.fold_parameters.values());
        scene.extend(self.mutation.fold_parameters.values());
        scene.extend([self.sierpinski.depth as f32, self.mutation.sierpinski.depth as f32]);
        scene.extend(self.orbit_depths.values());
        scene.extend(self.mutation.orbit_depths.values());
        scene.extend(self.four_branch.values());
        scene.extend(self.mutation.four_branch.values());
        for stage in &self.extra_mutations {
            scene.extend(stage.stacked_preset_values());
            scene.push(stage.sierpinski.depth as f32);
            scene.extend(stage.orbit_depths.values());
            scene.extend(stage.four_branch.values());
        }
        scene.push(self.base_weight);
        scene.extend(projection);
        scene.push(flag(self.adaptive_viewport.enabled));
        scene.push(self.pixel_sampling.uniform());
        scene.push(self.adaptive_viewport.budget_ms as f32);
        scene.extend([self.moving_samples as f32, self.moving_bounces as f32]);
        scene
    }

    pub(crate) fn still_sample_target(&self) -> u32 {
        if self.diagnostic { 1 }
        else { self.still_samples }
    }

    pub(crate) fn uses_cpu_viewport(&self) -> bool {
        self.output.device == cpu_render::Device::Cpu
            || (self.output.device == cpu_render::Device::Auto
                && self.scene_frame.precision == graph_workspace::scene::Precision::Fp64)
    }

    pub(crate) fn cpu_viewport_rect(&self, viewport: egui::Rect, frame: egui::Rect) -> egui::Rect {
        if self.scene_frame.camera.as_ref().is_some_and(|camera| camera.render_region) {
            frame
        } else {
            viewport
        }
    }

    pub(crate) fn update_cpu_viewport(&mut self, window: Arc<Window>, moving: bool, coasting: bool, pixels_per_point: f32) {
        let Some((viewport, frame)) = self.graph_workspace.viewport.zip(self.frame) else {
            self.cpu_viewport.clear();
            return;
        };
        let Some(project) = self.graph_workspace.snapshot().filter(|project| project.render_tree().is_some()) else {
            self.cpu_viewport.clear();
            return;
        };
        let rect = self.cpu_viewport_rect(viewport, frame);
        let size = [rect.width(), rect.height()].map(|side| (side * pixels_per_point).round().max(1.0));
        let mut uniforms = self.camera_uniforms(size, (!moving).then_some(0), [0.0; 4], false);
        uniforms[9] = graph_render::GRAPH_ID;
        uniforms[10] = (frame.height() * pixels_per_point).max(1.0);
        uniforms[GRAPH_PARAMETER_OFFSET..].fill(0.0);
        use mengervibes::render_engine::{ViewportMode, ViewportRequest};
        self.cpu_viewport.update(ViewportRequest {
            project,
            image: mengervibes::render_engine::Request {
                width: size[0] as u32,
                height: size[1] as u32,
                samples: if moving { 1 } else { self.still_sample_target() },
                time_limit: Duration::ZERO,
                uniforms,
                environment: self.environment_texture().as_ref().map(hdri::Environment::cpu),
            },
            projection: camera_effects::viewport_projection(rect, frame),
            mode: if moving { ViewportMode::Navigation } else { ViewportMode::Refine },
        }, self.output.cpu_threads, coasting, move || window.request_redraw());
    }

    pub(crate) fn still_request(&self, [width, height]: [u32; 2], samples: u32) -> gpu_render::still::Request {
        let transparent = self.scene_frame.film.as_ref().is_some_and(|film| film.transparent);
        gpu_render::still::Request {
            width, height, samples,
            time_limit: Duration::from_secs_f32(self.output.time_limit.max(0.0).min(86400.0)),
            denoise: if transparent { None } else { self.output.denoise },
            uniforms: self.camera_uniforms([width as f32, height as f32], None, [0.0; 4], true),
            environment: self.environment_texture(),
        }
    }

    pub(crate) fn begin_export(&mut self, window: Arc<Window>) {
        let precision64 = self.scene_frame.precision == graph_workspace::scene::Precision::Fp64;
        if precision64 && self.output.device == cpu_render::Device::Gpu {
            self.output.status = "FP64 export requires CPU. Choose Auto or CPU in Render Settings.".into();
            return;
        }
        let export_cpu = self.uses_cpu_viewport();
        let Some(project) = self.graph_workspace.snapshot().filter(|project| project.render_tree().is_some()) else {
            self.output.status = "Choose a render tree.".into();
            return;
        };
        if !export_cpu
            && self.renderer.as_ref().and_then(|renderer| renderer.viewport.graph.as_ref()).map(|graph| graph.recipe.tree) != project.render_tree()
        {
            self.output.status = "The render tree is still preparing.".into();
            return;
        }
        let size = [self.output.width, self.output.height].map(|side| side.clamp(64, 8192));
        let request = self.still_request(size, self.output.samples);
        let (sender, receiver) = std::sync::mpsc::channel();
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut compiling = false;
        let view = Arc::new(mengervibes::render_engine::PreviewView::default());
        if export_cpu {
            export::spawn_cpu(project, request.shared(), self.output.png_name.clone(), self.output.cpu_threads, request.denoise, cancel.clone(), sender, window.clone(), view.clone());
        } else {
            let Some(renderer) = &self.renderer else { return; };
            let Some(graph) = &renderer.viewport.graph else { return; };
            compiling = graph.export.get().is_none();
            export::spawn_gpu(project, graph.recipe.tree, renderer.viewport.device.clone(), renderer.viewport.queue.clone(), graph.export.clone(), graph.recipe.source.clone(), request, self.output.png_name.clone(), cancel.clone(), sender, window.clone());
        }
        // The viewport goes blank and stops refining: the PNG render has every core, and the
        // empty frame shows at once that it started. It restarts when the render ends.
        if export_cpu { self.cpu_viewport.clear(); }
        self.render_job = Some(RenderJob { receiver, cancel, compiling, preview: None, preview_buckets: Vec::new(), zoom: Default::default(), detail: None, view, requested: None });
        self.keys.clear();
        self.looking = false;
        self.camera.velocity = [0.0; 3];
        self.output.progress = 0.0;
        self.output.status = if compiling { "Compiling PNG shaders" } else { "Rendering PNG" }.into();
        window.request_redraw();
    }

    pub(crate) fn update_render_frame(&mut self, ctx: &egui::Context) {
        let Some(available) = self.graph_workspace.viewport else {
            self.frame = None;
            return;
        };
        let aspect = self.output.width as f32 / self.output.height as f32;
        let frame = camera_effects::render_frame(available, aspect);
        self.frame = Some(frame);
        let painter = ctx.layer_painter(egui::LayerId::background());
        let matte_visible = self.scene_frame.camera.as_ref().and_then(|camera| camera.passepartout)
            .unwrap_or(self.show_frame);
        let render_region = self.scene_frame.camera.as_ref().is_some_and(|camera| camera.render_region);
        if self.uses_cpu_viewport() {
            self.cpu_viewport.paint(&painter, self.cpu_viewport_rect(available, frame));
        }
        if matte_visible || render_region || self.picking_focus {
            let shade = egui::Color32::from_black_alpha(160);
            for (min, max) in [
                (available.min, egui::pos2(available.max.x, frame.min.y)),
                (egui::pos2(available.min.x, frame.max.y), available.max),
                (egui::pos2(available.min.x, frame.min.y), egui::pos2(frame.min.x, frame.max.y)),
                (egui::pos2(frame.max.x, frame.min.y), egui::pos2(available.max.x, frame.max.y)),
            ] {
                let matte = egui::Rect::from_min_max(min, max);
                if !render_region && matte.is_positive() { painter.rect_filled(matte, 0.0, shade); }
            }
            painter.with_clip_rect(available)
                .rect_stroke(frame, 0.0, egui::Stroke::new(1.0_f32, egui::Color32::from_gray(180)), egui::StrokeKind::Inside);
        }
        if self.section_active() { self.picking_focus = false; }
        if !self.section_active() {
            self.graph_workspace.capture_point(ctx, frame);
        }
        if self.picking_white_balance {
            if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
                self.picking_white_balance = false;
            } else if let Some(point) = ctx.input(|input| input.pointer.interact_pos()).filter(|point| frame.contains(*point)) {
                ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
                if ctx.input(|input| input.pointer.primary_clicked()) && self.pointer_in_graph_viewport() {
                    let screen = ctx.screen_rect();
                    self.white_balance_point = Some([(point.x - screen.left()) / screen.width(), (point.y - screen.top()) / screen.height()]);
                    self.picking_white_balance = false;
                }
            }
        }
        if self.picking_focus && (!ctx.is_pointer_over_area() || self.pointer_in_graph_viewport()) {
            if let Some(point) = ctx.input(|input| input.pointer.interact_pos()).filter(|p| frame.contains(*p)) {
                ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
                if ctx.input(|input| input.pointer.primary_clicked()) {
                    self.focus_point = Some([
                        2.0 * (point.x - frame.left()) / frame.width() - 1.0,
                        1.0 - 2.0 * (point.y - frame.top()) / frame.height(),
                    ]);
                    self.picking_focus = false;
                }
            }
        }
    }

    pub(crate) fn camera_uniforms(&self, size: [f32; 2], progress: Option<u32>, frame: [f32; 4], export: bool) -> [f32; CAMERA_UNIFORM_FLOATS] {
        let shot = self.scene_frame.camera.as_ref().filter(|_| export || self.scene_frame.view_camera);
        let c = shot.map_or(&self.camera, |shot| &shot.camera);
        let a = &self.lighting;
        let [r, g, b, roughness, metallic] = match self.material {
            STANDARD_MATERIAL => [a.color[0], a.color[1], a.color[2], a.roughness, a.metallic],
            MATCAP_MATERIAL => [0.0, 0.0, 0.0, self.matcap.roughness, self.matcap.metallic],
            _ => {
                let [r, g, b, ..] = self.material_settings;
                [r, g, b, 1.0, 0.0]
            }
        };
        let matcap_style = if self.material == MATCAP_MATERIAL { (self.matcap.style + 1) as f32 } else { 0.0 };
        let refined = export || progress.is_some();
        let quality = if refined { (self.quality * 1.25).min(4.0).max(self.quality) } else { self.quality };
        let base = [
            c.position[0], c.position[1], c.position[2], size[0] / size[1].max(1.0),
            c.yaw, c.pitch, flag(self.section_active()), self.slice.unwrap_or(0.0),
            self.power, self.fractal.value(), size[1], flag(self.diagnostic && !export),
            matcap_style, flag(self.ao), self.ao_strength, self.ao_radius,
            self.exposure, self.normal_smoothing, quality, flag(self.has_directional_shadows()),
            self.distant_filter, c.view_roll(), progress.unwrap_or(0) as f32, flag(refined),
            r, g, b, roughness,
            a.light_color[0], a.light_color[1], a.light_color[2], metallic,
            a.azimuth, a.elevation, if a.enabled { a.intensity } else { 0.0 }, 0.0,
            0.0, 0.0, 0.0, 0.0,
        ];
        let mut uniforms = [0.0; CAMERA_UNIFORM_FLOATS];
        uniforms[..40].copy_from_slice(&base);
        uniforms[40..51].copy_from_slice(&self.effects.uniforms(frame));
        uniforms[51] = if self.diagnostic && !export { 1.0 } else { self.contrast };
        uniforms[52] = self.matcap.rotation.to_radians();
        uniforms[56..60].copy_from_slice(&self.mandelbox_parameters.uniforms());
        uniforms[60..63].copy_from_slice(&self.mandelbulb_parameters.values());
        uniforms[64..80].copy_from_slice(&self.menger_parameters.uniforms());
        uniforms[80..83].copy_from_slice(&self.background_color);
        uniforms[84..96].copy_from_slice(&self.fold_parameters.uniforms());
        let mut base_coefficient = 1.0;
        let mut count = 0;
        let mut fields = uniforms[100..LIGHTING_UNIFORM_OFFSET].chunks_exact_mut(EXTRA_MUTATION_UNIFORMS);
        let active = std::iter::once(&self.mutation).chain(&self.extra_mutations)
            .filter_map(|stage| stage.selected(self.fractal).map(|formula| (stage, formula)))
            .filter(|(stage, _)| stage.weight > 0.0);
        let mut packed = [[0.0; EXTRA_MUTATION_UNIFORMS]; MAX_MUTATIONS];
        for ((stage, formula), field) in active.zip(&mut packed) {
            *field = stage.field_uniforms(formula, stage.weight);
            count += 1;
        }
        let active_fields = &mut packed[..count];
        // Keep floating-point accumulation stable when the same formulas change order.
        active_fields.sort_unstable_by(|a, b| {
            a[1].total_cmp(&b[1]).then_with(|| {
                a.iter().zip(b).map(|(left, right)| left.total_cmp(right))
                    .find(|order| !order.is_eq()).unwrap_or(std::cmp::Ordering::Equal)
            })
        });
        let total = f64::from(self.base_weight)
            + active_fields.iter().map(|field| f64::from(field[0])).sum::<f64>();
        if total > 0.0 {
            base_coefficient = (f64::from(self.base_weight) / total) as f32;
            for (field, output) in active_fields.iter_mut().zip(&mut fields) {
                field[0] = (f64::from(field[0]) / total) as f32;
                output.copy_from_slice(field);
            }
        }
        uniforms[96..98].copy_from_slice(&[base_coefficient, count as f32]);
        let environment = a.environment_color.map(|channel| channel * a.environment_strength);
        // Store the angular radius as the cone's span in cosine space.
        let half_angle_sine = (a.angular_radius.to_radians() * 0.5).sin();
        uniforms[LIGHTING_UNIFORM_OFFSET..PATH_UNIFORM_OFFSET].copy_from_slice(&[
            environment[0], environment[1], environment[2], 2.0 * half_angle_sine.powi(2),
        ]);
        let have_hdr = self.scene_frame.light_hdr.is_some() || (self.scene_frame.camera.is_none() && self.hdri.is_some());
        let environment_style = if a.environment == HDRI_ENVIRONMENT && !have_hdr { 0 } else { a.environment };
        uniforms[PATH_UNIFORM_OFFSET..PATH_UNIFORM_OFFSET + 6].copy_from_slice(&[
            flag(a.path_traced), environment_style as f32, a.environment_rotation.to_radians(),
            a.bounces as f32, flag(a.show_environment), 1.0 - a.environment_saturation.clamp(0.0, 1.0),
        ]);
        if self.material == DIFFUSE_GRAY_MATERIAL {
            // IOR 1 with zero specular, coat and emission gives a Lambertian surface.
            uniforms[SURFACE_UNIFORM_OFFSET..SIERPINSKI_UNIFORM_OFFSET].copy_from_slice(&[1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0]);
        } else {
            let finish = if self.material == MATCAP_MATERIAL { &self.matcap.finish } else { &self.custom_finish };
            let [r, g, b] = finish.emission_color.map(|channel| channel * finish.emission_strength);
            uniforms[SURFACE_UNIFORM_OFFSET..SIERPINSKI_UNIFORM_OFFSET].copy_from_slice(&[
                finish.ior, finish.specular, finish.coat, finish.coat_roughness, r, g, b, 0.0,
            ]);
        }
        uniforms[SIERPINSKI_UNIFORM_OFFSET] = self.sierpinski.depth as f32;
        uniforms[ORBIT_DEPTH_UNIFORM_OFFSET..FOUR_BRANCH_UNIFORM_OFFSET].copy_from_slice(&self.orbit_depths.offsets());
        uniforms[FOUR_BRANCH_UNIFORM_OFFSET..FOUR_BRANCH_UNIFORM_OFFSET + 5].copy_from_slice(&self.four_branch.uniforms());
        let [blades, rotation] = self.effects.bokeh();
        uniforms[BOKEH_UNIFORM_OFFSET..BOKEH_UNIFORM_OFFSET + 2].copy_from_slice(&[blades, rotation.to_radians()]);
        uniforms[PIXEL_SAMPLING_UNIFORM] = self.pixel_sampling.uniform();
        let film = self.scene_frame.film.as_ref();
        uniforms[SCENE_OPTIONS_UNIFORM..SCENE_OPTIONS_UNIFORM + 4].copy_from_slice(&[
            shot.and_then(|camera| camera.ortho_scale).map_or(0.0, |height| height.clamp(0.001, 100.0) * 0.5),
            flag(export && film.is_some_and(|film| film.transparent)),
            self.scene_frame.grade.code(),
            match self.scene_frame.precision {
                graph_workspace::scene::Precision::Fp32 => 1.0,
                _ => 0.0,
            },
        ]);
        uniforms[SCENE_COLOR_UNIFORM..GRAPH_PARAMETER_OFFSET].copy_from_slice(&self.scene_frame.grade.uniforms());
        if let Some(film) = film {
            uniforms[SCENE_CROP_UNIFORM..SCENE_CROP_UNIFORM + 4].copy_from_slice(&film.crop);
        }
        if self.scene_frame.camera.is_some() {
            uniforms[SCENE_BACKGROUND_UNIFORM..SCENE_BACKGROUND_UNIFORM + 4].copy_from_slice(&[
                self.scene_frame.background_studio as f32, self.scene_frame.background_rotation.to_radians(),
                self.scene_frame.background_gain, if self.scene_frame.background_display_color { 2.0 } else { 1.0 },
            ]);
        }
        if let Some(graph) = self.renderer.as_ref().and_then(|renderer| renderer.viewport.graph.as_ref()) {
            uniforms[9] = graph_render::GRAPH_ID;
            uniforms[6] = 0.0;
            // Graph shaders do not contain the legacy mutation stack.
            uniforms[96..98].copy_from_slice(&[1.0, 0.0]);
            uniforms[GRAPH_PARAMETER_OFFSET..].copy_from_slice(&graph.recipe.parameters);
        }
        uniforms
    }
}
