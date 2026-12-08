// SPDX-License-Identifier: GPL-3.0-only

// One method per window event handled after the preprocessing of `window_event` in main.rs.

use super::*;

impl App {
    pub(crate) fn on_close_requested(&mut self, event_loop: &ActiveEventLoop) {
        if self.confirm_close() {
            if let Some(job) = &self.render_job {
                job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            event_loop.exit();
        } else if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    pub(crate) fn on_resized(&mut self, size: winit::dpi::PhysicalSize<u32>) {
        if let Some(renderer) = &mut self.renderer {
            renderer.resize(size.width, size.height);
            self.last_scene.clear();
        }
        if let Some(window) = &self.window { window.request_redraw(); }
    }

    pub(crate) fn on_keyboard_input(&mut self, event: winit::event::KeyEvent) {
        if let PhysicalKey::Code(key) = event.physical_key {
            if event.state == ElementState::Pressed {
                self.keys.insert(key);
                if key == KeyCode::KeyR && !event.repeat { self.reset_framing(); }
                if key == KeyCode::KeyG && !event.repeat { self.diagnostic = !self.diagnostic; println!("Flat diagnostic: {}", if self.diagnostic { "ON" } else { "OFF" }); }
                if key == KeyCode::KeyX { self.exposure = (self.exposure + 0.25).min(5.0); }
                if key == KeyCode::KeyZ { self.exposure = (self.exposure - 0.25).max(-5.0); }
                if key == KeyCode::KeyN { self.normal_smoothing = (self.normal_smoothing * 1.25).clamp(SMOOTHNESS_KEY_FLOOR, *SMOOTHNESS.end()); }
                if key == KeyCode::KeyB {
                    self.normal_smoothing = if self.normal_smoothing <= SMOOTHNESS_KEY_FLOOR { 0.0 }
                        else { (self.normal_smoothing / 1.25).max(SMOOTHNESS_KEY_FLOOR) };
                }
                if key == KeyCode::KeyO && !event.repeat { self.ao = !self.ao; println!("Ambient occlusion: {}", if self.ao { "ON" } else { "OFF" }); }
                if key == KeyCode::KeyI { self.ao_strength = (self.ao_strength + 0.1).min(*AO_STRENGTH_RANGE.end()); self.ao = true; }
                if key == KeyCode::KeyK { self.ao_strength = (self.ao_strength - 0.1).max(*AO_STRENGTH_RANGE.start()); self.ao = true; }
                if key == KeyCode::KeyU { self.ao_radius = (self.ao_radius * 1.25).min(*AO_RADIUS_RANGE.end()); self.ao = true; }
                if key == KeyCode::KeyJ { self.ao_radius = (self.ao_radius / 1.25).max(*AO_RADIUS_RANGE.start()); self.ao = true; }
                if matches!(key, KeyCode::KeyI | KeyCode::KeyK | KeyCode::KeyU | KeyCode::KeyJ) {
                    println!("AO strength: {:.1}, radius: {:.4}", self.ao_strength, self.ao_radius);
                }
                if key == KeyCode::KeyM && !event.repeat {
                    let index = MATERIALS.iter().position(|(id, _)| *id == self.material).unwrap_or(0);
                    self.select_material(MATERIALS[(index + 1) % MATERIALS.len()].0);
                    println!("Material: {}", self.material_name());
                }
                if key == KeyCode::PageUp { self.power = (self.power + 1.0).min(23.0); }
                if key == KeyCode::PageDown { self.power = (self.power - 1.0).max(2.0); }
                if key == KeyCode::KeyC && !event.repeat && self.fractal == Fractal::Mandelbulb {
                    self.slice = if self.slice.is_some() { None } else { Some(0.0) };
                }
                if let Some(z) = &mut self.slice {
                    if key == KeyCode::ArrowUp { *z = (*z + 0.05).min(2.0); }
                    if key == KeyCode::ArrowDown { *z = (*z - 0.05).max(-2.0); }
                }
            } else { self.keys.remove(&key); }
            if let Some(window) = &self.window { window.request_redraw(); }
        }
    }

    pub(crate) fn on_right_mouse(&mut self, state: ElementState) {
        self.looking = state == ElementState::Pressed;
        if let Some(window) = &self.window { window.request_redraw(); }
    }

    pub(crate) fn on_mouse_wheel(&mut self, delta: MouseScrollDelta) {
        let delta = match delta { MouseScrollDelta::LineDelta(_, y) => y, MouseScrollDelta::PixelDelta(p) => (p.y as f32) / 100.0 };
        self.camera.speed = (self.camera.speed * (delta * 0.2).exp()).clamp(0.001, 100.0);
        self.speed_shown = Some(Instant::now());
        if let Some(window) = &self.window { window.request_redraw(); }
    }

    pub(crate) fn on_cursor_left(&mut self) {
        if !self.graph_workspace.canvas_grabbing() {
            self.graph_workspace.cancel_pointer_drag();
        }
        if let Some(window) = &self.window { window.request_redraw(); }
    }

    pub(crate) fn on_focus_lost(&mut self) {
        self.keys.clear();
        self.looking = false;
        self.graph_workspace.cancel_pointer_drag();
        self.modifiers = winit::keyboard::ModifiersState::empty();
        if let Some(window) = &self.window { window.request_redraw(); }
    }

    pub(crate) fn on_redraw(&mut self, event_loop: &ActiveEventLoop) {
        // Take finished CPU frames first: the early return below must not delay them.
        let cpu_denoise = if self.uses_cpu_viewport() && !self.diagnostic { self.output.viewport_denoise } else { None };
        // Every pass: OIDN runs on its own thread and only the newest pass waits for it.
        self.cpu_viewport.set_denoise(cpu_denoise, 1);
        self.cpu_viewport.poll(&self.egui_ctx, self.adaptive_viewport.budget_ms, self.still_sample_target());
        if let Some(renderer) = &mut self.renderer {
            if let Some(Some(stats)) = renderer.viewport.poll_viewport_work() {
                self.adaptive_viewport.observe(stats);
            }
            if renderer.viewport.viewport_in_flight.is_some() { renderer.viewport.poll_redraw = true; return; }
            renderer.viewport.poll_redraw = false;
            renderer.viewport.poll_viewport_denoise();
        }
        if let Some(job) = &mut self.render_job {
            let mut finished = None;
            // Only the newest preview is kept; older ones in the channel are dropped unread.
            let mut newest_preview = None;
            let mut newest_detail = None;
            while let Ok(update) = job.receiver.try_recv() {
                match update {
                    export::Update::Preview(image) => newest_preview = Some(image),
                    export::Update::PreviewBuckets(buckets) => job.preview_buckets = buckets,
                    export::Update::PreviewDetail(image, region) => newest_detail = Some((image, region)),
                    export::Update::PreviewDenoising => {}
                    export::Update::PreviewDenoised(image) => {
                        if let Some(image) = image { newest_preview = Some(image); }
                    }
                    export::Update::Compiling(fraction) => {
                        job.compiling = true;
                        self.output.progress = fraction;
                        self.output.status = "Compiling PNG shaders".into();
                    }
                    export::Update::Progress(p) => {
                        job.compiling = false;
                        self.output.progress = p;
                        self.output.status = if p >= 1.0 { "Saving PNG" } else { "Rendering PNG" }.into();
                    }
                    export::Update::Denoising(backend) => {
                        job.compiling = false;
                        self.output.progress = 1.0;
                        self.output.progress = 1.0;
                        self.output.status = format!("Denoising PNG on {}…", backend.label());
                    }
                    export::Update::Finished(result) => finished = Some(result),
                }
            }
            if let Some((image, region)) = newest_detail {
                let size = [image.width() as usize, image.height() as usize];
                let pixels = egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw());
                // Exact pixels when zoomed in, not smoothed.
                let texture = self.egui_ctx.load_texture("PNG preview detail", pixels, egui::TextureOptions::NEAREST);
                job.detail = Some((texture, region));
            }
            if let Some(image) = newest_preview {
                let size = [image.width() as usize, image.height() as usize];
                let pixels = egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw());
                match &mut job.preview {
                    Some(texture) => texture.set(pixels, egui::TextureOptions::LINEAR),
                    None => job.preview = Some(self.egui_ctx.load_texture("PNG preview", pixels, egui::TextureOptions::LINEAR)),
                }
            }
            if let Some(result) = finished {
                self.output.status = match result { Ok(path) => format!("Saved: {}", path.display()), Err(e) => e };
                self.render_job = None;
            }
        }
        let now = Instant::now();
        let frame_interval = now.duration_since(self.last_frame).as_secs_f32();
        let dt = frame_interval.min(0.05);
        self.last_frame = now;
        let keys = std::mem::take(&mut self.keys);
        let mut moving = self.navigate_view(|view| view.update(&keys, dt));
        self.keys = keys;
        if (moving || self.looking) && !self.camera_locked_to_view() {
            self.scene_frame.view_camera = false;
        }
        let window = self.window.as_ref().unwrap().clone();
        let loading_preset = self.graph_workspace.loading_preset;
        let input = self.egui_state.as_mut().unwrap().take_egui_input(&window);
        let ctx = self.egui_ctx.clone();
        let output = ctx.run(input, |ctx| {
            self.ui(ctx);
            self.update_render_frame(ctx);
        });
        if self.exit_requested {
            if let Some(job) = &self.render_job {
                job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            event_loop.exit();
            return;
        }
        // Preset loading can replace the render graph during this UI pass.
        let cpu_viewport = self.uses_cpu_viewport();
        let was_preparing = self.graph_workspace.is_preparing_render();
        if let Some(renderer) = &mut self.renderer
            && self.graph_workspace.update_renderer(&mut renderer.viewport, window.clone(), !cpu_viewport)
        {
            renderer.viewport.preview_dimensions = None;
            self.last_scene.clear();
            window.request_redraw();
        }
        let preparing_render = self.graph_workspace.is_preparing_render();
        if preparing_render != was_preparing { window.request_redraw(); }
        self.ui_deadline = output.viewport_output.get(&egui::ViewportId::ROOT)
            .and_then(|viewport| Instant::now().checked_add(viewport.repaint_delay));
        if let Some(point) = self.focus_point.take() {
            let mut uniforms = self.camera_uniforms([self.output.width as f32, self.output.height as f32], Some(0), [0.0; 4], false);
            uniforms[11] = 0.0;
            if let Some(depth) = self.viewport_focus(uniforms, point) {
                self.effects.focus = depth;
                self.graph_workspace.set_scene_focus(depth);
                self.focus_status = format!("Focused at {depth:.5}");
            } else {
                self.focus_status = "No surface found at that point.".into();
            }
            window.request_redraw();
        }
        if let Some(uv) = self.graph_workspace.pick_uv.take() {
            let mut uniforms = self.camera_uniforms([self.output.width as f32, self.output.height as f32], Some(0), [0.0; 4], false);
            uniforms[11] = 0.0;
            let point = self.viewport_focus(uniforms, uv)
                .map(|depth| camera_effects::world_point_at_depth(&uniforms, uv, depth));
            self.graph_workspace.accept_point(point);
            window.request_redraw();
        }
        let dragging = ctx.input(|input| input.pointer.primary_down());
        self.observe_history(dragging || text_edit_is_focused(&ctx) || moving || self.looking);
        if self.apply_history_actions() {
            moving = false;
            window.request_redraw();
        }
        let title = self.project_title();
        if self.displayed_title != title {
            window.set_title(&title);
            self.displayed_title = title;
        }
        self.graph_workspace.begin_graph_drag(&window);
        let mut platform_output = output.platform_output.clone();
        if self.graph_workspace.hide_grab_cursor() {
            platform_output.cursor_icon = egui::CursorIcon::None;
        }
        self.egui_state.as_mut().unwrap().handle_platform_output(&window, platform_output);
        if std::mem::take(&mut self.start_export) && self.render_job.is_none() {
            self.begin_export(window.clone());
        }
        let size = window.inner_size();
        let screen = ctx.screen_rect();
        let frame = self.frame.unwrap_or(screen);
        let viewport_visible = !cpu_viewport && self.graph_workspace.viewport.is_some()
            && self.renderer.as_ref().is_some_and(|renderer| renderer.viewport.graph.is_some());
        let pointer_on_editor = !self.pointer_in_graph_viewport();
        let editor_input = pointer_on_editor && ctx.input(|input| {
            input.pointer.any_down() || input.pointer.any_released() || input.raw_scroll_delta != egui::Vec2::ZERO
        });
        let dragging_node = self.graph_workspace.dragging_node();
        let pause_refinement = (editor_input && !dragging_node) || ctx.memory(|memory| memory.any_popup_open());
        if editor_input && !ctx.input(|input| input.pointer.any_down()) {
            window.request_redraw();
        }
        let projection = camera_effects::viewport_projection(screen, frame);
        let mut scene = self.viewport_scene(size, projection);
        let render_region = self.frame.filter(|_| self.scene_frame.camera.as_ref().is_some_and(|camera| camera.render_region))
            .map(|frame| {
                let min = (frame.min - screen.min) / screen.size();
                let max = (frame.max - screen.min) / screen.size();
                [min.x, min.y, max.x, max.y]
            });
        scene.push(flag(render_region.is_some()));
        // The sample target is not part of the scene: raising it continues the accumulated
        // image instead of restarting it, and lowering it below the samples done just stops.
        let target = self.still_sample_target();
        self.gpu_progress.continue_to(target);
        let denoise_viewport = if viewport_visible && !self.diagnostic && !self.section_active() { self.output.viewport_denoise } else { None };
        scene.push(match denoise_viewport { None => 0.0, Some(denoise::Backend::Cpu) => 1.0, Some(denoise::Backend::Gpu) => 2.0 });
        let wants_guiding = viewport_visible && render_region.is_none() && self.output.intelligent_sampling
            && target >= 3 && !self.diagnostic && !self.section_active();
        let intelligent_sampling = wants_guiding && self.renderer.as_mut().is_some_and(|renderer| {
            let wake_window = window.clone();
            renderer.viewport.prepare_intelligent_sampling(denoise_viewport.is_some(), move || wake_window.request_redraw())
        });
        scene.push(flag(intelligent_sampling));
        let selected_mutation = self.mutation.selected(self.fractal);
        let extra_selected = self.extra_mutations.iter().any(|stage| stage.selected(self.fractal).is_some());
        let mutation_selected = selected_mutation.is_some() || extra_selected;
        let distance_blend = extra_selected || (self.mutation.weight > 0.0 && selected_mutation.is_some());
        let ray_ao_preview = self.ray_traced_ao_preview();
        let path_preview = self.path_traced_preview();
        let shadows_preview = self.has_directional_shadows() && !self.diagnostic && !self.section_active();
        let scene_changed = scene != self.last_scene;
        let editing = !dragging_node && scene_changed && dragging && ctx.is_using_pointer()
            && (mutation_selected || ray_ao_preview || shadows_preview || path_preview);
        let navigating = moving || self.looking;
        let interacting = navigating || editing;
        if cpu_viewport {
            let accelerating = [KeyCode::KeyW, KeyCode::KeyA, KeyCode::KeyS, KeyCode::KeyD, KeyCode::KeyQ, KeyCode::KeyE]
                .into_iter().any(|key| self.keys.contains(&key));
            let coasting = moving && !accelerating && !self.looking && !editing;
            // A PNG render keeps the CPU to itself: the viewport holds its last image
            // (also when the window is resized) and catches up when the render ends.
            if self.render_job.is_none() {
                self.update_cpu_viewport(window.clone(), interacting, coasting, output.pixels_per_point);
            }
        } else {
            self.cpu_viewport.clear();
        }
        let environment = self.environment_texture();
        let environment_changed = self.renderer.as_ref().is_some_and(|renderer| renderer.viewport.environment_view != environment);
        let reset = scene_changed || interacting || environment_changed;
        if (interacting && !self.gpu_progress.interacting)
            || (!interacting && (scene_changed || environment_changed))
        {
            self.adaptive_viewport.restart();
        }
        if !navigating || !self.gpu_progress.interacting { self.gpu_progress.navigation_sample = 0; }
        self.gpu_progress.interacting = interacting;
        if reset {
            self.last_scene = scene;
            self.gpu_progress.reset();
        }
        let progressing = self.gpu_progress.schedule(
            viewport_visible && !preparing_render && !interacting, Instant::now(),
        );
        let capture_slot = self.capture_slot.take();
        // Capture a preset from the accumulated image when a still is already visible.
        let mut white_balance_point = self.white_balance_point.take();
        if cpu_viewport
            && let Some(point) = white_balance_point.take()
            && let Some(project) = self.graph_workspace.snapshot()
        {
            let screen_point = screen.min + egui::vec2(point[0] * screen.width(), point[1] * screen.height());
            let relative = screen_point - frame.min;
            let uv = [2.0 * relative.x / frame.width() - 1.0, 1.0 - 2.0 * relative.y / frame.height()];
            let frame_size = [frame.width(), frame.height()].map(|side| side * output.pixels_per_point);
            let uniforms = self.camera_uniforms(frame_size, Some(0), [0.0; 4], false);
            let pixel = [relative.x, relative.y].map(|axis| (axis * output.pixels_per_point) as u32);
            let environment = self.environment_texture().as_ref().map(hdri::Environment::cpu);
            if let Some(sample) = cpu_render::sample_color(&project, &uniforms, environment.as_ref(), uv, pixel)
                && sample.iter().all(|value| value.is_finite())
                && color_management::luma(sample) > 0.0001
            {
                self.graph_workspace.set_white_reference(sample);
                window.request_redraw();
            }
        }
        let composite_progress = progressing && white_balance_point.is_none() && (capture_slot.is_none() || self.gpu_progress.samples > 0);
        let awaiting_denoise = self.renderer.as_ref().is_some_and(|renderer| {
            renderer.viewport.viewport_denoise.awaiting_first_preview()
                || (self.gpu_progress.tile == 0 && renderer.viewport.viewport_denoise.snapshot_pending(
                    self.gpu_progress.samples, target, self.output.viewport_denoise_interval))
        });
        // Keep a complete checkpoint until OIDN can take its snapshot.
        let advance = composite_progress && capture_slot.is_none() && self.gpu_progress.samples < target
            && !awaiting_denoise && !pause_refinement;
        let hold_preview = preparing_render && capture_slot.is_none() && white_balance_point.is_none()
            && self.renderer.as_ref().is_some_and(|renderer| renderer.viewport.preview_dimensions.is_some());
        let progress = composite_progress.then_some(self.gpu_progress.samples).or(hold_preview.then_some(0));
        let mut data = self.camera_uniforms([size.width.max(1) as f32, size.height.max(1) as f32], progress, projection, false);
        if navigating && capture_slot.is_none() && !self.diagnostic {
            data[MOVING_SAMPLES_UNIFORM] = self.moving_samples as f32;
            data[MOVING_BOUNCES_UNIFORM] = self.moving_bounces as f32;
            data[NAVIGATION_SAMPLE_UNIFORM] = self.gpu_progress.navigation_sample as f32;
        }
        data[10] = frame.height() * output.pixels_per_point;
        let preview_divisor: f32 = if capture_slot.is_some() && !composite_progress {
            4.0
        } else if self.adaptive_viewport.enabled {
            if progressing { 1.0 } else { self.adaptive_viewport.divisor() }
        } else if progressing {
            if ray_ao_preview { 2.0 } else { 1.0 }
        } else if ray_ao_preview || path_preview {
            4.0
        } else if shadows_preview {
            2.0
        } else if mutation_selected || !navigating {
            if navigating && !distance_blend { 2.0 } else { 4.0 }
        } else {
            1.0
        };
        let full_size = [size.width.max(1), size.height.max(1)];
        let render_size = full_size.map(|side| adaptive_viewport::scaled(side, preview_divisor));
        let preview_work = (viewport_visible && self.adaptive_viewport.enabled && progress.is_none() && capture_slot.is_none())
            .then_some(adaptive_viewport::PreviewWork {
                size: render_size, divisor: preview_divisor, samples: data[MOVING_SAMPLES_UNIFORM].max(1.0) as u32,
            });
        if preview_work.is_some() {
            data[18] = (self.quality * 1.25).min(4.0).max(self.quality);
        }
        let [_, _, region_width, region_height] = gpu_render::region_pixels(render_region, render_size);
        let [columns, rows] = gpu_render::viewport_tile_grid([region_width, region_height]);
        let tile_count = columns * rows;
        let refine_tiles = advance.then(|| self.gpu_progress.next_tiles(tile_count, frame_interval));
        let next_tile = refine_tiles.as_ref().map_or(tile_count, |tiles| tiles.end);
        let pass_started = advance.then(Instant::now);
        let hold_gpu_image = cpu_viewport && self.graph_workspace.viewport.is_some() && !self.cpu_viewport.has_image();
        let capture_result = self.renderer.as_mut().and_then(|renderer| {
            renderer.viewport.show_last_viewport_composite = hold_gpu_image;
            renderer.viewport.hide_viewport = !viewport_visible;
            renderer.viewport.render_region = render_region;
            renderer.viewport.white_balance_pixel = white_balance_point;
            if !cpu_viewport {
                renderer.viewport.set_environment(environment.as_ref());
            }
            renderer.viewport.intelligent_sampling.enabled = intelligent_sampling;
            renderer.viewport.viewport_denoise.configure(denoise_viewport, reset);
            let ready_to_present = renderer.viewport.viewport_denoise.ready_to_present();
            let capture = renderer.render(data, progress, advance, refine_tiles, render_size, output, &ctx,
                capture_slot.is_some() && !cpu_viewport, self.adaptive_viewport.enabled, preview_work);
            if ready_to_present && !renderer.viewport.viewport_denoise.ready_to_present() { window.request_redraw(); }
            capture
        });
        if let Some(sample) = self.renderer.as_mut().and_then(|renderer| renderer.viewport.white_balance_sample.take())
            && sample.iter().all(|v| v.is_finite())
            && color_management::luma(sample) > 0.0001
        {
            self.graph_workspace.set_white_reference(sample);
            window.request_redraw();
        }
        if let Some(slot) = capture_slot {
            let capture_result = if cpu_viewport { self.cpu_viewport.image().map(Ok) } else { capture_result };
            match capture_result.unwrap_or_else(|| Err("Preview unavailable".into())) {
                Ok(image) => {
                    // The GPU capture is the whole window; the CPU image is already the frame.
                    let crop = if cpu_viewport { None } else { self.frame };
                    let thumb = preset_thumbnail(&image, crop, self.egui_ctx.pixels_per_point());
                    let mut png = Vec::new();
                    let encoded = thumb.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png);
                    self.preset_status = match encoded {
                        Ok(()) if self.graph_workspace.set_preset_preview(slot, png) => "Preset saved".into(),
                        Ok(()) => "Preset saved; preview failed".into(),
                        Err(e) => format!("Preset saved; preview failed: {e}"),
                    };
                }
                Err(e) => self.preset_status = format!("Preset saved; preview failed: {e}"),
            }
            window.request_redraw();
        }
        let submitted = self.renderer.as_ref().is_some_and(|renderer| renderer.frame_submitted);
        if submitted && navigating && capture_slot.is_none() {
            self.gpu_progress.navigation_sample = (self.gpu_progress.navigation_sample + self.moving_samples) % 1024;
        }
        if let Some(started) = pass_started.filter(|_| submitted) {
            self.gpu_progress.submitted_tiles(started, next_tile, tile_count);
        }
        self.gpu_progress.update_fraction(progressing, tile_count, target);
        if denoise_viewport.is_some() && composite_progress && self.gpu_progress.tile == 0 {
            if let Some(renderer) = &mut self.renderer {
                let wake_window = window.clone();
                if renderer.viewport.viewport_denoise.start(&renderer.viewport.device, &renderer.viewport.queue, &renderer.viewport.accumulation, gpu_render::region_pixels(render_region, render_size),
                    self.gpu_progress.samples, target, self.output.viewport_denoise_interval, move || wake_window.request_redraw())
                {
                    window.request_redraw();
                }
            }
        }
        if composite_progress && submitted && self.gpu_progress.tile == 0 && self.gpu_progress.samples == target {
            if let Some(renderer) = &self.renderer {
                let denoiser = &renderer.viewport.viewport_denoise;
                let final_image = denoise_viewport.is_none() || denoiser.error.is_some()
                    || denoiser.presented.as_ref().is_some_and(|frame| frame.samples == target);
                if final_image {
                    self.gpu_progress.finish(&renderer.viewport.queue);
                }
            }
        }
        if moving || advance || (self.adaptive_viewport.enabled && interacting) { window.request_redraw(); }
        if let Some(id) = loading_preset
            && self.graph_workspace.loading_preset == Some(id)
        {
            self.graph_workspace.loading_preset = None;
            self.preset_action(preset_gallery::Action::Load(id));
            window.request_redraw();
        }
    }
}
