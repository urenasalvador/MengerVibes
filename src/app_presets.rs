// SPDX-License-Identifier: GPL-3.0-only

use super::*;

impl App {
    pub(crate) fn load_hdri(&mut self, path: &std::path::Path) -> Result<(), String> {
        let panorama = hdri::Panorama::load(path)?;
        self.set_hdri(Some(panorama));
        Ok(())
    }

    pub(crate) fn apply_project_preset(
        &mut self, project: &mengervibes::math_graph::Project, preset: &mengervibes::math_graph::ProjectPreset,
    ) {
        self.restore_scene(&preset.legacy_values);
        self.preset_status = format!("Loaded {}", preset.name);
        self.apply_project_environment(project, &preset.environment);
    }

    pub(crate) fn apply_project_environment(
        &mut self, project: &mengervibes::math_graph::Project, environment: &mengervibes::math_graph::Environment,
    ) {
        use mengervibes::math_graph::Environment;
        self.set_hdri(None);
        match environment {
            Environment::Uniform => {}
            Environment::Missing { original } => self.hdri_status = format!("Project HDRI unavailable: {original}"),
            Environment::Embedded { resource } => {
                let result = (|| {
                    let asset = project.resources().get(resource).ok_or("Project HDRI unavailable")?;
                    hdri::Panorama::embedded(asset.bytes.clone())
                })();
                match result {
                    Ok(panorama) => self.set_hdri(Some(panorama)),
                    Err(error) => self.hdri_status = error,
                }
            }
        }
    }

    pub(crate) fn set_hdri(&mut self, panorama: Option<hdri::Panorama>) {
        self.hdri_input = panorama.as_ref().map(|asset| asset.path.to_string_lossy().into_owned()).unwrap_or_default();
        self.hdri_status = panorama.as_ref().map(|asset| {
            format!("Loaded {}", asset.path.file_name().unwrap_or_default().to_string_lossy())
        }).unwrap_or_default();
        self.hdri = panorama;
    }

    pub(crate) fn environment_texture(&self) -> Option<hdri::Environment> {
        if self.scene_frame.camera.is_some() {
            return hdri::Environment::for_scene(self.scene_frame.light_hdr.as_ref(), self.scene_frame.background_hdr.as_ref());
        }
        if self.lighting.environment == HDRI_ENVIRONMENT {
            self.hdri.as_ref().map(|asset| asset.texture.clone())
        } else {
            None
        }
    }

    pub(crate) fn preset_action(&mut self, action: preset_gallery::Action) {
        use preset_gallery::Action;
        let mut workspace = std::mem::take(&mut self.graph_workspace);
        match action {
            Action::Add => match workspace.add_preset(self) {
                Ok(id) => {
                    self.capture_slot = Some(id);
                    self.presets.show_last();
                    self.preset_status = "Preset added. Capturing preview…".into();
                }
                Err(error) => self.preset_status = format!("Add failed: {error}"),
            },
            Action::Load(id) => {
                if !workspace.load_preset(self, id) {
                    self.preset_status = "Could not apply the preset".into();
                }
            }
            Action::Update(id) => match workspace.update_preset(self, id) {
                Ok(()) => {
                    self.capture_slot = Some(id);
                    self.preset_status = "Preset updated".into();
                }
                Err(error) => self.preset_status = format!("Update failed: {error}"),
            },
            Action::Remove(id) => {
                self.preset_status = if workspace.remove_preset(id) { "Preset removed" } else { "Remove failed" }.into();
            }
            Action::Rename(id, name) => {
                self.preset_status = if workspace.rename_preset(id, name.trim().to_owned()) {
                    "Preset renamed"
                } else {
                    "Rename failed"
                }
                .into();
            }
            Action::Export(id) => {
                self.preset_status = workspace.export_preset_dialog(self, id);
            }
        }
        self.graph_workspace = workspace;
    }

    pub(crate) fn new_project(&mut self) {
        self.graph_workspace.discard_project();
        self.reset_to_defaults();
        // A new project starts with its own undo history.
        self.history = Default::default();
        self.history_actions.clear();
        self.observe_history(false);
        self.preset_status = "New project.".into();
    }

    pub(crate) fn reset_to_defaults(&mut self) {
        self.observe_history(false);
        let mut defaults = Self::default();
        if self.render_job.is_some() {
            defaults.output.progress = self.output.progress;
            defaults.output.status = std::mem::take(&mut self.output.status);
        }

        // Preserve the live app, saved presets, and Undo while restoring the working scene.
        *self = Self {
            graph_workspace: std::mem::take(&mut self.graph_workspace),
            about: std::mem::take(&mut self.about),
            startup: std::mem::take(&mut self.startup),
            event_proxy: self.event_proxy.take(),
            window: self.window.take(),
            renderer: self.renderer.take(),
            egui_ctx: self.egui_ctx.clone(),
            egui_state: self.egui_state.take(),
            presets: std::mem::take(&mut self.presets),
            preset_status: String::new(),
            render_job: self.render_job.take(),
            history: std::mem::take(&mut self.history),
            modifiers: self.modifiers,
            ..defaults
        };
        self.observe_history(false);
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    pub(crate) fn preset_values(&self) -> [f32; PRESET_VALUE_COUNT] {
        let c = &self.camera;
        let light = &self.lighting;
        let mut values = [0.0; PRESET_VALUE_COUNT];
        values[..35].copy_from_slice(&[
            c.position[0], c.position[1], c.position[2], c.yaw, c.pitch, c.speed,
            flag(self.slice.is_some()), self.slice.unwrap_or(0.0), self.power, self.fractal.value(),
            flag(self.diagnostic), self.material as f32, flag(self.ao), self.ao_strength, self.ao_radius,
            // Slots 18 and 20 retain the old AA settings for preset compatibility.
            self.exposure, self.normal_smoothing, self.quality, 0.0, self.distant_filter,
            1.0, light.color[0], light.color[1], light.color[2], light.roughness,
            light.metallic, light.light_color[0], light.light_color[1], light.light_color[2],
            light.azimuth, light.elevation, light.intensity, light.environment_strength, c.roll, self.still_samples as f32,
        ]);
        // Keep the former DOF contrast slot so existing preset fields retain their positions.
        values[35..44].copy_from_slice(&self.effects.preset());
        // Slots 44 and 45 retain the layout for legacy DOF contrast and matcap rotation.
        values[44..48].copy_from_slice(&[1.0, 0.0, c.look_roll, self.contrast]);
        values[48..52].copy_from_slice(&self.mandelbox_parameters.values());
        values[52..55].copy_from_slice(&self.mandelbulb_parameters.values());
        values[55..60].copy_from_slice(&self.menger_parameters.values());
        values[60..63].copy_from_slice(&self.background_color);
        values[63..79].copy_from_slice(&self.mutation.values());
        let base_folds = self.fold_parameters.values();
        let mutation_folds = self.mutation.fold_parameters.values();
        values[79..87].copy_from_slice(&base_folds[..8]);
        values[87..95].copy_from_slice(&mutation_folds[..8]);
        values[95..99].copy_from_slice(&base_folds[8..]);
        values[99..103].copy_from_slice(&mutation_folds[8..]);
        values[BASE_PRESET_FIELDS] = self.extra_mutations.len() as f32;
        for (stage, output) in self.extra_mutations.iter()
            .zip(values[BASE_PRESET_FIELDS + 1..].chunks_exact_mut(MUTATION_PRESET_FIELDS))
        {
            output.copy_from_slice(&stage.stacked_preset_values());
        }
        values[CASCADE_PRESET_FIELDS] = 1.0; // Former blend mode, retained for preset compatibility.
        values[CASCADE_PRESET_FIELDS + 1] = self.base_weight;
        values[PRESET_LIGHT_FLAGS..PRESET_ENVIRONMENT_FIELDS].copy_from_slice(&[flag(light.enabled), flag(light.shadows)]);
        values[PRESET_ENVIRONMENT_FIELDS..PRESET_ENVIRONMENT_FIELDS + 3].copy_from_slice(&light.environment_color);
        values[PRESET_ENVIRONMENT_FIELDS + 3] = light.angular_radius;
        values[PRESET_PATH_FIELDS..PRESET_MOVING_SAMPLES].copy_from_slice(&light.path_preset());
        values[PRESET_MOVING_SAMPLES] = self.moving_samples as f32;
        values[PRESET_MOVING_BOUNCES] = self.moving_bounces as f32;
        values[PRESET_SURFACE_FIELDS..PRESET_PRINCIPLED_FIELDS].copy_from_slice(&self.material_settings);
        values[PRESET_PRINCIPLED_FIELDS..PRESET_PRINCIPLED_FIELDS + 8].copy_from_slice(&self.material_finish.values());
        values[PRESET_PRINCIPLED_FIELDS + 8..PRESET_MATCAP_FIELDS].copy_from_slice(&self.custom_finish.values());
        values[PRESET_MATCAP_FIELDS..PRESET_SIERPINSKI_FIELDS].copy_from_slice(&self.matcap.values());
        values[PRESET_SIERPINSKI_FIELDS] = self.sierpinski.depth as f32;
        values[PRESET_ORBIT_DEPTH_FIELDS..PRESET_ORBIT_DEPTH_FIELDS + 4].copy_from_slice(&self.orbit_depths.values());
        values[PRESET_FOUR_BRANCH_FIELDS..PRESET_FOUR_BRANCH_FIELDS + 4].copy_from_slice(&self.four_branch.values());
        for (index, stage) in std::iter::once(&self.mutation).chain(&self.extra_mutations).enumerate()
        {
            values[PRESET_SIERPINSKI_FIELDS + 1 + index] = stage.sierpinski.depth as f32;
            let offset = PRESET_ORBIT_DEPTH_FIELDS + 4 * (index + 1);
            values[offset..offset + 4].copy_from_slice(&stage.orbit_depths.values());
            let offset = PRESET_FOUR_BRANCH_FIELDS + 4 * (index + 1);
            values[offset..offset + 4].copy_from_slice(&stage.four_branch.values());
        }
        values[PRESET_BOKEH_FIELDS..].copy_from_slice(&self.effects.bokeh());
        values
    }

    pub(crate) fn load_preset(&mut self, path: impl AsRef<std::path::Path>) -> bool {
        let result = std::fs::read_to_string(path).map_err(|e| e.to_string())
            .and_then(|text| legacy_preset::parse(&text));
        match result {
            Ok((v, hdri)) => {
                self.restore_scene(&v);
                self.preset_status = "Preset loaded".into();
                if let Some(path) = hdri {
                    if !self.hdri.as_ref().is_some_and(|asset| asset.path == path) {
                        self.set_hdri(None);
                        if let Err(error) = self.load_hdri(&path) {
                            self.hdri_input = path.to_string_lossy().into_owned();
                            self.hdri_status = format!("HDRI load failed: {error}");
                            self.preset_status = "Preset loaded with a uniform environment. HDRI unavailable.".into();
                        }
                    }
                } else {
                    self.set_hdri(None);
                }
                true
            }
            Err(e) => {
                self.preset_status = format!("Load failed: {e}");
                false
            }
        }
    }

    pub(crate) fn restore_formula(&mut self, v: &[f32]) {
        self.slice = (v[6] != 0.0).then_some(v[7].clamp(-2.0, 2.0)); self.power = v[8].clamp(2.0, 23.0); self.fractal = match (v.len(), Fractal::from_value(v[9])) {
            (58.., Some(Fractal::Menger)) => Fractal::Menger,
            (95.., Some(formula @ (Fractal::Kifs | Fractal::AmazingSurface))) => formula,
            (BASE_PRESET_FIELDS.., Some(Fractal::PseudoKleinian)) => Fractal::PseudoKleinian,
            (PRESET_FOUR_BRANCH_FIELDS.., Some(Fractal::Sierpinski)) => Fractal::Sierpinski,
            (PRESET_BOKEH_FIELDS.., Some(Fractal::FourBranch)) => Fractal::FourBranch,
            (_, Some(Fractal::Mandelbulb)) => Fractal::Mandelbulb,
            _ => Fractal::Mandelbox,
        };
        self.mandelbox_parameters = MandelboxParameters::from_preset(v.get(48..52).unwrap_or_default());
        self.mandelbulb_parameters = MandelbulbParameters::from_preset(v.get(52..55).unwrap_or_default());
        self.menger_parameters = MengerParameters::from_preset(v.get(55..v.len().min(60)).unwrap_or_default());
        self.mutation = MutationStage::from_preset(v.get(63..v.len().min(79)).unwrap_or_default());
        self.sierpinski = SierpinskiParameters::from_preset(v.get(PRESET_SIERPINSKI_FIELDS));
        self.mutation.sierpinski = SierpinskiParameters::from_preset(v.get(PRESET_SIERPINSKI_FIELDS + 1));
        self.orbit_depths = OrbitDepths::from_preset(v.get(PRESET_ORBIT_DEPTH_FIELDS..PRESET_ORBIT_DEPTH_FIELDS + 4));
        self.mutation.orbit_depths = OrbitDepths::from_preset(v.get(PRESET_ORBIT_DEPTH_FIELDS + 4..PRESET_ORBIT_DEPTH_FIELDS + 8));
        self.four_branch = FourBranchParameters::from_preset(v.get(PRESET_FOUR_BRANCH_FIELDS..PRESET_FOUR_BRANCH_FIELDS + 4));
        self.mutation.four_branch = FourBranchParameters::from_preset(v.get(PRESET_FOUR_BRANCH_FIELDS + 4..PRESET_FOUR_BRANCH_FIELDS + 8));
        self.fold_parameters = FoldParameters::from_preset(v.get(79..87).unwrap_or_default(), v.get(95..99).unwrap_or_default());
        self.mutation.fold_parameters = FoldParameters::from_preset(v.get(87..95).unwrap_or_default(), v.get(99..103).unwrap_or_default());
        let count = v.get(BASE_PRESET_FIELDS).copied().unwrap_or(0.0) as usize;
        self.extra_mutations = v.get(BASE_PRESET_FIELDS + 1..).unwrap_or_default()
            .chunks_exact(MUTATION_PRESET_FIELDS).take(count.min(MAX_MUTATIONS - 1)).enumerate().map(|(index, values)| {
                let mut stage = MutationStage::from_preset(&values[..16]);
                stage.fold_parameters = FoldParameters::from_preset(&values[16..24], &values[24..]);
                stage.sierpinski = SierpinskiParameters::from_preset(v.get(PRESET_SIERPINSKI_FIELDS + 2 + index));
                let offset = PRESET_ORBIT_DEPTH_FIELDS + 4 * (index + 2);
                stage.orbit_depths = OrbitDepths::from_preset(v.get(offset..offset + 4));
                let offset = PRESET_FOUR_BRANCH_FIELDS + 4 * (index + 2);
                stage.four_branch = FourBranchParameters::from_preset(v.get(offset..offset + 4));
                stage
            }).collect();
        self.base_weight = v.get(CASCADE_PRESET_FIELDS + 1).copied().unwrap_or(1.0).clamp(0.0, 1.0);
    }

    pub(crate) fn restore_scene(&mut self, v: &[f32]) {
        self.camera.position = [v[0], v[1], v[2]]; self.camera.velocity = [0.0; 3]; self.camera.yaw = v[3]; self.camera.speed = v[5].clamp(0.001, 100.0);
        self.restore_formula(v);
        self.diagnostic = v[10] != 0.0; self.material = (v[11] as u32).min(MATCAP_MATERIAL); self.ao = v[12] != 0.0; self.ao_strength = v[13].clamp(*AO_STRENGTH_RANGE.start(), *AO_STRENGTH_RANGE.end()); self.ao_radius = v[14].clamp(*AO_RADIUS_RANGE.start(), *AO_RADIUS_RANGE.end()); self.exposure = v[15].clamp(-5.0, 5.0); self.normal_smoothing = v[16].clamp(*SMOOTHNESS.start(), *SMOOTHNESS.end()); self.quality = v.get(17).copied().unwrap_or(1.0).clamp(*DETAIL_QUALITY.start(), *DETAIL_QUALITY.end()); self.distant_filter = v.get(19).copied().unwrap_or(2.0).clamp(0.5, 4.0);
        if v.len() >= 33 {
            self.lighting = Lighting { color: [v[21].clamp(0.0,1.0), v[22].clamp(0.0,1.0), v[23].clamp(0.0,1.0)], roughness: v[24].clamp(0.05,1.0), metallic: v[25].clamp(0.0,1.0), light_color: [v[26].clamp(0.0,1.0),v[27].clamp(0.0,1.0),v[28].clamp(0.0,1.0)], azimuth: v[29].clamp(-std::f32::consts::PI,std::f32::consts::PI), elevation: v[30].clamp(-1.55,1.55), intensity: v[31].clamp(0.0,10.0), ..Lighting::default() };
        } else {
            self.lighting = Lighting::default();
        }
        self.lighting.enabled = v.get(PRESET_LIGHT_FLAGS).copied().unwrap_or(1.0) != 0.0;
        self.lighting.shadows = v.get(PRESET_LIGHT_FLAGS + 1).copied().unwrap_or(0.0) != 0.0;
        if let Some([r, g, b, radius]) = v.get(PRESET_ENVIRONMENT_FIELDS..PRESET_PATH_FIELDS) {
            self.lighting.environment_color = [r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)];
            self.lighting.angular_radius = radius.clamp(*LIGHT_ANGULAR_RADIUS.start(), *LIGHT_ANGULAR_RADIUS.end());
        }
        if let Some([enabled, environment, rotation, bounces, visible, diffuse]) = v.get(PRESET_PATH_FIELDS..PRESET_MOVING_SAMPLES) {
            self.lighting.path_traced = *enabled != 0.0;
            self.lighting.environment = (*environment as usize).min(ENVIRONMENT_NAMES.len() - 1);
            self.lighting.environment_rotation = rotation.clamp(-180.0, 180.0);
            self.lighting.bounces = (*bounces as u32).clamp(1, 8);
            self.lighting.show_environment = *visible != 0.0;
            if self.lighting.path_traced && v.len() < PRESET_PRINCIPLED_FIELDS {
                self.material = if *diffuse != 0.0 { DIFFUSE_GRAY_MATERIAL } else { STANDARD_MATERIAL };
            }
        }
        if let Some(&strength) = v.get(32) {
            self.lighting.environment_strength = strength.clamp(0.0, self.lighting.environment_intensity_max());
        }
        self.material_settings = LEGACY_MATERIAL_DEFAULTS.get(self.material as usize).copied().unwrap_or(DIFFUSE_DEFAULTS);
        if let Some([r, g, b, roughness, metallic]) = v.get(PRESET_SURFACE_FIELDS..PRESET_PRINCIPLED_FIELDS) {
            self.material_settings = [r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0),
                roughness.clamp(0.05, 1.0), metallic.clamp(0.0, 1.0)];
        }
        self.material_finish = SurfaceFinish::from_values(v.get(PRESET_PRINCIPLED_FIELDS..PRESET_PRINCIPLED_FIELDS + 8).unwrap_or_default());
        self.custom_finish = SurfaceFinish::from_values(v.get(PRESET_PRINCIPLED_FIELDS + 8..PRESET_MATCAP_FIELDS).unwrap_or_default());
        self.matcap = MatcapMaterial::from_values(v.get(PRESET_MATCAP_FIELDS..PRESET_SIERPINSKI_FIELDS).unwrap_or_default());
        if !MATERIALS.iter().any(|(id, _)| *id == self.material) {
            let [r, g, b, roughness, metallic] = self.material_settings;
            self.lighting.color = [r, g, b];
            self.lighting.roughness = roughness;
            self.lighting.metallic = metallic;
            self.custom_finish = std::mem::take(&mut self.material_finish);
            self.select_material(STANDARD_MATERIAL);
        }
        self.moving_samples = match v.get(PRESET_MOVING_SAMPLES).copied() {
            Some(2.0) => 2,
            Some(4.0) => 4,
            _ => 1,
        };
        self.moving_bounces = (v.get(PRESET_MOVING_BOUNCES).copied().unwrap_or(1.0) as u32).clamp(1, 8);
        self.camera.roll = v.get(33).copied().unwrap_or(0.0).clamp(-std::f32::consts::PI, std::f32::consts::PI);
        let pitch_limit = if v.len() >= 47 && self.camera.roll != 0.0 { std::f32::consts::FRAC_PI_2 } else { 1.55 };
        self.camera.pitch = v[4].clamp(-pitch_limit, pitch_limit);
        self.camera.look_roll = v.get(46).copied().unwrap_or(0.0)
            .clamp(-std::f32::consts::TAU, std::f32::consts::TAU);
        if self.camera.roll == 0.0 { self.camera.look_roll = 0.0; }
        // Reuse the old stationary sample count. A disabled legacy toggle used the default in path-traced mode.
        let samples = v.get(34).copied().unwrap_or(DEFAULT_VIEWPORT_SAMPLES as f32) as u32;
        self.still_samples = if v.get(20) != Some(&0.0) && (1..=MAX_SAMPLES).contains(&samples) {
            samples
        } else {
            DEFAULT_VIEWPORT_SAMPLES
        };
        self.effects = CameraEffects::from_preset(v.get(35..v.len().min(44)).unwrap_or_default());
        self.effects.restore_bokeh(v.get(PRESET_BOKEH_FIELDS..).unwrap_or_default());
        let legacy_contrast = if self.effects.dof_enabled && self.effects.aperture > 0.0 {
            v.get(44).copied().unwrap_or(1.12)
        } else {
            1.0
        };
        self.contrast = v.get(47).copied().unwrap_or(legacy_contrast)
            .clamp(*CONTRAST_RANGE.start(), *CONTRAST_RANGE.end());
        self.background_color = match v.get(60..63) {
            Some([r, g, b]) => [r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)],
            _ => DEFAULT_BACKGROUND,
        };
        self.picking_focus = false;
        self.focus_status.clear();
    }
}
