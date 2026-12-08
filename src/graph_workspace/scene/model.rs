// SPDX-License-Identifier: GPL-3.0-only

use super::*;

impl SceneGraph {
    pub(in crate::graph_workspace) fn from_app(app: &App, field: Option<Id>) -> Self {
        let lighting = &app.lighting;
        let world = Environment {
            color: lighting.environment_color,
            strength: lighting.environment_strength,
            exposure: 0.0,
            rotation: lighting.environment_rotation,
            studio: lighting.environment,
            embedded: lighting.environment == crate::HDRI_ENVIRONMENT,
            texture: None,
            display_color: false,
            background_socket: false,
            saturation: lighting.environment_saturation,
        };
        let mut background = if lighting.show_environment {
            world.clone()
        } else {
            Environment {
                color: app.background_color,
                strength: 1.0,
                exposure: 0.0,
                rotation: 0.0,
                studio: 0,
                embedded: false,
                texture: None,
                display_color: false,
                background_socket: false,
                saturation: 1.0,
            }
        };
        background.background_socket = true;
        background.saturation = 1.0;
        let defaults = BTreeMap::from([
            (Slot::Field, Value::Field(field)),
            (
                Slot::Camera,
                Value::Camera(CameraNode {
                    camera: app.camera.clone(),
                    optics: app.effects.clone(),
                    ortho_scale: None,
                    passepartout: None,
                    lock_camera_to_view: true,
                    render_region: false,
                }),
            ),
            (Slot::Background, Value::Environment(background)),
            (Slot::Environment, Value::Environment(world)),
            (Slot::Lighting, Value::Lighting(Light::capture(app))),
            (Slot::Material, Value::Material(Material::capture(app))),
            (
                Slot::Film,
                Value::Film(Film {
                    size: [app.output.width, app.output.height],
                    crop: [0.0, 0.0, 1.0, 1.0],
                    transparent: false,
                    effects: None,
                    exposure: Some(app.exposure),
                }),
            ),
            (Slot::Render, Value::Render(Render::capture(app))),
            (
                Slot::Color,
                Value::Color {
                    exposure: app.exposure,
                    contrast: app.contrast,
                    reinhard: false,
                    grade: None,
                },
            ),
            (Slot::Precision, Value::Precision(Precision::Auto)),
        ]);
        Self {
            defaults,
            links: BTreeMap::new(),
            nodes: Vec::new(),
            output: [230.0, 55.0],
        }
    }

    pub(in crate::graph_workspace) fn from_legacy_preset(app: &App, field: Id, field_name: &str) -> Self {
        let mut graph = Self::from_app(app, Some(field));
        let legacy_world_background = app.lighting.show_environment
            && (app.lighting.path_traced
                || (app.lighting.environment == crate::HDRI_ENVIRONMENT && app.hdri.is_some()));
        if !legacy_world_background {
            graph.defaults.insert(
                Slot::Background,
                Value::Environment(Environment {
                    color: app.background_color,
                    strength: 1.0,
                    exposure: 0.0,
                    rotation: 0.0,
                    studio: 0,
                    embedded: false,
                    texture: None,
                    display_color: true,
                    background_socket: true,
                    saturation: 1.0,
                }),
            );
        }
        graph.output = [454.0, 62.0];
        for (index, slot) in Slot::ALL
            .into_iter()
            .filter(|slot| *slot != Slot::Precision)
            .enumerate()
        {
            let id = Id::new_v4();
            let name = if slot == Slot::Field {
                field_name
            } else {
                slot.label()
            };
            graph.nodes.push(Node {
                id,
                name: name.into(),
                value: graph.defaults[&slot].clone(),
                position: [
                    if index < 5 { 238.0 } else { 24.0 },
                    16.0 + (index % 5) as f32 * 70.0,
                ],
            });
            graph.links.insert(slot, id);
        }
        graph
    }

    pub(super) fn node(&self, id: Id) -> Option<&Node> {
        self.nodes.iter().find(|node| node.id == id)
    }

    pub(super) fn value(&self, slot: Slot) -> Option<&Value> {
        self.links
            .get(&slot)
            .and_then(|id| self.node(*id))
            .map(|node| &node.value)
            .filter(|value| value.accepts(slot))
            .or_else(|| self.defaults.get(&slot))
    }

    pub(super) fn camera_mut(&mut self) -> Option<&mut CameraNode> {
        let index = self.links.get(&Slot::Camera).and_then(|id| {
            self.nodes
                .iter()
                .position(|node| node.id == *id && matches!(node.value, Value::Camera(_)))
        });
        let value = match index {
            Some(index) => &mut self.nodes[index].value,
            None => self.defaults.get_mut(&Slot::Camera)?,
        };
        match value {
            Value::Camera(camera) => Some(camera),
            _ => None,
        }
    }

    pub(super) fn update_locked_camera_pose(&mut self, view: &Camera) {
        if let Some(camera) = self
            .camera_mut()
            .filter(|camera| camera.lock_camera_to_view)
        {
            camera.camera.copy_pose_from(view);
        }
    }

    pub(in crate::graph_workspace) fn field(&self) -> Option<Id> {
        match self.value(Slot::Field) {
            Some(Value::Field(field)) => *field,
            _ => None,
        }
    }

    pub(in crate::graph_workspace) fn default_field(&self) -> Option<Id> {
        match self.defaults.get(&Slot::Field) {
            Some(Value::Field(field)) => *field,
            _ => None,
        }
    }

    pub(in crate::graph_workspace) fn set_default_field(&mut self, field: Id) {
        self.defaults.insert(Slot::Field, Value::Field(Some(field)));
    }

    pub(in crate::graph_workspace) fn set_field(&mut self, field: Option<Id>) {
        if let Some(id) = self.links.get(&Slot::Field)
            && let Some(node) = self.nodes.iter_mut().find(|node| node.id == *id)
        {
            node.value = Value::Field(field);
        } else {
            self.defaults.insert(Slot::Field, Value::Field(field));
        }
    }

    pub(in crate::graph_workspace) fn field_ids(&self) -> impl Iterator<Item = Id> + '_ {
        self.defaults
            .values()
            .chain(self.nodes.iter().map(|node| &node.value))
            .filter_map(|value| {
                if let Value::Field(field) = value {
                    *field
                } else {
                    None
                }
            })
    }

    pub(in crate::graph_workspace) fn remap_field(&mut self, before: Id, after: Option<Id>) {
        for value in self
            .defaults
            .values_mut()
            .chain(self.nodes.iter_mut().map(|node| &mut node.value))
        {
            if matches!(value, Value::Field(Some(id)) if *id == before) {
                *value = Value::Field(after);
            }
        }
    }

    pub(super) fn resolve_environment(
        &self,
        slot: Slot,
        app: &App,
        cache: &mut AssetCache,
    ) -> ([f32; 3], usize, f32, f32, Option<hdri::Environment>) {
        let Some(Value::Environment(settings)) = self.value(slot) else {
            return ([0.0; 3], 0, 0.0, 1.0, None);
        };
        let texture = settings
            .texture
            .and_then(|id| self.node(id))
            .and_then(|node| {
                if let Value::Texture(texture) = &node.value {
                    Some(texture)
                } else {
                    None
                }
            });
        let rotation = settings.rotation + texture.map_or(0.0, |texture| texture.rotation);
        let hdr = if let Some(texture) = texture {
            cache.texture(&texture.path)
        } else if settings.embedded {
            app.hdri.as_ref().map(|asset| asset.texture.clone())
        } else {
            None
        };
        let missing_panorama = hdr.is_none()
            && (texture.is_some() || settings.embedded || settings.studio == crate::HDRI_ENVIRONMENT);
        let studio = if hdr.is_some() {
            crate::HDRI_ENVIRONMENT
        } else if settings.studio < crate::HDRI_ENVIRONMENT {
            settings.studio
        } else {
            0
        };
        let strength = settings.strength * settings.exposure.clamp(-16.0, 16.0).exp2();
        let strength = if missing_panorama && slot == Slot::Environment {
            strength.min(0.25)
        } else {
            strength
        };
        (
            if hdr.is_some() && texture.is_some() {
                [1.0; 3]
            } else {
                settings.color
            },
            studio,
            rotation,
            strength,
            hdr,
        )
    }

    pub(in crate::graph_workspace) fn apply(&self, app: &mut App, cache: &mut AssetCache) {
        let view_camera = app.scene_frame.view_camera;
        let mut frame = SceneFrame {
            view_camera,
            ..Default::default()
        };
        if let Some(Value::Camera(camera)) = self.value(Slot::Camera) {
            let fog = [app.effects.fog_density, app.effects.fog_start];
            let fog_color = app.effects.fog_color;
            app.effects = camera.optics.clone();
            [app.effects.fog_density, app.effects.fog_start] = fog;
            app.effects.fog_color = fog_color;
            frame.camera = Some(camera.clone());
        }
        if let Some(Value::Lighting(light)) = self.value(Slot::Lighting) {
            light.apply(app);
        }
        if let Some(Value::Material(material)) = self.value(Slot::Material) {
            material.apply(app);
        }
        if let Some(Value::Render(render)) = self.value(Slot::Render) {
            render.apply(app);
        }
        if let Some(Value::Film(film)) = self.value(Slot::Film) {
            [app.output.width, app.output.height] = film.size.map(|size| size.clamp(64, 8192));
            let mut film = film.clone();
            for axis in 0..2 {
                film.crop[axis] = film.crop[axis].clamp(0.0, 0.99);
                film.crop[axis + 2] = film.crop[axis + 2].clamp(film.crop[axis] + 0.01, 1.0);
            }
            frame.film = Some(film);
        }
        if let Some(Value::Precision(precision)) = self.value(Slot::Precision) {
            frame.precision = *precision;
        }
        if let Some(Value::Color {
            exposure,
            contrast,
            reinhard,
            grade,
        }) = self.value(Slot::Color)
        {
            app.exposure = frame
                .film
                .as_ref()
                .and_then(|film| film.exposure)
                .unwrap_or(*exposure);
            app.contrast = *contrast;
            frame.grade = grade
                .clone()
                .unwrap_or_else(|| crate::color_management::Grade::from_legacy(*reinhard));
        }
        let (color, environment, rotation, strength, light_hdr) =
            self.resolve_environment(Slot::Environment, app, cache);
        app.lighting.environment_color = color;
        app.lighting.environment = environment;
        app.lighting.environment_rotation = rotation;
        app.lighting.environment_strength = strength;
        app.lighting.environment_saturation = match self.value(Slot::Environment) {
            Some(Value::Environment(settings)) => settings.saturation.clamp(0.0, 1.0),
            _ => 1.0,
        };
        app.lighting.show_environment = false;
        frame.light_hdr = light_hdr;
        let (color, studio, rotation, strength, background_hdr) =
            self.resolve_environment(Slot::Background, app, cache);
        app.background_color = color.map(|channel| channel * strength);
        frame.background_hdr = background_hdr;
        frame.background_rotation = rotation;
        frame.background_gain = strength;
        frame.background_studio = studio;
        frame.background_display_color = matches!(
            self.value(Slot::Background), Some(Value::Environment(env))
                if env.display_color && env.texture.is_none() && studio == 0
        );
        app.scene_frame = frame;
    }
}
