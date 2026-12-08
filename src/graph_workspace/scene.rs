// SPDX-License-Identifier: GPL-3.0-only

use std::{collections::BTreeMap, path::PathBuf};

use egui::{Color32, Pos2, Rect, Sense, Stroke, Ui, Vec2, pos2, vec2};
use mengervibes::math_graph::{Edit, Id, OutputContract};
use serde::{Deserialize, Serialize};

use super::GraphWorkspace;
use crate::{
    App, Camera, CameraEffects, Lighting, MatcapMaterial, OutputSettings, SurfaceFinish, hdri,
};

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Slot {
    Field,
    Camera,
    Background,
    Environment,
    Material,
    Lighting,
    Film,
    Render,
    Color,
    Precision,
}

impl Slot {
    const ALL: [Self; 10] = [
        Self::Field,
        Self::Camera,
        Self::Background,
        Self::Environment,
        Self::Material,
        Self::Lighting,
        Self::Film,
        Self::Render,
        Self::Color,
        Self::Precision,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Field => "Field",
            Self::Camera => "Camera",
            Self::Background => "Background",
            Self::Environment => "Environment Lighting",
            Self::Material => "Material",
            Self::Lighting => "Lighting",
            Self::Film => "Film",
            Self::Render => "Render Settings",
            Self::Color => "Color Management",
            Self::Precision => "Precision",
        }
    }

    fn socket_color(self) -> Color32 {
        let [r, g, b] = match self {
            Self::Field => [104, 206, 163],
            Self::Camera => [109, 179, 243],
            Self::Background => [233, 146, 172],
            Self::Environment => [226, 185, 113],
            Self::Material => [229, 128, 119],
            Self::Lighting => [224, 219, 122],
            Self::Film => [105, 204, 223],
            Self::Render => [147, 157, 243],
            Self::Color => [219, 133, 225],
            Self::Precision => [177, 190, 210],
        };
        Color32::from_rgb(r, g, b)
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct CameraNode {
    pub camera: Camera,
    pub optics: CameraEffects,
    pub ortho_scale: Option<f32>,
    #[serde(default)]
    pub passepartout: Option<bool>,
    #[serde(default)]
    pub lock_camera_to_view: bool,
    #[serde(default)]
    pub render_region: bool,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Environment {
    color: [f32; 3],
    strength: f32,
    exposure: f32,
    rotation: f32,
    // Zero is uniform. Other values preserve the existing studio lighting profiles.
    studio: usize,
    embedded: bool,
    texture: Option<Id>,
    #[serde(default)]
    display_color: bool,
    #[serde(default)]
    background_socket: bool,
    /// Saturation of the light this environment casts (Environment Lighting only); 1 keeps it.
    #[serde(default = "crate::full_saturation")]
    saturation: f32,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Texture {
    path: PathBuf,
    rotation: f32,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Film {
    size: [u32; 2],
    pub crop: [f32; 4],
    pub transparent: bool,
    #[serde(default)]
    effects: Option<Id>,
    #[serde(default)]
    exposure: Option<f32>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Material {
    kind: u32,
    values: [f32; 5],
    finish: SurfaceFinish,
    custom: SurfaceFinish,
    matcap: MatcapMaterial,
    standard: [f32; 5],
}

impl Material {
    fn capture(app: &App) -> Self {
        let [r, g, b] = app.lighting.color;
        Self {
            kind: app.material,
            values: app.material_settings,
            finish: app.material_finish.clone(),
            custom: app.custom_finish.clone(),
            matcap: app.matcap.clone(),
            standard: [r, g, b, app.lighting.roughness, app.lighting.metallic],
        }
    }

    fn apply(&self, app: &mut App) {
        app.material = self.kind;
        app.material_settings = self.values;
        app.material_finish = self.finish.clone();
        app.custom_finish = self.custom.clone();
        app.matcap = self.matcap.clone();
        let [r, g, b, roughness, metallic] = self.standard;
        app.lighting.color = [r, g, b];
        app.lighting.roughness = roughness;
        app.lighting.metallic = metallic;
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Light {
    settings: Lighting,
    ao: bool,
    ao_strength: f32,
    ao_radius: f32,
    fog: [f32; 5],
}

impl Light {
    fn capture(app: &App) -> Self {
        let [r, g, b] = app.effects.fog_color;
        Self {
            settings: app.lighting.clone(),
            ao: app.ao,
            ao_strength: app.ao_strength,
            ao_radius: app.ao_radius,
            fog: [app.effects.fog_density, app.effects.fog_start, r, g, b],
        }
    }

    fn apply(&self, app: &mut App) {
        app.lighting = self.settings.clone();
        app.ao = self.ao;
        app.ao_strength = self.ao_strength;
        app.ao_radius = self.ao_radius;
        let [density, start, r, g, b] = self.fog;
        app.effects.fog_density = density;
        app.effects.fog_start = start;
        app.effects.fog_color = [r, g, b];
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Render {
    output: OutputSettings,
    sampling: crate::pixel_sampling::PixelSampling,
    path_traced: bool,
    bounces: u32,
    quality: f32,
    smoothness: f32,
    distant: f32,
    diagnostic: bool,
}

impl Render {
    fn capture(app: &App) -> Self {
        let mut output = app.output.clone();
        output.status.clear();
        output.progress = 0.0;
        Self {
            output,
            sampling: app.pixel_sampling,
            path_traced: app.lighting.path_traced,
            bounces: app.lighting.bounces,
            quality: app.quality,
            smoothness: app.normal_smoothing,
            distant: app.distant_filter,
            diagnostic: app.diagnostic,
        }
    }

    fn apply(&self, app: &mut App) {
        app.output.samples = self
            .output
            .samples
            .clamp(1, crate::MAX_SAMPLES);
        app.output.device = self.output.device;
        app.output.cpu_threads = self.output.cpu_threads;
        app.output.denoise = self.output.denoise;
        app.output.time_limit = self.output.time_limit;
        app.pixel_sampling = self.sampling;
        app.lighting.path_traced = self.path_traced;
        app.lighting.bounces = self.bounces.clamp(1, 8);
        app.quality = self.quality;
        app.normal_smoothing = self.smoothness;
        app.distant_filter = self.distant;
        app.diagnostic = self.diagnostic;
    }
}

#[derive(Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Precision {
    #[default]
    Auto,
    Fp32,
    Fp64,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "settings", rename_all = "snake_case")]
enum Value {
    Field(Option<Id>),
    Camera(CameraNode),
    Environment(Environment),
    Texture(Texture),
    Material(Material),
    Lighting(Light),
    Film(Film),
    Render(Render),
    Color {
        exposure: f32,
        contrast: f32,
        reinhard: bool,
        #[serde(default)]
        grade: Option<crate::color_management::Grade>,
    },
    Precision(Precision),
    Effects,
}

impl Value {
    fn accepts(&self, slot: Slot) -> bool {
        matches!(
            (self, slot),
            (Self::Field(_), Slot::Field)
                | (Self::Camera(_), Slot::Camera)
                | (Self::Environment(_), Slot::Background | Slot::Environment)
                | (Self::Material(_), Slot::Material)
                | (Self::Lighting(_), Slot::Lighting)
                | (Self::Film(_), Slot::Film)
                | (Self::Render(_), Slot::Render)
                | (Self::Color { .. }, Slot::Color)
                | (Self::Precision(_), Slot::Precision)
        )
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Node {
    id: Id,
    name: String,
    value: Value,
    position: [f32; 2],
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct SceneGraph {
    defaults: BTreeMap<Slot, Value>,
    links: BTreeMap<Slot, Id>,
    nodes: Vec<Node>,
    output: [f32; 2],
}

#[derive(Clone, Copy, PartialEq)]
enum Selected {
    Output,
    Node(Id),
}

#[derive(Clone)]
enum Add {
    Value(Value),
    Fractal(crate::Fractal),
}

#[derive(Default)]
pub(super) struct SceneView {
    pub(super) dragging_node: bool,
    selected: Option<Selected>,
    wire: Option<Id>,
    offset: Vec2,
    zoom: Option<f32>,
    library_width: Option<f32>,
    library_hidden: bool,
    pub(super) wire_area: Option<Id>,
}

#[derive(Clone, Default, PartialEq)]
pub(crate) struct SceneFrame {
    pub camera: Option<CameraNode>,
    pub film: Option<Film>,
    pub precision: Precision,
    pub grade: crate::color_management::Grade,
    pub view_camera: bool,
    pub background_hdr: Option<hdri::Environment>,
    pub light_hdr: Option<hdri::Environment>,
    pub background_rotation: f32,
    pub background_gain: f32,
    pub background_studio: usize,
    pub background_display_color: bool,
}

#[derive(Default)]
pub(super) struct AssetCache {
    assets: BTreeMap<PathBuf, Result<hdri::Environment, String>>,
}

impl AssetCache {
    fn texture(&mut self, path: &PathBuf) -> Option<hdri::Environment> {
        if path.as_os_str().is_empty() {
            return None;
        }
        self.assets
            .entry(path.clone())
            .or_insert_with(|| {
                hdri::Panorama::load(path)
                    .map(|asset| asset.texture)
            })
            .as_ref()
            .ok()
            .cloned()
    }
}

impl SceneGraph {
    pub(super) fn from_app(app: &App, field: Option<Id>) -> Self {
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

    pub(super) fn from_legacy_preset(app: &App, field: Id, field_name: &str) -> Self {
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

    fn node(&self, id: Id) -> Option<&Node> {
        self.nodes.iter().find(|node| node.id == id)
    }

    fn value(&self, slot: Slot) -> Option<&Value> {
        self.links
            .get(&slot)
            .and_then(|id| self.node(*id))
            .map(|node| &node.value)
            .filter(|value| value.accepts(slot))
            .or_else(|| self.defaults.get(&slot))
    }

    fn camera_mut(&mut self) -> Option<&mut CameraNode> {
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

    fn update_locked_camera_pose(&mut self, view: &Camera) {
        if let Some(camera) = self
            .camera_mut()
            .filter(|camera| camera.lock_camera_to_view)
        {
            camera.camera.copy_pose_from(view);
        }
    }

    pub(super) fn field(&self) -> Option<Id> {
        match self.value(Slot::Field) {
            Some(Value::Field(field)) => *field,
            _ => None,
        }
    }

    pub(super) fn default_field(&self) -> Option<Id> {
        match self.defaults.get(&Slot::Field) {
            Some(Value::Field(field)) => *field,
            _ => None,
        }
    }

    pub(super) fn set_default_field(&mut self, field: Id) {
        self.defaults.insert(Slot::Field, Value::Field(Some(field)));
    }

    pub(super) fn set_field(&mut self, field: Option<Id>) {
        if let Some(id) = self.links.get(&Slot::Field)
            && let Some(node) = self.nodes.iter_mut().find(|node| node.id == *id)
        {
            node.value = Value::Field(field);
        } else {
            self.defaults.insert(Slot::Field, Value::Field(field));
        }
    }

    pub(super) fn field_ids(&self) -> impl Iterator<Item = Id> + '_ {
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

    pub(super) fn remap_field(&mut self, before: Id, after: Option<Id>) {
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

    fn resolve_environment(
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

    pub(super) fn apply(&self, app: &mut App, cache: &mut AssetCache) {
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

    fn add(&mut self, name: &str, value: Value, position: Pos2, view: &mut SceneView) {
        let id = Id::new_v4();
        self.nodes.push(Node {
            id,
            name: name.into(),
            value,
            position: [position.x, position.y],
        });
        view.selected = Some(Selected::Node(id));
    }

    fn output_color(node: &Node, links: &BTreeMap<Slot, Id>) -> Color32 {
        match &node.value {
            Value::Field(_) => Slot::Field.socket_color(),
            Value::Camera(_) => Slot::Camera.socket_color(),
            Value::Environment(environment) => {
                let is_background = links.get(&Slot::Background) == Some(&node.id);
                let lights_scene = links.get(&Slot::Environment) == Some(&node.id);
                let socket = match (is_background, lights_scene) {
                    (true, false) => Slot::Background,
                    (false, true) => Slot::Environment,
                    _ if environment.background_socket || node.name == Slot::Background.label() => {
                        Slot::Background
                    }
                    _ => Slot::Environment,
                };
                socket.socket_color()
            }
            Value::Material(_) => Slot::Material.socket_color(),
            Value::Lighting(_) => Slot::Lighting.socket_color(),
            Value::Film(_) => Slot::Film.socket_color(),
            Value::Render(_) => Slot::Render.socket_color(),
            Value::Color { .. } => Slot::Color.socket_color(),
            Value::Precision(_) => Slot::Precision.socket_color(),
            Value::Texture(_) => Pin::TEXTURE_COLOR,
            Value::Effects => Pin::EFFECTS_COLOR,
        }
    }

    fn connect(&mut self, source: Id, target: Pin) {
        let Some(value) = self.node(source).map(|node| &node.value) else {
            return;
        };
        if !target.accepts(value) {
            return;
        }
        match target {
            Pin::Scene(slot) => {
                self.links.insert(slot, source);
            }
            Pin::Texture(target) => {
                if let Some(Node {
                    value: Value::Environment(env),
                    ..
                }) = self.nodes.iter_mut().find(|node| node.id == target)
                {
                    env.texture = Some(source);
                }
            }
            Pin::Effects(target) => {
                if let Some(Node {
                    value: Value::Film(film),
                    ..
                }) = self.nodes.iter_mut().find(|node| node.id == target)
                {
                    film.effects = Some(source);
                }
            }
        }
    }

    fn source(&self, target: Pin) -> Option<Id> {
        match target {
            Pin::Scene(slot) => self.links.get(&slot).copied(),
            Pin::Texture(id) | Pin::Effects(id) => match &self.node(id)?.value {
                Value::Environment(env) => env.texture,
                Value::Film(film) => film.effects,
                _ => None,
            },
        }
    }

    fn disconnect(&mut self, target: Pin) {
        match target {
            Pin::Scene(slot) => {
                self.links.remove(&slot);
            }
            Pin::Texture(target) => {
                if let Some(Node {
                    value: Value::Environment(env),
                    ..
                }) = self.nodes.iter_mut().find(|node| node.id == target)
                {
                    env.texture = None;
                }
            }
            Pin::Effects(target) => {
                if let Some(Node {
                    value: Value::Film(film),
                    ..
                }) = self.nodes.iter_mut().find(|node| node.id == target)
                {
                    film.effects = None;
                }
            }
        }
    }

    fn delete(&mut self, id: Id) {
        self.nodes.retain(|node| node.id != id);
        self.links.retain(|_, source| *source != id);
        for node in &mut self.nodes {
            if let Value::Environment(env) = &mut node.value
                && env.texture == Some(id)
            {
                env.texture = None;
            }
            if let Value::Film(film) = &mut node.value
                && film.effects == Some(id)
            {
                film.effects = None;
            }
        }
    }

    fn palette(&self, ui: &mut Ui, current: Option<Id>) -> Option<(&'static str, Add)> {
        let mut added = None;
        let mut entry = |ui: &mut Ui, name, add: Add| {
            let response = ui.add(egui::Button::new(name).sense(Sense::click_and_drag()));
            if response.drag_started() {
                response.dnd_set_drag_payload((name, add.clone()));
            }
            if response.clicked() {
                added = Some((name, add));
            }
        };
        let default = |slot| self.defaults.get(&slot).unwrap().clone();
        egui::CollapsingHeader::new("Fractals")
            .default_open(true)
            .show(ui, |ui| {
                for fractal in crate::Fractal::ALL {
                    entry(ui, fractal.name(), Add::Fractal(fractal));
                }
                entry(ui, "Existing Field", Add::Value(Value::Field(current)));
            });
        egui::CollapsingHeader::new("Cameras")
            .default_open(true)
            .show(ui, |ui| {
                let camera = default(Slot::Camera);
                entry(ui, "Perspective", Add::Value(camera.clone()));
                if let Value::Camera(mut camera) = camera {
                    camera.ortho_scale = Some(4.0);
                    camera.optics.dof_enabled = false;
                    entry(ui, "Orthographic", Add::Value(Value::Camera(camera)));
                }
            });
        egui::CollapsingHeader::new("Environment")
            .default_open(true)
            .show(ui, |ui| {
                entry(
                    ui,
                    "Environment Texture",
                    Add::Value(Value::Texture(Texture {
                        path: PathBuf::new(),
                        rotation: 0.0,
                    })),
                );
                entry(ui, "Background", Add::Value(default(Slot::Background)));
                entry(
                    ui,
                    "Environment Lighting",
                    Add::Value(default(Slot::Environment)),
                );
            });
        egui::CollapsingHeader::new("Render")
            .default_open(true)
            .show(ui, |ui| {
                for slot in [
                    Slot::Film,
                    Slot::Material,
                    Slot::Lighting,
                    Slot::Render,
                    Slot::Color,
                    Slot::Precision,
                ] {
                    entry(ui, slot.label(), Add::Value(default(slot)));
                }
                entry(ui, "Post Effects", Add::Value(Value::Effects));
            });
        added
    }

    fn canvas(
        &mut self,
        ui: &mut Ui,
        view: &mut SceneView,
        native_pan: bool,
        wire_allowed: bool,
    ) -> Option<(&'static str, Add, Pos2)> {
        let bounds = ui.available_rect_before_wrap();
        if !bounds.is_positive() {
            return None;
        }
        let canvas = ui.interact(bounds, ui.id().with("scene_canvas"), Sense::hover());
        let pointer = ui.input(|input| input.pointer.interact_pos());
        let mut zoom = view.zoom.unwrap_or_else(|| {
            (bounds.width() / (self.output[0] + 214.0).max(234.0))
                .min(bounds.height() / (self.output[1] + 305.0).max(300.0))
                .clamp(0.3, 1.0)
        });
        if canvas.hovered() {
            let (delta, pan, scroll) = ui.input(|input| {
                (
                    input.pointer.delta(),
                    input.pointer.middle_down(),
                    input.raw_scroll_delta.y,
                )
            });
            if pan && !native_pan {
                view.offset += delta;
            }
            if scroll != 0.0
                && let Some(point) = pointer
            {
                let anchor = point - bounds.min;
                let next = (zoom * (scroll * 0.002).exp()).clamp(0.3, 2.0);
                view.offset = anchor - (anchor - view.offset) * (next / zoom);
                zoom = next;
                view.zoom = Some(next);
            }
        }
        let origin = bounds.min + view.offset;
        if let Some(payload) = canvas.dnd_release_payload::<(&'static str, Add)>()
            && let Some(pointer) = pointer
        {
            let (name, item) = (*payload).clone();
            let local = (pointer - origin) / zoom;
            return Some((name, item, pos2(local.x, local.y)));
        }
        let at = |position: [f32; 2]| origin + vec2(position[0], position[1]) * zoom;
        let painter = ui.painter().with_clip_rect(bounds);
        painter.rect_filled(bounds, 0.0, Color32::from_rgb(18, 23, 28));
        let output = at(self.output);
        let scene_pin = |index: usize| output + vec2(0.0, 42.0 + index as f32 * 22.0) * zoom;
        let in_pin = |node: &Node| at(node.position) + vec2(0.0, 46.0) * zoom;
        let out_pin = |node: &Node| at(node.position) + vec2(170.0, 26.0) * zoom;
        let targets: Vec<_> = Slot::ALL
            .into_iter()
            .enumerate()
            .map(|(i, slot)| (scene_pin(i), Pin::Scene(slot)))
            .chain(self.nodes.iter().filter_map(|node| {
                let pin = match node.value {
                    Value::Environment(_) => Pin::Texture(node.id),
                    Value::Film(_) => Pin::Effects(node.id),
                    _ => return None,
                };
                Some((in_pin(node), pin))
            }))
            .collect();
        let hovered_target = pointer
            .filter(|point| bounds.contains(*point))
            .and_then(|point| {
                let hit_radius = (11.0 * zoom).max(9.0);
                targets
                    .iter()
                    .map(|(position, target)| (position.distance_sq(point), *target))
                    .filter(|(distance, _)| *distance < hit_radius * hit_radius)
                    .min_by(|(a, _), (b, _)| a.total_cmp(b))
                    .map(|(_, target)| target)
            });
        let wire = |from: Pos2, to: Pos2, color| {
            let bend = (to.x - from.x).abs() * 0.45 + 16.0;
            painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
                [from, from + vec2(bend, 0.0), to - vec2(bend, 0.0), to],
                false,
                Color32::TRANSPARENT,
                Stroke::new(1.7_f32, color),
            ));
        };
        for (point, target) in &targets {
            let source = self.source(*target);
            if let Some(node) = source.and_then(|id| self.node(id)) {
                wire(out_pin(node), *point, target.color());
            }
        }
        if wire_allowed
            && let Some(node) = view.wire.and_then(|id| self.node(id))
            && let Some(pointer) = pointer
        {
            let color = hovered_target
                .filter(|target| target.accepts(&node.value))
                .map_or_else(|| Self::output_color(node, &self.links), Pin::color);
            wire(out_pin(node), pointer, color);
        }
        let header = |point, id, name: &str, selected, width: f32, height: f32| {
            let bounds = Rect::from_min_size(point, vec2(width, height) * zoom);
            painter.rect_filled(bounds, 5.0 * zoom, Color32::from_rgb(32, 42, 52));
            let title = Rect::from_min_size(point, vec2(width, 27.0) * zoom);
            painter.rect_filled(
                title,
                4.0 * zoom,
                if selected {
                    Color32::from_rgb(52, 80, 108)
                } else {
                    Color32::from_rgb(45, 57, 69)
                },
            );
            painter.text(
                point + vec2(9.0, 13.0) * zoom,
                egui::Align2::LEFT_CENTER,
                name,
                egui::FontId::proportional((13.0 * zoom).max(8.0)),
                Color32::WHITE,
            );
            ui.interact(title.intersect(canvas.rect), id, Sense::click_and_drag())
        };
        let root = header(
            output,
            ui.id().with("scene_output"),
            "Scene Output",
            view.selected.unwrap_or(Selected::Output) == Selected::Output,
            200.0,
            55.0 + Slot::ALL.len() as f32 * 22.0,
        );
        if root.clicked() {
            view.selected = Some(Selected::Output);
        }
        if root.dragged() {
            view.dragging_node = true;
            let delta = ui.input(|input| input.pointer.delta()) / zoom;
            self.output[0] += delta.x;
            self.output[1] += delta.y;
        }
        for (index, slot) in Slot::ALL.into_iter().enumerate() {
            let point = scene_pin(index);
            let caption = if self.links.contains_key(&slot) {
                slot.label().to_string()
            } else {
                format!("{} · Default", slot.label())
            };
            painter.text(
                point + vec2(10.0, 0.0) * zoom,
                egui::Align2::LEFT_CENTER,
                caption,
                egui::FontId::proportional((11.0 * zoom).max(7.0)),
                Color32::LIGHT_GRAY,
            );
        }
        for node in &mut self.nodes {
            let point = at(node.position);
            let response = header(
                point,
                ui.id().with(node.id),
                &node.name,
                view.selected == Some(Selected::Node(node.id)),
                170.0,
                63.0,
            );
            if response.clicked() {
                view.selected = Some(Selected::Node(node.id));
                response.request_focus();
            }
            if response.dragged() {
                view.dragging_node = true;
                let delta = ui.input(|input| input.pointer.delta()) / zoom;
                node.position[0] += delta.x;
                node.position[1] += delta.y;
            }
            let pin = out_pin(node);
            painter.circle_filled(pin, 5.0 * zoom, Self::output_color(node, &self.links));
            let socket = ui.interact(
                Rect::from_center_size(pin, Vec2::splat((16.0 * zoom).max(9.0))).intersect(bounds),
                ui.id().with((node.id, "out")),
                Sense::click_and_drag(),
            );
            if wire_allowed && socket.drag_started() {
                view.wire = Some(node.id);
            }
            let caption = match node.value {
                Value::Environment(_) => Some("Color"),
                Value::Film(_) => Some("Post Effects"),
                _ => None,
            };
            if let Some(caption) = caption {
                painter.text(
                    in_pin(node) + vec2(10.0, 0.0) * zoom,
                    egui::Align2::LEFT_CENTER,
                    caption,
                    egui::FontId::proportional((11.0 * zoom).max(7.0)),
                    Color32::LIGHT_GRAY,
                );
            }
        }
        for (i, (point, target)) in targets.iter().enumerate() {
            let color = target.color();
            painter.circle_filled(*point, 5.0 * zoom, color);
            if wire_allowed
                && hovered_target == Some(*target)
                && view
                    .wire
                    .and_then(|source| self.node(source))
                    .is_some_and(|source| target.accepts(&source.value))
            {
                painter.circle_stroke(*point, 8.0 * zoom, Stroke::new(1.5_f32, color));
            }
            let pin = ui
                .interact(
                    Rect::from_center_size(*point, Vec2::splat((17.0 * zoom).max(10.0)))
                        .intersect(bounds),
                    ui.id().with(("scene_pin", i)),
                    Sense::click_and_drag(),
                )
                .on_hover_text("Connect a compatible node. Right click to disconnect.");
            if pin.secondary_clicked() {
                self.disconnect(*target);
            }
            if wire_allowed
                && pin.drag_started()
                && let Some(source) = self.source(*target)
            {
                self.disconnect(*target);
                view.wire = Some(source);
            }
        }
        if wire_allowed
            && ui.input(|input| !input.pointer.primary_down())
            && let Some(source) = view.wire.take()
            && let Some(target) = hovered_target
        {
            self.connect(source, target);
        }
        let focus_id = ui.id().with("scene_keyboard");
        if ui.input(|input| input.pointer.any_pressed()) {
            ui.data_mut(|data| {
                data.insert_temp(focus_id, pointer.is_some_and(|p| bounds.contains(p)))
            });
        }
        let keyboard_here = ui
            .data(|data| data.get_temp::<bool>(focus_id))
            .unwrap_or(false)
            || pointer.is_some_and(|p| bounds.contains(p));
        if wire_allowed
            && keyboard_here
            && !crate::text_edit_is_focused(ui.ctx())
            && !ui.ctx().memory(|memory| memory.any_popup_open())
        {
            if ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
                view.wire = None;
            }
            if let Some(Selected::Node(id)) = view.selected
                && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Delete))
            {
                self.delete(id);
                view.selected = None;
            }
        }
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pin {
    Scene(Slot),
    Texture(Id),
    Effects(Id),
}

impl Pin {
    const TEXTURE_COLOR: Color32 = Color32::from_rgb(240, 161, 105);
    const EFFECTS_COLOR: Color32 = Color32::from_rgb(183, 151, 231);

    fn color(self) -> Color32 {
        match self {
            Self::Scene(slot) => slot.socket_color(),
            Self::Texture(_) => Self::TEXTURE_COLOR,
            Self::Effects(_) => Self::EFFECTS_COLOR,
        }
    }

    fn accepts(self, source: &Value) -> bool {
        match self {
            Self::Scene(slot) => source.accepts(slot),
            Self::Texture(_) => matches!(source, Value::Texture(_)),
            Self::Effects(_) => matches!(source, Value::Effects),
        }
    }
}

impl GraphWorkspace {
    pub(crate) fn set_white_reference(&mut self, sample: [f32; 3]) {
        let Some(graph) = &mut self.scene else { return };
        let color = match self.scene_view.selected {
            Some(Selected::Node(id)) => graph
                .nodes
                .iter_mut()
                .find(|node| node.id == id)
                .map(|node| &mut node.value),
            _ => graph.defaults.get_mut(&Slot::Color),
        };
        if let Some(Value::Color {
            reinhard, grade, ..
        }) = color
        {
            grade
                .get_or_insert_with(|| crate::color_management::Grade::from_legacy(*reinhard))
                .pick_reference(sample);
        }
    }
    pub(crate) fn set_scene_focus(&mut self, depth: f32) {
        if let Some(camera) = self.scene.as_mut().and_then(SceneGraph::camera_mut) {
            camera.optics.focus = depth;
        }
    }

    pub(crate) fn update_locked_camera_pose(&mut self, view: &Camera) {
        if let Some(graph) = &mut self.scene {
            graph.update_locked_camera_pose(view);
        }
    }

    pub(crate) fn apply_scene_graph(&mut self, app: &mut App) {
        self.sync_scene_field();
        if let Some(graph) = &self.scene {
            graph.apply(app, &mut self.scene_assets);
        }
    }

    pub(super) fn scene_nodes(
        &mut self,
        ui: &mut Ui,
        app: &mut App,
        area: &mengervibes::math_graph::Area,
    ) {
        let rect = ui.available_rect_before_wrap();
        let separator_width = 18.0;
        let toolbar_gap = 8.0;
        let gap = separator_width + toolbar_gap;
        if rect.width() < gap + 24.0 {
            return;
        }
        let max_width = (rect.width() - gap - 52.0).clamp(0.0, 320.0);
        let min_width = max_width.min(90.0);
        let hidden = self.scene_view.library_hidden;
        let width = if hidden {
            0.0
        } else {
            self.scene_view
                .library_width
                .unwrap_or_else(|| (rect.width() * 0.27).clamp(100.0, 190.0))
                .clamp(min_width, max_width)
        };
        let Some(mut graph) = self.scene.take() else {
            return;
        };
        let palette_rect = Rect::from_min_max(rect.min, pos2(rect.left() + width, rect.bottom()));
        let canvas_rect =
            Rect::from_min_max(pos2(palette_rect.right() + gap, rect.top()), rect.max);
        let toggle = Rect::from_min_size(palette_rect.right_top(), vec2(separator_width, 20.0));
        if ui
            .put(
                toggle,
                egui::Button::new(if hidden { ">" } else { "<" }).small(),
            )
            .on_hover_text(if hidden { "Show Nodes" } else { "Hide Nodes" })
            .clicked()
        {
            self.scene_view.library_hidden = !hidden;
            ui.ctx().request_repaint();
        }
        if !hidden && rect.height() > 20.0 {
            let grip =
                Rect::from_min_max(toggle.left_bottom(), pos2(toggle.right(), rect.bottom()));
            let resize = ui
                .interact(grip, ui.id().with("scene_library_resize"), Sense::drag())
                .on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
            let color = if resize.hovered() || resize.dragged() {
                Color32::GRAY
            } else {
                Color32::from_gray(55)
            };
            ui.painter()
                .vline(grip.center().x, grip.y_range(), Stroke::new(1.0_f32, color));
            if resize.dragged() {
                self.scene_view.library_width =
                    Some((width + resize.drag_delta().x).clamp(min_width, max_width));
                ui.ctx().request_repaint();
            }
        }
        let mut palette = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("scene_palette")
                .max_rect(palette_rect),
        );
        palette.set_clip_rect(palette_rect);
        let current = self.active_tree;
        let added = if width > 0.0 {
            egui::ScrollArea::vertical()
                .show(&mut palette, |ui| graph.palette(ui, current))
                .inner
        } else {
            None
        };
        let mut canvas = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("scene_graph")
                .max_rect(canvas_rect),
        );
        canvas.set_clip_rect(canvas_rect);
        canvas.horizontal_wrapped(|ui| {
            if ui
                .button(if app.scene_frame.view_camera {
                    "Free view"
                } else {
                    "View camera"
                })
                .clicked()
            {
                app.toggle_camera_view();
            }
            if ui.button("Edit Field").clicked() {
                let selected_field = match self.scene_view.selected {
                    Some(Selected::Node(id)) => match graph.node(id).map(|node| &node.value) {
                        Some(Value::Field(field)) => *field,
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(tree) = selected_field
                    .or_else(|| graph.field())
                    .or_else(|| graph.default_field())
                {
                    self.active_tree = Some(tree);
                }
                ui.data_mut(|data| data.insert_temp(egui::Id::new((area.id, "field_nodes")), true));
            }
            if ui.button("Reset view").clicked() {
                self.scene_view.offset = Vec2::ZERO;
                self.scene_view.zoom = None;
            }
        });
        let bounds = canvas
            .available_rect_before_wrap()
            .intersect(canvas.clip_rect());
        self.canvas_rects.push((area.id, bounds));
        if self.pending_pan.is_some_and(|(owner, _)| owner == area.id)
            && let Some((_, delta)) = self.pending_pan.take()
        {
            self.scene_view.offset += delta;
        }
        let wire_allowed = self
            .scene_view
            .wire_area
            .is_none_or(|owner| owner == area.id);
        let placed = graph.canvas(
            &mut canvas,
            &mut self.scene_view,
            app.window.is_some(),
            wire_allowed,
        );
        if wire_allowed {
            self.scene_view.wire_area = self.scene_view.wire.map(|_| area.id);
        }
        let placement = placed.or_else(|| {
            added.map(|(name, value)| {
                (
                    name,
                    value,
                    pos2(20.0, 40.0 + graph.nodes.len().min(9) as f32 * 23.0),
                )
            })
        });
        if let Some((name, add, position)) = placement {
            let value = match add {
                Add::Value(value) => Some(value),
                Add::Fractal(fractal) => {
                    let trees =
                        super::canvas::FractalTemplate::legacy_definition(fractal, app, None);
                    let root = trees[0].id;
                    self.apply(trees.into_iter().flat_map(super::canvas::study_tree_edits))
                        .then_some(Value::Field(Some(root)))
                }
            };
            if let Some(value) = value {
                graph.add(name, value, position, &mut self.scene_view);
            }
        }
        self.scene = Some(graph);
    }

    pub(super) fn scene_properties(&mut self, ui: &mut Ui, app: &mut App) {
        let Some(mut graph) = self.scene.take() else {
            return;
        };
        let path_traced = match graph.value(Slot::Render) {
            Some(Value::Render(render)) => render.path_traced,
            _ => app.lighting.path_traced,
        };
        if let Some(Selected::Node(id)) = self.scene_view.selected {
            if let Some(index) = graph.nodes.iter().position(|node| node.id == id) {
                ui.text_edit_singleline(&mut graph.nodes[index].name);
                let mut value = graph.nodes[index].value.clone();
                self.scene_value(ui, app, &mut value, path_traced);
                graph.nodes[index].value = value;
                ui.separator();
            }
            if ui.button("Scene Output").clicked() {
                self.scene_view.selected = Some(Selected::Output);
            }
        } else {
            ui.heading("Scene Output");
            let mut expose = None;
            for slot in Slot::ALL {
                let connected = graph
                    .links
                    .get(&slot)
                    .and_then(|id| graph.node(*id))
                    .map(|node| (node.id, node.name.clone()));
                let title = connected.as_ref().map_or_else(
                    || format!("{} · Default", slot.label()),
                    |(_, name)| format!("{} · {name}", slot.label()),
                );
                ui.push_id(slot, |ui| {
                    egui::CollapsingHeader::new(title)
                        .default_open(slot == Slot::Field)
                        .show(ui, |ui| {
                            if let Some((id, _)) = connected {
                                if ui.button("Edit connected node").clicked() {
                                    self.scene_view.selected = Some(Selected::Node(id));
                                }
                                if ui.button("Disconnect").clicked() {
                                    graph.disconnect(Pin::Scene(slot));
                                }
                            } else if let Some(value) = graph.defaults.get_mut(&slot) {
                                self.scene_value(ui, app, value, path_traced);
                                if ui.button("Expose as node").clicked() {
                                    expose = Some((slot, value.clone()));
                                }
                            }
                        });
                });
            }
            if let Some((slot, value)) = expose {
                let position = pos2(
                    graph.output[0] - 240.0,
                    graph.output[1] + slot as u8 as f32 * 51.0,
                );
                graph.add(slot.label(), value, position, &mut self.scene_view);
                graph.links.insert(slot, graph.nodes.last().unwrap().id);
            }
        }
        egui::CollapsingHeader::new("Viewport").show(ui, |ui| {
            if let Some(view) = app.viewport_settings_ui(ui) {
                graph.update_locked_camera_pose(&view);
            }
        });
        self.scene = Some(graph);
    }

    fn scene_value(&mut self, ui: &mut Ui, app: &mut App, value: &mut Value, path_traced: bool) {
        match value {
            Value::Field(field) => {
                let selected = field.and_then(|id| self.project().trees().get(&id));
                egui::ComboBox::from_label("Fractal tree")
                    .selected_text(selected.map_or("Choose field", |tree| tree.name.as_str())).show_ui(ui, |ui| {
                        for tree in self.project().trees().values().filter(|tree| {
                            matches!(tree.contract, OutputContract::DistanceField { guarantee, .. }
                                if guarantee != mengervibes::math_graph::DistanceGuarantee::Unverified)
                        }) {
                            ui.selectable_value(field, Some(tree.id), &tree.name);
                        }
                    });
            }
            Value::Camera(camera) => {
                ui.horizontal_wrapped(|ui| {
                    let viewport_camera = if app.scene_frame.view_camera {
                        app.scene_frame.camera.as_ref()
                    } else {
                        None
                    };
                    let (view, ortho) = viewport_camera
                        .map_or((&app.camera, None), |node| (&node.camera, node.ortho_scale));
                    if ui.button("Align camera to view").clicked() {
                        camera.camera = view.clone();
                        camera.camera.velocity = [0.0; 3];
                    }
                    let angular_distance =
                        |a: f32, b: f32| (a - b).sin().abs() + (1.0 - (a - b).cos()).abs();
                    if camera
                        .camera
                        .position
                        .iter()
                        .zip(view.position)
                        .any(|(a, b)| (*a - b).abs() > 0.00001)
                        || angular_distance(camera.camera.yaw, view.yaw) > 0.00001
                        || angular_distance(camera.camera.pitch, view.pitch) > 0.00001
                        || angular_distance(camera.camera.view_roll(), view.view_roll()) > 0.00001
                        || camera.ortho_scale != ortho
                    {
                        ui.weak("Camera differs from viewport");
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    let mut matte = camera.passepartout.unwrap_or(app.show_frame);
                    if ui.checkbox(&mut matte, "Passepartout").changed() {
                        camera.passepartout = Some(matte);
                    }
                    if ui
                        .selectable_label(camera.render_region, "Render Region")
                        .on_hover_text("Limit viewport rendering to the Film frame")
                        .clicked()
                    {
                        camera.render_region = !camera.render_region;
                    }
                });
                ui.checkbox(&mut camera.lock_camera_to_view, "Lock Camera to View")
                    .on_hover_text("Move the active camera while looking through it.");
                if ui
                    .button(if app.scene_frame.view_camera {
                        "Free view"
                    } else {
                        "View active camera"
                    })
                    .clicked()
                {
                    app.toggle_camera_view();
                }
                ui.horizontal_wrapped(|ui| {
                    ui.label("Position");
                    for coordinate in &mut camera.camera.position {
                        crate::numeric_wheel::drag(ui, coordinate, -1000.0..=1000.0, 0.1, |drag| {
                            drag.speed(0.1)
                        });
                    }
                });
                for (label, angle) in [
                    ("Yaw", &mut camera.camera.yaw),
                    ("Pitch", &mut camera.camera.pitch),
                    ("Roll", &mut camera.camera.roll),
                ] {
                    let mut degrees = angle.to_degrees();
                    if crate::precision_slider(ui, &mut degrees, -180.0..=180.0, label, false, true)
                        .changed()
                    {
                        *angle = degrees.to_radians();
                    }
                }
                if let Some(scale) = &mut camera.ortho_scale {
                    crate::precision_slider(
                        ui,
                        scale,
                        0.001..=100.0,
                        "Orthographic height",
                        true,
                        false,
                    );
                } else {
                    let previous = std::mem::replace(&mut app.effects, camera.optics.clone());
                    app.lens_ui(ui);
                    camera.optics = std::mem::replace(&mut app.effects, previous);
                }
            }
            Value::Environment(env) => {
                ui.add_enabled_ui(env.texture.is_none() && !env.embedded, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Color");
                        crate::color_edit_button(ui, &mut env.color);
                    });
                    egui::ComboBox::from_label("Environment")
                        .selected_text(
                            crate::ENVIRONMENT_NAMES[env.studio.min(crate::HDRI_ENVIRONMENT - 1)],
                        )
                        .show_ui(ui, |ui| {
                            for (index, name) in crate::ENVIRONMENT_NAMES[..crate::HDRI_ENVIRONMENT]
                                .iter()
                                .enumerate()
                            {
                                ui.selectable_value(&mut env.studio, index, *name);
                            }
                        });
                });
                if env.texture.is_some() {
                    ui.label("Color from Environment Texture");
                }
                if env.embedded && env.texture.is_none() {
                    ui.label("Embedded HDRI");
                }
                let mut strength = env.strength * env.exposure.clamp(-16.0, 16.0).exp2();
                let max_strength = 10.0_f32.max(strength);
                if crate::precision_slider(
                    ui,
                    &mut strength,
                    0.0..=max_strength,
                    "Strength",
                    false,
                    false,
                )
                .changed()
                {
                    env.strength = strength;
                    env.exposure = 0.0;
                }
                crate::precision_slider(
                    ui,
                    &mut env.rotation,
                    -180.0..=180.0,
                    "Rotation",
                    false,
                    true,
                );
                if !env.background_socket {
                    crate::precision_slider(ui, &mut env.saturation, 0.0..=1.0, "Saturation", false, false)
                        .on_hover_text("Colour of the light the environment casts: 0 grey, 1 its own colours. The visible background keeps its colours.");
                }
            }
            Value::Texture(texture) => {
                let id = ui.id().with("texture_path");
                let mut draft = ui
                    .data(|data| data.get_temp::<String>(id))
                    .unwrap_or_else(|| texture.path.to_string_lossy().into_owned());
                if ui
                    .add(egui::TextEdit::singleline(&mut draft).desired_width(f32::INFINITY))
                    .changed()
                {
                    ui.data_mut(|data| data.insert_temp(id, draft.clone()));
                }
                let current = texture.path.clone();
                let load = ui
                    .horizontal_wrapped(|ui| {
                        let mut load = ui.button("Load").clicked();
                        if ui.button("Browse…").clicked() {
                            app.file_browser = Some(crate::file_browser::FileBrowser::open(
                                super::FileTask::Hdri(id), crate::file_browser::Mode::Open, "Open HDRI panorama",
                                hdri::HDRI_FILES, Some(current.as_path()).filter(|path| !path.as_os_str().is_empty()),
                            ));
                        }
                        // A panorama chosen in the dialog (on an earlier frame) loads like Load.
                        if let Some(path) = ui.data_mut(|data| data.remove_temp::<PathBuf>(id.with("picked"))) {
                            draft = path.to_string_lossy().into_owned();
                            load = true;
                        }
                        load
                    })
                    .inner;
                if load {
                    let path = PathBuf::from(draft.trim().trim_matches('"'));
                    texture.path = if path.as_os_str().is_empty() {
                        path
                    } else {
                        std::path::absolute(&path).unwrap_or(path)
                    };
                    self.scene_assets.assets.remove(&texture.path);
                    self.scene_assets.texture(&texture.path);
                    ui.data_mut(|data| data.remove::<String>(id));
                }
                if let Some(Err(error)) = self.scene_assets.assets.get(&texture.path) {
                    ui.label(error);
                }
                ui.small("Linked Radiance HDR · Linear RGB");
                crate::precision_slider(
                    ui,
                    &mut texture.rotation,
                    -180.0..=180.0,
                    "Rotation",
                    false,
                    true,
                );
            }
            Value::Material(material) => {
                material.apply(app);
                app.material_ui(ui);
                *material = Material::capture(app);
            }
            Value::Lighting(light) => {
                light.apply(app);
                app.lighting_ui(ui, path_traced);
                *light = Light::capture(app);
            }
            Value::Film(film) => {
                let mut exposure = film.exposure.unwrap_or(app.exposure);
                if crate::precision_slider(
                    ui,
                    &mut exposure,
                    -8.0..=8.0,
                    "Exposure (EV)",
                    false,
                    false,
                )
                .changed()
                {
                    film.exposure = Some(exposure);
                }
                for (name, value) in ["Width", "Height"].into_iter().zip(&mut film.size) {
                    ui.horizontal(|ui| {
                        ui.label(name);
                        crate::numeric_wheel::drag(ui, value, 64..=8192, 4.0, |drag| {
                            drag.suffix(" px")
                        });
                    });
                }
                if ui.button("Swap width and height").clicked() {
                    film.size.swap(0, 1);
                }
                ui.checkbox(&mut film.transparent, "Transparent background");
                ui.collapsing("Crop", |ui| {
                    for (label, value) in ["Left", "Bottom", "Right", "Top"]
                        .into_iter()
                        .zip(&mut film.crop)
                    {
                        crate::precision_slider(ui, value, 0.0..=1.0, label, false, false);
                    }
                    if ui.button("Reset crop").clicked() {
                        film.crop = [0.0, 0.0, 1.0, 1.0];
                    }
                });
            }
            Value::Render(render) => {
                render.apply(app);
                app.render_device_ui(ui, self.project().render_tree().is_some());
                app.render_settings_body(ui);
                app.surface_ui(ui);
                *render = Render::capture(app);
            }
            Value::Color {
                contrast,
                reinhard,
                grade,
                ..
            } => {
                crate::precision_slider(ui, contrast, 0.25..=2.0, "Contrast", false, false);
                let mut controls = grade
                    .clone()
                    .unwrap_or_else(|| crate::color_management::Grade::from_legacy(*reinhard));
                let before = controls.clone();
                controls.ui(ui, &mut app.picking_white_balance);
                if controls != before {
                    *grade = Some(controls);
                }
                ui.label("Output · sRGB (PNG)");
            }
            Value::Precision(precision) => {
                for (value, label) in [
                    (Precision::Auto, "Auto"),
                    (Precision::Fp32, "FP32"),
                    (Precision::Fp64, "FP64 (CPU export)"),
                ] {
                    ui.radio_value(precision, value, label);
                }
                ui.small("Viewport uses GPU FP32.");
            }
            Value::Effects => {
                ui.label("Empty · HDR linear before color management");
            }
        }
    }

    pub(super) fn sync_scene_field(&mut self) {
        let Some(graph) = &self.scene else { return };
        let renderable = |id: &Id| {
            self.project().trees().get(id).is_some_and(|tree| {
                matches!(tree.contract, OutputContract::DistanceField { guarantee, .. }
                if guarantee != mengervibes::math_graph::DistanceGuarantee::Unverified)
            })
        };
        let field = graph
            .field()
            .filter(renderable)
            .or_else(|| graph.default_field().filter(renderable));
        if field != self.project().render_tree() {
            self.apply([Edit::SelectRenderTree(field)]);
        }
    }
}

