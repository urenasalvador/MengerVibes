// SPDX-License-Identifier: GPL-3.0-only

use mengervibes::legacy_preset::{self, *};

mod about;
mod adaptive_viewport;
mod denoise;
mod viewport_denoise;
mod export;
#[cfg(windows)]
mod file_dialog;
mod camera_effects;
mod color_management;
mod cpu_render;
mod cpu_viewport;
mod history;
mod hdri;
mod graph_workspace;
mod graph_render;
mod gpu_render;
mod desktop_renderer;
mod preset_gallery;
mod render_cli;
mod startup;
mod pixel_sampling;
mod intelligent_sampling;
mod numeric_wheel;
#[cfg(test)]
mod sampling_benchmark;
use camera_effects::CameraEffects;
use desktop_renderer::Renderer;
use gpu_render::GpuViewport;
use std::{collections::HashSet, sync::Arc, time::{Duration, Instant}};
use winit::{application::ApplicationHandler, event::{DeviceEvent, DeviceId, ElementState, MouseButton, MouseScrollDelta, WindowEvent}, event_loop::{ActiveEventLoop, EventLoop, ControlFlow}, keyboard::{KeyCode, PhysicalKey}, window::{Window, WindowId}};

const APP_NAME: &str = "MengerVibes";
use mengervibes::render_engine::camera::*;
const CAMERA_UNIFORM_BYTES: u64 = (CAMERA_UNIFORM_FLOATS * std::mem::size_of::<f32>()) as u64;
const CONTRAST_RANGE: std::ops::RangeInclusive<f32> = 0.5..=3.0;
const AO_STRENGTH_RANGE: std::ops::RangeInclusive<f32> = 0.0..=10.0;
const AO_RADIUS_RANGE: std::ops::RangeInclusive<f32> = 0.000001..=2.0;
const MAX_FORMULA_DEPTH: u32 = 14;
const LIGHT_ANGULAR_RADIUS: std::ops::RangeInclusive<f32> = 0.0..=45.0;
const DEFAULT_VIEWPORT_SAMPLES: u32 = 16;
const STARTING_FOCAL_MM: f32 = 60.0;
const MOVING_SAMPLE_COUNTS: [u32; 3] = [1, 2, 4];
const MOVING_SAMPLES_UNIFORM: usize = PATH_UNIFORM_OFFSET + 6;
const MOVING_BOUNCES_UNIFORM: usize = PATH_UNIFORM_OFFSET + 7;
const DETAIL_QUALITY: std::ops::RangeInclusive<f32> = 0.5..=8.0;
const SMOOTHNESS: std::ops::RangeInclusive<f32> = 0.0..=0.2;
const SMOOTHNESS_KEY_FLOOR: f32 = 0.000020;
const FRACTAL_SHADER: &str = concat!(include_str!("contrast.wgsl"), "\n", include_str!("fractal_kernels.wgsl"), "\n", include_str!("fractal.wgsl"), "\n",
    include_str!("path_tracer.wgsl"), "\n", include_str!("pixel_sampling.wgsl"), "\n", include_str!("intelligent_sampling.wgsl"));
const COMPOSITE_SHADER: &str = concat!(include_str!("contrast.wgsl"), "\n", include_str!("composite.wgsl"));
const MAX_SAMPLES: u32 = 4096;
const REFINE_TILE_WIDTH: u32 = 256;
const REFINE_TILE_HEIGHT: u32 = 128;
const STANDARD_MATERIAL: u32 = 4;
const DIFFUSE_GRAY_MATERIAL: u32 = 10;
const MATERIALS: [(u32, &str); 3] = [
    (DIFFUSE_GRAY_MATERIAL, "Diffuse"),
    (STANDARD_MATERIAL, "Standard"),
    (MATCAP_MATERIAL, "Matcap"),
];
const MATCAP_STYLES: [(u32, &str); 9] = [
    (0, "Original"), (1, "Pearl"), (2, "Copper"), (3, "Nebula"), (5, "Gold"),
    (6, "Steel"), (7, "Clay"), (8, "Jade"), (9, "Aurora"),
];
const DIFFUSE_DEFAULTS: [f32; 5] = [0.50, 0.50, 0.50, 1.0, 0.0];
// Older presets that predate editable materials still need their original base parameters.
const LEGACY_MATERIAL_DEFAULTS: [[f32; 5]; LEGACY_MATERIAL_COUNT] = [
    // Base RGB, roughness, metallic.
    [0.18, 0.48, 0.62, 0.5, 0.0],
    [0.55, 0.61, 0.69, 0.3, 0.0],
    [0.72, 0.33, 0.17, 0.38, 0.82],
    [0.26, 0.14, 0.48, 0.32, 0.25],
    [0.35, 0.62, 0.72, 0.5, 0.0],
    [0.78, 0.51, 0.16, 0.32, 0.85],
    [0.30, 0.39, 0.49, 0.28, 0.82],
    [0.54, 0.27, 0.18, 0.78, 0.0],
    [0.06, 0.37, 0.26, 0.35, 0.0],
    [0.34, 0.16, 0.46, 0.36, 0.35],
    DIFFUSE_DEFAULTS,
];

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct MatcapMaterial {
    style: u32,
    rotation: f32,
    roughness: f32,
    metallic: f32,
    finish: SurfaceFinish,
}

impl Default for MatcapMaterial {
    fn default() -> Self {
        Self { style: 0, rotation: 0.0, roughness: 0.5, metallic: 0.0, finish: SurfaceFinish::default() }
    }
}

impl MatcapMaterial {
    fn style_name(&self) -> &'static str {
        MATCAP_STYLES.iter().find(|(id, _)| *id == self.style).unwrap_or(&MATCAP_STYLES[0]).1
    }

    fn values(&self) -> [f32; 12] {
        let mut values = [0.0; 12];
        values[..4].copy_from_slice(&[self.style as f32, self.rotation, self.roughness, self.metallic]);
        values[4..].copy_from_slice(&self.finish.values());
        values
    }

    fn from_values(values: &[f32]) -> Self {
        let [style, rotation, roughness, metallic, finish @ ..] = values else { return Self::default(); };
        let style = MATCAP_STYLES.iter().find(|(id, _)| *id as f32 == *style).map_or(0, |(id, _)| *id);
        Self {
            style,
            rotation: rotation.clamp(-180.0, 180.0),
            roughness: roughness.clamp(0.05, 1.0),
            metallic: metallic.clamp(0.0, 1.0),
            finish: SurfaceFinish::from_values(finish),
        }
    }
}

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct SurfaceFinish {
    ior: f32,
    specular: f32,
    coat: f32,
    coat_roughness: f32,
    emission_color: [f32; 3],
    emission_strength: f32,
}

impl Default for SurfaceFinish {
    fn default() -> Self {
        Self { ior: 1.5, specular: 0.5, coat: 0.0, coat_roughness: 0.2,
            emission_color: [1.0; 3], emission_strength: 0.0 }
    }
}

impl SurfaceFinish {
    fn values(&self) -> [f32; 8] {
        let [r, g, b] = self.emission_color;
        [self.ior, self.specular, self.coat, self.coat_roughness, r, g, b, self.emission_strength]
    }

    fn from_values(values: &[f32]) -> Self {
        match values {
            [ior, specular, coat, roughness, r, g, b, strength] => Self {
                ior: ior.clamp(1.0, 3.0), specular: specular.clamp(0.0, 1.0),
                coat: coat.clamp(0.0, 1.0), coat_roughness: roughness.clamp(0.05, 1.0),
                emission_color: [r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)],
                emission_strength: strength.clamp(0.0, 20.0),
            },
            _ => Self::default(),
        }
    }
}
const ENVIRONMENT_NAMES: [&str; HDRI_ENVIRONMENT + 1] = ["Uniform", "Studio", "Pearl", "Copper", "Nebula", "Gold", "Steel", "Clay", "Jade", "Aurora", "HDRI"];

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct Lighting {
    color: [f32; 3],
    roughness: f32,
    metallic: f32,
    light_color: [f32; 3],
    azimuth: f32,
    elevation: f32,
    intensity: f32,
    environment_strength: f32,
    environment_color: [f32; 3],
    angular_radius: f32,
    enabled: bool,
    shadows: bool,
    path_traced: bool,
    environment: usize,
    environment_rotation: f32,
    show_environment: bool,
    bounces: u32,
    #[serde(default = "full_saturation")]
    environment_saturation: f32,
}
fn full_saturation() -> f32 { 1.0 }
impl Default for Lighting {
    fn default() -> Self {
        Self {
            color: [0.35, 0.62, 0.72], roughness: 0.5, metallic: 0.0,
            light_color: [1.0; 3], azimuth: 0.6, elevation: 0.8, intensity: 1.0,
            environment_strength: 0.25, environment_color: [1.0; 3], angular_radius: 0.0,
            enabled: true, shadows: true,
            path_traced: false, environment: 0, environment_rotation: 0.0,
            show_environment: false, bounces: 4, environment_saturation: 1.0,
        }
    }
}

impl Lighting {
    fn environment_intensity_max(&self) -> f32 {
        if self.environment == HDRI_ENVIRONMENT { 10.0 } else { 2.0 }
    }

    fn path_preset(&self) -> [f32; 6] {
        // The last slot was the path-only diffuse material toggle.
        [flag(self.path_traced), self.environment as f32, self.environment_rotation,
            self.bounces as f32, flag(self.show_environment), 0.0]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Fractal {
    Mandelbulb = 0,
    Mandelbox = 1,
    #[default]
    Menger = 2,
    Kifs = 3,
    AmazingSurface = 4,
    PseudoKleinian = 5,
    Sierpinski = 6,
    FourBranch = 7,
}

impl Fractal {
    const ALL: [Self; 8] = [Self::Mandelbulb, Self::Mandelbox, Self::Menger, Self::Kifs, Self::AmazingSurface, Self::PseudoKleinian, Self::Sierpinski, Self::FourBranch];

    fn name(self) -> &'static str {
        match self {
            Self::Mandelbulb => "Mandelbulb",
            Self::Mandelbox => "Mandelbox",
            Self::Menger => "Menger",
            Self::Kifs => "KIFS",
            Self::AmazingSurface => "Amazing Surface",
            Self::PseudoKleinian => "Pseudo-Kleinian",
            Self::Sierpinski => "Sierpinski Tetrahedron",
            Self::FourBranch => "Four-Branch Knot",
        }
    }

    fn value(self) -> f32 { self as u8 as f32 }

    fn from_value(value: f32) -> Option<Self> {
        Self::ALL.into_iter().find(|formula| formula.value() == value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct FourBranchParameters {
    depth: u32,
    thickness: f32,
    spread: f32,
    twist: f32,
}

impl Default for FourBranchParameters {
    fn default() -> Self {
        Self { depth: 5, thickness: 0.16, spread: 1.05, twist: 32.0 }
    }
}

impl FourBranchParameters {
    const MAX_DEPTH: u32 = MAX_FORMULA_DEPTH;
    const THICKNESS: std::ops::RangeInclusive<f32> = 0.055..=0.24;
    const SPREAD: std::ops::RangeInclusive<f32> = 0.72..=1.35;
    const TWIST: std::ops::RangeInclusive<f32> = -90.0..=90.0;

    fn values(self) -> [f32; 4] { [self.depth as f32, self.thickness, self.spread, self.twist] }

    fn uniforms(self) -> [f32; 5] {
        let (sine, cosine) = self.twist.to_radians().sin_cos();
        [self.depth as f32, self.thickness, self.spread, cosine, sine]
    }

    fn from_preset(values: Option<&[f32]>) -> Self {
        let Some([depth, thickness, spread, twist]) = values else { return Self::default(); };
        Self {
            depth: (*depth as u32).min(Self::MAX_DEPTH),
            thickness: thickness.clamp(*Self::THICKNESS.start(), *Self::THICKNESS.end()),
            spread: spread.clamp(*Self::SPREAD.start(), *Self::SPREAD.end()),
            twist: twist.clamp(*Self::TWIST.start(), *Self::TWIST.end()),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct SierpinskiParameters {
    depth: u32,
}

impl Default for SierpinskiParameters {
    fn default() -> Self { Self { depth: 5 } }
}

impl SierpinskiParameters {
    const MAX_DEPTH: u32 = MAX_FORMULA_DEPTH;

    fn from_preset(depth: Option<&f32>) -> Self {
        Self { depth: depth.map_or(Self::default().depth, |depth| (*depth as u32).min(Self::MAX_DEPTH)) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OrbitDepths([u32; 4]);

impl Default for OrbitDepths {
    fn default() -> Self { Self([Self::DEFAULT; 4]) }
}

impl OrbitDepths {
    const DEFAULT: u32 = 11;
    const RANGE: std::ops::RangeInclusive<u32> = 2..=MAX_FORMULA_DEPTH;

    fn index(formula: Fractal) -> Option<usize> {
        match formula {
            Fractal::Mandelbulb => Some(0),
            Fractal::Mandelbox => Some(1),
            Fractal::AmazingSurface => Some(2),
            Fractal::PseudoKleinian => Some(3),
            _ => None,
        }
    }

    fn values(self) -> [f32; 4] { self.0.map(|depth| depth as f32) }

    fn offsets(self) -> [f32; 4] { self.values().map(|depth| depth - Self::DEFAULT as f32) }

    fn from_preset(values: Option<&[f32]>) -> Self {
        let Some([bulb, mandelbox, surface, kleinian]) = values else { return Self::default(); };
        Self([*bulb, *mandelbox, *surface, *kleinian].map(|depth|
            (depth as u32).clamp(*Self::RANGE.start(), *Self::RANGE.end())))
    }
}

#[derive(Debug, PartialEq)]
struct FoldParameters {
    kifs: [f32; 4],
    amazing_surface: [f32; 4],
    pseudo_kleinian: [f32; 4],
}

impl Default for FoldParameters {
    fn default() -> Self {
        Self {
            kifs: [7.0, 2.45, 12.0, 1.0],
            amazing_surface: [-2.5, 1.0, 0.65, 0.0],
            pseudo_kleinian: [1.0, 0.88, 0.08, 0.16],
        }
    }
}

impl FoldParameters {
    const LEGACY_SURFACE_DEFAULTS: [f32; 4] = [-1.8, 1.0, 0.5, 0.0];
    const LEGACY_KLEINIAN_DEFAULTS: [f32; 4] = [0.80, 1.0, 0.12, 0.08];
    const KIFS_RANGES: [std::ops::RangeInclusive<f32>; 4] = [2.0..=MAX_FORMULA_DEPTH as f32, 2.0..=3.5, -180.0..=180.0, 0.3..=1.5];
    const SURFACE_RANGES: [std::ops::RangeInclusive<f32>; 4] = [-3.0..=-1.2, 0.25..=2.0, 0.2..=0.95, -0.2..=0.2];
    const KLEINIAN_RANGES: [std::ops::RangeInclusive<f32>; 4] = [0.2..=1.5, 0.35..=2.0, 0.02..=0.4, -0.5..=0.5];

    fn values(&self) -> [f32; 12] {
        let [depth, scale, rotation, radius] = self.kifs;
        let [surface_scale, fold, inner, variation] = self.amazing_surface;
        let [limit, inversion, thickness, offset] = self.pseudo_kleinian;
        [depth, scale, rotation, radius, surface_scale, fold, inner, variation, limit, inversion, thickness, offset]
    }

    fn uniforms(&self) -> [f32; 12] {
        let mut values = self.values();
        values[2] = values[2].to_radians();
        values[6] *= values[6];
        values
    }

    fn from_preset(values: &[f32], kleinian: &[f32]) -> Self {
        let mut settings = Self {
            amazing_surface: Self::LEGACY_SURFACE_DEFAULTS,
            pseudo_kleinian: Self::LEGACY_KLEINIAN_DEFAULTS,
            ..Self::default()
        };
        if let [kifs @ .., scale, fold, inner, variation] = values {
            if kifs.len() == 4 {
                for (i, value) in kifs.iter().enumerate() {
                    let range = &Self::KIFS_RANGES[i];
                    settings.kifs[i] = value.clamp(*range.start(), *range.end());
                }
                settings.kifs[0] = settings.kifs[0].round();
                for (i, value) in [*scale, *fold, *inner, *variation].into_iter().enumerate() {
                    let range = &Self::SURFACE_RANGES[i];
                    settings.amazing_surface[i] = value.clamp(*range.start(), *range.end());
                }
            }
        }
        if kleinian.len() == 4 {
            for (i, value) in kleinian.iter().enumerate() {
                let range = &Self::KLEINIAN_RANGES[i];
                settings.pseudo_kleinian[i] = value.clamp(*range.start(), *range.end());
            }
        }
        settings
    }
}

#[derive(Debug, PartialEq)]
struct MengerParameters {
    depth: u32,
    tunnel_width: f32,
    rotation: [f32; 3],
}

impl Default for MengerParameters {
    fn default() -> Self {
        Self { depth: 5, tunnel_width: 1.0, rotation: [0.0; 3] }
    }
}

impl MengerParameters {
    const DEPTH: std::ops::RangeInclusive<u32> = 1..=mengervibes::math_graph::MAX_MENGER_DEPTH;
    const TUNNEL_WIDTH: std::ops::RangeInclusive<f32> = 0.6..=1.4;
    const ROTATION: std::ops::RangeInclusive<f32> = -360.0..=360.0;

    fn values(&self) -> [f32; 5] {
        let [x, y, z] = self.rotation;
        // Keep Z in the original preset slot.
        [self.depth as f32, self.tunnel_width, z, x, y]
    }

    fn uniforms(&self) -> [f32; 16] {
        let [(sx, cx), (sy, cy), (sz, cz)] = self.rotation.map(|angle| {
            (angle % 360.0).to_radians().sin_cos()
        });
        // Sample in the inverse of the grid's rotation. The forward matrix's
        // rows become columns of its inverse, with uniform-buffer padding.
        [
            self.depth as f32, self.tunnel_width, 0.0, 0.0,
            cz * cy, cz * sy * sx - sz * cx, cz * sy * cx + sz * sx, 0.0,
            sz * cy, sz * sy * sx + cz * cx, sz * sy * cx - cz * sx, 0.0,
            -sy, cy * sx, cy * cx, 0.0,
        ]
    }

    fn from_preset(values: &[f32]) -> Self {
        let (depth, width, rotation) = match values {
            [depth, width, z] => (*depth, *width, [0.0, 0.0, *z]),
            [depth, width, z, x, y] => (*depth, *width, [*x, *y, *z]),
            _ => return Self::default(),
        };
        Self {
            depth: (depth as u32).clamp(*Self::DEPTH.start(), *Self::DEPTH.end()),
            tunnel_width: width.clamp(*Self::TUNNEL_WIDTH.start(), *Self::TUNNEL_WIDTH.end()),
            rotation: rotation.map(|angle| angle.clamp(*Self::ROTATION.start(), *Self::ROTATION.end())),
        }
    }
}

#[derive(Debug, PartialEq)]
struct MandelboxParameters {
    scale: f32,
    fold_limit: f32,
    inner_radius: f32,
    outer_radius: f32,
}

impl Default for MandelboxParameters {
    fn default() -> Self {
        Self { scale: -1.8, fold_limit: 1.0, inner_radius: 0.5, outer_radius: 1.0 }
    }
}

impl MandelboxParameters {
    const LEGACY_SCALE: f32 = -1.5;
    const SCALE: std::ops::RangeInclusive<f32> = -2.5..=-1.15;
    const FOLD_LIMIT: std::ops::RangeInclusive<f32> = 0.25..=2.0;
    const MIN_INNER_RADIUS: f32 = 0.2;
    const MIN_OUTER_RADIUS: f32 = 0.5;
    const MAX_OUTER_RADIUS: f32 = 1.5;

    fn values(&self) -> [f32; 4] {
        [self.scale, self.fold_limit, self.inner_radius, self.outer_radius]
    }

    fn uniforms(&self) -> [f32; 4] {
        let outer_squared = self.outer_radius * self.outer_radius;
        let inner_squared = self.inner_radius * self.inner_radius;
        [self.scale, self.fold_limit, outer_squared, outer_squared / inner_squared]
    }

    fn from_preset(values: &[f32]) -> Self {
        let [scale, fold_limit, inner_radius, outer_radius] = values else {
            return Self { scale: Self::LEGACY_SCALE, ..Self::default() };
        };
        let outer_radius = outer_radius.clamp(Self::MIN_OUTER_RADIUS, Self::MAX_OUTER_RADIUS);
        Self {
            scale: scale.clamp(*Self::SCALE.start(), *Self::SCALE.end()),
            fold_limit: fold_limit.clamp(*Self::FOLD_LIMIT.start(), *Self::FOLD_LIMIT.end()),
            inner_radius: inner_radius.clamp(Self::MIN_INNER_RADIUS, outer_radius),
            outer_radius,
        }
    }
}

#[derive(Default, Debug, PartialEq)]
struct MandelbulbParameters {
    polar_offset: f32,
    azimuth_twist: f32,
    seed_offset: f32,
}

impl MandelbulbParameters {
    const POLAR_OFFSET: std::ops::RangeInclusive<f32> = -1.5..=1.5;
    const AZIMUTH_TWIST: std::ops::RangeInclusive<f32> = -4.0..=4.0;
    const SEED_OFFSET: std::ops::RangeInclusive<f32> = -1.0..=1.0;

    fn values(&self) -> [f32; 3] {
        [self.polar_offset, self.azimuth_twist, self.seed_offset]
    }

    fn from_preset(values: &[f32]) -> Self {
        let [polar, twist, seed] = values else { return Self::default(); };
        Self {
            polar_offset: polar.clamp(*Self::POLAR_OFFSET.start(), *Self::POLAR_OFFSET.end()),
            azimuth_twist: twist.clamp(*Self::AZIMUTH_TWIST.start(), *Self::AZIMUTH_TWIST.end()),
            seed_offset: seed.clamp(*Self::SEED_OFFSET.start(), *Self::SEED_OFFSET.end()),
        }
    }
}

#[derive(Debug, PartialEq)]
struct MutationStage {
    formula: Option<Fractal>,
    weight: f32,
    box_parameters: MandelboxParameters,
    bulb_parameters: MandelbulbParameters,
    bulb_power: f32,
    menger_parameters: MengerParameters,
    fold_parameters: FoldParameters,
    sierpinski: SierpinskiParameters,
    four_branch: FourBranchParameters,
    orbit_depths: OrbitDepths,
}

impl Default for MutationStage {
    fn default() -> Self {
        Self {
            formula: None, weight: 0.25,
            box_parameters: MandelboxParameters::default(),
            bulb_parameters: MandelbulbParameters::default(),
            bulb_power: 8.0,
            menger_parameters: MengerParameters::default(),
            fold_parameters: FoldParameters::default(),
            sierpinski: SierpinskiParameters::default(),
            four_branch: FourBranchParameters::default(),
            orbit_depths: OrbitDepths::default(),
        }
    }
}

impl MutationStage {
    fn selected(&self, base: Fractal) -> Option<Fractal> {
        self.formula.filter(|formula| *formula != base)
    }

    fn values(&self) -> [f32; 16] {
        // The third slot held the legacy repeat count.
        let [scale, fold, inner, outer] = self.box_parameters.values();
        let [polar, twist, seed] = self.bulb_parameters.values();
        let [depth, width, z, x, y] = self.menger_parameters.values();
        [self.formula.map_or(-1.0, Fractal::value), self.weight, 1.0,
         scale, fold, inner, outer, polar, twist, seed, self.bulb_power, depth, width, z, x, y]
    }

    fn field_uniforms(&self, formula: Fractal, coefficient: f32) -> [f32; EXTRA_MUTATION_UNIFORMS] {
        let mut data = [0.0; EXTRA_MUTATION_UNIFORMS];
        data[0] = coefficient;
        data[1] = formula.value();
        if let Some(index) = OrbitDepths::index(formula) {
            data[2] = self.orbit_depths.offsets()[index];
        }
        let folds = self.fold_parameters.uniforms();
        let parameters = match formula {
            Fractal::Mandelbox => self.box_parameters.uniforms(),
            Fractal::Mandelbulb => {
                let [polar, twist, seed] = self.bulb_parameters.values();
                [polar, twist, seed, self.bulb_power]
            }
            Fractal::Menger => {
                data[4..].copy_from_slice(&self.menger_parameters.uniforms());
                return data;
            }
            Fractal::Kifs => folds[0..4].try_into().unwrap(),
            Fractal::AmazingSurface => folds[4..8].try_into().unwrap(),
            Fractal::PseudoKleinian => folds[8..12].try_into().unwrap(),
            Fractal::Sierpinski => [self.sierpinski.depth as f32, 0.0, 0.0, 0.0],
            Fractal::FourBranch => {
                data[4..9].copy_from_slice(&self.four_branch.uniforms());
                return data;
            }
        };
        data[4..8].copy_from_slice(&parameters);
        data
    }

    fn stacked_preset_values(&self) -> [f32; MUTATION_PRESET_FIELDS] {
        let mut values = [0.0; MUTATION_PRESET_FIELDS];
        values[..16].copy_from_slice(&self.values());
        values[16..].copy_from_slice(&self.fold_parameters.values());
        values
    }

    fn from_preset(values: &[f32]) -> Self {
        let [formula, weight, _, _, _, _, _, _, _, _, power, ..] = values else {
            return Self::default();
        };
        Self {
            formula: Fractal::from_value(*formula),
            weight: weight.clamp(0.0, 1.0),
            box_parameters: MandelboxParameters::from_preset(&values[3..7]),
            bulb_parameters: MandelbulbParameters::from_preset(&values[7..10]),
            bulb_power: power.clamp(2.0, 23.0),
            menger_parameters: MengerParameters::from_preset(&values[11..]),
            fold_parameters: FoldParameters::default(),
            sierpinski: SierpinskiParameters::default(),
            four_branch: FourBranchParameters::default(),
            orbit_depths: OrbitDepths::default(),
        }
    }
}

fn color_edit_button(ui: &mut egui::Ui, color: &mut [f32; 3]) {
    // The RGB widget converts through HSV even when it only paints the swatch.
    let mut edited = *color;
    if ui.color_edit_button_rgb(&mut edited).changed() {
        *color = edited;
    }
}

fn precision_slider(ui: &mut egui::Ui, value: &mut f32, range: std::ops::RangeInclusive<f32>, label: &str, logarithmic: bool, degree_step: bool) -> egui::Response {
    let lo = *range.start();
    let hi = *range.end();
    let log_floor = if lo == 0.0 { 0.0001 } else { lo };
    let (shift, dx) = ui.input(|i| (i.modifiers.shift, i.pointer.delta().x));
    let track_origin = ui.next_widget_position();
    let track_width = ui.spacing().slider_width.max(1.0);
    let ctx = ui.ctx();
    // The slider and its numeric field are separate drag targets. Only the track
    // needs custom handling. The numeric field already supports Shift.
    let track = ctx.dragged_id().or_else(|| ctx.drag_stopped_id())
        .and_then(|id| ctx.read_response(id))
        .filter(|r| {
            (r.rect.left() - track_origin.x).abs() < 1.0
                && (r.rect.width() - track_width).abs() < 1.0
                && r.rect.y_range().contains(track_origin.y + 1.0)
        });
    let fine_value = track.and_then(|track| {
        let fine_id = track.id.with("precision_drag");
        let started = ctx.drag_started_id() == Some(track.id);
        let stopped = ctx.drag_stopped_id() == Some(track.id);
        let relative = ctx.data_mut(|data| {
            let relative = shift || (!started && data.get_temp::<bool>(fine_id).unwrap_or(false));
            data.insert_temp(fine_id, relative && !stopped);
            relative
        });
        relative.then(|| {
            let sensitivity = if shift { 0.1 } else { 1.0 };
            let motion = if started { 0.0 } else { dx * sensitivity / track_width };
            if motion == 0.0 {
                *value
            } else if logarithmic {
                let next = value.max(log_floor) * ((hi / log_floor).ln() * motion).exp();
                if lo == 0.0 && next < log_floor { 0.0 } else { next }
            } else {
                *value + (hi - lo) * motion
            }
        })
    });
    let step = if degree_step { 1.0 } else { numeric_wheel::slider_step(f64::from(lo), f64::from(hi)) };
    // The label sits outside the slider, so the wheel changes the value only over the track
    // and the number, not over the label text.
    ui.horizontal(|ui| {
        let mut slider = egui::Slider::from_get_set(f64::from(lo)..=f64::from(hi), |edit| {
            if let Some(edited) = edit {
                *value = fine_value.unwrap_or(edited as f32).clamp(lo, hi);
            }
            f64::from(*value)
        }).logarithmic(logarithmic).clamping(egui::SliderClamping::Edits);
        if logarithmic && lo == 0.0 {
            slider = slider.smallest_positive(f64::from(log_floor)).smart_aim(false);
        }
        if degree_step { slider = slider.step_by(if shift { 0.1 } else { 1.0 }).fixed_decimals(1).suffix("°"); }
        let response = ui.add(slider);
        let response = numeric_wheel::apply(ui, response, value, range, step);
        if !label.is_empty() { ui.label(label); }
        response
    }).inner
}
#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct Camera {
    position: [f32; 3],
    velocity: [f32; 3],
    yaw: f32,
    pitch: f32,
    roll: f32,
    // Offset between the transported view frame and the world-up frame.
    look_roll: f32,
    speed: f32,
}
impl Default for Camera {
    fn default() -> Self { Self { position: [0.0, 0.0, 3.2], velocity: [0.0; 3], yaw: 0.0, pitch: 0.0, roll: 0.0, look_roll: 0.0, speed: 1.0 } }
}
impl Camera {
    fn starting_view() -> Self {
        // Equal offsets along the three axes frame the Menger like the app icon.
        Self {
            position: [6.0; 3],
            yaw: -std::f32::consts::FRAC_PI_4,
            pitch: -(1.0 / 2.0_f32.sqrt()).atan(),
            ..Self::default()
        }
    }

    fn framed_view(fractal: Fractal) -> Self {
        let position: [f32; 3] = match fractal {
            Fractal::Mandelbulb => [4.0; 3],
            Fractal::Mandelbox => [12.0; 3],
            Fractal::AmazingSurface => [2.8, 1.0, 4.9],
            Fractal::PseudoKleinian => [1.1, 0.6, 3.4],
            Fractal::FourBranch => [2.8, 1.8, 4.2],
            _ => return Self::starting_view(),
        };
        let [x, y, z] = position;
        Self { position, yaw: (-x).atan2(z), pitch: (-y).atan2(x.hypot(z)), ..Self::default() }
    }

    fn view_roll(&self) -> f32 {
        self.roll + self.look_roll
    }

    fn copy_pose_from(&mut self, view: &Self) {
        self.position = view.position;
        self.yaw = view.yaw;
        self.pitch = view.pitch;
        self.roll = view.roll;
        self.look_roll = view.look_roll;
    }

    fn basis(&self, roll: f32) -> [[f32; 3]; 3] {
        basis(self.yaw, self.pitch, roll)
    }

    fn look(&mut self, dx: f32, dy: f32) {
        if self.roll == 0.0 {
            self.yaw += dx / self.pitch.cos().abs().max(0.1);
            self.pitch = (self.pitch - dy).clamp(-1.55, 1.55);
            return;
        }
        let angle = dx.hypot(dy);
        if angle == 0.0 { return; }
        let [forward, right, up] = self.basis(self.view_roll());
        let (sin, cos) = angle.sin_cos();
        let horizontal = dx / angle;
        let tangent = std::array::from_fn::<_, 3, _>(|i| horizontal * right[i] - (dy / angle) * up[i]);
        // Rotate the whole view frame in the plane of the pointer motion.
        let [x, y, z] = std::array::from_fn(|i| forward[i] * cos + tangent[i] * sin);
        let rotated_right: [f32; 3] = std::array::from_fn(|i| {
            right[i] + horizontal * (tangent[i] * (cos - 1.0) - forward[i] * sin)
        });
        let horizontal_length = x.hypot(z);
        if horizontal_length > 1.0e-7 { self.yaw = x.atan2(-z); }
        self.pitch = y.atan2(horizontal_length);
        let [_, base_right, base_up] = self.basis(0.0);
        let project = |axis: [f32; 3]| rotated_right.iter().zip(axis).map(|(r, a)| r * a).sum::<f32>();
        self.look_roll = project(base_up).atan2(project(base_right)) - self.roll;
    }

    #[cfg(test)]
    fn set_roll(&mut self, roll: f32) {
        self.roll = roll;
        if roll == 0.0 {
            self.look_roll = 0.0;
            self.pitch = self.pitch.clamp(-1.55, 1.55);
        }
    }

    fn update(&mut self, keys: &HashSet<KeyCode>, dt: f32) -> bool {
        let [forward, right, up] = self.basis(self.view_roll());
        let axis = |positive, negative| (keys.contains(&positive) as i32 - keys.contains(&negative) as i32) as f32;
        let f = axis(KeyCode::KeyW, KeyCode::KeyS);
        let r = axis(KeyCode::KeyD, KeyCode::KeyA);
        let u = axis(KeyCode::KeyE, KeyCode::KeyQ);
        let direction = std::array::from_fn::<_, 3, _>(|i| forward[i] * f + right[i] * r + up[i] * u);
        let length = direction.iter().map(|v| v * v).sum::<f32>().sqrt().max(1.0);
        let blend = 1.0 - (-5.0 * dt).exp();
        for i in 0..3 {
            self.velocity[i] += (direction[i] / length * self.speed - self.velocity[i]) * blend;
            self.position[i] += self.velocity[i] * dt;
        }
        let moving = self.velocity.iter().any(|v| v.abs() > 0.0001) || f != 0.0 || r != 0.0 || u != 0.0;
        if !moving { self.velocity = [0.0; 3]; }
        moving
    }
}
fn flag(enabled: bool) -> f32 { f32::from(u8::from(enabled)) }

/// Roboto (SIL OFL 1.1, `assets/fonts/Roboto-OFL.txt`) leads the proportional family; the egui
/// default fonts stay behind it for the symbols and emoji Roboto does not cover.
fn install_interface_font(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "Roboto".to_owned(),
        std::sync::Arc::new(egui::FontData::from_static(include_bytes!("../assets/fonts/Roboto-Regular.ttf"))),
    );
    if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
        family.insert(0, "Roboto".to_owned());
    }
    ctx.set_fonts(fonts);
    // Labels are plain text: no text cursor over them and no selection.
    ctx.all_styles_mut(|style| style.interaction.selectable_labels = false);
}

fn text_edit_is_focused(ctx: &egui::Context) -> bool {
    ctx.memory(|memory| memory.focused())
        .is_some_and(|id| egui::TextEdit::load_state(ctx, id).is_some())
}

#[cfg(windows)]
fn cursor_in_window(window: &Window) -> Option<winit::dpi::PhysicalPosition<f64>> {
    use windows_sys::Win32::{
        Foundation::POINT, Graphics::Gdi::ScreenToClient, UI::WindowsAndMessaging::GetCursorPos,
    };
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let handle = window.window_handle().ok()?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else { return None };
    let mut point = POINT { x: 0, y: 0 };
    // SAFETY: The window handle is live and both calls write to this stack-local POINT.
    if unsafe { GetCursorPos(&mut point) == 0 || ScreenToClient(handle.hwnd.get() as _, &mut point) == 0 } {
        return None;
    }
    Some(winit::dpi::PhysicalPosition::new(f64::from(point.x), f64::from(point.y)))
}

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct OutputSettings {
    width: u32, height: u32, samples: u32,
    device: cpu_render::Device,
    cpu_threads: Option<usize>,
    denoise: Option<denoise::Backend>, viewport_denoise: Option<denoise::Backend>,
    viewport_denoise_interval: u32,
    intelligent_sampling: bool,
    time_limit: f32,
    /// Starts the name of each PNG; lasts for the session.
    #[serde(skip)]
    png_name: String,
    #[serde(skip)]
    status: String,
    #[serde(skip)]
    progress: f32,
}
impl Default for OutputSettings { fn default() -> Self { Self {
    width: 1920, height: 1080, samples: 16, device: cpu_render::Device::Auto, cpu_threads: None, denoise: None, viewport_denoise: None,
    viewport_denoise_interval: viewport_denoise::DEFAULT_INTERVAL, intelligent_sampling: false,
    time_limit: 0.0, png_name: "render".into(), status: String::new(), progress: 0.0,
} } }
struct RenderJob {
    receiver: std::sync::mpsc::Receiver<export::Update>,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    compiling: bool,
}

struct App {
    cpu_viewport: cpu_viewport::CpuViewport,
    scene_frame: graph_workspace::scene::SceneFrame, displayed_title: String, graph_workspace: graph_workspace::GraphWorkspace, gpu_progress: gpu_render::progress::Progress, pixel_sampling: pixel_sampling::PixelSampling, adaptive_viewport: adaptive_viewport::AdaptiveViewport, hdri: Option<hdri::Panorama>, hdri_input: String, hdri_status: String, about: about::About, close_dialog: bool, exit_requested: bool, speed_shown: Option<Instant>, startup: startup::Startup, event_proxy: Option<winit::event_loop::EventLoopProxy<startup::Event>>, window: Option<Arc<Window>>, renderer: Option<Renderer>, camera: Camera, keys: HashSet<KeyCode>, looking: bool, last_frame: Instant, slice: Option<f32>, power: f32, fractal: Fractal, mutation: MutationStage, extra_mutations: Vec<MutationStage>, base_weight: f32, menger_parameters: MengerParameters, mandelbox_parameters: MandelboxParameters, mandelbulb_parameters: MandelbulbParameters, fold_parameters: FoldParameters, sierpinski: SierpinskiParameters, four_branch: FourBranchParameters, orbit_depths: OrbitDepths, diagnostic: bool, material: u32, material_settings: [f32; 5], material_finish: SurfaceFinish, custom_finish: SurfaceFinish, matcap: MatcapMaterial, ao: bool, ao_strength: f32, ao_radius: f32, exposure: f32, contrast: f32, normal_smoothing: f32, quality: f32, distant_filter: f32, lighting: Lighting, still_samples: u32, moving_samples: u32, moving_bounces: u32, ui_deadline: Option<Instant>, last_scene: Vec<f32>, egui_ctx: egui::Context, egui_state: Option<egui_winit::State>, preset_status: String, presets: preset_gallery::Gallery, capture_slot: Option<mengervibes::math_graph::Id>, output: OutputSettings, render_job: Option<RenderJob>, start_export: bool, effects: CameraEffects, background_color: [f32; 3], show_frame: bool, frame: Option<egui::Rect>, picking_white_balance: bool, white_balance_point: Option<[f32; 2]>, picking_focus: bool, focus_point: Option<[f32; 2]>, focus_status: String, history: history::History, history_actions: Vec<history::Action>, modifiers: winit::keyboard::ModifiersState }
/// The preview of a preset: the part of a window capture inside `crop` (the render frame, in
/// points), scaled to fit 200 x 140 without changing its shape. Without a crop the whole image.
fn preset_thumbnail(image: &image::RgbaImage, crop: Option<egui::Rect>, pixels_per_point: f32) -> image::RgbaImage {
    let (width, height) = image.dimensions();
    let (x, y, w, h) = crop
        .map(|rect| {
            let edge = |value: f32, limit: u32, low: u32| ((value * pixels_per_point).round().max(low as f32) as u32).min(limit);
            let (x0, y0) = (edge(rect.min.x, width, 0), edge(rect.min.y, height, 0));
            let (x1, y1) = (edge(rect.max.x, width, x0), edge(rect.max.y, height, y0));
            (x0, y0, x1 - x0, y1 - y0)
        })
        .filter(|(_, _, w, h)| *w > 0 && *h > 0)
        .unwrap_or((0, 0, width, height));
    let cropped = image::imageops::crop_imm(image, x, y, w, h).to_image();
    let scale = (200.0 / w as f32).min(140.0 / h as f32);
    let size = |length: u32| ((length as f32 * scale).round() as u32).max(1);
    image::imageops::resize(&cropped, size(w), size(h), image::imageops::FilterType::Triangle)
}

impl Default for App {
    fn default() -> Self {
        let camera = Camera::starting_view();
        let effects = CameraEffects { focal: STARTING_FOCAL_MM, ..CameraEffects::default() };
        Self { cpu_viewport: Default::default(), scene_frame: Default::default(), displayed_title: String::new(), graph_workspace: graph_workspace::GraphWorkspace::default(), gpu_progress: Default::default(), pixel_sampling: pixel_sampling::PixelSampling::default(), adaptive_viewport: adaptive_viewport::AdaptiveViewport::default(), hdri: None, hdri_input: String::new(), hdri_status: String::new(), about: about::About::default(), close_dialog: false, exit_requested: false, speed_shown: None, startup: startup::Startup::default(), event_proxy: None, window: None, renderer: None, camera, keys: HashSet::new(), looking: false, last_frame: Instant::now(), slice: None, power: 8.0, fractal: Fractal::default(), mutation: MutationStage::default(), extra_mutations: Vec::new(), base_weight: 1.0, menger_parameters: MengerParameters::default(), mandelbox_parameters: MandelboxParameters::default(), mandelbulb_parameters: MandelbulbParameters::default(), fold_parameters: FoldParameters::default(), sierpinski: SierpinskiParameters::default(), four_branch: FourBranchParameters::default(), orbit_depths: OrbitDepths::default(), diagnostic: false, material: MATCAP_MATERIAL, material_settings: DIFFUSE_DEFAULTS, material_finish: SurfaceFinish::default(), custom_finish: SurfaceFinish::default(), matcap: MatcapMaterial::default(), ao: false, ao_strength: 0.5, ao_radius: 0.048, exposure: 0.0, contrast: 1.0, normal_smoothing: 0.002, quality: 1.0, distant_filter: 2.0, lighting: Lighting::default(), still_samples: DEFAULT_VIEWPORT_SAMPLES, moving_samples: 1, moving_bounces: 1, ui_deadline: None, last_scene: Vec::new(), egui_ctx: egui::Context::default(), egui_state: None, preset_status: String::new(), presets: preset_gallery::Gallery::default(), capture_slot: None, output: OutputSettings::default(), render_job: None, start_export: false, effects, background_color: DEFAULT_BACKGROUND, show_frame: true, frame: None, picking_white_balance: false, white_balance_point: None, picking_focus: false, focus_point: None, focus_status: String::new(), history: history::History::default(), history_actions: Vec::new(), modifiers: winit::keyboard::ModifiersState::empty() }
    }
}

impl App {
    fn section_active(&self) -> bool { self.fractal == Fractal::Mandelbulb && self.slice.is_some() }

    fn camera_locked_to_view(&self) -> bool {
        self.scene_frame.view_camera
            && self.scene_frame.camera.as_ref().is_some_and(|camera| camera.lock_camera_to_view)
    }

    fn toggle_camera_view(&mut self) {
        self.scene_frame.view_camera = !self.scene_frame.view_camera;
        self.camera.velocity = [0.0; 3];
    }

    fn edit_navigation<T>(&mut self, edit: impl FnOnce(&mut Camera) -> T) -> (T, Option<Camera>) {
        let shot_view = self.camera_locked_to_view();
        let mut view = self.camera.clone();
        if shot_view && let Some(shot) = &self.scene_frame.camera {
            view.copy_pose_from(&shot.camera);
        }
        let mut previous = view.clone();
        let result = edit(&mut view);
        previous.speed = view.speed;
        previous.velocity = view.velocity;

        if shot_view {
            self.camera.speed = view.speed;
            self.camera.velocity = view.velocity;
        } else {
            self.camera = view.clone();
        }
        if shot_view && view != previous && let Some(shot) = &mut self.scene_frame.camera {
            shot.camera.copy_pose_from(&view);
            return (result, Some(view));
        }
        (result, None)
    }

    fn navigate_view<T>(&mut self, edit: impl FnOnce(&mut Camera) -> T) -> T {
        let (result, pose) = self.edit_navigation(edit);
        if let Some(view) = pose {
            self.graph_workspace.update_locked_camera_pose(&view);
        }
        result
    }

    fn ray_traced_ao_preview(&self) -> bool {
        !self.lighting.path_traced && self.ao && self.ao_strength > 0.0 && !self.diagnostic && !self.section_active()
    }

    fn path_traced_preview(&self) -> bool {
        self.lighting.path_traced && !self.diagnostic && !self.section_active()
    }

    fn has_directional_shadows(&self) -> bool {
        self.lighting.enabled && self.lighting.shadows && self.lighting.intensity > 0.0
    }

    fn project_title(&self) -> String {
        let marker = if self.graph_workspace.is_dirty(self) { " *" } else { "" };
        if let Some(path) = self.graph_workspace.project_path() {
            let name = path.file_stem().unwrap_or(path.as_os_str());
            format!("{} - {APP_NAME} - {}{marker}", path.display(), name.to_string_lossy())
        } else {
            format!("{APP_NAME} - Untitled{marker}")
        }
    }

    fn viewport_scene(&self, size: winit::dpi::PhysicalSize<u32>, projection: [f32; 4]) -> Vec<f32> {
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

    fn still_sample_target(&self) -> u32 {
        if self.diagnostic { 1 }
        else { self.still_samples }
    }

    fn uses_cpu_viewport(&self) -> bool {
        self.output.device == cpu_render::Device::Cpu
            || (self.output.device == cpu_render::Device::Auto
                && self.scene_frame.precision == graph_workspace::scene::Precision::Fp64)
    }

    fn cpu_viewport_rect(&self, viewport: egui::Rect, frame: egui::Rect) -> egui::Rect {
        if self.scene_frame.camera.as_ref().is_some_and(|camera| camera.render_region) {
            frame
        } else {
            viewport
        }
    }

    fn update_cpu_viewport(&mut self, window: Arc<Window>, moving: bool, coasting: bool, pixels_per_point: f32) {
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

    fn viewport_focus(&self, uniforms: [f32; CAMERA_UNIFORM_FLOATS], uv: [f32; 2]) -> Option<f32> {
        if self.uses_cpu_viewport() {
            let project = self.graph_workspace.snapshot()?;
            return cpu_render::focus(&project, &uniforms, uv);
        }
        self.renderer.as_ref()?.viewport.pick_active_field(uniforms, uv)
    }

    fn still_request(&self, [width, height]: [u32; 2], samples: u32) -> gpu_render::still::Request {
        let transparent = self.scene_frame.film.as_ref().is_some_and(|film| film.transparent);
        gpu_render::still::Request {
            width, height, samples,
            time_limit: Duration::from_secs_f32(self.output.time_limit.max(0.0).min(86400.0)),
            denoise: if transparent { None } else { self.output.denoise },
            uniforms: self.camera_uniforms([width as f32, height as f32], None, [0.0; 4], true),
            environment: self.environment_texture(),
        }
    }

    fn begin_export(&mut self, window: Arc<Window>) {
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
        if export_cpu {
            export::spawn_cpu(project, request.shared(), self.output.png_name.clone(), self.output.cpu_threads, cancel.clone(), sender, window.clone());
        } else {
            let Some(renderer) = &self.renderer else { return; };
            let Some(graph) = &renderer.viewport.graph else { return; };
            compiling = graph.export.get().is_none();
            export::spawn_gpu(project, graph.recipe.tree, renderer.viewport.device.clone(), renderer.viewport.queue.clone(), graph.export.clone(), graph.recipe.source.clone(), request, self.output.png_name.clone(), cancel.clone(), sender, window.clone());
        }
        self.render_job = Some(RenderJob { receiver, cancel, compiling });
        self.keys.clear();
        self.looking = false;
        self.camera.velocity = [0.0; 3];
        self.output.progress = 0.0;
        self.output.status = if compiling { "Compiling PNG shaders" } else { "Rendering PNG" }.into();
        window.request_redraw();
    }

    fn ui(&mut self, ctx: &egui::Context) {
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
        self.speed_notice(ctx);
    }
    /// After the wheel changes the navigation speed, the new value shows in the lower left
    /// corner of the viewport for a moment and then fades out.
    fn speed_notice(&mut self, ctx: &egui::Context) {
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
    fn confirm_close(&mut self) -> bool {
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
    fn close_dialog_ui(&mut self, ctx: &egui::Context) {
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
    fn input_blocked(&self) -> bool { self.about.open || self.close_dialog || self.render_job.is_some() }
    fn about_button(&mut self, ui: &mut egui::Ui) {
        if ui.small_button("About").clicked() {
            self.keys.clear();
            self.looking = false;
            self.camera.velocity = [0.0; 3];
            self.about.open = true;
        }
    }
    #[cfg(test)]
    fn select_fractal(&mut self, fractal: Fractal) {
        let starting = Camera::framed_view(self.fractal);
        let at_starting_view = self.camera.position == starting.position
            && self.camera.yaw == starting.yaw && self.camera.pitch == starting.pitch
            && self.camera.view_roll() == 0.0 && self.effects.focal == STARTING_FOCAL_MM;
        self.fractal = fractal;
        if at_starting_view {
            self.reset_framing();
        }
    }

    fn reset_framing(&mut self) {
        let framed = Camera::framed_view(self.fractal);
        self.navigate_view(|view| {
            view.copy_pose_from(&framed);
            view.velocity = [0.0; 3];
        });
        self.effects.set_focal(STARTING_FOCAL_MM);
    }

    fn surface_ui(&mut self, ui: &mut egui::Ui) {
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

    fn material_ui(&mut self, ui: &mut egui::Ui) {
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

    fn select_material(&mut self, material: u32) {
        self.material = material;
        self.material_settings = DIFFUSE_DEFAULTS;
        self.material_finish = SurfaceFinish::default();
    }

    fn material_name(&self) -> &'static str {
        MATERIALS.iter().find(|(id, _)| *id == self.material).unwrap_or(&MATERIALS[1]).1
    }

    fn base_color_ui(ui: &mut egui::Ui, color: &mut [f32; 3]) {
        ui.horizontal(|ui| { ui.label("Base color"); color_edit_button(ui, color); });
    }

    fn render_device_ui(&mut self, ui: &mut egui::Ui, has_field: bool) {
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

    fn render_settings_body(&mut self, ui: &mut egui::Ui) {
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
            if !self.uses_cpu_viewport() {
                denoise::selector(ui, "Denoise PNG", &mut self.output.denoise);
            }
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

    fn viewport_settings_ui(&mut self, ui: &mut egui::Ui) -> Option<Camera> {
        ui.heading("Viewport");
        let cpu_viewport = self.uses_cpu_viewport();
        if cpu_viewport {
            ui.add_enabled_ui(!self.diagnostic, |ui| {
                numeric_wheel::drag(ui, &mut self.still_samples, 1..=MAX_SAMPLES, 1.0,
                    |field| field.prefix("Samples "));
            });
            ui.small("Intelligent ray sampling and Denoise viewport require GPU rendering.");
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

    fn viewport_diagnostics_ui(&self, ui: &mut egui::Ui) {
        if self.uses_cpu_viewport() {
            ui.small(if self.lighting.path_traced { "CPU viewport · Diffuse path tracing" } else { "CPU viewport · Direct light and shadows" });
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

    fn lighting_ui(&mut self, ui: &mut egui::Ui, path_traced: bool) {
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

    fn load_hdri(&mut self, path: &std::path::Path) -> Result<(), String> {
        let panorama = hdri::Panorama::load(path)?;
        self.set_hdri(Some(panorama));
        Ok(())
    }

    fn apply_project_preset(
        &mut self, project: &mengervibes::math_graph::Project, preset: &mengervibes::math_graph::ProjectPreset,
    ) {
        self.restore_scene(&preset.legacy_values);
        self.preset_status = format!("Loaded {}", preset.name);
        self.apply_project_environment(project, &preset.environment);
    }

    fn apply_project_environment(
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

    fn set_hdri(&mut self, panorama: Option<hdri::Panorama>) {
        self.hdri_input = panorama.as_ref().map(|asset| asset.path.to_string_lossy().into_owned()).unwrap_or_default();
        self.hdri_status = panorama.as_ref().map(|asset| {
            format!("Loaded {}", asset.path.file_name().unwrap_or_default().to_string_lossy())
        }).unwrap_or_default();
        self.hdri = panorama;
    }

    fn environment_texture(&self) -> Option<hdri::Environment> {
        if self.scene_frame.camera.is_some() {
            return hdri::Environment::for_scene(self.scene_frame.light_hdr.as_ref(), self.scene_frame.background_hdr.as_ref());
        }
        if self.lighting.environment == HDRI_ENVIRONMENT {
            self.hdri.as_ref().map(|asset| asset.texture.clone())
        } else {
            None
        }
    }

    fn lens_ui(&mut self, ui: &mut egui::Ui) {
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

    fn navigation_ui(&mut self, ui: &mut egui::Ui) -> Option<Camera> {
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

    fn preset_action(&mut self, action: preset_gallery::Action) {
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

    /// Loads an old whole-project `.mvpreset` the way the benchmarks need it: values, output
    /// settings, trees and HDRI.
    #[cfg(test)]
    fn load_benchmark_preset(&mut self, path: &str) {
        let mut workspace = std::mem::take(&mut self.graph_workspace);
        let preset = mengervibes::math_graph::Project::open(path).unwrap();
        assert!(workspace.apply_scene_preset(self, &preset));
        self.preset_status = "Preset loaded".into();
        self.graph_workspace = workspace;
    }

    fn new_project(&mut self) {
        self.graph_workspace.discard_project();
        self.reset_to_defaults();
        // A new project starts with its own undo history.
        self.history = Default::default();
        self.history_actions.clear();
        self.observe_history(false);
        self.preset_status = "New project.".into();
    }

    fn reset_to_defaults(&mut self) {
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

    fn update_render_frame(&mut self, ctx: &egui::Context) {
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

    fn pointer_in_graph_viewport(&self) -> bool {
        self.graph_workspace.viewport.is_some_and(|rect| {
            self.egui_ctx.input(|state| state.pointer.hover_pos()).is_some_and(|p| rect.contains(p))
        }) && !self.egui_ctx.is_using_pointer()
    }

    fn camera_uniforms(&self, size: [f32; 2], progress: Option<u32>, frame: [f32; 4], export: bool) -> [f32; CAMERA_UNIFORM_FLOATS] {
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
            if graph.recipe.owns_mutation {
                uniforms[96..98].copy_from_slice(&[1.0, 0.0]);
            }
            uniforms[GRAPH_PARAMETER_OFFSET..].copy_from_slice(&graph.recipe.parameters);
        }
        uniforms
    }

    fn preset_values(&self) -> [f32; PRESET_VALUE_COUNT] {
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

    #[cfg(test)]
    fn preset_text(&self) -> String {
        let values = self.preset_values().into_iter().map(|x| x.to_string()).collect::<Vec<_>>().join("\n");
        match self.hdri.as_ref().filter(|asset| !asset.embedded) {
            Some(asset) => format!("HDRI={}\n{values}", asset.path.display()),
            None => values,
        }
    }
    #[cfg(test)]
    fn save_preset(&mut self, path: impl AsRef<std::path::Path>) -> bool {
        match std::fs::write(path, self.preset_text()) { Ok(()) => { self.preset_status = "Preset saved; capturing preview".into(); true }, Err(e) => { self.preset_status = format!("Save failed: {e}"); false } }
    }
    fn load_preset(&mut self, path: impl AsRef<std::path::Path>) -> bool {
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

    fn restore_formula(&mut self, v: &[f32]) {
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

    fn restore_scene(&mut self, v: &[f32]) {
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
impl ApplicationHandler<startup::Event> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() { return; }
        let icon = image::load_from_memory_with_format(
            include_bytes!("../assets/mengervibes.png"),
            image::ImageFormat::Png,
        )
        .expect("Decode the embedded application icon")
        .into_rgba8();
        let (width, height) = icon.dimensions();
        let icon = winit::window::Icon::from_rgba(icon.into_raw(), width, height)
            .expect("Create the application icon");
        let attributes = Window::default_attributes()
            .with_title(self.project_title())
            .with_inner_size(winit::dpi::LogicalSize::new(960, 960))
            .with_window_icon(Some(icon.clone()));
        #[cfg(target_os = "windows")]
        let attributes = {
            use winit::platform::windows::WindowAttributesExtWindows;
            attributes.with_taskbar_icon(Some(icon))
        };
        let window = Arc::new(event_loop.create_window(attributes).expect("Window"));
        window.request_redraw();
        self.window = Some(window);
    }
    fn user_event(&mut self, _: &ActiveEventLoop, event: startup::Event) {
        let Some(window) = self.window.as_ref().cloned() else { return; };
        match event {
            startup::Event::Stage(stage) => self.startup.set_stage(stage),
            startup::Event::UpdateChecked(result) => self.about.finish(result),
            startup::Event::CreateSurface { instance, reply } => startup::create_surface(window.clone(), instance, reply),
            startup::Event::Finished(Err(error)) => self.startup.fail(error),
            startup::Event::Finished(Ok(renderer)) => {
                let mut renderer = *renderer;
                let size = window.inner_size();
                if size.width != renderer.config.width || size.height != renderer.config.height {
                    renderer.resize(size.width, size.height);
                }
                self.renderer = Some(renderer);
                self.egui_state = Some(egui_winit::State::new(
                    self.egui_ctx.clone(), egui::ViewportId::ROOT, &*window,
                    Some(window.scale_factor() as f32), window.theme(), None,
                ));
                install_interface_font(&self.egui_ctx);
                self.last_frame = Instant::now();
                self.observe_history(false);
                let elapsed = self.startup.started.map_or(0.0, |started| started.elapsed().as_secs_f64());
                println!("Startup: viewer ready after {elapsed:.2}s");
                println!("WASD: fly | E/Q: up/down | right mouse: look | wheel: speed | R: reset | C: bulb section | Up/Down: section | Page Up/Down: bulb power");
            }
        }
        window.request_redraw();
    }
    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, mut event: WindowEvent) {
        if self.renderer.is_none() {
            let Some(window) = self.window.as_ref() else { return; };
            match event {
                WindowEvent::CloseRequested => event_loop.exit(),
                WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => window.request_redraw(),
                WindowEvent::RedrawRequested => {
                    self.startup.paint(window);
                    if self.startup.started.is_none() {
                        self.startup.start(window.inner_size(), self.event_proxy.as_ref().expect("Event proxy").clone());
                        if self.startup.next_repaint.is_none() { window.request_redraw(); }
                    }
                }
                _ => {}
            }
            return;
        }
        if let Some(window) = &self.window {
            match &mut event {
                WindowEvent::CursorMoved { position, .. } => {
                    *position = self.graph_workspace.track_cursor(window, *position, self.egui_ctx.pixels_per_point());
                }
                WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Left, .. } => {
                    self.graph_workspace.end_graph_drag(window);
                }
                WindowEvent::MouseInput { state, button: MouseButton::Middle, .. } => {
                    let handled = match state {
                        ElementState::Pressed if !self.input_blocked() && !self.looking => {
                            self.graph_workspace.begin_canvas_grab(window, &self.egui_ctx)
                        }
                        ElementState::Released => self.graph_workspace.end_pan_grab(window),
                        _ => false,
                    };
                    if handled {
                        window.request_redraw();
                        return;
                    }
                }
                WindowEvent::CursorLeft { .. } => self.graph_workspace.forget_cursor(window),
                WindowEvent::Focused(false) => {
                    self.graph_workspace.end_canvas_grab(window, false);
                    self.graph_workspace.forget_cursor(window);
                }
                _ => {}
            }
        }
        if let WindowEvent::ModifiersChanged(modifiers) = &event {
            self.modifiers = modifiers.state();
        }
        let mut text_history_shortcut = false;
        if let WindowEvent::KeyboardInput { event: key, is_synthetic: false, .. } = &event {
            let modifiers = self.modifiers;
            if !self.input_blocked() && modifiers.control_key() && !modifiers.alt_key() && !modifiers.super_key()
                && matches!(key.physical_key, PhysicalKey::Code(KeyCode::KeyZ | KeyCode::KeyY))
            {
                if !text_edit_is_focused(&self.egui_ctx) {
                    if key.state == ElementState::Pressed && !key.repeat {
                        self.history_actions.push(if modifiers.shift_key()
                            || key.physical_key == PhysicalKey::Code(KeyCode::KeyY)
                        {
                            history::Action::Redo
                        } else {
                            history::Action::Undo
                        });
                        if let Some(window) = &self.window { window.request_redraw(); }
                    }
                    return;
                }
                text_history_shortcut = true;
            }
        }
        if matches!(event, WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. })
            && self.egui_ctx.is_pointer_over_area() && !self.looking
            && !self.keys.iter().any(|key| matches!(key, KeyCode::KeyW | KeyCode::KeyA | KeyCode::KeyS | KeyCode::KeyD | KeyCode::KeyE | KeyCode::KeyQ))
        {
            // End camera coasting when an edit in the panel begins.
            self.camera.velocity = [0.0; 3];
            self.observe_history(false);
        }
        let graph_pointer = self.pointer_in_graph_viewport();
        if let (Some(window), Some(state)) = (&self.window, &mut self.egui_state) {
            #[cfg(windows)]
            let graph_pointer = if let WindowEvent::MouseWheel { device_id, .. } = &event
                && let Some(position) = cursor_in_window(window)
            {
                let size = window.inner_size();
                if position.x < 0.0 || position.y < 0.0
                    || position.x >= f64::from(size.width) || position.y >= f64::from(size.height)
                {
                    return;
                }
                // Windows can send a wheel event before the next cursor-move event.
                let _ = state.on_window_event(window, &WindowEvent::CursorMoved { device_id: *device_id, position });
                let point = position.to_logical::<f32>(
                    window.scale_factor() * f64::from(self.egui_ctx.zoom_factor()),
                );
                self.graph_workspace.viewport.is_some_and(|rect| rect.contains(egui::pos2(point.x, point.y)))
                    && !self.egui_ctx.is_using_pointer()
            } else {
                graph_pointer
            };
            let response = state.on_window_event(window, &event);
            // egui reports that RedrawRequested itself needs repainting; asking
            // for another redraw here would make the viewport render forever.
            if response.repaint && !matches!(event, WindowEvent::RedrawRequested) { window.request_redraw(); }
            if text_history_shortcut { return; }
            if matches!(event, WindowEvent::MouseWheel { .. }) && !graph_pointer {
                return;
            }
            let viewport_mouse = graph_pointer && matches!(event, WindowEvent::MouseInput { .. } | WindowEvent::MouseWheel { .. });
            if ((response.consumed && !viewport_mouse) || self.input_blocked()) && matches!(event, WindowEvent::KeyboardInput { .. } | WindowEvent::MouseInput { .. } | WindowEvent::MouseWheel { .. }) {
                if let WindowEvent::KeyboardInput { ref event, .. } = event { if event.state == ElementState::Released { if let PhysicalKey::Code(key) = event.physical_key { self.keys.remove(&key); } } }
                if matches!(event, WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Right, .. }) { self.looking = false; }
                return;
            }
        }
        match event {
            WindowEvent::CloseRequested => {
                if self.confirm_close() {
                    if let Some(job) = &self.render_job {
                        job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    event_loop.exit();
                } else if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            WindowEvent::Resized(size) => {
                if let Some(renderer) = &mut self.renderer {
                    renderer.resize(size.width, size.height);
                    self.last_scene.clear();
                }
                if let Some(window) = &self.window { window.request_redraw(); }
            }
            WindowEvent::KeyboardInput { event, .. } => {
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
            WindowEvent::MouseInput { state, button: MouseButton::Right, .. } => {
                self.looking = state == ElementState::Pressed;
                if let Some(window) = &self.window { window.request_redraw(); }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let delta = match delta { MouseScrollDelta::LineDelta(_, y) => y, MouseScrollDelta::PixelDelta(p) => (p.y as f32) / 100.0 };
                self.camera.speed = (self.camera.speed * (delta * 0.2).exp()).clamp(0.001, 100.0);
                self.speed_shown = Some(Instant::now());
                if let Some(window) = &self.window { window.request_redraw(); }
            }
            WindowEvent::CursorLeft { .. } => {
                if !self.graph_workspace.canvas_grabbing() {
                    self.graph_workspace.cancel_pointer_drag();
                }
                if let Some(window) = &self.window { window.request_redraw(); }
            }
            WindowEvent::Focused(false) => {
                self.keys.clear();
                self.looking = false;
                self.graph_workspace.cancel_pointer_drag();
                self.modifiers = winit::keyboard::ModifiersState::empty();
                if let Some(window) = &self.window { window.request_redraw(); }
            }
            WindowEvent::RedrawRequested => {
                // Take finished CPU frames first: the early return below must not delay them.
                self.cpu_viewport.poll(&self.egui_ctx, self.adaptive_viewport.budget_ms);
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
                    while let Ok(update) = job.receiver.try_recv() {
                        match update {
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
                let denoise_viewport = if viewport_visible && render_region.is_none() && !self.diagnostic && !self.section_active() { self.output.viewport_denoise } else { None };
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
                        if renderer.viewport.viewport_denoise.start(&renderer.viewport.device, &renderer.viewport.queue, &renderer.viewport.accumulation, render_size,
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
            _ => {}
        }
    }
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.renderer.is_none() {
            if let Some(mut deadline) = self.startup.next_repaint {
                let now = Instant::now();
                if now >= deadline {
                    if let Some(window) = &self.window { window.request_redraw(); }
                    deadline = now + Duration::from_secs(1);
                    self.startup.next_repaint = Some(deadline);
                }
                event_loop.set_control_flow(ControlFlow::WaitUntil(deadline));
            } else {
                event_loop.set_control_flow(ControlFlow::Wait);
            }
            return;
        }
        if let Some(renderer) = &mut self.renderer {
            if let Some(result) = renderer.viewport.poll_viewport_work() {
                if let Some(stats) = result { self.adaptive_viewport.observe(stats); }
                if let Some(window) = &self.window {
                    if renderer.viewport.poll_redraw { window.request_redraw(); }
                }
                renderer.viewport.poll_redraw = false;
            }
            if renderer.viewport.viewport_in_flight.is_some() {
                event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + adaptive_viewport::POLL_INTERVAL));
                return;
            }
            match self.gpu_progress.poll_completion(&renderer.viewport.device) {
                Some(true) => {
                    if let Some(window) = &self.window { window.request_redraw(); }
                }
                Some(false) => {
                    event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + adaptive_viewport::POLL_INTERVAL));
                    return;
                }
                None => {}
            }
        }
        let now = Instant::now();
        let repaint_ui = self.ui_deadline.is_some_and(|deadline| deadline <= now);
        if repaint_ui { self.ui_deadline = None; }
        let refine_viewport = self.gpu_progress.tick(now);
        if (repaint_ui || refine_viewport) && let Some(window) = &self.window {
            window.request_redraw();
        }
        let next_deadline = self.gpu_progress.deadline.into_iter().chain(self.ui_deadline).min();
        event_loop.set_control_flow(next_deadline.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }
    fn device_event(&mut self, _: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        if let DeviceEvent::MouseMotion { delta } = event {
            if self.graph_workspace.canvas_motion(delta, self.egui_ctx.pixels_per_point()) {
                if let Some(window) = &self.window { window.request_redraw(); }
            } else if self.looking {
                let dx = delta.0 as f32 * 0.003;
                let dy = delta.1 as f32 * 0.003;
                self.navigate_view(|view| view.look(dx, dy));
                if let Some(window) = &self.window { window.request_redraw(); }
            }
        }
    }
}
fn main() {
    let mut args = std::env::args_os().skip(1);
    let command = args.next();
    let result = match command.as_deref().and_then(std::ffi::OsStr::to_str) {
        Some("--mcp") => Some(mengervibes::math_graph::mcp::run_cli(args)),
        Some("--render-cpu") => Some(render_cli::run(args)),
        _ => None,
    };
    if let Some(result) = result {
        if let Err(error) = result {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    let event_loop = EventLoop::<startup::Event>::with_user_event().build().expect("Event loop");
    let mut app = App { event_proxy: Some(event_loop.create_proxy()), ..App::default() };
    event_loop.run_app(&mut app).expect("Application");
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    #[test]
    #[ignore = "Requires a Windows desktop to verify the actual viewport presentation"]
    fn cpu_viewport_keeps_last_gpu_image_until_its_first_frame() {
        use super::*;
        use winit::platform::windows::EventLoopBuilderExtWindows;

        struct Probe<'a> {
            app: App,
            passed: &'a mut bool,
            switched: bool,
            held_image: bool,
            deadline: Instant,
        }

        impl ApplicationHandler<startup::Event> for Probe<'_> {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                let window = event_loop.create_window(Window::default_attributes()
                    .with_active(false).with_inner_size(winit::dpi::PhysicalSize::new(640, 480))).unwrap();
                let window = Arc::new(window);
                window.request_redraw();
                self.app.window = Some(window);
            }

            fn user_event(&mut self, event_loop: &ActiveEventLoop, event: startup::Event) {
                self.app.user_event(event_loop, event);
            }

            fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
                self.app.window_event(event_loop, id, event);
                let Some(renderer) = &self.app.renderer else { return };
                if !self.switched && renderer.viewport.last_viewport_composite.is_some() {
                    self.app.output.device = cpu_render::Device::Cpu;
                    self.app.graph_workspace.scene = None;
                    self.switched = true;
                    self.app.window.as_ref().unwrap().request_redraw();
                }
                if renderer.viewport.show_last_viewport_composite && renderer.viewport.last_viewport_composite.is_some() {
                    self.held_image = true;
                }
                if self.app.cpu_viewport.has_image() {
                    *self.passed = self.held_image
                        && renderer.viewport.hide_viewport
                        && renderer.viewport.viewport_pipelines().is_none()
                        && renderer.viewport.viewport_in_flight.is_none()
                        && !renderer.viewport.intelligent_sampling.enabled
                        && renderer.viewport.viewport_denoise.active_snapshot().is_none();
                    event_loop.exit();
                }
            }

            fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
                if Instant::now() >= self.deadline || self.app.cpu_viewport.session.error.is_some() {
                    event_loop.exit();
                    return;
                }
                self.app.about_to_wait(event_loop);
                match event_loop.control_flow() {
                    ControlFlow::Wait => event_loop.set_control_flow(ControlFlow::WaitUntil(self.deadline)),
                    ControlFlow::WaitUntil(next) if next > self.deadline => {
                        event_loop.set_control_flow(ControlFlow::WaitUntil(self.deadline));
                    }
                    _ => {}
                }
            }
        }

        let event_loop = EventLoop::<startup::Event>::with_user_event().with_any_thread(true).build().unwrap();
        let mut app = App { event_proxy: Some(event_loop.create_proxy()), ..App::default() };
        app.mutation.formula = Some(Fractal::Mandelbox);
        app.mutation.weight = 0.4;
        let mut passed = false;
        event_loop.run_app(&mut Probe {
            app, passed: &mut passed, switched: false, held_image: false,
            deadline: Instant::now() + Duration::from_secs(45),
        }).unwrap();
        assert!(passed, "Keep the last GPU image until the CPU presents a frame without a GPU render graph");
    }

    fn open_render_controls(app: &mut super::App, ctx: &egui::Context, screen: egui::Rect) -> egui::FullOutput {
        let mut draw = |events| ctx.run(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ctx| app.ui(ctx));
        for label in ["Viewport", "Render Settings · Default"] {
            let heading = draw(vec![]).shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == label => Some(text.visual_bounding_rect().center()),
                _ => None,
            }).max_by(|a, b| a.x.total_cmp(&b.x)).expect("Settings section in Properties");
            let button = |pressed| egui::Event::PointerButton {
                pos: heading, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            draw(vec![egui::Event::PointerMoved(heading), button(true)]);
            draw(vec![button(false)]);
        }
        draw(vec![])
    }

    #[test]
    fn aperture_shape_round_trips_and_legacy_presets_keep_a_circular_aperture() {
        let mut app = super::App::default();
        app.fractal = super::Fractal::FourBranch;
        app.effects.dof_enabled = true;
        app.effects.aperture_blades = 6;
        app.effects.aperture_rotation = 30.0;
        let preset = app.preset_values();
        let mut restored = super::App::default();
        restored.restore_scene(&preset);
        assert_eq!(restored.effects.bokeh(), [6.0, 30.0]);
        let uniforms = restored.camera_uniforms([640.0, 480.0], None, [0.0; 4], true);
        assert_eq!(&uniforms[super::BOKEH_UNIFORM_OFFSET..][..2], &[6.0, 30.0_f32.to_radians()]);
        restored.restore_scene(&preset[..super::PRESET_BOKEH_FIELDS]);
        assert_eq!(restored.fractal, super::Fractal::FourBranch);
        assert_eq!(restored.effects.bokeh(), [0.0, 0.0]);
    }

    #[test]
    fn render_controls_fit_in_the_explore_workspace() {
        let mut app = super::App::default();
        app.lighting.path_traced = true;
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1120.0, 1300.0));
        let frame = open_render_controls(&mut app, &ctx, screen);
        for label in ["Intelligent ray sampling", "Denoise Interval", "Moving bounces", "Max bounces"] {
            let (bounds, clip) = frame.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == label => Some((text.visual_bounding_rect(), shape.clip_rect)),
                _ => None,
            }).unwrap_or_else(|| panic!("Missing Render panel label {label}"));
            assert!(clip.contains_rect(bounds), "{label} is clipped: {bounds:?} outside {clip:?}");
        }
    }

    #[test]
    fn hdr_environment_intensity_survives_preset_restore() {
        let mut app = super::App::default();
        app.lighting.path_traced = true;
        app.lighting.environment = super::HDRI_ENVIRONMENT;
        app.lighting.environment_strength = 10.0;
        let mut values = app.preset_values();
        let mut restored = super::App::default();
        restored.restore_scene(&values);
        assert_eq!(restored.lighting.environment_strength, 10.0);

        let uniforms = restored.camera_uniforms([640.0, 480.0], None, [0.0; 4], true);
        assert_eq!(&uniforms[super::LIGHTING_UNIFORM_OFFSET..][..3], &[10.0; 3]);

        values[super::PRESET_PATH_FIELDS] = 0.0;
        restored.restore_scene(&values);
        assert_eq!(restored.lighting.environment, super::HDRI_ENVIRONMENT);
        assert_eq!(restored.lighting.environment_strength, 10.0);

        values[super::PRESET_PATH_FIELDS + 1] = 0.0;
        restored.restore_scene(&values);
        assert_eq!(restored.lighting.environment_strength, 2.0);
    }

    #[test]
    fn png_uses_the_viewports_stationary_detail_settings() {
        let mut app = super::App::default();
        app.still_samples = 128;
        for (quality, stationary_quality) in [(0.7, 0.7 * 1.25), (4.0, 4.0), (8.0, 8.0)] {
            app.quality = quality;
            for path_traced in [false, true] {
                app.lighting.path_traced = path_traced;
                let viewport = app.camera_uniforms([1380.0, 900.0], Some(0), [0.0; 4], false);
                let moving = app.camera_uniforms([1380.0, 900.0], None, [0.0; 4], false);
                let export = app.camera_uniforms([3840.0, 2160.0], None, [0.0; 4], true);
                assert_eq!([export[18], export[23]], [stationary_quality, 1.0]);
                assert_eq!([viewport[18], viewport[23]], [stationary_quality, 1.0]);
                assert_eq!([moving[18], moving[23]], [quality, 0.0]);
                assert_eq!(app.still_sample_target(), 128);
            }
        }
        assert_eq!(app.output.samples, 16);
        let mut legacy = app.preset_values();
        legacy[20] = 0.0;
        legacy[34] = 64.0;
        app.restore_scene(&legacy[..super::PRESET_MOVING_SAMPLES]);
        assert_eq!(app.still_sample_target(), super::DEFAULT_VIEWPORT_SAMPLES);
        app.diagnostic = true;
        assert_eq!(app.still_sample_target(), 1);
    }

    #[test]
    fn shift_drag_tracks_relative_motion_and_respects_slider_limits() {
        for (range, start, logarithmic, degrees) in [
            (-2.5..=-1.15, -1.5, false, false),
            (0.2..=0.5234, 0.5, false, false),
            (0.0001..=30.0, 0.1, true, false),
            (0.0..=30.0, 0.1, true, false),
            (-180.0..=180.0, 20.0, false, true),
        ] {
            let ctx = egui::Context::default();
            let track_width = ctx.style().spacing.slider_width;
            let mut value = start;
            let mut frame = |shift, events| {
                let mut track = egui::Rect::NOTHING;
                let _ = ctx.run(egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 300.0))),
                    modifiers: egui::Modifiers { shift, ..Default::default() },
                    events,
                    ..Default::default()
                }, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        track = super::precision_slider(ui, &mut value, range.clone(), "Test", logarithmic, degrees).rect;
                    });
                });
                (track, value)
            };
            let (rect, _) = frame(false, vec![]);
            let pos = egui::pos2(rect.left() + 8.0, rect.center().y);
            let button = |pos, pressed, shift| egui::Event::PointerButton {
                pos, pressed, button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers { shift, ..Default::default() },
            };
            assert_eq!(frame(true, vec![egui::Event::PointerMoved(pos), button(pos, true, true)]).1, start);
            let next = pos + egui::vec2(track_width / 2.0, 0.0);
            let actual = frame(true, vec![egui::Event::PointerMoved(next)]).1;
            let (lo, hi) = (*range.start(), *range.end());
            let mid = if logarithmic {
                let floor = if lo == 0.0 { 0.0001 } else { lo };
                start * ((hi / floor).ln() * 0.05).exp()
            } else {
                start + (hi - lo) * 0.05
            };
            assert!((actual - mid).abs() < 1.0e-5, "range {range:?}: {actual} vs {mid}");
            assert_eq!(frame(false, vec![]).1, actual);
            assert_eq!(frame(false, vec![button(next, false, false)]).1, actual);

            frame(true, vec![egui::Event::PointerMoved(pos), button(pos, true, true)]);
            let right = pos + egui::vec2(2000.0, 0.0);
            let left = pos - egui::vec2(2000.0, 0.0);
            assert_eq!(frame(true, vec![egui::Event::PointerMoved(right)]).1, hi);
            assert_eq!(frame(true, vec![egui::Event::PointerMoved(left)]).1, lo);
            assert_eq!(frame(true, vec![button(left, false, true)]).1, lo);
        }
    }

    #[test]
    fn startup_frames_menger_from_above_a_corner() {
        let app = super::App::default();
        assert_eq!(app.fractal, super::Fractal::Menger);
        assert_eq!(app.material, super::MATCAP_MATERIAL);
        assert_eq!(app.matcap.style_name(), "Original");
        assert_eq!(app.project_title(), "MengerVibes - Untitled *");
        let [x, y, z] = app.camera.position;
        assert!(x > 1.0 && x == y && y == z);
        assert_eq!(app.camera.view_roll(), 0.0);
        let [forward, _, _] = app.camera.basis(app.camera.view_roll());
        let expected = -1.0 / 3.0_f32.sqrt();
        assert!(forward.into_iter().all(|axis| (axis - expected).abs() < 1.0e-6));
    }

    #[test]
    fn rolled_camera_looks_horizontally_across_the_pole() {
        let mut camera = super::Camera {
            pitch: 1.54,
            roll: std::f32::consts::FRAC_PI_2,
            ..Default::default()
        };
        let [_, _, initial_up] = camera.basis(camera.view_roll());
        for _ in 0..8 {
            camera.look(0.01, 0.0);
            let [_, _, up] = camera.basis(camera.view_roll());
            for (actual, expected) in up.into_iter().zip(initial_up) {
                assert!((actual - expected).abs() < 1.0e-5);
            }
        }
        assert_eq!(camera.roll, std::f32::consts::FRAC_PI_2);
        assert!(camera.pitch < 1.54);
        camera.set_roll(0.0);
        assert_eq!(camera.view_roll(), 0.0);
    }

    #[test]
    fn switching_formulas_reframes_only_a_camera_at_its_starting_view() {
        use super::Fractal::{Mandelbox, Mandelbulb, Menger};
        let mut app = super::App::default();
        assert_eq!(app.fractal, Menger);
        app.select_fractal(Mandelbox);
        assert_eq!(app.camera.position, super::Camera::framed_view(Mandelbox).position);
        app.camera.position = [2.0, 4.0, 8.0];
        app.select_fractal(Mandelbulb);
        assert_eq!(app.camera.position, [2.0, 4.0, 8.0]);
        app.reset_framing();
        assert_eq!(app.camera.position, super::Camera::framed_view(Mandelbulb).position);
        assert_eq!(app.effects.focal, super::STARTING_FOCAL_MM);
    }

    #[test]
    fn a_preset_thumbnail_is_the_render_frame_with_its_own_shape() {
        let mut window = image::RgbaImage::from_pixel(100, 200, image::Rgba([0, 0, 255, 255]));
        for y in 20..70 {
            for x in 10..60 {
                window.put_pixel(x, y, image::Rgba([255, 0, 0, 255]));
            }
        }
        let frame = egui::Rect::from_min_max(egui::pos2(10.0, 20.0), egui::pos2(60.0, 70.0));
        let thumb = super::preset_thumbnail(&window, Some(frame), 1.0);
        assert_eq!(thumb.dimensions(), (140, 140));
        assert!(thumb.pixels().all(|pixel| pixel.0 == [255, 0, 0, 255]));
        // Points are scaled to pixels, and the thumbnail keeps a wide frame wide.
        let wide = egui::Rect::from_min_max(egui::pos2(5.0, 10.0), egui::pos2(30.0, 20.0));
        assert_eq!(super::preset_thumbnail(&window, Some(wide), 2.0).dimensions(), (200, 80));
        // No frame, or one outside the capture: the whole image, in proportion.
        assert_eq!(super::preset_thumbnail(&window, None, 1.0).dimensions(), (70, 140));
        let outside = egui::Rect::from_min_max(egui::pos2(500.0, 500.0), egui::pos2(600.0, 600.0));
        assert_eq!(super::preset_thumbnail(&window, Some(outside), 1.0).dimensions(), (70, 140));
    }

    #[test]
    fn reset_defaults_restores_the_startup_state_and_can_be_undone() {
        let mut app = super::App::default();
        app.fractal = super::Fractal::Mandelbox;
        app.camera.position = [4.0, 2.0, 6.0];
        app.exposure = 1.7;
        app.effects.focal = 55.0;
        app.output.width = 800;
        app.output.viewport_denoise = Some(super::denoise::Backend::Cpu);
        app.hdri_input = "environment.hdr".into();
        app.picking_focus = true;
        app.gpu_progress.samples = 12;
        app.show_frame = false;
        let edited = app.preset_values();

        app.reset_to_defaults();

        let defaults = super::App::default();
        assert_eq!(app.preset_values(), defaults.preset_values());
        assert_eq!(app.output.width, defaults.output.width);
        assert_eq!(app.output.viewport_denoise, defaults.output.viewport_denoise);
        assert_eq!(app.show_frame, defaults.show_frame);
        assert_eq!(app.gpu_progress.samples, 0);
        assert!(app.hdri_input.is_empty());
        assert!(!app.picking_focus);

        app.history_actions.push(super::history::Action::Undo);
        assert!(app.apply_history_actions());
        assert_eq!(app.preset_values(), edited);
        assert_eq!(app.output.width, 800);
        assert!(!app.show_frame);
    }

    #[test]
    fn formula_depths_round_trip_for_base_and_mutations() {
        use super::Fractal::{Mandelbox, Sierpinski};
        let mut app = super::App::default();
        app.fractal = Sierpinski;
        app.sierpinski.depth = 14;
        app.orbit_depths = super::OrbitDepths([5, 14, 10, 8]);
        app.mutation.formula = Some(Mandelbox);
        app.mutation.orbit_depths.0[1] = 14;
        app.extra_mutations.push(super::MutationStage::default());
        app.extra_mutations[0].sierpinski.depth = 3;
        app.extra_mutations[0].orbit_depths.0[2] = 7;

        let mut loaded = super::App::default();
        loaded.restore_scene(&app.preset_values());
        assert_eq!(loaded.fractal, Sierpinski);
        assert_eq!(loaded.preset_values(), app.preset_values());
        let uniforms = loaded.camera_uniforms([100.0; 2], None, [0.0; 4], true);
        assert_eq!(uniforms[super::SIERPINSKI_UNIFORM_OFFSET], 14.0);
        assert_eq!(uniforms[super::ORBIT_DEPTH_UNIFORM_OFFSET..super::FOUR_BRANCH_UNIFORM_OFFSET], [-6.0, 3.0, -1.0, -3.0]);
        assert_eq!(loaded.mutation.field_uniforms(Mandelbox, 0.5)[2], 3.0);
        assert_eq!(loaded.extra_mutations[0].field_uniforms(Sierpinski, 0.5)[4], 3.0);

        loaded.restore_scene(&super::App::default().preset_values()[..super::PRESET_SIERPINSKI_FIELDS]);
        assert_eq!(loaded.sierpinski, super::SierpinskiParameters::default());
        assert_eq!(loaded.orbit_depths, super::OrbitDepths::default());
    }

    #[test]
    fn four_branch_parameters_survive_presets_and_reach_the_shader() {
        use super::{App, FourBranchParameters, Fractal, MutationStage};
        let parameters = FourBranchParameters { depth: 14, thickness: 0.13, spread: 1.2, twist: -45.0 };
        let mut app = App::default();
        app.select_fractal(Fractal::FourBranch);
        app.four_branch = parameters;
        let mut restored = App::default();
        restored.restore_scene(&app.preset_values());
        assert_eq!(restored.fractal, Fractal::FourBranch);
        assert_eq!(restored.four_branch, parameters);
        let uniforms = restored.camera_uniforms([100.0; 2], None, [0.0; 4], true);
        let offset = super::FOUR_BRANCH_UNIFORM_OFFSET;
        assert_eq!(uniforms[offset..offset + 5], parameters.uniforms());

        app.fractal = Fractal::Sierpinski;
        app.mutation.formula = Some(Fractal::FourBranch);
        app.mutation.four_branch = parameters;
        app.extra_mutations.push(MutationStage { four_branch: parameters, ..MutationStage::default() });
        restored.restore_scene(&app.preset_values());
        assert_eq!(restored.mutation.field_uniforms(Fractal::FourBranch, 0.5)[4..9], parameters.uniforms());
        assert_eq!(restored.extra_mutations[0].four_branch, parameters);

        let old_preset = app.preset_values();
        restored.restore_scene(&old_preset[..super::PRESET_FOUR_BRANCH_FIELDS]);
        assert_eq!(restored.fractal, Fractal::Sierpinski);
        assert_eq!(restored.four_branch, FourBranchParameters::default());
        assert_eq!(restored.mutation.four_branch, FourBranchParameters::default());
    }

    #[test]
    fn matcap_preset_round_trips_with_separate_principled_settings() {
        let path = std::env::temp_dir().join(format!("mengervibes-matcap-test-{}.txt", std::process::id()));
        let mut app = super::App::default();
        app.select_material(super::MATCAP_MATERIAL);
        app.matcap.style = 3;
        app.matcap.rotation = 35.0;
        app.matcap.roughness = 0.42;
        app.matcap.metallic = 0.75;
        app.matcap.finish.coat = 0.3;
        app.custom_finish.coat = 0.5;
        assert!(app.save_preset(&path));
        let mut loaded = super::App::default();
        loaded.load_preset(&path);
        std::fs::remove_file(path).unwrap();
        assert_eq!(loaded.material, super::MATCAP_MATERIAL);
        assert_eq!(loaded.matcap.values(), app.matcap.values());
        assert_eq!(loaded.custom_finish.coat, 0.5);
        let uniforms = loaded.camera_uniforms([100.0; 2], None, [0.0; 4], true);
        assert_eq!(uniforms[12], 4.0);
        assert_eq!(uniforms[52], 35.0_f32.to_radians());
    }

    #[test]
    fn presets_round_trip_and_recover_duplicated_sample_count() {
        let path = std::env::temp_dir().join(format!("mengervibes-preset-test-{}.txt", std::process::id()));
        let path = path.to_str().unwrap();
        let mut original = super::App::default();
        original.camera.position = [1.0, 2.0, 3.0];
        original.camera.roll = 0.7;
        original.camera.look_roll = -0.3;
        original.camera.pitch = 1.56;
        original.exposure = 2.2;
        original.distant_filter = 3.3;
        original.still_samples = 64;
        original.moving_samples = 4;
        original.ao_strength = 4.0;
        original.moving_bounces = 3;
        original.lighting.color = [0.1, 0.2, 0.3];
        original.lighting.environment_color = [0.8, 0.5, 0.3];
        original.lighting.environment_strength = 0.45;
        original.lighting.angular_radius = 8.0;
        original.lighting.enabled = false;
        original.select_material(super::DIFFUSE_GRAY_MATERIAL);
        original.material_settings = [0.18, 0.38, 0.58, 0.71, 0.6];
        original.material_finish.coat = 0.4;
        original.material_finish.emission_strength = 2.0;
        original.custom_finish.ior = 2.0;
        original.effects.focal = 50.0;
        original.effects.focus = 0.15;
        original.effects.aperture = 0.002;
        original.effects.dof_enabled = true;
        original.contrast = 2.5;
        original.quality = 8.0;
        original.normal_smoothing = 0.0;
        original.fractal = super::Fractal::Menger;
        original.menger_parameters.depth = 14;
        original.menger_parameters.tunnel_width = 1.15;
        original.menger_parameters.rotation = [15.0, -25.0, 138.0];
        original.background_color = [0.32, 0.45, 0.88];
        original.mandelbox_parameters.scale = -1.7;
        original.mandelbox_parameters.inner_radius = 0.65;
        original.mandelbulb_parameters.polar_offset = 0.3;
        original.mandelbulb_parameters.seed_offset = -0.2;
        original.mutation.formula = Some(super::Fractal::Mandelbulb);
        original.mutation.weight = 0.6;
        original.mutation.bulb_power = 6.0;
        original.mutation.bulb_parameters.azimuth_twist = 0.22;
        original.mutation.menger_parameters.depth = 14;
        original.mutation.menger_parameters.tunnel_width = 0.8;
        original.mutation.menger_parameters.rotation = [12.0, 50.0, -26.0];
        original.effects.fog_density = 0.4;
        assert!(original.save_preset(path));
        let text = std::fs::read_to_string(path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), super::PRESET_VALUE_COUNT);
        let mut loaded = super::App::default();
        loaded.load_preset(path);
        assert_eq!(loaded.preset_status, "Preset loaded");
        assert_eq!(loaded.camera.position, original.camera.position);
        assert_eq!(loaded.camera.roll, original.camera.roll);
        assert_eq!(loaded.camera.look_roll, original.camera.look_roll);
        assert_eq!(loaded.camera.pitch, original.camera.pitch);
        assert_eq!(loaded.exposure, original.exposure);
        assert_eq!(loaded.distant_filter, original.distant_filter);
        assert_eq!(loaded.lighting.color, original.lighting.color);
        assert_eq!(loaded.lighting.environment_color, original.lighting.environment_color);
        assert_eq!(loaded.lighting.environment_strength, original.lighting.environment_strength);
        assert_eq!(loaded.lighting.angular_radius, original.lighting.angular_radius);
        assert_eq!(loaded.material, super::DIFFUSE_GRAY_MATERIAL);
        assert_eq!(loaded.material_settings, original.material_settings);
        assert_eq!(loaded.material_finish.values(), original.material_finish.values());
        assert_eq!(loaded.custom_finish.values(), original.custom_finish.values());
        let mut legacy_path = original.preset_values();
        legacy_path[super::PRESET_PATH_FIELDS] = 1.0;
        let mut old_path_scene = super::App::default();
        old_path_scene.restore_scene(&legacy_path[..super::PRESET_SURFACE_FIELDS]);
        assert_eq!(old_path_scene.material, super::STANDARD_MATERIAL);
        assert_eq!(old_path_scene.lighting.color, original.lighting.color);
        assert!(!loaded.lighting.enabled);
        assert!(loaded.lighting.shadows);
        for export in [false, true] {
            let uniforms = loaded.camera_uniforms([64.0, 64.0], None, [0.0; 4], export);
            assert_eq!(uniforms[34], 0.0);
            assert_eq!(uniforms[24..28], [0.18, 0.38, 0.58, 1.0]);
            assert_eq!(uniforms[31], 0.0);
            assert_eq!(uniforms[super::SURFACE_UNIFORM_OFFSET..super::SIERPINSKI_UNIFORM_OFFSET],
                [1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0]);
        }
        let mut legacy_lighting = super::App::default();
        legacy_lighting.restore_scene(&original.preset_values()[..super::PRESET_LIGHT_FLAGS]);
        assert!(legacy_lighting.lighting.enabled);
        assert!(!legacy_lighting.lighting.shadows);
        assert_eq!(legacy_lighting.lighting.environment_color, [1.0; 3]);
        assert_eq!(legacy_lighting.lighting.environment_strength, 0.45);
        assert_eq!(legacy_lighting.lighting.angular_radius, 0.0);
        assert_eq!(loaded.still_samples, 64);
        assert_eq!(loaded.moving_samples, 4);
        assert_eq!(loaded.ao_strength, 4.0);
        assert_eq!(loaded.moving_bounces, 3);
        assert_eq!(legacy_lighting.moving_samples, 1);
        assert_eq!(legacy_lighting.moving_bounces, 1);
        assert_eq!(loaded.effects.preset(), original.effects.preset());
        assert_eq!(loaded.contrast, 2.5);
        assert_eq!(loaded.quality, 8.0);
        assert_eq!(loaded.normal_smoothing, 0.0);
        assert_eq!(loaded.fractal, super::Fractal::Menger);
        assert_eq!(loaded.menger_parameters, original.menger_parameters);
        assert_eq!(loaded.background_color, original.background_color);
        assert_eq!(loaded.mandelbox_parameters, original.mandelbox_parameters);
        assert_eq!(loaded.mandelbulb_parameters, original.mandelbulb_parameters);
        assert_eq!(loaded.mutation.values(), original.mutation.values());
        let legacy_effects = super::CameraEffects::from_preset(&original.effects.preset()[..8]);
        assert!(legacy_effects.dof_enabled);
        assert_eq!(legacy_effects.aperture, original.effects.aperture);
        assert!((loaded.effects.f_stop() - 12.5).abs() < 0.0001);
        loaded.effects.set_focal(100.0);
        assert!((loaded.effects.f_stop() - 12.5).abs() < 0.0001);
        assert!((loaded.effects.aperture - 0.004).abs() < 0.000001);
        loaded.effects.set_focal(original.effects.focal);
        loaded.effects.dof_enabled = false;
        loaded.output.samples = 1;
        for export in [false, true] {
            let uniforms = loaded.camera_uniforms([1920.0, 1080.0], None, [0.0; 4], export);
            assert_eq!(uniforms[42], 0.0);
            assert_eq!(uniforms[51], 2.5);
            assert_eq!(uniforms[56..60], original.mandelbox_parameters.uniforms());
            assert_eq!(uniforms[60..63], original.mandelbulb_parameters.values());
            assert_eq!(uniforms[64..80], original.menger_parameters.uniforms());
            assert_eq!(uniforms[80..83], original.background_color);
            assert_eq!(uniforms[96..98], [0.625, 1.0]);
            assert_eq!(uniforms[100], 0.375);
        }
        assert!((loaded.effects.aperture - original.effects.aperture).abs() < 0.000001);
        loaded.fractal = super::Fractal::Mandelbox;
        loaded.mutation.formula = Some(super::Fractal::Menger);
        assert!(loaded.save_preset(path));
        let mut restored = super::App::default();
        restored.load_preset(path);
        assert_eq!(restored.mutation.selected(restored.fractal), Some(super::Fractal::Menger));
        assert_eq!(restored.mutation, loaded.mutation);

        for (base, secondary) in [
            (super::Fractal::Kifs, super::Fractal::AmazingSurface),
            (super::Fractal::AmazingSurface, super::Fractal::Kifs),
            (super::Fractal::PseudoKleinian, super::Fractal::Kifs),
            (super::Fractal::AmazingSurface, super::Fractal::PseudoKleinian),
        ] {
            restored.fractal = base;
            restored.mutation.formula = Some(secondary);
            restored.fold_parameters.kifs[2] = 36.0;
            restored.fold_parameters.amazing_surface[1] = 1.2;
            restored.fold_parameters.kifs[0] = 14.0;
            restored.mutation.fold_parameters.kifs[0] = 14.0;
            restored.mutation.fold_parameters.amazing_surface[0] = -1.55;
            restored.fold_parameters.pseudo_kleinian[2] = 0.26;
            restored.mutation.fold_parameters.pseudo_kleinian[3] = -0.17;
            assert!(restored.save_preset(path));
            loaded.load_preset(path);
            assert_eq!(loaded.preset_status, "Preset loaded");
            assert_eq!(loaded.fractal, base);
            assert_eq!(loaded.mutation.selected(base), Some(secondary));
            assert_eq!(loaded.fold_parameters, restored.fold_parameters);
            assert_eq!(loaded.mutation.fold_parameters, restored.mutation.fold_parameters);
        }
        std::fs::write(path, lines[..95].join("\n")).unwrap();
        loaded.load_preset(path);
        assert_eq!(loaded.preset_status, "Preset loaded");
        assert_eq!(loaded.fold_parameters.kifs, original.fold_parameters.kifs);
        assert_eq!(loaded.fold_parameters.amazing_surface, original.fold_parameters.amazing_surface);
        assert_eq!(loaded.fold_parameters.pseudo_kleinian, super::FoldParameters::LEGACY_KLEINIAN_DEFAULTS);
        assert_eq!(loaded.mutation.values(), original.mutation.values());
        assert_eq!(loaded.mutation.fold_parameters.kifs, original.mutation.fold_parameters.kifs);
        assert_eq!(loaded.mutation.fold_parameters.amazing_surface, original.mutation.fold_parameters.amazing_surface);
        assert_eq!(loaded.mutation.fold_parameters.pseudo_kleinian, super::FoldParameters::LEGACY_KLEINIAN_DEFAULTS);
        restored.fractal = super::Fractal::PseudoKleinian;
        restored.lighting.enabled = true;
        restored.lighting.shadows = false;
        restored.lighting.environment_color = [1.0; 3];
        restored.lighting.angular_radius = 0.0;
        restored.select_material(super::DIFFUSE_GRAY_MATERIAL);
        restored.extra_mutations = vec![
            super::MutationStage {
                formula: Some(super::Fractal::Kifs), weight: 0.25,
                ..Default::default()
            },
            super::MutationStage {
                formula: Some(super::Fractal::AmazingSurface), weight: 0.5,
                ..Default::default()
            },
        ];
        restored.extra_mutations[0].fold_parameters.kifs[0] = 14.0;
        assert!(restored.save_preset(path));
        loaded.load_preset(path);
        assert_eq!(loaded.fractal, super::Fractal::PseudoKleinian);
        assert_eq!(loaded.extra_mutations, restored.extra_mutations);
        let uniforms = loaded.camera_uniforms([1920.0, 1080.0], None, [0.0; 4], false);
        assert_eq!(uniforms[96..98], [1.0 / 1.75, 2.0]);
        assert_eq!(uniforms[100], 0.25 / 1.75);
        assert_eq!(uniforms[120], 0.5 / 1.75);
        let previous = restored.preset_text();
        std::fs::write(path, previous.lines().take(super::CASCADE_PRESET_FIELDS).collect::<Vec<_>>().join("\n")).unwrap();
        loaded.load_preset(path);
        assert_eq!(loaded.camera_uniforms([1920.0, 1080.0], None, [0.0; 4], false), uniforms);

        restored.base_weight = 0.5;
        restored.mutation.formula = Some(super::Fractal::Menger);
        restored.mutation.weight = 1.0;
        restored.extra_mutations[0].weight = 1.0;
        restored.extra_mutations[1].weight = 0.5;
        assert!(restored.save_preset(path));
        loaded.load_preset(path);
        assert_eq!(loaded.base_weight, 0.5);
        let relative = loaded.camera_uniforms([1920.0, 1080.0], None, [0.0; 4], false);
        assert_eq!(relative[96..98], [1.0 / 6.0, 3.0]);
        assert_eq!([relative[100], relative[120], relative[140]], [1.0 / 3.0, 1.0 / 3.0, 1.0 / 6.0]);
        let mut former_mode = restored.preset_values();
        former_mode[super::CASCADE_PRESET_FIELDS] = 0.0;
        loaded.restore_scene(&former_mode);
        assert_eq!(loaded.camera_uniforms([1920.0, 1080.0], None, [0.0; 4], false), relative);

        std::fs::write(path, previous.lines().take(super::BASE_PRESET_FIELDS).collect::<Vec<_>>().join("\n")).unwrap();
        loaded.load_preset(path);
        assert_eq!(loaded.preset_status, "Preset loaded");
        assert_eq!(loaded.fractal, super::Fractal::PseudoKleinian);
        assert!(loaded.extra_mutations.is_empty());
        std::fs::write(path, lines[..79].join("\n")).unwrap();
        loaded.load_preset(path);
        assert_eq!(loaded.preset_status, "Preset loaded");
        assert_eq!(loaded.fractal, original.fractal);
        let legacy_folds = super::FoldParameters::from_preset(&[], &[]);
        assert_eq!(loaded.fold_parameters, legacy_folds);
        assert_eq!(loaded.mutation.fold_parameters, legacy_folds);
        assert_eq!(loaded.mutation.values(), original.mutation.values());

        std::fs::write(path, lines[..74].join("\n")).unwrap();
        loaded.load_preset(path);
        assert_eq!(loaded.preset_status, "Preset loaded");
        assert_eq!(loaded.mutation.formula, Some(super::Fractal::Mandelbulb));
        assert_eq!(loaded.mutation.menger_parameters, super::MengerParameters::default());
        std::fs::write(path, lines[..63].join("\n")).unwrap();
        loaded.load_preset(path);
        assert_eq!(loaded.preset_status, "Preset loaded");
        assert_eq!(loaded.background_color, original.background_color);
        assert_eq!(loaded.mutation.formula, None);
        std::fs::write(path, lines[..60].join("\n")).unwrap();
        loaded.load_preset(path);
        assert_eq!(loaded.preset_status, "Preset loaded");
        assert_eq!(loaded.menger_parameters, original.menger_parameters);
        assert_eq!(loaded.background_color, super::DEFAULT_BACKGROUND);
        std::fs::write(path, lines[..58].join("\n")).unwrap();
        loaded.load_preset(path);
        assert_eq!(loaded.preset_status, "Preset loaded");
        assert_eq!(loaded.fractal, super::Fractal::Menger);
        assert_eq!(loaded.menger_parameters.rotation, [0.0, 0.0, 138.0]);
        let mut previous_preset = lines[..55].to_vec();
        previous_preset[9] = "1";
        std::fs::write(path, previous_preset.join("\n")).unwrap();
        loaded.load_preset(path);
        assert_eq!(loaded.fractal, super::Fractal::Mandelbox);
        assert_eq!(loaded.menger_parameters, super::MengerParameters::default());
        assert_eq!(loaded.mandelbulb_parameters, original.mandelbulb_parameters);
        std::fs::write(path, previous_preset[..52].join("\n")).unwrap();
        loaded.load_preset(path);
        assert_eq!(loaded.mandelbox_parameters, original.mandelbox_parameters);
        assert_eq!(loaded.mandelbulb_parameters, super::MandelbulbParameters::default());
        let mut legacy = lines[..45].to_vec();
        legacy[44] = "1.6";
        std::fs::write(path, legacy.join("\n")).unwrap();
        loaded.load_preset(path);
        assert_eq!(loaded.preset_status, "Preset loaded");
        assert_eq!(loaded.camera.look_roll, 0.0);
        assert_eq!(loaded.effects.preset(), original.effects.preset());
        assert_eq!(loaded.contrast, 1.6);
        assert_eq!(loaded.mandelbox_parameters.scale, super::MandelboxParameters::LEGACY_SCALE);
        legacy[43] = "0";
        std::fs::write(path, legacy.join("\n")).unwrap();
        loaded.load_preset(path);
        assert_eq!(loaded.contrast, 1.0);
        let mut old_lines = lines[..35].to_vec();
        old_lines.insert(21, lines[34]);
        std::fs::write(path, old_lines.join("\n")).unwrap();
        let mut recovered = super::App::default();
        recovered.load_preset(path);
        assert_eq!(recovered.preset_status, "Preset loaded");
        assert_eq!(recovered.camera.roll, original.camera.roll);
        assert_eq!(recovered.lighting.color, original.lighting.color);
        assert_eq!(recovered.still_samples, 64);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn fractal_shader_parses_and_validates() {
        for source in [super::FRACTAL_SHADER, include_str!("viewport_metrics.wgsl")] {
            let module = naga::front::wgsl::parse_str(source)
                .unwrap_or_else(|error| panic!("{}", error.emit_to_string(source)));
            naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all())
                .validate(&module)
                .unwrap_or_else(|error| panic!("{}", error.emit_to_string(source)));
        }
    }

    #[test]
    fn progressive_pipelines_validate_on_gpu() {
        check_progressive_pipelines(false);
    }

    #[test]
    #[ignore = "GPU benchmark with multiple scene and resolution combinations"]
    fn benchmark_adaptive_viewport() {
        check_progressive_pipelines(true);
    }

    fn check_progressive_pipelines(benchmark: bool) {
        let instance = if benchmark {
            wgpu::Instance::new(&wgpu::InstanceDescriptor { backends: wgpu::Backends::VULKAN, ..Default::default() })
        } else {
            wgpu::Instance::default()
        };
        let Some(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else {
            eprintln!("No GPU adapter available; skipping GPU validation");
            return;
        };
        let required_features = adapter.features() & wgpu::Features::TIMESTAMP_QUERY;
        if benchmark {
            println!("Benchmark adapter: {:?}; timestamp query: {}", adapter.get_info(),
                required_features.contains(wgpu::Features::TIMESTAMP_QUERY));
            assert!(required_features.contains(wgpu::Features::TIMESTAMP_QUERY), "GPU timestamps unavailable");
        }
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { required_features, ..Default::default() }, None)).expect("GPU device");
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Fractal test"), source: wgpu::ShaderSource::Wgsl(super::FRACTAL_SHADER.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Progress test"), layout: None,
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState { module: &shader, entry_point: Some("fs_progress"), compilation_options: Default::default(), targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba16Float, blend: Some(wgpu::BlendState {
                    color: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Constant, dst_factor: wgpu::BlendFactor::OneMinusConstant, operation: wgpu::BlendOperation::Add },
                    alpha: wgpu::BlendComponent::REPLACE,
                }), write_mask: wgpu::ColorWrites::ALL,
            })] }),
            primitive: Default::default(), depth_stencil: None, multisample: Default::default(), multiview: None, cache: None,
        });
        let composite = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Composite test"), source: wgpu::ShaderSource::Wgsl(super::COMPOSITE_SHADER.into()),
        });
        let composite_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Composite test"), layout: None,
            vertex: wgpu::VertexState { module: &composite, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState { module: &composite, entry_point: Some("fs_main"), compilation_options: Default::default(), targets: &[Some(wgpu::TextureFormat::Bgra8UnormSrgb.into())] }),
            primitive: Default::default(), depth_stencil: None, multisample: Default::default(), multiview: None, cache: None,
        });
        let camera = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: super::CAMERA_UNIFORM_BYTES, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let (texture, bind) = super::GpuViewport::create_accumulation(&device, &composite_pipeline, &camera, 8, 8);
        let mut values = [0.0f32; super::CAMERA_UNIFORM_FLOATS];
        values[2] = 3.2; values[3] = 1.0; values[8] = 8.0; values[10] = 8.0; values[17] = 0.002; values[18] = 1.0; values[20] = 2.0;
        let environment = super::hdri::from_rgb(1, 1, &[0.0; 3]);
        let blue_noise = super::pixel_sampling::blue_noise_view(&device, &queue);
        let (focus_pipeline, focus_bind) = super::GpuViewport::create_focus_pipeline(&device, &queue, &shader, &camera, &environment, &blue_noise);
        let depth = super::GpuViewport::pick_focus(&device, &queue, &camera, &focus_pipeline, &focus_bind, values, [0.0, 0.0]);
        assert!(matches!(depth, Some(d) if d > 1.0 && d < 3.2), "unexpected focus depth: {depth:?}");
        assert!(super::GpuViewport::pick_focus(&device, &queue, &camera, &focus_pipeline, &focus_bind, values, [1.0, 1.0]).is_none());
        let mut inside = values;
        inside[2] = 0.0;
        let exit = super::GpuViewport::pick_focus(&device, &queue, &camera, &focus_pipeline, &focus_bind, inside, [0.0, 0.0]);
        assert!(matches!(exit, Some(d) if d > 0.25 && d < 2.0), "unexpected interior exit depth: {exit:?}");
        let mut menger = values;
        menger[9] = super::Fractal::Menger.value();
        let parameters = super::MengerParameters { depth: 1, ..Default::default() };
        menger[64..80].copy_from_slice(&parameters.uniforms());
        let focus = |view| super::GpuViewport::pick_focus(&device, &queue, &camera, &focus_pipeline, &focus_bind, view, [0.0, 0.0]);
        assert!(focus(menger).is_none(), "the central Menger tunnel must be open");
        menger[0..3].copy_from_slice(&[0.7, 0.7, 3.2]);
        let front = focus(menger);
        assert!(matches!(front, Some(d) if (d - 2.2).abs() < 0.002), "unexpected Menger front depth: {front:?}");
        menger[0..3].copy_from_slice(&[0.0, 0.5, 0.0]);
        menger[4] = std::f32::consts::FRAC_PI_2;
        let wall = focus(menger);
        assert!(matches!(wall, Some(d) if (d - 1.0 / 3.0).abs() < 0.002), "unexpected Menger tunnel wall: {wall:?}");
        values[22] = 1.0;
        values[40..43].copy_from_slice(&[1.8, 1.5, 0.025]);
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_ne_bytes()).collect();
        queue.write_buffer(&camera, 0, &bytes);
        let camera_bind = super::hdri::bind(&device, &queue, &pipeline.get_bind_group_layout(0), &camera, &environment, &blue_noise);
        let output = device.create_texture(&wgpu::TextureDescriptor {
            label: None, size: wgpu::Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8UnormSrgb, usage: wgpu::TextureUsages::RENDER_ATTACHMENT, view_formats: &[],
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        for index in 0..2 {
            let view = texture.create_view(&Default::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None, color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view, resolve_target: None,
                    ops: wgpu::Operations { load: if index == 0 { wgpu::LoadOp::Clear(wgpu::Color::BLACK) } else { wgpu::LoadOp::Load }, store: wgpu::StoreOp::Store },
                })], depth_stencil_attachment: None, timestamp_writes: None, occlusion_query_set: None,
            });
            pass.set_pipeline(&pipeline); pass.set_bind_group(0, &camera_bind, &[]);
            let weight = 1.0 / (index + 1) as f64;
            pass.set_blend_constant(wgpu::Color { r: weight, g: weight, b: weight, a: 1.0 });
            pass.draw(0..3, 0..1);
        }
        {
            let view = output.create_view(&Default::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None, color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view, resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })], depth_stencil_attachment: None, timestamp_writes: None, occlusion_query_set: None,
            });
            pass.set_pipeline(&composite_pipeline); pass.set_bind_group(0, &bind, &[]); pass.draw(0..3, 0..1);
        }
        queue.submit(Some(encoder.finish()));
        let _ = device.poll(wgpu::Maintain::Wait);
        if required_features.contains(wgpu::Features::TIMESTAMP_QUERY) {
            let sizes = if benchmark && std::env::var_os("MENGERVIBES_BENCHMARK_1080P").is_some() {
                [1920u32, 1080u32]
            } else {
                [640, 360]
            };
            let (preview, _) = super::GpuViewport::create_accumulation(&device, &composite_pipeline, &camera, sizes[0], sizes[1]);
            let view = preview.create_view(&Default::default());
            let timing = super::adaptive_viewport::GpuTiming::new(&device, &queue);
            let measure = |app: &super::App, divisor: u32, adaptive: bool| {
                let [width, height] = sizes.map(|side| side.div_ceil(divisor));
                let mut uniforms = app.camera_uniforms(sizes.map(|side| side as f32), None, [0.0; 4], false);
                if adaptive || divisor != 1 {
                    uniforms[53] = width as f32;
                    uniforms[54] = height as f32;
                }
                if adaptive {
                    uniforms[super::FULL_PRECISION_PREVIEW_UNIFORM] = sizes[1] as f32;
                    uniforms[18] = (app.quality * 1.25).min(4.0).max(app.quality);
                } else {
                    uniforms[10] /= divisor as f32;
                }
                let bytes: Vec<u8> = uniforms.iter().flat_map(|value| value.to_ne_bytes()).collect();
                queue.write_buffer(&camera, 0, &bytes);
                let mut encoder = device.create_command_encoder(&Default::default());
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("Adaptive navigation comparison"), color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view, resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                    })], depth_stencil_attachment: None, timestamp_writes: Some(timing.writes()), occlusion_query_set: None,
                });
                pass.set_viewport(0.0, 0.0, width as f32, height as f32, 0.0, 1.0);
                pass.set_pipeline(&pipeline);
                pass.set_bind_group(0, &camera_bind, &[]);
                pass.set_blend_constant(wgpu::Color::WHITE);
                pass.draw(0..3, 0..1);
                drop(pass);
                timing.resolve(&mut encoder, &device, &preview, &camera);
                queue.submit(Some(encoder.finish()));
                let pending = super::adaptive_viewport::InFlight::submit(&queue, Some(&timing), Some(super::adaptive_viewport::PreviewWork {
                    size: [width, height], divisor: divisor as f32, samples: 1,
                }));
                let _ = device.poll(wgpu::Maintain::Wait);
                let stats = pending.poll(Some(&timing)).flatten().expect("completed benchmark pass");
                assert!(stats.gpu && stats.ms > 0.0);
                assert!(stats.valid_fraction.is_some_and(|fraction| (0.0..=1.0).contains(&fraction)));
                stats
            };
            let mut app = super::App::default();
            app.lighting.shadows = false;
            let stats = measure(&app, 4, true);
            assert_eq!(stats.size, sizes.map(|side| side.div_ceil(4)));
            assert!(stats.valid_fraction.unwrap() > 0.9);
            if benchmark {
                use super::{Camera, Fractal, MutationStage};
                println!("{}×{} target; 1 primary ray/pixel; AO and shadows off", sizes[0], sizes[1]);
                for (name, base, position, mutations, path_traced) in [
                    ("Menger exterior", Fractal::Menger, None, &[][..], false),
                    ("Mandelbox exterior", Fractal::Mandelbox, None, &[][..], false),
                    ("Bulb exterior", Fractal::Mandelbulb, None, &[][..], false),
                    ("Bulb interior", Fractal::Mandelbulb, Some([0.0; 3]), &[][..], false),
                    ("Menger tunnel", Fractal::Menger, Some([0.0, 0.5, 0.0]), &[][..], false),
                    ("Bulb + Box", Fractal::Mandelbulb, None, &[Fractal::Mandelbox][..], false),
                    ("Bulb + three fields", Fractal::Mandelbulb, None, &[Fractal::Mandelbox, Fractal::AmazingSurface, Fractal::Menger][..], false),
                    ("Interior + paths", Fractal::Mandelbulb, Some([0.0; 3]), &[Fractal::Mandelbox, Fractal::Menger][..], true),
                ] {
                    app.fractal = base;
                    app.lighting.path_traced = path_traced;
                    app.camera = Camera::framed_view(base);
                    if let Some(position) = position { app.camera.position = position; }
                    app.mutation = MutationStage::default();
                    app.extra_mutations.clear();
                    for &formula in mutations {
                        app.extra_mutations.push(MutationStage { formula: Some(formula), ..Default::default() });
                    }
                    let legacy = if mutations.is_empty() { 1 } else { 4 };
                    for (label, divisor, adaptive) in [("Legacy", legacy, false), ("Quarter", 4, true), ("Half", 2, true), ("Full", 1, true)] {
                        let mut samples = Vec::new();
                        let yaw = app.camera.yaw;
                        for offset in [0.0, 0.26, -0.31, 0.0, 0.26, -0.31] {
                            app.camera.yaw = yaw + offset;
                            samples.push(measure(&app, divisor, adaptive));
                        }
                        app.camera.yaw = yaw;
                        samples.drain(..3);
                        samples.sort_by(|a, b| a.ms.total_cmp(&b.ms));
                        let median = &samples[1];
                        let valid = median.valid_fraction.unwrap();
                        println!("{name:22} {label:7} {:6.2} ms {:6.1}% valid {:5.2} M valid primary rays/s | {:.3} ms GPU metrics | {:.2} ms completion",
                            median.ms, valid * 100.0, valid * median.rays as f64 / (median.ms * 1000.0),
                            median.metrics_ms.unwrap_or_default(), median.completion_ms);
                    }
                }
            }
        }
    }
}
