// SPDX-License-Identifier: GPL-3.0-only

//! Per-pixel work of the CPU renderer: the camera and lighting `Scene`, its ray marcher and
//! shading, and the small vector and shading helpers it uses.

use super::*;

pub(super) struct Scene<'a> {
    pub(super) uniforms: &'a [f32],
    pub(super) environment: Option<&'a Environment>,
    pub(super) origin: [f64; 3],
    pub(super) forward: [f64; 3],
    pub(super) right: [f64; 3],
    pub(super) up: [f64; 3],
    pub(super) light: [f64; 3],
    pub(super) light_color: [f32; 3],
    pub(super) color: [f32; 3],
    pub(super) background: [f32; 3],
    pub(super) exposure_scale: f32,
    pub(super) contrast: f32,
    pub(super) intensity: f32,
    pub(super) shadows: bool,
    pub(super) transparent: bool,
    pub(super) ambient: [f32; 3],
    /// Navigation and preview frames skip cast shadows, and trace rays and normals at the
    /// size of their own (large) pixels, so they finish fast enough to show where the
    /// camera is heading. Ambient occlusion follows the user's setting, probed along the normal
    /// instead of with a random ray.
    pub(super) navigation: bool,
    /// Records the albedo and normal of the first hit for denoising.
    pub(super) guided: bool,
    /// Size of one pixel of a navigation frame in world units: `[per unit of travel, constant]`.
    pub(super) pixel_footprint: [f64; 2],
}

impl<'a> Scene<'a> {
    pub(super) fn new(request: &'a Request) -> Self {
        Self::from_uniforms(&request.uniforms, request.environment.as_ref())
    }

    pub(super) fn from_uniforms(u: &'a [f32], environment: Option<&'a Environment>) -> Self {
        let (sin_az, cos_az) = f64::from(u[32]).sin_cos();
        let (sin_el, cos_el) = f64::from(u[33]).sin_cos();
        let [forward, right, up] = basis(u[4], u[5], u[21]);
        let exposure_scale = u[16].exp2();
        let background_scale = if (0.5..=1.5).contains(&u[SCENE_BACKGROUND_UNIFORM + 3]) {
            exposure_scale
        } else {
            1.0
        };
        Self {
            uniforms: u,
            environment,
            origin: std::array::from_fn(|i| f64::from(u[i])),
            forward: forward.map(f64::from),
            right: right.map(f64::from),
            up: up.map(f64::from),
            light: [sin_az * cos_el, sin_el, cos_az * cos_el],
            light_color: [u[28], u[29], u[30]],
            color: if u[12] > 0.0 {
                [0.18, 0.48, 0.62]
            } else {
                [u[24], u[25], u[26]]
            },
            background: [u[80], u[81], u[82]].map(|channel| channel * background_scale),
            exposure_scale,
            contrast: u[51],
            intensity: u[34].max(0.0),
            shadows: u[19] > 0.5,
            transparent: u[SCENE_OPTIONS_UNIFORM + 1] > 0.5,
            ambient: std::array::from_fn(|i| u[LIGHTING_UNIFORM_OFFSET + i]),
            navigation: false,
            guided: false,
            pixel_footprint: [0.0; 2],
        }
    }

    pub(super) fn camera_ray(&self, uv: [f32; 2], lens: [f32; 2]) -> ([f64; 3], [f64; 3]) {
        let point = world_point_at_depth(self.uniforms, uv, 1.0);
        if self.uniforms[SCENE_OPTIONS_UNIFORM] > 0.0 {
            let origin = world_point_at_depth(self.uniforms, uv, 0.0).map(f64::from);
            return (
                origin,
                normalize(std::array::from_fn(|i| f64::from(point[i]) - origin[i])),
            );
        }
        let shift: [f64; 3] = std::array::from_fn(|i| {
            self.right[i] * f64::from(lens[0]) + self.up[i] * f64::from(lens[1])
        });
        let focus = if lens == [0.0; 2] {
            1.0
        } else {
            f64::from(self.uniforms[41])
        };
        let origin = std::array::from_fn(|i| self.origin[i] + shift[i]);
        let direction = normalize(std::array::from_fn(|i| {
            (f64::from(point[i]) - self.origin[i]) * focus - shift[i]
        }));
        (origin, direction)
    }

    pub(super) fn lens_offset(&self, [x, y]: [u32; 2], index: u32) -> [f32; 2] {
        let aperture = self.uniforms[42];
        if aperture <= 0.0 || self.uniforms[SCENE_OPTIONS_UNIFORM] > 0.0 {
            return [0.0; 2];
        }
        let seed = x.wrapping_add(13_763_u32.wrapping_mul(y));
        let shift = [44_293, 94_273].map(|offset| {
            (sampling::pixel_hash(seed.wrapping_add(offset)) >> 8) as f32 / 16_777_216.0
        });
        let radius = (shift[0] + index as f32 * 0.438_579_02).fract().sqrt() * aperture;
        let turn = (shift[1] + index as f32 * 0.328_173_4).fract();
        let blades = self.uniforms[BOKEH_UNIFORM_OFFSET];
        if blades < 3.0 {
            let (sin, cos) = (std::f32::consts::TAU * turn).sin_cos();
            return [radius * cos, radius * sin];
        }
        let sector = turn * blades;
        let step = std::f32::consts::TAU / blades;
        let start = sector.floor() * step + self.uniforms[BOKEH_UNIFORM_OFFSET + 1];
        let (sin_a, cos_a) = start.sin_cos();
        let (sin_b, cos_b) = (start + step).sin_cos();
        let blend = sector.fract();
        [
            radius * (cos_a * (1.0 - blend) + cos_b * blend),
            radius * (sin_a * (1.0 - blend) + sin_b * blend),
        ]
    }

    pub(super) fn detail_at(&self, field: &DistanceSampler<'_>, point: [f64; 3]) -> f32 {
        let reduced = self.uniforms[PREVIEW_WIDTH_UNIFORM] > 0.0
            && self.uniforms[FULL_PRECISION_PREVIEW_UNIFORM] == 0.0;
        field.detail_at(point, self.origin, reduced)
    }

    /// Width of one navigation pixel at `travel` along the ray.
    pub(super) fn footprint(&self, travel: f64) -> f64 {
        self.pixel_footprint[1] + self.pixel_footprint[0] * travel
    }

    pub(super) fn sample_distance(&self, field: &mut DistanceSampler<'_>, point: [f64; 3]) -> Result<f64, String> {
        field.sample_with_detail(point, self.detail_at(field, point)).map_err(|error| error.to_string())
    }

    pub(super) fn trace(
        &self,
        signed_field: bool,
        mut sample: impl FnMut([f64; 3]) -> Result<f64, String>,
        origin: [f64; 3],
        ray: [f64; 3],
    ) -> Result<Option<f64>, String> {
        let first = sample(origin)?;
        let signed = signed_field && first < 0.0;
        let side = if signed { -1.0 } else { 1.0 };
        let quality = f64::from(self.uniforms[18].clamp(0.5, 8.0));
        let mut travel = 0.0;
        let mut closest = (f64::INFINITY, 0.0);
        let steps = if self.uniforms[23] > 0.5 {
            MAX_RAY_STEPS
        } else {
            256
        };
        let tolerance = |travel: f64| {
            let base = 0.00008 * travel.max(1.0) * distance_factor(travel) / quality;
            if self.navigation { base.max(0.5 * self.footprint(travel)) } else { base }
        };
        for step in 0..steps {
            let distance = side
                * if step == 0 {
                    first
                } else {
                    sample(along(origin, ray, travel))?
                };
            if distance < closest.0 {
                closest = (distance, travel);
            }
            if distance < tolerance(travel) {
                return Ok(Some(travel));
            }
            travel += distance * 0.8;
            if travel > MAX_DISTANCE {
                return Ok(None);
            }
        }
        let (distance, travel) = closest;
        Ok(
            (distance < 2.0 * tolerance(travel)).then_some(travel),
        )
    }

    pub(super) fn pixel(
        &self,
        field: &mut DistanceSampler<'_>,
        uv: [f32; 2],
        pixel: [u32; 2],
        sample: u32,
    ) -> Result<[f32; 4], String> {
        self.pixel_guided(field, uv, pixel, sample, &mut [0.0; 6])
    }

    /// `pixel`, also writing the albedo and the normal of the first hit to `guide`
    /// (zeros on a miss, as the GPU guide passes).
    pub(super) fn pixel_guided(
        &self,
        field: &mut DistanceSampler<'_>,
        uv: [f32; 2],
        pixel: [u32; 2],
        sample: u32,
        guide: &mut [f32; 6],
    ) -> Result<[f32; 4], String> {
        let (origin, direction) = self.camera_ray(uv, self.lens_offset(pixel, sample));
        let Some(depth) = self.trace(
            field.is_signed(),
            |point| self.sample_distance(field, point),
            origin,
            direction,
        )?
        else {
            return Ok(if self.transparent {
                [0.0; 4]
            } else {
                self.fogged(self.background(direction), 30.0)
            });
        };
        let path_traced = self.uniforms[PATH_UNIFORM_OFFSET] > 0.5 && self.uniforms[23] > 0.5;
        if path_traced && !self.guided {
            return self.path_trace(field, origin, direction, depth, pixel, sample);
        }
        let point = along(origin, direction, depth);
        let normal = self.surface_normal(field, point, direction, depth)?;
        if self.guided {
            let albedo = self.base_color(normal);
            *guide = [albedo[0], albedo[1], albedo[2], normal[0] as f32, normal[1] as f32, normal[2] as f32];
        }
        if path_traced {
            return self.path_trace(field, origin, direction, depth, pixel, sample);
        }
        let view = direction.map(|value| -value);
        let material = Material::new(self.uniforms, self.base_color(normal));
        let ambient = self.ambient_light(normal);
        let visibility = self.ambient_visibility(field, origin, point, normal, depth, pixel, sample)?;
        let mut seed = pixel[0].wrapping_mul(1973).wrapping_add(pixel[1].wrapping_mul(9277))
            .wrapping_add(sample.wrapping_mul(26699));
        // The sun is sampled twice, from the light and from the material, and the two are
        // weighted against each other, so a sharp coat does not leave isolated bright pixels.
        let sun = self.sun_light(field, point, normal, view, origin, depth, &material, &mut seed)?;
        let by_lobe = self.sun_by_lobe(field, point, normal, view, origin, depth, &material, &mut seed)?;
        let transmission = material.ambient_transmission(normal, view);
        let emission = material.emission(normal, view);
        // As on the GPU, an HDRI leaves the sun unoccluded and anything else shares the AO.
        let sun_visibility = if self.uniforms[PATH_UNIFORM_OFFSET + 1] == HDRI_ENVIRONMENT as f32 {
            1.0
        } else {
            visibility
        };
        let color = std::array::from_fn(|i| {
            (material.base[i] * ambient[i] * visibility * transmission
                + (sun[i] + by_lobe[i]) * sun_visibility
                + emission[i])
                * self.exposure_scale
        });
        Ok(self.fogged(color, depth as f32))
    }

    /// Ray-traced ambient occlusion, as `ray_traced_occlusion` in `fractal.wgsl`: four
    /// cosine-weighted rays per sample, one in each quadrant of the pixel's AO sample, and
    /// `1 - strength x mean occlusion` clamped to [0, 1]. Averaged over the samples it converges
    /// without the bands that probes of an inexact fractal distance draw.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn ambient_visibility(
        &self,
        field: &mut DistanceSampler<'_>,
        camera: [f64; 3],
        point: [f64; 3],
        normal: [f64; 3],
        depth: f64,
        pixel: [u32; 2],
        sample: u32,
    ) -> Result<f32, String> {
        let strength = self.uniforms[14];
        // The slider is the radius at 3.2 units from the camera; it scales with the distance.
        let radius = f64::from(self.uniforms[15]) * depth.max(0.0) / 3.2;
        if self.uniforms[13] <= 0.5 || strength <= 0.0 || radius <= 0.0
            || self.uniforms[PATH_UNIFORM_OFFSET] > 0.5
            || self.uniforms[11] > 0.5 || self.uniforms[6] > 0.5
            || self.ambient == [0.0; 3]
        {
            return Ok(1.0);
        }
        let side = if field.is_signed() && self.sample_distance(field, camera)? < 0.0 {
            -1.0
        } else {
            1.0
        };
        let quality = f64::from(self.uniforms[18]).clamp(0.5, 8.0);
        let hit_tolerance = (0.00008_f64).max(depth * 0.00008) * distance_factor(depth) / quality;
        let bias = (2.0 * hit_tolerance).min(radius * 0.125);
        let origin = along(point, normal, bias);
        let base = ao_sample(pixel, sample);
        let reference = if normal[2].abs() > 0.95 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0] };
        let tangent = normalize([
            reference[1] * normal[2] - reference[2] * normal[1],
            reference[2] * normal[0] - reference[0] * normal[2],
            reference[0] * normal[1] - reference[1] * normal[0],
        ]);
        let bitangent = [
            normal[1] * tangent[2] - normal[2] * tangent[1],
            normal[2] * tangent[0] - normal[0] * tangent[2],
            normal[0] * tangent[1] - normal[1] * tangent[0],
        ];
        let mut occlusion = 0.0;
        for k in 0..4u32 {
            let u = (base[0] + f64::from(k & 1)) * 0.5;
            let v = (base[1] + f64::from(k >> 1)) * 0.5;
            let angle = v * std::f64::consts::TAU;
            let radial = u.sqrt();
            let height = (1.0 - u).max(0.0).sqrt();
            let ray: [f64; 3] = std::array::from_fn(|i| {
                radial * (tangent[i] * angle.cos() + bitangent[i] * angle.sin()) + normal[i] * height
            });
            // Occlusion along one ray: a blocker near the surface counts fully and fades out
            // towards the radius; a ray that runs out of steps is crawling along nearby geometry
            // (an inner corner) and counts as blocked where it stopped.
            let mut distance = bias;
            let mut hit_distance = radius;
            let mut reached = false;
            for _ in 0..64 {
                if distance >= radius {
                    reached = true;
                    break;
                }
                let step = side * self.sample_distance(field, along(origin, ray, distance))?;
                if step <= bias * 0.25 {
                    hit_distance = distance;
                    reached = true;
                    break;
                }
                distance += step * 0.8;
            }
            if !reached {
                hit_distance = distance.min(radius);
            }
            occlusion += 0.25 * (1.0 - smoothstep(0.5 * radius, radius, hit_distance));
        }
        Ok((1.0 - strength * occlusion as f32).clamp(0.0, 1.0))
    }

    pub(super) fn surface_normal(
        &self,
        field: &mut DistanceSampler<'_>,
        point: [f64; 3],
        direction: [f64; 3],
        depth: f64,
    ) -> Result<[f64; 3], String> {
        let focal = if self.uniforms[40] > 0.0 {
            self.uniforms[40]
        } else {
            1.8
        };
        let smoothness = f64::from(self.uniforms[17]) * distance_factor(depth);
        let footprint =
            f64::from(self.uniforms[20]) * depth / f64::from((self.uniforms[10] * focal).max(1.0));
        let precision_floor = 1e-6
            * point
                .iter()
                .map(|coordinate| coordinate.abs())
                .fold(1.0, f64::max);
        let mut epsilon = smoothness.max(footprint).max(precision_floor);
        if self.navigation {
            epsilon = epsilon.max(0.5 * self.footprint(depth));
        }
        let detail = self.detail_at(field, point);
        let mut gradient = [0.0; 3];
        for axis in 0..3 {
            let mut a = point;
            let mut b = point;
            a[axis] += epsilon;
            b[axis] -= epsilon;
            gradient[axis] = field.sample_with_detail(a, detail).map_err(|error| error.to_string())?
                - field.sample_with_detail(b, detail).map_err(|error| error.to_string())?;
        }
        let mut normal = if (1.0e-24..=1.0e30).contains(&dot(gradient, gradient)) {
            normalize(gradient)
        } else {
            direction.map(|value| -value)
        };
        if dot(normal, direction) > 0.0 {
            normal = normal.map(|value| -value);
        }
        Ok(normal)
    }

    /// Angular size of the sun as the span of its cone in cosine space (`1 - cos` of its radius).
    pub(super) fn sun_cone(&self) -> f32 {
        self.uniforms[LIGHTING_UNIFORM_OFFSET + 3].max(0.0)
    }

    /// A sun with an angular radius that is being refined: its cone is integrated.
    pub(super) fn soft_sun(&self) -> bool {
        !self.navigation && self.shadows && self.sun_cone() > 0.0 && self.intensity > 0.0
    }

    pub(super) fn sun_radiance(&self) -> [f32; 3] {
        self.light_color.map(|channel| channel * self.intensity * std::f32::consts::PI)
    }

    pub(super) fn sun_blocked(
        &self,
        field: &mut DistanceSampler<'_>,
        point: [f64; 3],
        normal: [f64; 3],
        origin: [f64; 3],
        direction: [f64; 3],
        depth: f64,
    ) -> Result<bool, String> {
        if !self.shadows || self.navigation {
            return Ok(false);
        }
        directional_shadow(
            self,
            field,
            point,
            normal,
            origin,
            direction,
            depth,
            f64::from(self.uniforms[18].clamp(0.5, 8.0)),
            if self.uniforms[23] > 0.5 { 160 } else { 96 },
        )
    }

    /// Light from the sun by choosing a direction toward it: inside its cone when it has one,
    /// weighted against the material's own directions, and in the single sun direction with
    /// softened lobes otherwise. The caller applies the path throughput.
    pub(super) fn sun_light(
        &self,
        field: &mut DistanceSampler<'_>,
        point: [f64; 3],
        normal: [f64; 3],
        view: [f64; 3],
        origin: [f64; 3],
        depth: f64,
        material: &Material,
        seed: &mut u32,
    ) -> Result<[f32; 3], String> {
        if self.intensity <= 0.0 {
            return Ok([0.0; 3]);
        }
        let soft = self.soft_sun();
        let light = if soft {
            let delta = self.sun_cone() * random(seed);
            path_direction(self.light, f64::from(1.0 - delta), f64::from(random(seed)))
        } else {
            self.light
        };
        let cosine = dot(normal, light).max(0.0) as f32;
        if cosine <= 0.0 || self.sun_blocked(field, point, normal, origin, light, depth)? {
            return Ok([0.0; 3]);
        }
        let bsdf = if soft {
            material.bsdf(normal, view, light)
        } else {
            material.widened(sun_widening(self.uniforms, true)).bsdf(normal, view, light)
        };
        let weight = if soft {
            mis_weight(1.0 / (2.0 * std::f32::consts::PI * self.sun_cone()), bsdf.pdf)
        } else {
            1.0
        };
        let radiance = self.sun_radiance();
        Ok(std::array::from_fn(|i| bsdf.value[i] * radiance[i] * cosine * weight))
    }

    /// What a bounce direction that escapes into the sun's cone adds, before the throughput.
    pub(super) fn sun_hit_radiance(&self, ray: [f64; 3], pdf: f32) -> [f32; 3] {
        let cone = self.sun_cone();
        if !self.soft_sun() || dot(ray, self.light) < f64::from(1.0 - cone) {
            return [0.0; 3];
        }
        let solid_angle = 2.0 * std::f32::consts::PI * cone;
        let weight = mis_weight(pdf, 1.0 / solid_angle);
        self.sun_radiance().map(|channel| channel / solid_angle * weight)
    }

    /// The second strategy for engines without bounces: a direction chosen by the material,
    /// kept when it points into the sun's cone and is not blocked.
    pub(super) fn sun_by_lobe(
        &self,
        field: &mut DistanceSampler<'_>,
        point: [f64; 3],
        normal: [f64; 3],
        view: [f64; 3],
        origin: [f64; 3],
        depth: f64,
        material: &Material,
        seed: &mut u32,
    ) -> Result<[f32; 3], String> {
        if !self.soft_sun() {
            return Ok([0.0; 3]);
        }
        let ray = material.sample(normal, view, [random(seed), random(seed), random(seed)]);
        if dot(ray, self.light) < f64::from(1.0 - self.sun_cone()) {
            return Ok([0.0; 3]);
        }
        let bsdf = material.bsdf(normal, view, ray);
        let cosine = dot(normal, ray).max(0.0) as f32;
        if bsdf.pdf <= 0.0 || cosine <= 0.0 || self.sun_blocked(field, point, normal, origin, ray, depth)? {
            return Ok([0.0; 3]);
        }
        let radiance = self.sun_hit_radiance(ray, bsdf.pdf);
        Ok(std::array::from_fn(|i| bsdf.value[i] * cosine / bsdf.pdf * radiance[i]))
    }

    pub(super) fn base_color(&self, normal: [f64; 3]) -> [f32; 3] {
        let style = self.uniforms[12];
        if style < 1.0 {
            return self.color;
        }
        let view = [dot(self.right, normal), dot(self.up, normal), -dot(self.forward, normal)];
        // Same rotation as `rotated_matcap_normal` in the shader.
        let (sin, cos) = f64::from(self.uniforms[52]).sin_cos();
        let view = [cos * view[0] + sin * view[1], -sin * view[0] + cos * view[1], view[2]];
        matcap_base(style as u32 - 1, normal, view)
    }

    pub(super) fn path_trace(
        &self,
        field: &mut DistanceSampler<'_>,
        mut origin: [f64; 3],
        mut direction: [f64; 3],
        primary_depth: f64,
        [x, y]: [u32; 2],
        sample: u32,
    ) -> Result<[f32; 4], String> {
        let mut seed = x.wrapping_mul(1973).wrapping_add(y.wrapping_mul(9277))
            .wrapping_add(sample.wrapping_mul(26699));
        let mut environment_seed = seed ^ 0xa511_e9b3;
        let world = PATH_UNIFORM_OFFSET;
        let environment = self.environment
            .filter(|_| self.uniforms[world + 1] == HDRI_ENVIRONMENT as f32);
        let importance = environment
            .filter(|_| self.ambient.iter().any(|&channel| channel > 0.0))
            .and_then(|map| Some((map, map.importance()?)));
        let rotation = self.uniforms[world + 2];
        let side = if field.is_signed() && self.sample_distance(field, origin)? < 0.0 { -1.0 } else { 1.0 };
        let mut depth = primary_depth;
        let mut radiance = [0.0; 3];
        let mut throughput = [1.0; 3];
        let limit = (self.uniforms[PATH_UNIFORM_OFFSET + 3] as u32).clamp(1, 8);
        let quality = f64::from(self.uniforms[18].clamp(0.5, 8.0));
        for bounce in 0..limit {
            let point = along(origin, direction, depth);
            let normal = self.surface_normal(field, point, direction, depth)?;
            let view = direction.map(|value| -value);
            let material = Material::new(self.uniforms, self.base_color(normal));
            let emission = material.emission(normal, view);
            let sun = self.sun_light(field, point, normal, view, origin, depth, &material, &mut seed)?;
            for i in 0..3 {
                radiance[i] += throughput[i] * (emission[i] + sun[i]);
            }
            let bias = 0.00016 * depth.max(1.0) * distance_factor(depth) / quality;
            if let Some((environment, importance)) = importance {
                let (light, pdf) = importance.sample(rotation, &mut environment_seed);
                let cosine = dot(normal, light) as f32;
                if cosine > 0.0 {
                    let bsdf = material.bsdf(normal, view, light);
                    if bsdf.value.iter().any(|&channel| channel > 0.0) && matches!(
                        self.path_intersection(field, along(along(point, normal, bias), light, bias), light, side, quality)?,
                        PathIntersection::Escaped
                    ) {
                        let sample = environment.sample(light, rotation, false);
                        let sky = self.lighting_saturation(std::array::from_fn(|i| sample[i] * self.ambient[i]));
                        let weight = cosine * mis_weight(pdf, bsdf.pdf) / pdf;
                        for i in 0..3 {
                            radiance[i] += throughput[i] * bsdf.value[i] * sky[i] * weight;
                        }
                    }
                }
            }

            let lobe = [random(&mut seed), random(&mut seed), random(&mut seed)];
            direction = material.sample(normal, view, lobe);
            let bsdf = material.bsdf(normal, view, direction);
            if bsdf.pdf <= 0.0 {
                break;
            }
            let factor = dot(normal, direction).max(0.0) as f32 / bsdf.pdf;
            for i in 0..3 {
                throughput[i] *= bsdf.value[i] * factor;
            }
            if bounce >= 2 {
                let survival = throughput.into_iter().fold(0.0_f32, f32::max).clamp(0.05, 0.95);
                if random(&mut seed) >= survival {
                    break;
                }
                throughput = throughput.map(|channel| channel / survival);
            }
            origin = along(along(point, normal, bias), direction, bias);
            match self.path_intersection(field, origin, direction, side, quality)? {
                PathIntersection::Hit(next) => depth = next,
                PathIntersection::Escaped => {
                    let sample = match studio_style(self.uniforms[world + 1]) {
                        Some(style) => studio_radiance(style, direction, rotation),
                        None => environment.map_or([1.0; 3], |env| env.sample(direction, rotation, false)),
                    };
                    let sky = self.lighting_saturation(std::array::from_fn(|i| sample[i] * self.ambient[i]));
                    let weight = importance.map_or(1.0, |(_, importance)| {
                        mis_weight(bsdf.pdf, importance.pdf(direction, rotation))
                    });
                    let sun = self.sun_hit_radiance(direction, bsdf.pdf);
                    for i in 0..3 {
                        radiance[i] += throughput[i] * (sky[i] * weight + sun[i]);
                    }
                    break;
                }
                PathIntersection::Exhausted => break,
            }
        }
        Ok(self.fogged(
            radiance.map(|channel| channel * self.exposure_scale),
            primary_depth as f32,
        ))
    }

    pub(super) fn path_intersection(
        &self,
        field: &mut DistanceSampler<'_>,
        origin: [f64; 3],
        direction: [f64; 3],
        side: f64,
        quality: f64,
    ) -> Result<PathIntersection, String> {
        let mut travel = 0.0;
        let refined = self.uniforms[23] > 0.5 || self.uniforms[FULL_PRECISION_PREVIEW_UNIFORM] > 0.0;
        for _ in 0..if refined { 320 } else { 128 } {
            let distance = side * self.sample_distance(field, along(origin, direction, travel))?;
            if distance < 0.00008 * travel.max(1.0) * distance_factor(travel) / quality {
                return Ok(PathIntersection::Hit(travel));
            }
            travel += distance * 0.8;
            if travel > MAX_DISTANCE {
                return Ok(PathIntersection::Escaped);
            }
        }
        Ok(PathIntersection::Exhausted)
    }

    pub(super) fn background(&self, direction: [f64; 3]) -> [f32; 3] {
        let u = self.uniforms;
        let offset = SCENE_BACKGROUND_UNIFORM;
        let world = PATH_UNIFORM_OFFSET;
        let hdr = HDRI_ENVIRONMENT as f32;
        // Procedural environments, as `camera_background` in `path_tracer.wgsl`: a linked
        // background uses its own style, otherwise a path-traced scene shows the lighting one.
        if u[offset + 3] > 0.5 {
            if u[offset + 3] <= 1.5
                && let Some(style) = studio_style(u[offset])
            {
                let sample = studio_radiance(style, direction, u[offset + 1]);
                return std::array::from_fn(|i| sample[i] * self.background[i]);
            }
        } else if u[world] > 0.5
            && u[world + 4] > 0.5
            && let Some(style) = studio_style(u[world + 1])
        {
            let sample = studio_radiance(style, direction, u[world + 2]);
            return std::array::from_fn(|i| sample[i] * self.ambient[i] * self.exposure_scale);
        }
        let (tint, rotation, background) = if u[offset + 3] > 0.5 && u[offset] == hdr {
            (self.background, u[offset + 1], true)
        } else if u[offset + 3] <= 0.5 && u[world + 1] == hdr && u[world + 4] > 0.5 {
            (
                self.ambient.map(|value| value * self.exposure_scale),
                u[world + 2],
                false,
            )
        } else {
            return self.background;
        };
        self.environment.map_or(DEFAULT_BACKGROUND, |environment| {
            let sample = environment.sample(direction, rotation, background);
            std::array::from_fn(|i| sample[i] * tint[i])
        })
    }

    /// Moving frames of a path-traced scene (`navigating` in `fractal.wgsl`) take the ambient
    /// light of a procedural environment from the direction of the normal and four directions
    /// tilted 30 degrees from it, so they show the same colours as the paths of a stopped frame.
    pub(super) fn studio_ambient(&self, style: u32, normal: [f64; 3]) -> [f32; 3] {
        let rotation = self.uniforms[PATH_UNIFORM_OFFSET + 2];
        let reference = if normal[2].abs() > 0.95 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0] };
        let tangent = normalize([
            reference[1] * normal[2] - reference[2] * normal[1],
            reference[2] * normal[0] - reference[0] * normal[2],
            reference[0] * normal[1] - reference[1] * normal[0],
        ]);
        let bitangent = [
            normal[1] * tangent[2] - normal[2] * tangent[1],
            normal[2] * tangent[0] - normal[0] * tangent[2],
            normal[0] * tangent[1] - normal[1] * tangent[0],
        ];
        let mut sky = studio_radiance(style, normal, rotation).map(|value| 0.4 * value);
        for tap in 0..4 {
            let angle = std::f64::consts::FRAC_PI_2 * f64::from(tap) + std::f64::consts::FRAC_PI_4;
            let ray = std::array::from_fn(|i| {
                0.5 * (tangent[i] * angle.cos() + bitangent[i] * angle.sin()) + 0.866_025_4 * normal[i]
            });
            let radiance = studio_radiance(style, ray, rotation);
            for i in 0..3 {
                sky[i] += 0.15 * radiance[i];
            }
        }
        std::array::from_fn(|i| sky[i] * self.ambient[i])
    }

    /// The Saturation of Environment Lighting, as `lighting_saturation` in `path_tracer.wgsl`:
    /// the uniform holds 1 - saturation and the colour is mixed towards its luminance.
    pub(super) fn lighting_saturation(&self, color: [f32; 3]) -> [f32; 3] {
        let amount = self.uniforms[PATH_UNIFORM_OFFSET + 5].clamp(0.0, 1.0);
        let luma = 0.2126 * color[0] + 0.7152 * color[1] + 0.0722 * color[2];
        color.map(|channel| channel + (luma - channel) * amount)
    }

    pub(super) fn ambient_light(&self, normal: [f64; 3]) -> [f32; 3] {
        let light = self.unsaturated_ambient_light(normal);
        self.lighting_saturation(light)
    }

    pub(super) fn unsaturated_ambient_light(&self, normal: [f64; 3]) -> [f32; 3] {
        let world = PATH_UNIFORM_OFFSET;
        if self.uniforms[world] > 0.5
            && self.uniforms[23] <= 0.5
            && let Some(style) = studio_style(self.uniforms[world + 1])
        {
            return self.studio_ambient(style, normal);
        }
        let Some(environment) = self
            .environment
            .filter(|_| self.uniforms[world + 1] == HDRI_ENVIRONMENT as f32)
        else {
            return self.ambient;
        };
        let irradiance = environment.irradiance(normal, self.uniforms[world + 2]);
        std::array::from_fn(|i| irradiance[i] * self.ambient[i])
    }

    pub(super) fn fogged(&self, color: [f32; 3], depth: f32) -> [f32; 4] {
        let uniforms = self.uniforms;
        let visibility = (-uniforms[43] * (depth - uniforms[47]).max(0.0)).exp();
        let [r, g, b] = std::array::from_fn(|channel| {
            uniforms[44 + channel] * (1.0 - visibility) + color[channel] * visibility
        });
        [r, g, b, 1.0]
    }
}

/// The AO sample of a pixel, as `pixel_sample(pixel, index, 0)` in `fractal.wgsl`: a per-pixel
/// scramble plus the R2 sequence.
pub(super) fn ao_sample(pixel: [u32; 2], index: u32) -> [f64; 2] {
    let seed = pixel[0].wrapping_mul(1973).wrapping_add(pixel[1].wrapping_mul(9277));
    let scramble = [pixel_random(seed), pixel_random(seed.wrapping_add(26699))];
    let index = index as f32;
    [
        (scramble[0] + index * 0.754_877_7).fract() as f64,
        (scramble[1] + index * 0.569_840_3).fract() as f64,
    ]
}

/// `pixel_hash` and `pixel_random` of `fractal.wgsl`.
pub(super) fn pixel_random(seed: u32) -> f32 {
    let mut bits = seed;
    bits = (bits ^ (bits >> 16)).wrapping_mul(0x7feb_352d);
    bits = (bits ^ (bits >> 15)).wrapping_mul(0x846c_a68b);
    bits ^= bits >> 16;
    (bits >> 8) as f32 / 16_777_216.0
}

pub(super) fn smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub(super) fn distance_factor(travel: f64) -> f64 {
    1.0 + travel.clamp(0.0, 10.0) * 0.5
}

/// Accent colours `[positive X, Y, Z, negative X, Y, Z]` that tint each matcap style by face.
pub(super) fn matcap_accents(style: u32) -> [[f32; 3]; 6] {
    match style {
        1 => [[0.79, 0.67, 0.96], [0.97, 0.87, 0.69], [0.67, 0.90, 0.82], [0.96, 0.69, 0.80], [0.62, 0.73, 0.95], [0.65, 0.85, 0.98]],
        2 => [[0.93, 0.32, 0.17], [0.86, 0.60, 0.27], [0.36, 0.68, 0.55], [0.76, 0.45, 0.32], [0.52, 0.28, 0.26], [0.91, 0.49, 0.27]],
        3 => [[0.71, 0.23, 0.93], [0.16, 0.78, 0.92], [0.39, 0.29, 0.96], [0.87, 0.19, 0.58], [0.19, 0.37, 0.81], [0.54, 0.28, 0.73]],
        5 => [[0.93, 0.55, 0.17], [0.96, 0.83, 0.44], [0.75, 0.73, 0.27], [0.84, 0.39, 0.16], [0.67, 0.55, 0.22], [0.97, 0.70, 0.32]],
        6 => [[0.46, 0.61, 0.86], [0.83, 0.77, 0.63], [0.49, 0.74, 0.72], [0.67, 0.61, 0.79], [0.36, 0.49, 0.70], [0.62, 0.72, 0.85]],
        7 => [[0.79, 0.34, 0.24], [0.91, 0.64, 0.39], [0.62, 0.43, 0.39], [0.69, 0.48, 0.28], [0.52, 0.30, 0.24], [0.82, 0.45, 0.32]],
        8 => [[0.15, 0.76, 0.57], [0.62, 0.85, 0.31], [0.19, 0.69, 0.83], [0.22, 0.56, 0.42], [0.15, 0.45, 0.62], [0.27, 0.75, 0.38]],
        _ => [[0.10, 0.70, 0.90], [0.32, 0.85, 0.64], [0.29, 0.48, 0.94], [0.34, 0.30, 0.78], [0.15, 0.45, 0.90], [0.14, 0.76, 0.77]],
    }
}

/// Base colour of the matcap styles, mirroring `surface_base_color` in `path_tracer.wgsl`.
/// `view` is the normal in camera space, already turned by the matcap rotation.
pub(super) fn matcap_base(style: u32, normal: [f64; 3], view: [f64; 3]) -> [f32; 3] {
    let clamp01 = |v: f32| v.clamp(0.0, 1.0);
    let color: [f32; 3] = if style == 0 {
        let light = dot(normal, normalize([0.5, 0.8, 1.0])).max(0.0) as f32;
        [0.18, 0.48, 0.62].map(|channel| channel * (0.2 + 0.8 * light))
    } else {
        let lit = |axis: [f64; 3]| dot(view, normalize(axis)).max(0.0) as f32;
        let diffuse = lit([-0.4, 0.7, 0.8]);
        let rim = (1.0 - (view[2].abs() as f32).clamp(0.0, 1.0)).powi(2);
        let spec = |power: i32| lit([-0.35, 0.55, 0.85]).powi(power);
        let (broad, sharp) = (spec(8), spec(64));
        let mix = |terms: &[([f32; 3], f32)]| -> [f32; 3] {
            std::array::from_fn(|i| terms.iter().map(|(color, weight)| color[i] * weight).sum())
        };
        match style {
            1 => mix(&[([0.48, 0.53, 0.6], 0.3 + 0.7 * diffuse), ([0.5; 3], spec(24)), ([0.1; 3], rim)]),
            2 => mix(&[([0.47, 0.19, 0.07], 0.25 + 0.8 * diffuse), ([1.0, 0.65, 0.32], spec(24)), ([0.16, 0.06, 0.02], rim)]),
            3 => mix(&[([0.15, 0.08, 0.32], 0.3 + 0.8 * diffuse), ([0.08, 0.5, 0.7], rim), ([0.75, 0.45, 0.9], spec(24))]),
            4 | 5 => mix(&[([0.50, 0.33, 0.10], 0.25 + 0.85 * diffuse), ([1.0, 0.83, 0.42], 0.5 * broad + 0.6 * sharp)]),
            6 => mix(&[([0.22, 0.27, 0.34], 0.22 + 0.8 * diffuse), ([0.7, 0.8, 1.0], 0.45 * broad + sharp), ([0.15, 0.25, 0.4], rim)]),
            7 => mix(&[([0.54, 0.27, 0.18], 0.35 + 0.65 * diffuse), ([0.18, 0.10, 0.07], broad)]),
            8 => mix(&[([0.04, 0.27, 0.22], 0.3 + 0.8 * diffuse), ([0.20, 0.95, 0.70], 0.32 * broad + 0.5 * sharp), ([0.04, 0.18, 0.12], rim)]),
            _ => mix(&[([0.12, 0.06, 0.18], 0.3 + 0.7 * diffuse), ([0.70, 0.20, 0.60], broad), ([0.16, 0.50, 0.95], rim), ([0.9, 0.8, 1.0], sharp)]),
        }
    };
    if style == 9 {
        return color.map(clamp01);
    }
    let direction = if style == 0 { normal } else { view };
    let accents = matcap_accents(style);
    let accent: [f32; 3] = std::array::from_fn(|channel| {
        (0..3)
            .map(|axis| {
                let palette = accents[axis + if direction[axis] >= 0.0 { 0 } else { 3 }];
                (direction[axis] * direction[axis]) as f32 * palette[channel]
            })
            .sum()
    });
    let gain = color::luma(color) / color::luma(accent).max(1e-6);
    std::array::from_fn(|i| clamp01(color[i] * 0.35 + accent[i] * gain * 0.65))
}

pub(super) fn directional_shadow(
    scene: &Scene<'_>,
    field: &mut DistanceSampler<'_>,
    point: [f64; 3],
    normal: [f64; 3],
    camera: [f64; 3],
    ray: [f64; 3],
    depth: f64,
    quality: f64,
    steps: usize,
) -> Result<bool, String> {
    let side =
        if field.is_signed() && scene.sample_distance(field, camera)? < 0.0 {
            -1.0
        } else {
            1.0
        };
    let tolerance = 0.00008 * depth.max(1.0) * distance_factor(depth) / quality;
    let bias = 2.0 * tolerance;
    let origin = along(point, normal, bias);
    let mut travel = bias;
    for _ in 0..steps {
        if travel >= MAX_DISTANCE {
            break;
        }
        let distance = side * scene.sample_distance(field, along(origin, ray, travel))?;
        if distance <= tolerance * 0.5 {
            return Ok(true);
        }
        travel += distance * 0.8;
    }
    Ok(false)
}

pub(super) fn along(origin: [f64; 3], ray: [f64; 3], t: f64) -> [f64; 3] {
    std::array::from_fn(|i| origin[i] + ray[i] * t)
}

pub(super) fn mis_weight(pdf: f32, other: f32) -> f32 {
    pdf * pdf / (pdf * pdf + other * other)
}

pub(super) fn normalize(vector: [f64; 3]) -> [f64; 3] {
    let size = dot(vector, vector).sqrt();
    if size > 0.0 && size.is_finite() {
        vector.map(|value| value / size)
    } else {
        [0.0, 0.0, 1.0]
    }
}

pub(super) fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}
