// SPDX-License-Identifier: GPL-3.0-only

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}
struct MutationField {
    blend: vec4<f32>,
    settings: vec4<f32>,
    rotation: mat3x3<f32>,
}
struct Camera {
    position_aspect: vec4<f32>,
    orientation: vec4<f32>,
    parameters: vec4<f32>,
    appearance: vec4<f32>,
    display: vec4<f32>,
    filtering: vec4<f32>,
    surface: vec4<f32>,
    light_color_metallic: vec4<f32>,
    light_settings: vec4<f32>,
    render_region: vec4<f32>,
    lens: vec4<f32>,
    fog: vec4<f32>,
    viewport: vec4<f32>,
    preview: vec4<f32>,
    mandelbox: vec4<f32>,
    mandelbulb: vec4<f32>,
    menger: vec4<f32>,
    menger_rotation: mat3x3<f32>,
    background_color: vec4<f32>,
    kifs: vec4<f32>,
    amazing_surface: vec4<f32>,
    pseudo_kleinian: vec4<f32>,
    mutation_stack: vec4<f32>,
    extra_mutations: array<MutationField, 8>,
    environment_and_light_radius: vec4<f32>,
    path_settings: vec4<f32>,
    path_display: vec4<f32>,
    surface_finish: vec4<f32>,
    surface_emission: vec4<f32>,
    sierpinski: vec4<f32>,
    orbit_depth: vec4<f32>,
    four_branch: vec4<f32>,
    four_branch_twist: vec4<f32>,
    noise_sampling: vec4<f32>,
    scene_options: vec4<f32>,
    scene_crop: vec4<f32>,
    scene_background: vec4<f32>,
    scene_color: vec4<f32>,
    scene_curves: array<vec4<f32>, 9>,
}
@group(0) @binding(0) var<uniform> camera: Camera;
@group(0) @binding(1) var panorama: texture_2d<f32>;
@group(0) @binding(3) var panorama_importance: texture_2d<f32>;
@group(0) @binding(5) var background_panorama: texture_2d<f32>;
@group(0) @binding(6) var panorama_irradiance: texture_2d<f32>;
@vertex fn vs_main(@builtin(vertex_index) i: u32) -> VertexOut {
    var positions = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    var out: VertexOut;
    out.position = vec4<f32>(positions[i], 0.0, 1.0);
    out.uv = positions[i];
    return out;
}
fn bulb_seed(p: vec3<f32>) -> vec3<f32> {
    return p + vec3<f32>(camera.mandelbulb.z, 0.0, 0.0);
}

fn bulb_escape(p: vec3<f32>, iterations: i32) -> i32 {
    let seed = bulb_seed(p);
    let power = camera.parameters.x;
    let seed_r2 = dot(seed, seed);
    var z = p;
    for (var i = 0; i < iterations; i++) {
        let r2 = dot(z, z);
        if (r2 > 16.0) { return i; }
        // For power >= 2, r <= 0.5 maps to r <= 0.25 before adding the seed.
        if (r2 <= 0.25 && seed_r2 <= 0.0625) { return iterations; }
        let r = max(sqrt(r2), 0.00001);
        z = bulb_direction(z, r, power, camera.mandelbulb.xyz) * pow(r, power) + seed;
    }
    return iterations;
}

const MANDELBULB: f32 = 0.0;
const MANDELBOX: f32 = 1.0;
const MENGER: f32 = 2.0;
const KIFS: f32 = 3.0;
const AMAZING_SURFACE: f32 = 4.0;
const PSEUDO_KLEINIAN: f32 = 5.0;
const SIERPINSKI: f32 = 6.0;
const FOUR_BRANCH: f32 = 7.0;

fn base_orbit_distance(p: vec3<f32>, iterations: i32) -> f32 {
    if (camera.parameters.y == MANDELBOX) {
        return box_distance(p, iterations, camera.mandelbox);
    }
    return bulb_distance(p, iterations, vec4<f32>(camera.mandelbulb.xyz, camera.parameters.x));
}
// Compute the adaptive level independently so a normal can use one consistent
// level for all of its neighbouring samples.
fn detail_level(p: vec3<f32>, iterations: f32) -> f32 {
    if (camera.mutation_stack.y == 0.0 && (camera.parameters.y == MENGER || camera.parameters.y == SIERPINSKI
        || camera.parameters.y == FOUR_BRANCH)) { return 1.0; }
    let distance_to_camera = max(length(p - camera.position_aspect.xyz), 0.0001);
    let extra_detail = max(-log2(distance_to_camera) - 2.0, 0.0);
    // Reduced previews evaluate a single nearby orbit level per sample.
    // Still frames and export blend adjacent levels at the full detail range.
    if (camera.preview.y > 0.0 && camera.four_branch_twist.y == 0.0) {
        return iterations + round(min(extra_detail, 4.0));
    }
    return iterations + min(extra_detail, 11.0);
}
fn primary_distance_at_level(p: vec3<f32>, level: f32) -> f32 {
    if (camera.parameters.y == MENGER) {
        return menger_distance(p, camera.menger, camera.menger_rotation);
    }
    let depth_offset = select(camera.orbit_depth.x, camera.orbit_depth.y, camera.parameters.y == MANDELBOX);
    let lower = i32(floor(level + depth_offset));
    let fraction = fract(level);
    let a = base_orbit_distance(p, lower);
    if (fraction < 0.0001) { return a; }
    let b = base_orbit_distance(p, lower + 1);
    return mix(a, b, smoothstep(0.0, 1.0, fraction));
}
fn distance_at_level(p: vec3<f32>, level: f32) -> f32 {
    let count = i32(camera.mutation_stack.y);
    let primary_coefficient = select(camera.mutation_stack.x, 1.0, count == 0);
    let folded = camera.parameters.y >= KIFS;
    var result = 0.0;
    if (primary_coefficient > 0.0 && !folded) {
        result = primary_coefficient * primary_distance_at_level(p, level);
    }

    let folded_layers = select(0, 1, folded && primary_coefficient > 0.0);
    let iterations = i32(round(level));
    // Share one call site per field for both primary and additional mutations.
    for (var i = 0; i < count + folded_layers; i++) {
        var coefficient = 0.0;
        var formula = MANDELBULB;
        var settings = vec4<f32>(0.0);
        var rotation = camera.menger_rotation;
        var depth_offset = 0;
        var four_branch_sine = 0.0;
        if (i < folded_layers) {
            coefficient = primary_coefficient;
            formula = camera.parameters.y;
            if (formula == KIFS) {
                settings = camera.kifs;
            } else if (formula == AMAZING_SURFACE) {
                settings = camera.amazing_surface;
                depth_offset = i32(camera.orbit_depth.z);
            } else if (formula == PSEUDO_KLEINIAN) {
                settings = camera.pseudo_kleinian;
                depth_offset = i32(camera.orbit_depth.w);
            } else if (formula == FOUR_BRANCH) {
                settings = camera.four_branch;
                four_branch_sine = camera.four_branch_twist.x;
            } else {
                settings = camera.sierpinski;
            }
        } else {
            let stage = camera.extra_mutations[i - folded_layers];
            coefficient = stage.blend.x;
            formula = stage.blend.y;
            settings = stage.settings;
            rotation = stage.rotation;
            four_branch_sine = stage.rotation[0].x;
            depth_offset = i32(stage.blend.z);
        }
        var distance = 0.0;
        if (formula == KIFS) {
            distance = kifs_distance(p, settings);
        } else if (formula == AMAZING_SURFACE) {
            distance = amazing_surface_distance(p, iterations + depth_offset, settings);
        } else if (formula == PSEUDO_KLEINIAN) {
            distance = pseudo_kleinian_distance(p, iterations + depth_offset, settings);
        } else if (formula == SIERPINSKI) {
            distance = sierpinski_distance(p, u32(settings.x));
        } else if (formula == FOUR_BRANCH) {
            distance = four_branch_distance(p, settings, four_branch_sine);
        } else if (formula == MENGER) {
            distance = menger_distance(p, settings, rotation);
        } else if (formula == MANDELBOX) {
            distance = box_distance(p, iterations + depth_offset, settings);
        } else {
            distance = bulb_distance(p, iterations + depth_offset, settings);
        }
        result += coefficient * distance;
    }
    return result;
}
// Give nearby samples more detail and blend adjacent levels continuously.
fn distance_estimate(p: vec3<f32>, iterations: f32) -> f32 {
    return distance_at_level(p, detail_level(p, iterations));
}
// The sliders specify close-range values; distant samples use a larger
// surface tolerance and a broader normal filter.
fn distance_factor(travel: f32) -> f32 {
    return 1.0 + min(max(travel, 0.0), 10.0) * 0.5;
}
fn adaptive_normal_step(travel: f32) -> f32 {
    let smoothness = camera.display.y * distance_factor(travel);
    let pixel_footprint = camera.filtering.x * travel / max(camera.parameters.z * focal_scale(), 1.0);
    return max(smoothness, pixel_footprint);
}
fn normal(p: vec3<f32>, e: f32, iterations: f32, fallback: vec3<f32>) -> vec3<f32> {
    let level = detail_level(p, iterations);
    let step = max(e, 0.000001 * max(1.0, max(abs(p.x), max(abs(p.y), abs(p.z)))));
    var gradient = vec3<f32>(0.0);
    // A single call site avoids replicating the full distance pipeline per sample.
    for (var sample = 0u; sample < 6u; sample++) {
        let axis = sample / 2u;
        let side = select(1.0, -1.0, sample % 2u != 0u);
        var offset = vec3<f32>(0.0);
        offset[axis] = side * step;
        gradient[axis] += side * distance_at_level(p + offset, level);
    }
    let magnitude2 = dot(gradient, gradient);
    if (!(magnitude2 > 1e-24) || magnitude2 > 1e30) { return fallback; }
    return gradient * inverseSqrt(magnitude2);
}
fn appearance(point: vec3<f32>, n: vec3<f32>, view_direction: vec3<f32>, iterations: f32, side: f32, camera_distance: f32,
    light_sample: vec2<f32>, material: PathMaterial, ambient_radiance: vec3<f32>, direct_visibility: f32, navigation: bool) -> vec3<f32> {
    let azimuth = camera.light_settings.x;
    let elevation = camera.light_settings.y;
    let sun_axis = normalize(vec3<f32>(sin(azimuth) * cos(elevation), sin(elevation), cos(azimuth) * cos(elevation)));
    var light_direction = sun_axis;
    // A sun with an angular radius, while refining, is a cone sampled once per pass.
    let soft = light_sample.x >= 0.0;
    if (soft) {
        let axis = select(vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(0.0, 0.0, 1.0), abs(sun_axis.y) > 0.95);
        let tangent = normalize(cross(axis, sun_axis));
        let bitangent = cross(sun_axis, tangent);
        let delta = light_sample.x * camera.environment_and_light_radius.w;
        let radial = sqrt(delta * (2.0 - delta));
        let angle = light_sample.y * 6.2831853;
        light_direction = (1.0 - delta) * sun_axis + radial * (cos(angle) * tangent + sin(angle) * bitangent);
    }
    let ambient = material.base * ambient_radiance * coat_transmission(material.coat, dot(n, view_direction));
    if (camera.light_settings.z <= 0.0) { return ambient; }
    let sun_radiance = camera.light_color_metallic.rgb * (camera.light_settings.z * PATH_PI);
    let sun_cone = camera.environment_and_light_radius.w;
    let solid_angle = 2.0 * PATH_PI * sun_cone;
    let shadows = camera.display.w > 0.5 && !navigation;
    var direct = vec3<f32>(0.0);
    // First strategy: a direction toward the sun. A cone is weighted against the material's own
    // directions; a single direction softens the lobes, since one sun direction against a
    // mirror-like lobe lights isolated pixels (see `sun_widening`).
    let ndotl = max(dot(n, light_direction), 0.0);
    if (ndotl > 0.0 && !(shadows && directional_shadow(point, n, light_direction, iterations, side, camera_distance))) {
        var sun_material = material;
        var weight = 1.0;
        if (soft) {
            weight = mis_weight(1.0 / solid_angle, path_bsdf(material, n, view_direction, light_direction).pdf);
        } else {
            sun_material = sun_lobe(material, sun_widening(true));
        }
        direct += path_bsdf(sun_material, n, view_direction, light_direction).value * sun_radiance * (ndotl * weight);
    }
    // Second strategy: a direction chosen by the material, kept when it points into the cone.
    if (soft) {
        var seed = bitcast<u32>(light_sample.x) ^ (bitcast<u32>(light_sample.y) * 2654435761u) ^ 0x68e31da4u;
        let lobe = path_random(&seed);
        let radial_sample = path_random(&seed);
        let angle_sample = path_random(&seed);
        let ray = sample_lobe(material, n, view_direction, lobe, radial_sample, angle_sample);
        if (dot(ray, sun_axis) >= 1.0 - sun_cone) {
            let bsdf = path_bsdf(material, n, view_direction, ray);
            let cosine = max(dot(n, ray), 0.0);
            if (bsdf.pdf > 0.0 && cosine > 0.0 && !(shadows && directional_shadow(point, n, ray, iterations, side, camera_distance))) {
                direct += bsdf.value * (cosine / bsdf.pdf) * (sun_radiance / solid_angle) * mis_weight(bsdf.pdf, 1.0 / solid_angle);
            }
        }
    }
    return ambient + direct * direct_visibility;
}
const BULB_INTERIOR_ITERATIONS: i32 = 12;

fn inside_escape_fractal(p: vec3<f32>) -> bool {
    let iterations = BULB_INTERIOR_ITERATIONS + i32(camera.orbit_depth.x);
    return camera.mutation_stack.y == 0.0 && camera.parameters.y == MANDELBULB
        && bulb_escape(p, iterations) == iterations;
}

fn directional_shadow(point: vec3<f32>, n: vec3<f32>, direction: vec3<f32>, iterations: f32, side: f32, camera_distance: f32) -> bool {
    let quality = clamp(camera.display.z, 0.5, 8.0);
    let tolerance = max(0.00008, camera_distance * 0.00008) * distance_factor(camera_distance) / quality;
    // Start on the visible side of the surface to avoid hitting the originating boundary.
    let bias = 2.0 * tolerance;
    let origin = point + n * bias;
    var travel = bias;
    let refined = camera.filtering.w > 0.5 || camera.four_branch_twist.y > 0.0;
    if (side == 0.0) {
        // The Mandelbulb interior is traced with escape-time membership.
        let budget = select(64, 112, refined);
        let min_step = select(0.0015, 0.00065, refined) / sqrt(quality);
        let max_step = select(0.16, 0.07, refined);
        for (var i = 0; i < budget; i++) {
            if (!inside_escape_fractal(origin + direction * travel)) { return true; }
            if (travel >= 5.12) { break; }
            travel = min(5.12, travel + clamp(travel * 0.16, min_step, max_step));
        }
        return false;
    }
    let budget = select(96, 160, refined);
    for (var i = 0; i < budget && travel < 30.0; i++) {
        let distance = side * distance_estimate(origin + direction * travel, iterations);
        if (distance <= tolerance * 0.5) { return true; }
        travel += distance * 0.8;
    }
    return false;
}

fn pixel_hash(seed: u32) -> u32 {
    var bits = seed;
    bits = (bits ^ (bits >> 16u)) * 0x7feb352du;
    bits = (bits ^ (bits >> 15u)) * 0x846ca68bu;
    return bits ^ (bits >> 16u);
}

fn pixel_random(seed: u32) -> f32 {
    return f32(pixel_hash(seed) >> 8u) / 16777216.0;
}

fn ao_ray_sample(pixel: vec2<u32>, index: f32) -> vec2<f32> {
    let ambient_panorama = camera.path_settings.x < 0.5 && u32(camera.path_settings.y) == 10u;
    if (!ambient_panorama && (camera.appearance.y <= 0.5 || camera.appearance.z <= 0.0)) {
        return vec2<f32>(-1.0);
    }
    return pixel_sample(pixel, index, 0u);
}

fn light_ray_sample(pixel: vec2<u32>, index: f32) -> vec2<f32> {
    if (camera.display.w <= 0.5 || camera.environment_and_light_radius.w <= 0.0) { return vec2<f32>(-1.0); }
    return pixel_sample(pixel, index, 672827u);
}

fn pixel_sample(pixel: vec2<u32>, index: f32, seed_offset: u32) -> vec2<f32> {
    let seed = pixel.x * 1973u + pixel.y * 9277u + seed_offset;
    let scramble = vec2<f32>(pixel_random(seed), pixel_random(seed + 26699u));
    return fract(scramble + index * vec2<f32>(0.754877666, 0.569840296));
}

fn ambient_ray(n: vec3<f32>, sample: vec2<f32>) -> vec3<f32> {
    let reference = select(vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(0.0, 1.0, 0.0), abs(n.z) > 0.95);
    let tangent = normalize(cross(reference, n));
    let bitangent = cross(n, tangent);
    let angle = sample.y * 6.2831853;
    let radial = sqrt(sample.x);
    return radial * (tangent * cos(angle) + bitangent * sin(angle)) + n * sqrt(1.0 - sample.x);
}

// The AO radius slider is the radius at 3.2 units from the camera and grows or shrinks in
// proportion to the distance to the surface, so it keeps its size on screen while zooming.
fn ao_radius_at(travel: f32) -> f32 {
    return camera.appearance.w * max(travel, 0.0) / 3.2;
}

// Occlusion along one AO ray: 1 for a blocker close to the surface, fading to 0 at the radius.
fn ao_ray_occlusion(origin: vec3<f32>, ray: vec3<f32>, iterations: f32, side: f32, bias: f32, radius: f32) -> f32 {
    var distance = bias;
    var hit_distance = radius;
    if (side == 0.0) {
        // The Mandelbulb interior uses the same membership query as the primary ray.
        for (var i = 1; i <= 32; i++) {
            let fraction = f32(i) / 32.0;
            distance = mix(bias, radius, fraction * fraction);
            if (!inside_escape_fractal(origin + ray * distance)) {
                hit_distance = distance;
                break;
            }
        }
    } else {
        // A ray that runs out of steps before the radius is crawling along nearby geometry, as in
        // an inner corner: it counts as blocked where it stopped, not as free.
        var reached = false;
        for (var i = 0; i < 64; i++) {
            if (distance >= radius) { reached = true; break; }
            let step = side * distance_estimate(origin + ray * distance, iterations);
            if (step <= bias * 0.25) {
                hit_distance = distance;
                reached = true;
                break;
            }
            distance += step * 0.8;
        }
        if (!reached) { hit_distance = min(distance, radius); }
    }
    // Let nearby blockers contribute fully, then soften the edge of the AO radius.
    return 1.0 - smoothstep(0.5 * radius, radius, hit_distance);
}

// Four AO rays per sample, one in each quadrant of the sample square. Their mean occlusion goes
// through `1 - strength x occlusion` clamped to [0, 1] per sample: Strength above 1 still darkens,
// and the ambient term is never negative, so it cannot take light away from the sun.
fn ray_traced_occlusion(point: vec3<f32>, n: vec3<f32>, iterations: f32, side: f32, camera_distance: f32, sample: vec2<f32>) -> f32 {
    let radius = ao_radius_at(camera_distance);
    let hit_tolerance = max(0.00008, camera_distance * 0.00008) * distance_factor(camera_distance)
        / clamp(camera.display.z, 0.5, 8.0);
    let bias = min(2.0 * hit_tolerance, radius * 0.125);
    let origin = point + n * bias;
    var occlusion = 0.0;
    for (var k = 0u; k < 4u; k++) {
        let quadrant = vec2<f32>(f32(k & 1u), f32(k >> 1u));
        let ray = ambient_ray(n, (sample + quadrant) * 0.5);
        occlusion += 0.25 * ao_ray_occlusion(origin, ray, iterations, side, bias, radius);
    }
    return clamp(1.0 - camera.appearance.z * occlusion, 0.0, 1.0);
}
fn focal_scale() -> f32 {
    return select(1.8, camera.lens.x, camera.lens.x > 0.0);
}

fn fogged(color: vec3<f32>, distance: f32) -> vec4<f32> {
    let visibility = exp(-camera.lens.w * max(distance - camera.fog.w, 0.0));
    return vec4<f32>(mix(camera.fog.rgb, color, visibility), 1.0);
}

struct SurfaceGuide {
    albedo: vec3<f32>,
    normal: vec3<f32>,
    valid: f32,
    depth: f32,
}

// Fraction of the AO radius blocked at one height along the normal, used by the noise-free
// navigation shading in place of random AO rays.
fn navigation_probe(point: vec3<f32>, n: vec3<f32>, iterations: f32, side: f32, height: f32) -> f32 {
    let distance = side * distance_estimate(point + n * height, iterations);
    return clamp((height - distance) / height, 0.0, 1.0);
}

// Fraction of the AO radius blocked by a probe tilted 60 degrees from the normal, at `height`
// along its own direction. On a flat surface the field there equals `height * 0.5`; a concave
// curve (the inside of a sphere) reads less, which the probes along the normal cannot see.
fn tilted_probe(point: vec3<f32>, direction: vec3<f32>, iterations: f32, side: f32, height: f32) -> f32 {
    let distance = side * distance_estimate(point + direction * height, iterations);
    return clamp((0.5 * height - distance) / (0.5 * height), 0.0, 1.0);
}

// Ambient occlusion from four probes of the field along the normal and two tilted ones: smooth,
// noise free and identical in moving and stopped frames, so the strength looks the same before
// and after the image refines. A point on a flat surface reads as unoccluded. The tilted probes
// only add occlusion on curved concave surfaces: the result is the larger of the two readings.
// The tangent matches `path_direction` on the CPU.
fn probe_visibility(point: vec3<f32>, n: vec3<f32>, iterations: f32, side: f32, radius: f32) -> f32 {
    let along_normal = (navigation_probe(point, n, iterations, side, radius * 0.12)
        + 0.5 * navigation_probe(point, n, iterations, side, radius * 0.3)
        + 0.3333333 * navigation_probe(point, n, iterations, side, radius * 0.55)
        + 0.25 * navigation_probe(point, n, iterations, side, radius)) / 2.0833333;
    let up = select(vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(0.0, 0.0, 1.0), abs(n.y) > 0.95);
    let tangent = normalize(cross(up, n));
    let tilted = 0.5 * (
        tilted_probe(point, 0.5 * n + 0.8660254 * tangent, iterations, side, radius * 0.7)
        + tilted_probe(point, 0.5 * n - 0.8660254 * tangent, iterations, side, radius * 0.7));
    return max(0.05, 1.0 - camera.appearance.z * max(along_normal, tilted));
}

// Diffuse irradiance of the HDRI for a surface with normal `n`: the same small map the CPU
// viewport reads. Unlike sampling the panorama, it has no noise and no isolated bright pixels
// where a normal happens to point at a small sun.
fn panorama_irradiance_at(n: vec3<f32>) -> vec3<f32> {
    let ray = rotate_environment(n, camera.path_settings.z);
    let dims = vec2<i32>(textureDimensions(panorama_irradiance));
    let texel = panorama_uv(ray) * vec2<f32>(dims) - 0.5;
    let base = vec2<i32>(floor(texel));
    let fraction = fract(texel);
    let x0 = (base.x + dims.x) % dims.x;
    let x1 = (x0 + 1) % dims.x;
    let y0 = clamp(base.y, 0, dims.y - 1);
    let y1 = clamp(base.y + 1, 0, dims.y - 1);
    let upper = mix(textureLoad(panorama_irradiance, vec2<i32>(x0, y0), 0).rgb,
        textureLoad(panorama_irradiance, vec2<i32>(x1, y0), 0).rgb, fraction.x);
    let lower = mix(textureLoad(panorama_irradiance, vec2<i32>(x0, y1), 0).rgb,
        textureLoad(panorama_irradiance, vec2<i32>(x1, y1), 0).rgb, fraction.x);
    return mix(upper, lower, fraction.y);
}

fn shade_surface(point: vec3<f32>, n: vec3<f32>, view: vec3<f32>, iterations: f32, side: f32, travel: f32,
    world_to_view: mat3x3<f32>, occlusion_sample: vec2<f32>, light_sample: vec2<f32>, path_seed: u32,
    guide: ptr<function, SurfaceGuide>) -> vec4<f32> {
    let material = surface_material(surface_base_color(n, world_to_view));
    (*guide).albedo = material.base;
    (*guide).normal = n;
    (*guide).depth = travel;
    var color: vec3<f32>;
    // Moving and preview frames of a path-traced scene use a deterministic shading: a
    // single path sample is too noisy to steer by. Stopped frames and exports keep the paths.
    let navigating = camera.path_settings.x > 0.5 && camera.filtering.w < 0.5;
    if (navigating) {
        let reference = select(vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(0.0, 1.0, 0.0), abs(n.z) > 0.95);
        let tangent = normalize(cross(reference, n));
        let bitangent = cross(n, tangent);
        var ambient_radiance = 0.4 * world_radiance(n);
        for (var k = 0u; k < 4u; k++) {
            let angle = 1.5707963 * f32(k) + 0.7853982;
            let ray = 0.5 * (tangent * cos(angle) + bitangent * sin(angle)) + 0.8660254 * n;
            ambient_radiance += 0.15 * world_radiance(ray);
        }
        if (u32(camera.path_settings.y) == 10u) {
            // Four fixed taps of an HDRI light up isolated pixels at a small sun.
            ambient_radiance = lighting_saturation(camera.environment_and_light_radius.rgb * panorama_irradiance_at(n));
        }
        var visibility = 1.0;
        let radius = ao_radius_at(travel);
        if (camera.appearance.y > 0.5 && camera.appearance.z > 0.0 && radius > 0.0 && side != 0.0) {
            visibility = probe_visibility(point, n, iterations, side, radius);
        }
        color = appearance(point, n, view, iterations, side, travel, vec2<f32>(-1.0), material,
            ambient_radiance * visibility, 1.0, true) + material_emission(n, view);
    } else if (camera.path_settings.x > 0.5) {
        color = trace_light_path(point, n, view, side, travel, path_seed, material, world_to_view);
    } else {
        let use_panorama = u32(camera.path_settings.y) == 10u;
        var ambient_radiance = camera.environment_and_light_radius.rgb;
        if (use_panorama) {
            ambient_radiance = ambient_radiance * panorama_irradiance_at(n);
        }
        ambient_radiance = lighting_saturation(ambient_radiance);
        var visibility = 1.0;
        if (camera.appearance.y > 0.5 && camera.appearance.z > 0.0 && camera.appearance.w > 0.0) {
            // One AO ray per sample, moving frames included: it converges without the bands the
            // probes draw on fractals with an inexact distance. The probes remain only where a
            // pass has no AO sample.
            let trace_ao = occlusion_sample.x >= 0.0;
            if (trace_ao) {
                visibility = ray_traced_occlusion(point, n, iterations, side, travel, occlusion_sample);
            } else if (side != 0.0) {
                visibility = probe_visibility(point, n, iterations, side, ao_radius_at(travel));
            }
        }
        let direct_visibility = select(clamp(visibility, 0.05, 1.0), 1.0, use_panorama);
        color = appearance(point, n, view, iterations, side, travel, light_sample, material,
            ambient_radiance * visibility, direct_visibility, false) + material_emission(n, view);
    }
    return fogged(color * exp2(camera.display.x), travel);
}

fn trace(frame_uv: vec2<f32>, lens_offset: vec2<f32>, focus_only: bool, occlusion_sample: vec2<f32>, light_sample: vec2<f32>, path_seed: u32, guide: ptr<function, SurfaceGuide>) -> vec4<f32> {
    let crop_size = camera.scene_crop.zw - camera.scene_crop.xy;
    let uv = select(frame_uv, frame_uv * crop_size + camera.scene_crop.xy + camera.scene_crop.zw - 1.0,
        all(crop_size > vec2<f32>(0.0)));
    (*guide).valid = 1.0;
    (*guide).depth = -1.0;
    let background = select(camera.background_color.rgb, vec3<f32>(0.015, 0.02, 0.04), camera.parameters.w > 0.5);
    if (camera.orientation.z > 0.5) {
        let p = vec3<f32>(uv.x * camera.position_aspect.w * 1.6, uv.y * 1.6, camera.orientation.w);
        var escaped = 0;
        if (camera.mutation_stack.y > 0.0) {
            escaped = select(0, 9, distance_at_level(p, 9.0) < 0.0);
        } else {
            escaped = bulb_escape(p, 9);
        }
        if (escaped == 9) { return vec4<f32>(0.1, 0.7, 0.85, 1.0); }
        let shade = f32(escaped) / 9.0;
        return vec4<f32>(background + shade * vec3<f32>(0.2, 0.12, 0.04), 1.0);
    }
    // All distance, normal and AO samples use the same spatial detail rule.
    let iterations = 11.0;
    let yaw = camera.orientation.x;
    let pitch = camera.orientation.y;
    let roll = camera.filtering.y;
    let forward = vec3<f32>(sin(yaw) * cos(pitch), sin(pitch), -cos(yaw) * cos(pitch));
    let base_right = vec3<f32>(cos(yaw), 0.0, sin(yaw));
    let base_up = cross(base_right, forward);
    let right = base_right * cos(roll) + base_up * sin(roll);
    let up = base_up * cos(roll) - base_right * sin(roll);
    let world_to_view = transpose(mat3x3<f32>(right, up, -forward));
    let primary_ray = forward * focal_scale() + right * uv.x * camera.position_aspect.w + up * uv.y;
    let lens_shift = right * lens_offset.x + up * lens_offset.y;
    var origin = camera.position_aspect.xyz + lens_shift;
    var direction = primary_ray;
    if (dot(lens_offset, lens_offset) > 0.0) {
        direction = primary_ray * (camera.lens.y / focal_scale()) - lens_shift;
    }
    if (camera.scene_options.x > 0.0) {
        origin = camera.position_aspect.xyz + (right * uv.x * camera.position_aspect.w + up * uv.y) * camera.scene_options.x;
        direction = forward;
    }
    let ray = normalize(direction);
    var travel = 0.0;
    var hit = false;
    let quality = clamp(camera.display.z, 0.5, 8.0);
    if (inside_escape_fractal(origin)) {
        let refined = focus_only || camera.filtering.w > 0.5 || camera.four_branch_twist.y > 0.0;
        let scan_budget = select(64, 112, refined);
        let min_step = select(0.0015, 0.00065, refined) / sqrt(quality);
        let max_step = select(0.16, 0.07, refined);
        let growth = select(0.24, 0.16, refined);
        var previous_travel = 0.0;
        // Use escape-time membership instead of two distance evaluations per step.
        // Nearby openings receive the smallest steps, with a bounded search farther out.
        for (var i = 0; i < scan_budget; i++) {
            previous_travel = travel;
            travel = min(5.12, travel + clamp(travel * growth, min_step, max_step));
            if (!inside_escape_fractal(origin + ray * travel)) { hit = true; break; }
            if (travel >= 5.12) { break; }
        }
        if (!hit) {
            (*guide).valid = select(0.0, 1.0, travel >= 5.12);
            if (camera.parameters.w > 0.5) { return vec4<f32>(1.0, 0.1, 0.05, 1.0); }
            if (focus_only) { return vec4<f32>(0.0); }
            return fogged(camera_background(background, ray), 5.12);
        }
        if (!focus_only && camera.parameters.w > 0.5) { return vec4<f32>(0.25, 0.65, 0.75, 1.0); }
        // Refine the transition. Features thinner than the step may still be missed.
        var low = previous_travel;
        var high = travel;
        for (var j = 0; j < 6; j++) {
            let mid = (low + high) * 0.5;
            if (!inside_escape_fractal(origin + ray * mid)) { high = mid; }
            else { low = mid; }
        }
        travel = high;
        if (focus_only) { return vec4<f32>(max(travel * dot(ray, forward), 0.0001)); }
        let point = origin + ray * travel;
        let n = -normal(point, adaptive_normal_step(travel), iterations, ray);
        return shade_surface(point, n, -ray, iterations, 0.0, travel, world_to_view, occlusion_sample, light_sample, path_seed, guide);
    }
    var closest_distance = 1e20;
    var closest_travel = 0.0;
    var exhausted = true;
    var approximate_hit = false;
    var extended_hit = false;
    // March to the next boundary when starting inside a signed field.
    let signed_field = camera.mutation_stack.y > 0.0 || camera.parameters.y == MENGER || camera.parameters.y == KIFS
        || camera.parameters.y == PSEUDO_KLEINIAN || camera.parameters.y == SIERPINSKI || camera.parameters.y == FOUR_BRANCH;
    let inside_field = signed_field && distance_estimate(origin, iterations) < 0.0;
    let side = select(1.0, -1.0, inside_field);
    // Only rays which have not converged continue beyond the regular budget.
    // The extra work is limited to still-frame rendering and export.
    // A mixed signed field can need more steps to resolve narrow surfaces.
    let preview_budget = select(512, 256, camera.preview.y > 0.0);
    let step_budget = select(preview_budget, 3072, camera.filtering.w > 0.5 || camera.four_branch_twist.y > 0.0);
    for (var i = 0; i < step_budget; i++) {
        let d = side * distance_estimate(origin + ray * travel, iterations);
        let local_quality = quality / distance_factor(travel);
        let epsilon = max(0.00008, travel * 0.00008) / local_quality;
        if (d < closest_distance) { closest_distance = d; closest_travel = travel; }
        if (d < epsilon) {
            hit = true;
            extended_hit = i >= 768;
            exhausted = false;
            break;
        }
        travel += d * 0.8;
        // Extend the search distance without changing the step budget, so
        // distant openings can be distinguished from the old range limit.
        if (travel > 30.0) { exhausted = false; break; }
    }
    // Approximate a hit only when the step budget runs out very near a surface.
    // This reduces false background pixels but is not an exact intersection.
    if (!hit && exhausted && closest_distance < max(0.00016, closest_travel * 0.00016) * distance_factor(closest_travel) / quality) {
        travel = closest_travel;
        hit = true;
        approximate_hit = true;
    }
    (*guide).valid = select(1.0, 0.0, exhausted);
    if (!hit) {
        if (focus_only) { return vec4<f32>(0.0); }
        if (camera.parameters.w > 0.5 && exhausted) {
            return vec4<f32>(1.0, 0.1, 0.05, 1.0);
        }
        if (camera.parameters.w > 0.5) { return vec4<f32>(background, 1.0); }
        return fogged(camera_background(background, ray), 30.0);
    }
    if (focus_only) { return vec4<f32>(max(travel * dot(ray, forward), 0.0001)); }
    if (camera.parameters.w > 0.5) {
        if (approximate_hit) { return vec4<f32>(1.0, 0.75, 0.0, 1.0); }
        if (extended_hit) { return vec4<f32>(0.1, 1.0, 0.2, 1.0); }
        return vec4<f32>(0.25, 0.65, 0.75, 1.0);
    }
    // Sample the normal over roughly a pixel footprint to reduce unstable
    // high-frequency shading when the fractal has subpixel details.
    let normal_step = adaptive_normal_step(travel);
    let point = origin + ray * travel;
    let n = side * normal(point, normal_step, iterations, -side * ray);
    return shade_surface(point, n, -ray, iterations, side, travel, world_to_view, occlusion_sample, light_sample, path_seed, guide);
}

fn viewport_uv(uv: vec2<f32>) -> vec2<f32> {
    let scale = select(1.0, camera.viewport.z, camera.viewport.z > 0.0);
    return (uv - camera.viewport.xy) * scale;
}

fn sample_lens(pixel: vec2<u32>, index: f32) -> vec2<f32> {
    if (camera.lens.z <= 0.0 || camera.parameters.w > 0.5) { return vec2<f32>(0.0); }
    // Give nearby pixels different starting points on the aperture, while
    // keeping the pattern stable between passes and across export tiles.
    let seed = pixel.x + 13763u * pixel.y;
    let shift = vec2<f32>(pixel_random(seed + 44293u), pixel_random(seed + 94273u));
    let sample = fract(shift + index * vec2<f32>(0.43857902, 0.3281734));
    let blades = camera.noise_sampling.y;
    let radius = sqrt(sample.x) * camera.lens.z;
    if (blades >= 3.0) {
        // Each blade spans an equal-area triangle with the center of the lens.
        let sector = sample.y * blades;
        let angle_step = 6.2831853 / blades;
        let start = floor(sector) * angle_step + camera.noise_sampling.z;
        let end = start + angle_step;
        return radius * mix(vec2<f32>(cos(start), sin(start)), vec2<f32>(cos(end), sin(end)), fract(sector));
    }
    let angle = 6.2831853 * sample.y;
    return vec2<f32>(cos(angle), sin(angle)) * radius;
}

@fragment fn fs_focus() -> @location(0) f32 {
    var guide: SurfaceGuide;
    return trace(camera.render_region.xy, vec2<f32>(0.0), true, vec2<f32>(-1.0), vec2<f32>(-1.0), 0u, &guide).x;
}

@fragment fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    var guide: SurfaceGuide;
    let color = viewport_samples(in, 0.0, false, &guide);
    return display_tone(vec4<f32>(color.rgb, 1.0), camera.viewport.w, camera.scene_options.z > 0.5);
}

fn viewport_samples(in: VertexOut, first_index: f32, progressive: bool, guide_out: ptr<function, SurfaceGuide>) -> vec4<f32> {
    let count = u32(clamp(camera.path_display.z, 1.0, 4.0));
    return viewport_sample_range(in, first_index, count, progressive, guide_out);
}

fn viewport_sample_range(in: VertexOut, first_index: f32, count: u32, progressive: bool, guide_out: ptr<function, SurfaceGuide>) -> vec4<f32> {
    let preview_scale = select(1.0, camera.preview.z / max(camera.four_branch_twist.y, 1.0), camera.four_branch_twist.y > 0.0);
    let height = max(camera.parameters.z * max(camera.viewport.z, 1.0) * preview_scale, 1.0);
    let pixel = vec2<f32>(2.0 / (height * camera.position_aspect.w), 2.0 / height);
    let position = vec2<u32>(in.position.xy);
    var color = vec4<f32>(0.0);
    for (var sample = 0u; sample < count; sample++) {
        var guide: SurfaceGuide;
        let index = first_index + f32(sample);
        let offset = primary_offset(position, index, camera.four_branch_twist.w);
        var ao_sample = vec2<f32>(-1.0);
        var light_sample = vec2<f32>(-1.0);
        // AO rays in every frame, moving ones included, so the AO has the same strength while
        // moving and after the image refines.
        ao_sample = ao_ray_sample(position, index);
        if (progressive || count > 1u) {
            light_sample = light_ray_sample(position, index);
        }
        let sample_color = trace(viewport_uv(in.uv + pixel * offset), sample_lens(position, index), false,
            ao_sample, light_sample, path_pixel_seed(position, index), &guide);
        color += vec4<f32>(sample_color.rgb, guide.valid);
        (*guide_out).albedo += guide.albedo / f32(count);
        (*guide_out).normal += guide.normal / f32(count);
        (*guide_out).depth = guide.depth;
    }
    return color / f32(count);
}

@fragment fn fs_progress(in: VertexOut) -> @location(0) vec4<f32> {
    let index = select(camera.filtering.z, 0.0, camera.parameters.w > 0.5);
    var guide: SurfaceGuide;
    return viewport_samples(in, index, true, &guide);
}

// The export renderer renders independent tiles. Pixel coordinates remain
// relative to the full output image, so neighbouring tiles line up exactly.
fn export_sample(in: VertexOut, guide: ptr<function, SurfaceGuide>) -> vec4<f32> {
    let full_size = camera.render_region.zw;
    let pixel_position = camera.render_region.xy + in.position.xy;
    let uv = vec2<f32>(2.0 * pixel_position.x / full_size.x - 1.0,
                       1.0 - 2.0 * pixel_position.y / full_size.y);
    let index = camera.filtering.z;
    let position = vec2<u32>(pixel_position);
    let offset = primary_offset(position, index, 0.0);
    let jitter = vec2<f32>(2.0 * offset.x / full_size.x, 2.0 * offset.y / full_size.y);
    let color = trace(uv + jitter, sample_lens(position, index), false, ao_ray_sample(position, index), light_ray_sample(position, index), path_pixel_seed(position, index), guide);
    if (camera.scene_options.y > 0.5) {
        return select(vec4<f32>(0.0), vec4<f32>(color.rgb, 1.0), (*guide).depth >= 0.0);
    }
    return color;
}

@fragment fn fs_export(in: VertexOut) -> @location(0) vec4<f32> {
    var guide: SurfaceGuide;
    return export_sample(in, &guide);
}

struct ExportPasses {
    @location(0) color: vec4<f32>,
    @location(1) albedo: vec4<f32>,
    @location(2) normal: vec4<f32>,
}

@fragment fn fs_progress_denoise(in: VertexOut) -> ExportPasses {
    var guide: SurfaceGuide;
    let color = viewport_samples(in, camera.filtering.z, true, &guide);
    return ExportPasses(color, vec4<f32>(guide.albedo, 1.0), vec4<f32>(guide.normal, 1.0));
}

@fragment fn fs_export_denoise(in: VertexOut) -> ExportPasses {
    var guide: SurfaceGuide;
    let color = export_sample(in, &guide);
    return ExportPasses(color, vec4<f32>(guide.albedo, 1.0), vec4<f32>(guide.normal, 1.0));
}
