// SPDX-License-Identifier: GPL-3.0-only

use std::{collections::BTreeMap, path::PathBuf};

use egui::{Color32, Vec2};
use mengervibes::math_graph::Id;
use serde::{Deserialize, Serialize};

use crate::{
    App, Camera, CameraEffects, Lighting, MatcapMaterial, OutputSettings, SurfaceFinish, hdri,
};

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::graph_workspace) enum Slot {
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
    pub(in crate::graph_workspace) const ALL: [Self; 10] = [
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

    pub(in crate::graph_workspace) fn label(self) -> &'static str {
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

    pub(in crate::graph_workspace) fn socket_color(self) -> Color32 {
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
pub(in crate::graph_workspace) struct Environment {
    pub(in crate::graph_workspace) color: [f32; 3],
    pub(in crate::graph_workspace) strength: f32,
    pub(in crate::graph_workspace) exposure: f32,
    pub(in crate::graph_workspace) rotation: f32,
    // Zero is uniform. Other values preserve the existing studio lighting profiles.
    pub(in crate::graph_workspace) studio: usize,
    pub(in crate::graph_workspace) embedded: bool,
    pub(in crate::graph_workspace) texture: Option<Id>,
    #[serde(default)]
    pub(in crate::graph_workspace) display_color: bool,
    #[serde(default)]
    pub(in crate::graph_workspace) background_socket: bool,
    /// Saturation of the light this environment casts (Environment Lighting only); 1 keeps it.
    #[serde(default = "crate::full_saturation")]
    pub(in crate::graph_workspace) saturation: f32,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(in crate::graph_workspace) struct Texture {
    pub(in crate::graph_workspace) path: PathBuf,
    pub(in crate::graph_workspace) rotation: f32,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Film {
    pub(in crate::graph_workspace) size: [u32; 2],
    pub crop: [f32; 4],
    pub transparent: bool,
    #[serde(default)]
    pub(in crate::graph_workspace) effects: Option<Id>,
    #[serde(default)]
    pub(in crate::graph_workspace) exposure: Option<f32>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(in crate::graph_workspace) struct Material {
    pub(in crate::graph_workspace) kind: u32,
    pub(in crate::graph_workspace) values: [f32; 5],
    pub(in crate::graph_workspace) finish: SurfaceFinish,
    pub(in crate::graph_workspace) custom: SurfaceFinish,
    pub(in crate::graph_workspace) matcap: MatcapMaterial,
    pub(in crate::graph_workspace) standard: [f32; 5],
}

impl Material {
    pub(in crate::graph_workspace) fn capture(app: &App) -> Self {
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

    pub(in crate::graph_workspace) fn apply(&self, app: &mut App) {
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
pub(in crate::graph_workspace) struct Light {
    pub(in crate::graph_workspace) settings: Lighting,
    pub(in crate::graph_workspace) ao: bool,
    pub(in crate::graph_workspace) ao_strength: f32,
    pub(in crate::graph_workspace) ao_radius: f32,
    pub(in crate::graph_workspace) fog: [f32; 5],
}

impl Light {
    pub(in crate::graph_workspace) fn capture(app: &App) -> Self {
        let [r, g, b] = app.effects.fog_color;
        Self {
            settings: app.lighting.clone(),
            ao: app.ao,
            ao_strength: app.ao_strength,
            ao_radius: app.ao_radius,
            fog: [app.effects.fog_density, app.effects.fog_start, r, g, b],
        }
    }

    pub(in crate::graph_workspace) fn apply(&self, app: &mut App) {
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
pub(in crate::graph_workspace) struct Render {
    pub(in crate::graph_workspace) output: OutputSettings,
    pub(in crate::graph_workspace) sampling: crate::pixel_sampling::PixelSampling,
    pub(in crate::graph_workspace) path_traced: bool,
    pub(in crate::graph_workspace) bounces: u32,
    pub(in crate::graph_workspace) quality: f32,
    pub(in crate::graph_workspace) smoothness: f32,
    pub(in crate::graph_workspace) distant: f32,
    pub(in crate::graph_workspace) diagnostic: bool,
}

impl Render {
    pub(in crate::graph_workspace) fn capture(app: &App) -> Self {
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

    pub(in crate::graph_workspace) fn apply(&self, app: &mut App) {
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
pub(in crate::graph_workspace) enum Value {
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
    pub(in crate::graph_workspace) fn accepts(&self, slot: Slot) -> bool {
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
pub(in crate::graph_workspace) struct Node {
    pub(in crate::graph_workspace) id: Id,
    pub(in crate::graph_workspace) name: String,
    pub(in crate::graph_workspace) value: Value,
    pub(in crate::graph_workspace) position: [f32; 2],
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct SceneGraph {
    pub(in crate::graph_workspace) defaults: BTreeMap<Slot, Value>,
    pub(in crate::graph_workspace) links: BTreeMap<Slot, Id>,
    pub(in crate::graph_workspace) nodes: Vec<Node>,
    pub(in crate::graph_workspace) output: [f32; 2],
}

#[derive(Clone, Copy, PartialEq)]
pub(in crate::graph_workspace) enum Selected {
    Output,
    Node(Id),
}

#[derive(Clone)]
pub(in crate::graph_workspace) enum Add {
    Value(Value),
    Fractal(crate::Fractal),
}

#[derive(Default)]
pub(in crate::graph_workspace) struct SceneView {
    pub(in crate::graph_workspace) dragging_node: bool,
    pub(in crate::graph_workspace) selected: Option<Selected>,
    pub(in crate::graph_workspace) wire: Option<Id>,
    pub(in crate::graph_workspace) offset: Vec2,
    pub(in crate::graph_workspace) zoom: Option<f32>,
    pub(in crate::graph_workspace) library_width: Option<f32>,
    pub(in crate::graph_workspace) library_hidden: bool,
    pub(in crate::graph_workspace) wire_area: Option<Id>,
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
pub(in crate::graph_workspace) struct AssetCache {
    pub(in crate::graph_workspace) assets: BTreeMap<PathBuf, Result<hdri::Environment, String>>,
}

impl AssetCache {
    pub(in crate::graph_workspace) fn texture(&mut self, path: &PathBuf) -> Option<hdri::Environment> {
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
