// SPDX-License-Identifier: GPL-3.0-only

use super::*;

pub(crate) const STANDARD_MATERIAL: u32 = 4;
pub(crate) const DIFFUSE_GRAY_MATERIAL: u32 = 10;
pub(crate) const MATERIALS: [(u32, &str); 3] = [
    (DIFFUSE_GRAY_MATERIAL, "Diffuse"),
    (STANDARD_MATERIAL, "Standard"),
    (MATCAP_MATERIAL, "Matcap"),
];
pub(crate) const MATCAP_STYLES: [(u32, &str); 9] = [
    (0, "Original"), (1, "Pearl"), (2, "Copper"), (3, "Nebula"), (5, "Gold"),
    (6, "Steel"), (7, "Clay"), (8, "Jade"), (9, "Aurora"),
];
pub(crate) const DIFFUSE_DEFAULTS: [f32; 5] = [0.50, 0.50, 0.50, 1.0, 0.0];
// Older presets that predate editable materials still need their original base parameters.
pub(crate) const LEGACY_MATERIAL_DEFAULTS: [[f32; 5]; LEGACY_MATERIAL_COUNT] = [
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
pub(crate) struct MatcapMaterial {
    pub(crate) style: u32,
    pub(crate) rotation: f32,
    pub(crate) roughness: f32,
    pub(crate) metallic: f32,
    pub(crate) finish: SurfaceFinish,
}

impl Default for MatcapMaterial {
    fn default() -> Self {
        Self { style: 0, rotation: 0.0, roughness: 0.5, metallic: 0.0, finish: SurfaceFinish::default() }
    }
}

impl MatcapMaterial {
    pub(crate) fn style_name(&self) -> &'static str {
        MATCAP_STYLES.iter().find(|(id, _)| *id == self.style).unwrap_or(&MATCAP_STYLES[0]).1
    }

    pub(crate) fn values(&self) -> [f32; 12] {
        let mut values = [0.0; 12];
        values[..4].copy_from_slice(&[self.style as f32, self.rotation, self.roughness, self.metallic]);
        values[4..].copy_from_slice(&self.finish.values());
        values
    }

    pub(crate) fn from_values(values: &[f32]) -> Self {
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
pub(crate) struct SurfaceFinish {
    pub(crate) ior: f32,
    pub(crate) specular: f32,
    pub(crate) coat: f32,
    pub(crate) coat_roughness: f32,
    pub(crate) emission_color: [f32; 3],
    pub(crate) emission_strength: f32,
}

impl Default for SurfaceFinish {
    fn default() -> Self {
        Self { ior: 1.5, specular: 0.5, coat: 0.0, coat_roughness: 0.2,
            emission_color: [1.0; 3], emission_strength: 0.0 }
    }
}

impl SurfaceFinish {
    pub(crate) fn values(&self) -> [f32; 8] {
        let [r, g, b] = self.emission_color;
        [self.ior, self.specular, self.coat, self.coat_roughness, r, g, b, self.emission_strength]
    }

    pub(crate) fn from_values(values: &[f32]) -> Self {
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
pub(crate) const ENVIRONMENT_NAMES: [&str; HDRI_ENVIRONMENT + 1] = ["Uniform", "Studio", "Pearl", "Copper", "Nebula", "Gold", "Steel", "Clay", "Jade", "Aurora", "HDRI"];

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Lighting {
    pub(crate) color: [f32; 3],
    pub(crate) roughness: f32,
    pub(crate) metallic: f32,
    pub(crate) light_color: [f32; 3],
    pub(crate) azimuth: f32,
    pub(crate) elevation: f32,
    pub(crate) intensity: f32,
    pub(crate) environment_strength: f32,
    pub(crate) environment_color: [f32; 3],
    pub(crate) angular_radius: f32,
    pub(crate) enabled: bool,
    pub(crate) shadows: bool,
    pub(crate) path_traced: bool,
    pub(crate) environment: usize,
    pub(crate) environment_rotation: f32,
    pub(crate) show_environment: bool,
    pub(crate) bounces: u32,
    #[serde(default = "full_saturation")]
    pub(crate) environment_saturation: f32,
}
pub(crate) fn full_saturation() -> f32 { 1.0 }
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
    pub(crate) fn environment_intensity_max(&self) -> f32 {
        if self.environment == HDRI_ENVIRONMENT { 10.0 } else { 2.0 }
    }

    pub(crate) fn path_preset(&self) -> [f32; 6] {
        // The last slot was the path-only diffuse material toggle.
        [flag(self.path_traced), self.environment as f32, self.environment_rotation,
            self.bounces as f32, flag(self.show_environment), 0.0]
    }
}
