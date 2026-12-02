// SPDX-License-Identifier: GPL-3.0-only

//! Principled surface shading for the CPU renderer. It follows `surface_material`, `path_bsdf` and
//! the lobe sampling of `path_tracer.wgsl` formula by formula, so the CPU and the GPU light a
//! surface the same way: base colour, metal, specular, clear coat and emission.

use super::camera::{LIGHTING_UNIFORM_OFFSET, SURFACE_UNIFORM_OFFSET};

const PI: f32 = std::f32::consts::PI;

#[derive(Clone, Copy)]
pub(super) struct Material {
    pub base: [f32; 3],
    alpha: f32,
    metallic: f32,
    f0: [f32; 3],
    specular_probability: f32,
    coat: f32,
    coat_alpha: f32,
    emission: [f32; 3],
}

#[derive(Clone, Copy)]
pub(super) struct Bsdf {
    pub value: [f32; 3],
    pub pdf: f32,
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross([x, y, z]: [f64; 3], [a, b, c]: [f64; 3]) -> [f64; 3] {
    [y * c - z * b, z * a - x * c, x * b - y * a]
}

fn normalize(vector: [f64; 3]) -> [f64; 3] {
    let size = dot(vector, vector).sqrt();
    if size > 0.0 && size.is_finite() {
        vector.map(|value| value / size)
    } else {
        [0.0, 0.0, 1.0]
    }
}

fn fresnel_schlick(f0: [f32; 3], cosine: f32) -> [f32; 3] {
    let factor = (1.0 - cosine.clamp(0.0, 1.0)).powi(5);
    f0.map(|value| value + (1.0 - value) * factor)
}

fn coat_transmission(weight: f32, cosine: f32) -> f32 {
    1.0 - weight * fresnel_schlick([0.04; 3], cosine)[0]
}

fn microfacet(alpha: f32, fresnel: [f32; 3], no_l: f32, no_v: f32, no_h: f32, vo_h: f32) -> Bsdf {
    let alpha2 = alpha * alpha;
    let denominator = (1.0 - no_h * no_h) + alpha2 * no_h * no_h;
    let distribution = alpha2 / (PI * denominator * denominator);
    let smith_l = no_l + (alpha2 + (1.0 - alpha2) * no_l * no_l).sqrt();
    let smith_v = no_v + (alpha2 + (1.0 - alpha2) * no_v * no_v).sqrt();
    Bsdf {
        value: fresnel.map(|channel| channel * distribution / (smith_v * smith_l)),
        pdf: distribution * no_h / (4.0 * vo_h),
    }
}

/// A direction at `cosine` from `axis` and angle `2 pi azimuth` around it (`path_direction`).
pub(super) fn path_direction(axis: [f64; 3], cosine: f64, azimuth: f64) -> [f64; 3] {
    let up = if axis[1].abs() > 0.95 { [0.0, 0.0, 1.0] } else { [0.0, 1.0, 0.0] };
    let tangent = normalize(cross(up, axis));
    let bitangent = cross(axis, tangent);
    let radial = (1.0 - cosine * cosine).max(0.0).sqrt();
    let angle = std::f64::consts::TAU * azimuth;
    std::array::from_fn(|i| {
        tangent[i] * radial * angle.cos() + bitangent[i] * radial * angle.sin() + axis[i] * cosine
    })
}

impl Material {
    /// `u` is the camera packet; `base` is the base colour or matcap colour of the surface point.
    pub(super) fn new(u: &[f32], base: [f32; 3]) -> Self {
        let finish = SURFACE_UNIFORM_OFFSET;
        let roughness = u[27].clamp(0.05, 1.0);
        let metal = u[31];
        let ior = u[finish];
        let ratio = (ior - 1.0) / (ior + 1.0).max(1.0);
        let dielectric = if ior >= 1.0 {
            (2.0 * u[finish + 1] * ratio * ratio).clamp(0.0, 1.0)
        } else {
            0.04
        };
        let coat_roughness = u[finish + 3].clamp(0.05, 1.0);
        Self {
            base,
            alpha: roughness * roughness,
            metallic: metal,
            f0: base.map(|channel| dielectric * (1.0 - metal) + channel * metal),
            specular_probability: if dielectric > 0.0 || metal > 0.0 {
                0.35 * (1.0 - metal) + metal
            } else {
                0.0
            },
            coat: u[finish + 2],
            coat_alpha: coat_roughness * coat_roughness,
            emission: [u[finish + 4], u[finish + 5], u[finish + 6]],
        }
    }

    /// The same material with sharper lobes softened, for a light evaluated in one direction.
    pub(super) fn widened(self, widening: f32) -> Self {
        Self {
            alpha: (self.alpha + widening).min(1.0),
            coat_alpha: (self.coat_alpha + widening).min(1.0),
            ..self
        }
    }

    /// Fraction of ambient light that gets through the clear coat.
    pub(super) fn ambient_transmission(&self, normal: [f64; 3], view: [f64; 3]) -> f32 {
        coat_transmission(self.coat, dot(normal, view) as f32)
    }

    pub(super) fn emission(&self, normal: [f64; 3], view: [f64; 3]) -> [f32; 3] {
        let transmission = self.ambient_transmission(normal, view);
        self.emission.map(|channel| channel * transmission)
    }

    pub(super) fn bsdf(&self, normal: [f64; 3], view: [f64; 3], light: [f64; 3]) -> Bsdf {
        let no_l = dot(normal, light).max(0.0) as f32;
        let no_v = dot(normal, view).max(0.0) as f32;
        if no_l.min(no_v) <= 0.0 {
            return Bsdf { value: [0.0; 3], pdf: 0.0 };
        }
        let half = normalize(std::array::from_fn(|i| view[i] + light[i]));
        let no_h = (dot(normal, half) as f32).clamp(0.0, 1.0);
        let vo_h = (dot(view, half) as f32).max(0.00001);
        let fresnel = if self.specular_probability > 0.0 {
            fresnel_schlick(self.f0, vo_h)
        } else {
            [0.0; 3]
        };
        let specular = microfacet(self.alpha, fresnel, no_l, no_v, no_h, vo_h);
        let mut value: [f32; 3] = std::array::from_fn(|i| {
            self.base[i] * (1.0 - self.metallic) * (1.0 - fresnel[i]) / PI + specular.value[i]
        });
        let mix = |a: f32, b: f32, t: f32| a * (1.0 - t) + b * t;
        let mut pdf = mix(no_l / PI, specular.pdf, self.specular_probability);
        if self.coat != 0.0 {
            let coat = microfacet(self.coat_alpha, fresnel_schlick([0.04; 3], vo_h), no_l, no_v, no_h, vo_h);
            let transmission = coat_transmission(self.coat, no_l) * coat_transmission(self.coat, no_v);
            value = std::array::from_fn(|i| value[i] * transmission + coat.value[i] * self.coat);
            pdf = mix(pdf, coat.pdf, 0.25 * self.coat);
        }
        Bsdf { value, pdf }
    }

    /// A bounce direction: the clear coat with probability `0.25 coat`, the base specular lobe
    /// with its own probability and a cosine-weighted direction otherwise. `random` is
    /// `[lobe, radial, azimuth]`, each in `0..1`. The density is the `pdf` of `bsdf`.
    pub(super) fn sample(&self, normal: [f64; 3], view: [f64; 3], [lobe, radial, azimuth]: [f32; 3]) -> [f64; 3] {
        let coat_probability = 0.25 * self.coat;
        let specular_threshold = self.specular_probability * (1.0 - coat_probability) + coat_probability;
        if lobe < specular_threshold {
            let alpha = if lobe < coat_probability { self.coat_alpha } else { self.alpha };
            let alpha2 = alpha * alpha;
            let cosine = ((1.0 - radial) / (1.0 - radial + alpha2 * radial)).sqrt();
            let half = path_direction(normal, f64::from(cosine), f64::from(azimuth));
            let along = dot(view, half);
            return std::array::from_fn(|i| 2.0 * along * half[i] - view[i]);
        }
        path_direction(normal, f64::from((1.0 - radial).sqrt()), f64::from(azimuth))
    }
}

/// How much to widen the lobes for the sun when it is evaluated in one direction: its angular
/// radius, and never less than a small floor (`sun_widening` in `path_tracer.wgsl`).
pub(super) fn sun_widening(u: &[f32], single_direction: bool) -> f32 {
    let angular_radius = (2.0 * u[LIGHTING_UNIFORM_OFFSET + 3].max(0.0)).sqrt();
    if single_direction { (0.5 * angular_radius).max(0.02) } else { 0.02 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render_engine::camera::CAMERA_UNIFORM_FLOATS;

    fn packet(coat: f32, coat_roughness: f32, metal: f32) -> Vec<f32> {
        let mut u = vec![0.0; CAMERA_UNIFORM_FLOATS];
        u[27] = 0.5;
        u[31] = metal;
        u[SURFACE_UNIFORM_OFFSET] = 1.5;
        u[SURFACE_UNIFORM_OFFSET + 1] = 0.5;
        u[SURFACE_UNIFORM_OFFSET + 2] = coat;
        u[SURFACE_UNIFORM_OFFSET + 3] = coat_roughness;
        u
    }

    #[test]
    fn a_diffuse_material_is_lambertian() {
        let mut u = packet(0.0, 0.5, 0.0);
        u[SURFACE_UNIFORM_OFFSET + 1] = 0.0; // no specular
        let material = Material::new(&u, [0.2, 0.4, 0.8]);
        let normal = [0.0, 1.0, 0.0];
        let light = normalize([0.3, 1.0, 0.2]);
        let bsdf = material.bsdf(normal, [0.0, 1.0, 0.0], light);
        for (value, base) in bsdf.value.into_iter().zip([0.2, 0.4, 0.8]) {
            assert!((value * PI - base).abs() < 1e-5, "{value}");
        }
        assert!((bsdf.pdf - dot(normal, light) as f32 / PI).abs() < 1e-5);
    }

    #[test]
    fn sampled_directions_have_a_finite_weight_even_for_a_sharp_coat() {
        let material = Material::new(&packet(1.0, 0.05, 0.0), [0.5; 3]);
        let normal = normalize([0.2, 1.0, 0.1]);
        let view = normalize([-0.3, 1.0, 0.4]);
        let mut worst = 0.0f32;
        for index in 0..4096u32 {
            let random = |salt: u32| ((index.wrapping_mul(2654435761).wrapping_add(salt.wrapping_mul(40503)) >> 8) & 0xffff) as f32 / 65536.0;
            let ray = material.sample(normal, view, [random(1), random(2), random(3)]);
            let bsdf = material.bsdf(normal, view, ray);
            if bsdf.pdf > 0.0 {
                let weight = bsdf.value[0] * dot(normal, ray).max(0.0) as f32 / bsdf.pdf;
                assert!(weight.is_finite());
                worst = worst.max(weight);
            }
        }
        assert!(worst < 50.0, "worst sample weight {worst}");
    }
}
