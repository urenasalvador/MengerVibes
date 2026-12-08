// SPDX-License-Identifier: GPL-3.0-only

use super::*;

impl App {
    pub(crate) fn ui(&mut self, ctx: &egui::Context) {
        let mut workspace = std::mem::take(&mut self.graph_workspace);
        workspace.show(ctx, self);
        self.graph_workspace = workspace;
        if std::mem::take(&mut self.graph_workspace.new_project_requested) {
            self.new_project();
        }
        match self.graph_workspace.preset_action.take() {
            Some(preset_gallery::Action::Load(id)) => {
                self.graph_workspace.loading_preset = Some(id);
                ctx.request_repaint();
            }
            Some(action) => self.preset_action(action),
            None => {}
        }
        let mut workspace = std::mem::take(&mut self.graph_workspace);
        workspace.apply_scene_graph(self);
        self.graph_workspace = workspace;
        self.about.show(ctx, self.event_proxy.as_ref());
        self.close_dialog_ui(ctx);
        self.file_browser_ui(ctx);
        self.speed_notice(ctx);
    }

    /// After the wheel changes the navigation speed, the new value shows in the lower left
    /// corner of the viewport for a moment and then fades out.
    pub(crate) fn speed_notice(&mut self, ctx: &egui::Context) {
        const SHOWN: f32 = 1.5;
        const FADE: f32 = 0.5;
        let Some(shown) = self.speed_shown else { return };
        let age = shown.elapsed().as_secs_f32();
        let Some(viewport) = self.graph_workspace.viewport.filter(|_| age < SHOWN + FADE) else {
            self.speed_shown = None;
            return;
        };
        let opacity = if age <= SHOWN { 1.0 } else { 1.0 - (age - SHOWN) / FADE };
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("speed_notice")));
        let galley = painter.layout_no_wrap(
            format!("Speed {:.3}", self.camera.speed),
            egui::FontId::proportional(14.0),
            egui::Color32::from_white_alpha((235.0 * opacity) as u8),
        );
        let origin = viewport.left_bottom() + egui::vec2(10.0, -10.0 - galley.size().y);
        let background = egui::Rect::from_min_size(origin, galley.size()).expand2(egui::vec2(8.0, 4.0));
        painter.rect_filled(background, 4.0, egui::Color32::from_black_alpha((150.0 * opacity) as u8));
        painter.galley(origin, galley, egui::Color32::WHITE);
        ctx.request_repaint();
    }

    /// Closing the window exits at once when there is nothing to lose; with unsaved changes or
    /// a PNG render running it opens the close dialog instead. True when the program may exit.
    pub(crate) fn confirm_close(&mut self) -> bool {
        if !(self.graph_workspace.is_dirty(self) || self.render_job.is_some()) {
            return true;
        }
        self.keys.clear();
        self.looking = false;
        self.camera.velocity = [0.0; 3];
        self.close_dialog = true;
        false
    }

    /// The close dialog, in the style of About: Save and close, Close without saving, Cancel
    /// (also Escape or a click outside). Cancel keeps everything running, a PNG render included.
    pub(crate) fn close_dialog_ui(&mut self, ctx: &egui::Context) {
        if !self.close_dialog {
            return;
        }
        enum Choice { Save, Discard, Cancel }
        let rendering = self.render_job.is_some();
        let dialog = egui::Modal::new(egui::Id::new("close_mengervibes")).show(ctx, |ui| {
            ui.set_width((ctx.screen_rect().width() - 40.0).clamp(200.0, 420.0));
            ui.heading(format!("Close {APP_NAME}"));
            ui.label(if self.graph_workspace.is_dirty(self) {
                "The project has unsaved changes."
            } else {
                "The project is saved."
            });
            if rendering {
                ui.label("The PNG render in progress stops if you close.");
            }
            ui.separator();
            let mut choice = None;
            ui.horizontal(|ui| {
                if ui.button("Save and close").clicked() { choice = Some(Choice::Save); }
                if ui.button("Close without saving").clicked() { choice = Some(Choice::Discard); }
                if ui.button("Cancel").clicked() { choice = Some(Choice::Cancel); }
            });
            choice
        });
        let choice = if dialog.should_close() { Some(Choice::Cancel) } else { dialog.inner };
        match choice {
            Some(Choice::Save) => {
                self.close_dialog = false;
                let mut workspace = std::mem::take(&mut self.graph_workspace);
                // A save that did not happen (cancelled file dialog, write error) keeps the program open.
                let saved = workspace.save_for_exit(self);
                self.graph_workspace = workspace;
                self.exit_requested = saved;
            }
            Some(Choice::Discard) => {
                self.close_dialog = false;
                self.exit_requested = true;
            }
            Some(Choice::Cancel) => self.close_dialog = false,
            None => {}
        }
        if self.exit_requested { ctx.request_repaint(); }
    }

    /// While About or the close dialog is open, or a PNG render runs, the camera and the
    /// shortcuts stay still.
    pub(crate) fn input_blocked(&self) -> bool {
        self.about.open || self.close_dialog || self.file_browser.is_some() || self.render_job.is_some()
    }

    /// The program's own Open/Save dialog, drawn while one is open. When a path is chosen the
    /// workspace runs the task the dialog was opened for; a cancelled dialog does nothing.
    pub(crate) fn file_browser_ui(&mut self, ctx: &egui::Context) {
        let Some(outcome) = self.file_browser.as_mut().and_then(|browser| browser.ui(ctx)) else { return };
        let Some(browser) = self.file_browser.take() else { return };
        if let crate::file_browser::Outcome::Chosen(path) = outcome {
            let mut workspace = std::mem::take(&mut self.graph_workspace);
            workspace.file_chosen(self, browser.into_purpose(), path);
            self.graph_workspace = workspace;
        }
        ctx.request_repaint();
    }

    pub(crate) fn about_button(&mut self, ui: &mut egui::Ui) {
        if ui.small_button("About").clicked() {
            self.keys.clear();
            self.looking = false;
            self.camera.velocity = [0.0; 3];
            self.about.open = true;
        }
    }

    pub(crate) fn surface_ui(&mut self, ui: &mut egui::Ui) {
        precision_slider(ui, &mut self.quality, DETAIL_QUALITY, "Detail quality", false, false);
        ui.small("Higher quality can slow down close views.");
        precision_slider(ui, &mut self.normal_smoothing, SMOOTHNESS, "Smoothness", true, false);
        precision_slider(ui, &mut self.distant_filter, 0.5..=4.0, "Distant smoothing", false, false);
        ui.checkbox(&mut self.diagnostic, "Surface diagnostic");
        if self.diagnostic {
            ui.colored_label(egui::Color32::from_rgb(64, 200, 220), "Cyan: surface found");
            ui.colored_label(egui::Color32::LIGHT_GREEN, "Green: found with extra steps (still)");
            ui.colored_label(egui::Color32::YELLOW, "Yellow: approximate surface");
            ui.colored_label(egui::Color32::LIGHT_RED, "Red: step limit reached");
            ui.small("Dark blue: no surface found within range.");
        }
    }

    pub(crate) fn material_ui(&mut self, ui: &mut egui::Ui) {
        let mut selected = self.material;
        egui::ComboBox::from_label("Material").selected_text(self.material_name()).show_ui(ui, |ui| {
            for (id, name) in MATERIALS {
                ui.selectable_value(&mut selected, id, name);
            }
        });
        if selected != self.material {
            self.select_material(selected);
        }
        ui.separator();
        if self.material == DIFFUSE_GRAY_MATERIAL {
            let [r, g, b, ..] = &mut self.material_settings;
            let mut color = [*r, *g, *b];
            Self::base_color_ui(ui, &mut color);
            [*r, *g, *b] = color;
            return;
        }
        ui.heading("Principled");
        let (roughness, metallic, finish) = match self.material {
            MATCAP_MATERIAL => {
                egui::ComboBox::from_label("Base color matcap").selected_text(self.matcap.style_name()).show_ui(ui, |ui| {
                    for (id, name) in MATCAP_STYLES {
                        ui.selectable_value(&mut self.matcap.style, id, name);
                    }
                });
                if self.matcap.style != 0 {
                    precision_slider(ui, &mut self.matcap.rotation, -180.0..=180.0, "Matcap rotation", false, true);
                }
                (&mut self.matcap.roughness, &mut self.matcap.metallic, &mut self.matcap.finish)
            }
            _ => {
                Self::base_color_ui(ui, &mut self.lighting.color);
                (&mut self.lighting.roughness, &mut self.lighting.metallic, &mut self.custom_finish)
            }
        };
        precision_slider(ui, roughness, 0.05..=1.0, "Roughness", false, false);
        precision_slider(ui, metallic, 0.0..=1.0, "Metallic", false, false);
        egui::CollapsingHeader::new("Specular").show(ui, |ui| {
            precision_slider(ui, &mut finish.ior, 1.0..=3.0, "IOR", false, false);
            precision_slider(ui, &mut finish.specular, 0.0..=1.0, "IOR level", false, false);
        });
        egui::CollapsingHeader::new("Coat").show(ui, |ui| {
            precision_slider(ui, &mut finish.coat, 0.0..=1.0, "Weight", false, false);
            precision_slider(ui, &mut finish.coat_roughness, 0.05..=1.0, "Roughness", false, false);
        });
        egui::CollapsingHeader::new("Emission").show(ui, |ui| {
            ui.horizontal(|ui| { ui.label("Color"); color_edit_button(ui, &mut finish.emission_color); });
            precision_slider(ui, &mut finish.emission_strength, 0.0..=20.0, "Strength", false, false);
        });
    }

    pub(crate) fn base_color_ui(ui: &mut egui::Ui, color: &mut [f32; 3]) {
        ui.horizontal(|ui| { ui.label("Base color"); color_edit_button(ui, color); });
    }

    pub(crate) fn render_device_ui(&mut self, ui: &mut egui::Ui, has_field: bool) {
        use cpu_render::Device;
        egui::ComboBox::from_label("Render device").selected_text(self.output.device.label()).show_ui(ui, |ui| {
            for device in [Device::Auto, Device::Gpu, Device::Cpu] {
                ui.add_enabled_ui(device != Device::Cpu || has_field, |ui| ui.selectable_value(&mut self.output.device, device, device.label()));
            }
        });
        let maximum = cpu_render::available_threads();
        let mut automatic = self.output.cpu_threads.is_none();
        ui.horizontal(|ui| {
            ui.label("CPU Threads");
            if ui.checkbox(&mut automatic, format!("Auto ({maximum})")).changed() {
                self.output.cpu_threads = (!automatic).then_some(maximum);
            }
        });
        if let Some(threads) = &mut self.output.cpu_threads {
            *threads = (*threads).clamp(1, maximum);
            numeric_wheel::slider(ui, threads, 1..=maximum, 1.0, "Threads", |slider| slider);
        }
        if self.uses_cpu_viewport() {
            ui.small("The CPU viewport renders the same materials and sun as the GPU. While moving it uses a smaller image and skips cast shadows.");
        }
    }

    pub(crate) fn render_settings_body(&mut self, ui: &mut egui::Ui) {
        egui::ComboBox::from_label("Engine")
            .selected_text(if self.lighting.path_traced { "Path Traced" } else { "Ambient + AO" })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.lighting.path_traced, false, "Ambient + AO");
                ui.selectable_value(&mut self.lighting.path_traced, true, "Path Traced");
            });
        ui.separator();
        ui.heading("Sampling");
        egui::ComboBox::from_label("Pixel sampling")
            .selected_text(self.pixel_sampling.label())
            .show_ui(ui, |ui| {
                for mode in pixel_sampling::PixelSampling::ALL {
                    ui.selectable_value(&mut self.pixel_sampling, mode, mode.label());
                }
            }).response.on_hover_text("Subpixel sampling for the viewport and PNG renders.");
        ui.heading("Render PNG");
        ui.add_enabled_ui(self.render_job.is_none(), |ui| {
            numeric_wheel::slider(ui, &mut self.output.samples, 1..=4096, 1.0, "Samples", |slider| slider.logarithmic(true));
            ui.horizontal(|ui| {
                ui.label("Name");
                ui.add(egui::TextEdit::singleline(&mut self.output.png_name).desired_width(f32::INFINITY).hint_text("render"))
                    .on_hover_text("Starts the file name: name_yymmdd_hhmm_time.png, saved in the renders folder.");
            });
            ui.horizontal(|ui| {
                ui.label("Time Limit");
                numeric_wheel::drag(ui, &mut self.output.time_limit, 0.0..=86400.0, 0.1, |field| field.speed(0.1).suffix(" s"))
                    .on_hover_text("Time budget for tracing. 0 is unlimited. Finishes at least one pass over every tile before denoising and saving.");
            });
            denoise::selector(ui, "Denoise PNG", &mut self.output.denoise);
        });
        if !self.section_active() && self.effects.dof_enabled && self.effects.aperture > 0.0 && self.output.samples == 1 {
            ui.small("Use 4 or more PNG samples for smoother depth of field.");
        }
        if self.lighting.path_traced {
            ui.separator();
            ui.heading("Light Paths");
            numeric_wheel::slider(ui, &mut self.lighting.bounces, 1..=8, 1.0, "Max bounces", |slider| slider)
                .on_hover_text("Bounces for the still viewport and PNG. 1 lights the visible surface. Higher values add indirect light.");
        }
        ui.separator();
    }

    pub(crate) fn viewport_settings_ui(&mut self, ui: &mut egui::Ui) -> Option<Camera> {
        ui.heading("Viewport");
        let cpu_viewport = self.uses_cpu_viewport();
        if cpu_viewport {
            ui.add_enabled_ui(!self.diagnostic, |ui| {
                numeric_wheel::drag(ui, &mut self.still_samples, 1..=MAX_SAMPLES, 1.0,
                    |field| field.prefix("Samples "));
            });
            ui.add_enabled_ui(!self.diagnostic, |ui| {
                denoise::selector(ui, "Denoise viewport", &mut self.output.viewport_denoise);
            });
            ui.small("Denoise viewport filters every pass with OIDN on the chosen device. Intelligent ray sampling requires GPU rendering.");
        } else {
            ui.add_enabled_ui(!self.diagnostic && !self.section_active(), |ui| {
                numeric_wheel::drag(ui, &mut self.still_samples, 1..=MAX_SAMPLES, 1.0,
                    |field| field.prefix("Samples "));
                ui.checkbox(&mut self.output.intelligent_sampling, "Intelligent ray sampling")
                    .on_hover_text("Redistributes rays during still refinement.");
                denoise::selector(ui, "Denoise viewport", &mut self.output.viewport_denoise);
                ui.add_enabled_ui(self.output.viewport_denoise.is_some(), |ui| {
                    numeric_wheel::slider(ui, &mut self.output.viewport_denoise_interval, 1..=512, 1.0, "Denoise Interval",
                        |slider| slider.suffix(" spp").step_by(1.0).drag_value_speed(1.0).smart_aim(false))
                        .on_hover_text("Filters the first sample, then at fixed multiples of this interval, and at the final sample.");
                });
            });
        }
        egui::CollapsingHeader::new("Navigation").default_open(true).show(ui, |ui| {
            if cpu_viewport {
                // The CPU always adapts its moving resolution (at full size it would take seconds
                // per frame) and renders one sample per frame; only the budget is shared.
                numeric_wheel::slider(ui, &mut self.adaptive_viewport.budget_ms, 8..=66, 1.0, "Pass budget",
                    |slider| slider.suffix(" ms"))
                    .on_hover_text("Target time for a moving frame. Higher values give a sharper image while moving.");
                ui.small("On the CPU, adaptive resolution is always on, with one sample per frame.");
                return;
            }
            let adaptive = &mut self.adaptive_viewport;
            let toggled = ui.checkbox(&mut adaptive.enabled, "Adaptive resolution").changed();
            let budget_changed = ui.add_enabled_ui(adaptive.enabled, |ui| {
                numeric_wheel::slider(ui, &mut adaptive.budget_ms, 8..=66, 1.0, "Pass budget",
                    |slider| slider.suffix(" ms"))
                    .on_hover_text("Target time for a complete navigation preview. The visor starts at quarter resolution per axis.").changed()
            }).inner;
            if toggled || budget_changed { adaptive.restart(); }
            ui.add_enabled_ui(!self.diagnostic, |ui| {
                numeric_wheel::choices(ui, "Moving Samples", &mut self.moving_samples, &MOVING_SAMPLE_COUNTS,
                    |count| count.to_string())
                    .on_hover_text("Samples per frame while moving or looking around. Higher values can slow navigation.");
            });
            if self.lighting.path_traced {
                ui.add_enabled_ui(self.path_traced_preview(), |ui| {
                    numeric_wheel::slider(ui, &mut self.moving_bounces, 1..=8, 1.0, "Moving bounces", |slider| slider)
                        .on_hover_text("Bounces while moving or looking around. Higher values can slow navigation.");
                });
            }
        });
        ui.separator();
        let pose = self.navigation_ui(ui);
        self.viewport_diagnostics_ui(ui);
        pose
    }

    pub(crate) fn viewport_diagnostics_ui(&self, ui: &mut egui::Ui) {
        if self.uses_cpu_viewport() {
            ui.small(if self.lighting.path_traced { "CPU viewport · Diffuse path tracing" } else { "CPU viewport · Direct light and shadows" });
            let cpu = &self.cpu_viewport;
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
            let still_time = cpu.still_time().map_or_else(|| "—".to_string(), |elapsed| format!("{:.2} s", elapsed.as_secs_f64()));
            ui.small(format!("Still time: {still_time}"))
                .on_hover_text("Elapsed time from the first still pass through the final viewport frame, including denoising when enabled.");
            if let Some(([width, height], ms)) = cpu.navigation_stats() {
                ui.small(format!("{width} × {height} · {ms:.1} ms CPU · {:.2} M primary rays/s",
                    f64::from(width) * f64::from(height) / (ms.max(0.001) * 1000.0)));
            }
            let target = self.still_sample_target();
            ui.small(format!("Completed: {} / {target} passes", cpu.completed_passes().min(target)));
            if let Some((samples, backend)) = cpu.denoise_running() {
                ui.small(format!("Denoising {samples} spp on {}", backend.label()));
            }
            if let Some(frame) = cpu.presented() {
                ui.small(format!("Denoised pass {}, shown at {}", frame.samples, frame.shown_at));
                ui.small(format!("Prepare {:.1} ms", frame.prepare_ms))
                    .on_hover_text("Building the colour, albedo and normal planes for OIDN.");
                ui.small(format!("OIDN {:.1} ms · Present {:.1} ms", frame.oidn_ms, frame.present_ms))
                    .on_hover_text("OIDN includes setup and internal transfers. Present is measured from OIDN completion to showing the image.");
            }
            if let Some(error) = cpu.denoise_error() { ui.small(error); }
            return;
        }
        // Keep the scroll area stable when measurements appear or disappear.
        let row_height = ui.text_style_height(&egui::TextStyle::Small) + ui.spacing().item_spacing.y;
        ui.set_min_height(12.0 * row_height);
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
        let still_time = self.gpu_progress.elapsed.map_or_else(|| "—".to_string(), |elapsed| {
            format!("{:.2} s", elapsed.as_secs_f64())
        });
        ui.small(format!("Still time: {still_time}"))
            .on_hover_text("Elapsed time from the first still pass through the final viewport frame, including denoising when enabled.");
        let adaptive = &self.adaptive_viewport;
        if adaptive.enabled {
            if let Some(stats) = &adaptive.last {
                let [width, height] = stats.size;
                let source = if stats.gpu { "GPU" } else { "completion" };
                ui.small(format!("{width} × {height} · {:.1} ms {source} · {:.2} M primary rays/s",
                    stats.ms, stats.rays as f64 / (stats.ms * 1000.0)));
                if let Some(valid) = stats.valid_fraction {
                    ui.small(format!("Estimated valid: {:.1}% · {:.2} M rays/s",
                        valid * 100.0, valid * stats.rays as f64 / (stats.ms * 1000.0)));
                }
                if let Some(metrics) = stats.metrics_ms {
                    ui.small(format!("{:.1} ms completion · {metrics:.3} ms GPU metrics", stats.completion_ms));
                }
            }
        }
        if self.path_traced_preview() || self.ray_traced_ao_preview() || self.environment_texture().is_some()
            || self.output.viewport_denoise.is_some()
        {
            let target = self.still_sample_target();
            let samples = if self.gpu_progress.ready { self.gpu_progress.samples.min(target) } else { 0 };
            ui.small(format!("Completed: {samples} / {target} passes"))
                .on_hover_text("A pass can trace different numbers of rays per pixel with Intelligent ray sampling.");
        }
        if let Some(renderer) = &self.renderer {
            if self.output.intelligent_sampling && self.still_sample_target() >= 3 {
                if let Some(status) = renderer.viewport.intelligent_sampling.status(self.output.viewport_denoise.is_some()) { ui.small(status); }
            }
            let denoiser = &renderer.viewport.viewport_denoise;
            if let Some((backend, samples)) = denoiser.active_snapshot() {
                ui.small(format!("Denoising {samples} spp on {}", backend.label()));
            }
            if let Some(frame) = &denoiser.presented {
                ui.small(format!("Denoised pass {}, shown at {}", frame.samples, frame.traced_samples));
                ui.small(format!("Readback {:.1} ms · Prepare {:.1} ms", frame.readback_ms, frame.preparation_ms))
                    .on_hover_text("Readback includes GPU queue wait and copying the snapshot to CPU memory.");
                ui.small(format!("OIDN {:.1} ms · Present {:.1} ms", frame.oidn_ms, frame.presentation_ms))
                    .on_hover_text("OIDN includes setup and internal transfers. Present is measured from OIDN completion to the window presentation call.");
            }
            if let Some(error) = &denoiser.error { ui.small(error); }
        }
    }

    pub(crate) fn lighting_ui(&mut self, ui: &mut egui::Ui, path_traced: bool) {
        ui.heading("Directional light");
        ui.checkbox(&mut self.lighting.enabled, "Enabled");
        ui.add_enabled_ui(self.lighting.enabled, |ui| {
            ui.checkbox(&mut self.lighting.shadows, "Cast shadows");
            ui.horizontal(|ui| { ui.label("Light color"); color_edit_button(ui, &mut self.lighting.light_color); });
            for (angle, limit, label) in [
                (&mut self.lighting.azimuth, 180.0, "Azimuth"),
                (&mut self.lighting.elevation, 1.55_f32.to_degrees(), "Elevation"),
            ] {
                let mut degrees = angle.to_degrees();
                if precision_slider(ui, &mut degrees, -limit..=limit, label, false, true).changed() {
                    *angle = degrees.to_radians();
                }
            }
            precision_slider(ui, &mut self.lighting.intensity, 0.0..=10.0, "Intensity", false, false);
            ui.add_enabled_ui(self.lighting.shadows, |ui| {
                precision_slider(ui, &mut self.lighting.angular_radius, LIGHT_ANGULAR_RADIUS, "Angular radius (°)", false, false)
                    .on_hover_text("0° gives hard shadows. Larger angles soften the shadows as samples accumulate.");
            });
        });
        ui.separator();
        ui.heading("Ambient occlusion");
        if path_traced {
            ui.small("Choose Ambient + AO as the Engine in Render Settings.");
        }
        ui.add_enabled_ui(!path_traced, |ui| {
            ui.checkbox(&mut self.ao, "Ray-traced AO")
                .on_hover_text("Applies to both the viewport and PNG renders.");
            ui.add_enabled_ui(self.ao, |ui| {
                precision_slider(ui, &mut self.ao_strength, AO_STRENGTH_RANGE, "Strength", false, false);
                precision_slider(ui, &mut self.ao_radius, AO_RADIUS_RANGE, "Radius", true, false)
                    .on_hover_text("Radius at 3.2 units from the camera. It scales with the distance to the surface, so zooming in shrinks it.");
            });
        });
        ui.separator();
        ui.heading("Fog");
        precision_slider(ui, &mut self.effects.fog_density, 0.0..=20.0, "Density", false, false);
        precision_slider(ui, &mut self.effects.fog_start, 0.0..=30.0, "Start distance", true, false)
            .on_hover_text("Distance from the camera, in scene units. Hold Shift for fine adjustment.");
        ui.horizontal(|ui| {
            ui.label("Color");
            color_edit_button(ui, &mut self.effects.fog_color);
        });
    }

    pub(crate) fn lens_ui(&mut self, ui: &mut egui::Ui) {
        ui.heading("Lens");
        let mut focal = self.effects.focal;
        precision_slider(ui, &mut focal, 8.0..=120.0, "Focal length (mm)", false, false);
        if focal != self.effects.focal {
            self.effects.set_focal(focal);
        }
        ui.separator();
        let section = self.section_active();
        ui.add_enabled_ui(!section, |ui| {
            if ui.checkbox(&mut self.effects.dof_enabled, "Depth of field").changed() {
                if !self.effects.dof_enabled {
                    self.picking_focus = false;
                } else if self.effects.aperture == 0.0 {
                    self.effects.set_f_stop(self.effects.f_stop());
                }
            }
            ui.add_enabled_ui(self.effects.dof_enabled, |ui| {
                let mut f_stop = self.effects.f_stop();
                precision_slider(ui, &mut f_stop, self.effects.f_stop_range(), "Aperture (f/)", true, false)
                    .on_hover_text("Lower f-numbers give more blur. Hold Shift for fine adjustment.");
                if f_stop != self.effects.f_stop() {
                    self.effects.set_f_stop(f_stop);
                }
                precision_slider(ui, &mut self.effects.focus, 0.0001..=30.0, "Focus distance", true, false);
                const BLADE_COUNTS: [u32; 15] = [0, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
                numeric_wheel::choices(ui, "Aperture blades", &mut self.effects.aperture_blades,
                    &BLADE_COUNTS, |blades| if blades == 0 { "Circular".into() } else { blades.to_string() });
                if self.effects.aperture_blades >= 3 {
                    precision_slider(ui, &mut self.effects.aperture_rotation, -180.0..=180.0, "Aperture rotation", false, true);
                }
                if ui.button(if self.picking_focus { "Cancel focus pick" } else { "Pick focus" }).clicked() {
                    self.picking_focus = !self.picking_focus;
                }
                if self.picking_focus { ui.small("Click a surface inside the render frame."); }
                else if !self.focus_status.is_empty() { ui.small(&self.focus_status); }
            });
        });
    }

    pub(crate) fn navigation_ui(&mut self, ui: &mut egui::Ui) -> Option<Camera> {
        ui.separator(); ui.heading("Navigation");
        let fractal = self.fractal;
        let (reset_framing, pose) = self.edit_navigation(|view| {
            precision_slider(ui, &mut view.speed, 0.001..=100.0, "Speed", true, false);
            let reset = ui.button("Reset framing")
                .on_hover_text("Frame the selected fractal from its starting camera position.").clicked();
            if reset { *view = Camera { speed: view.speed, ..Camera::framed_view(fractal) }; }
            reset
        });
        if reset_framing {
            self.effects.set_focal(STARTING_FOCAL_MM);
        }
        ui.small("WASD: move · E / Q: up / down\nRight mouse: look · Wheel: speed");
        pose
    }
}
