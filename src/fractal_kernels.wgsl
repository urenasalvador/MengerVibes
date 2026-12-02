// SPDX-License-Identifier: GPL-3.0-only

fn bulb_direction(z: vec3<f32>, r: f32, power: f32, settings: vec3<f32>) -> vec3<f32> {
    let axis = clamp(z.z / r, -1.0, 1.0);
    let polar_offset = settings.x * sqrt(max(0.0, 1.0 - axis * axis));
    let polar = acos(axis) * power + polar_offset;
    let azimuth = atan2(z.y, z.x) * power + settings.y * r;
    return vec3<f32>(sin(polar) * cos(azimuth), sin(polar) * sin(azimuth), cos(polar));
}

fn menger_distance(p: vec3<f32>, settings: vec4<f32>, rotation: mat3x3<f32>) -> f32 {
    let box = abs(p) - vec3<f32>(1.0);
    var distance = length(max(box, vec3<f32>(0.0))) + min(max(box.x, max(box.y, box.z)), 0.0);
    var point = p;
    var cell_size = 2.0;
    for (var level = 0; level < i32(settings.x); level++) {
        let tunnel_radius = cell_size * settings.y / 6.0;
        // A finer tunnel can't contribute a distance larger than its radius.
        if (distance >= tunnel_radius) { break; }
        // A centered grid at each scale cuts the central cross out of every cell.
        let offset = cell_size * abs(fract(point / cell_size + vec3<f32>(0.5)) - vec3<f32>(0.5));
        let q = offset - vec3<f32>(tunnel_radius);
        let cross_distance = min(max(q.x, q.y), min(max(q.x, q.z), max(q.y, q.z)));
        distance = max(distance, -cross_distance);
        point = rotation * point;
        cell_size /= 3.0;
    }
    return distance;
}

fn box_step(orbit: vec4<f32>, seed: vec3<f32>, settings: vec4<f32>) -> vec4<f32> {
    let limit = vec3<f32>(settings.y);
    let folded = 2.0 * clamp(orbit.xyz, -limit, limit) - orbit.xyz;
    let factor = clamp(settings.z / max(dot(folded, folded), 0.000001), 1.0, settings.w);
    return vec4<f32>(folded * factor * settings.x + seed, orbit.w * factor * abs(settings.x) + 1.0);
}

fn bulb_step(orbit: vec4<f32>, seed: vec3<f32>, r: f32, settings: vec4<f32>) -> vec4<f32> {
    let power = settings.w;
    let radial_power = pow(r, power - 1.0);
    let angular_stretch = power + abs(settings.x) + abs(settings.y) * r;
    let derivative = radial_power * angular_stretch * orbit.w + 1.0;
    let next = bulb_direction(orbit.xyz, r, power, settings.xyz) * (radial_power * r) + seed;
    return vec4<f32>(next, derivative);
}

fn box_distance(p: vec3<f32>, iterations: i32, settings: vec4<f32>) -> f32 {
    var state = vec4<f32>(p, 1.0);
    // Keep the Mandelbox orbit three levels deeper than the Mandelbulb orbit.
    let count = min(iterations + 3, 25);
    for (var i = 0; i < count; i++) {
        state = box_step(state, p, settings);
    }
    return length(state.xyz) / abs(state.w);
}

fn bulb_distance(p: vec3<f32>, iterations: i32, settings: vec4<f32>) -> f32 {
    var state = vec4<f32>(p, 1.0);
    var r = 0.0;
    let seed = p + vec3<f32>(settings.z, 0.0, 0.0);
    for (var i = 0; i < 22; i++) {
        if (i >= iterations) { break; }
        r = length(state.xyz);
        if (r > 4.0) { break; }
        let safe_r = max(r, 0.00001);
        state = bulb_step(state, seed, safe_r, settings);
    }
    return 0.5 * log(max(r, 0.00001)) * r / state.w;
}

// KIFS folding method by Knighty, described in Tim McGraw's
// "Interactive Procedural Building Generation", Algorithm 1.
// This octahedral distance estimator was written in WGSL for SDF_Fractal.
// https://web.ics.purdue.edu/~tmcgraw/papers/kifs_mcgraw_2015.pdf
fn kifs_distance(p: vec3<f32>, settings: vec4<f32>) -> f32 {
    let scale = settings.y;
    let offset = (scale - 1.0) * vec3<f32>(1.0, 1.0, 0.85);
    let c = cos(settings.z);
    let s = sin(settings.z);
    var z = p;
    var inverse_scale = 1.0;
    for (var i = 0; i < i32(settings.x); i++) {
        if (dot(z, z) > 16.0) {
            return (length(z) - 2.0) * inverse_scale;
        }
        let q = abs(vec3<f32>(c * z.x + s * z.z, z.y, c * z.z - s * z.x));
        let largest = max(q.x, max(q.y, q.z));
        let smallest = min(q.x, min(q.y, q.z));
        let middle = max(min(q.x, q.y), min(max(q.x, q.y), q.z));
        let scaled_z = scale * smallest;
        z = vec3<f32>(scale * largest - offset.x, scale * middle - offset.y,
                      abs(scaled_z - 0.5 * offset.z) - 0.5 * offset.z);
        inverse_scale /= scale;
    }
    return (length(z) - settings.w) * inverse_scale;
}

// Amazing Surface by Kali. This XY box and cylinder fold distance estimator
// was written in WGSL for SDF_Fractal using the formula description and the
// Mandelbulber project's GPLv3 implementation as references.
// https://www.fractalforums.com/index.php?action=downloads;sa=view;down=32
// https://github.com/buddhi1980/mandelbulber2/blob/master/mandelbulber2/formula/opencl/amazing_surf.cl
fn amazing_surface_distance(p: vec3<f32>, iterations: i32, settings: vec4<f32>) -> f32 {
    var z = p;
    var derivative = 1.0;
    var scale = settings.x;
    let limit = vec2<f32>(settings.y);
    for (var i = 0; i < min(iterations + 2, 22); i++) {
        if (dot(z, z) > 256.0) { break; }
        let folded = 2.0 * clamp(z.xy, -limit, limit) - z.xy;
        let radius_squared = dot(folded, folded);
        let gain = scale / clamp(radius_squared, settings.z, 1.0);
        // The cylindrical inversion also scales Z. Account for its shear
        // when the gain varies with the XY radius.
        var stretch = abs(gain);
        if (radius_squared > settings.z && radius_squared < 1.0) {
            stretch *= 1.0 + 2.0 * abs(z.z) * inverseSqrt(radius_squared);
        }
        derivative = min(derivative * stretch + 1.0, 1e30);
        z = gain * vec3<f32>(folded, z.z) + p.yxz;
        scale = settings.x + settings.w * (abs(scale) - 1.0);
    }
    return 0.65 * length(z) / derivative;
}

const TETRAHEDRON_CORNERS = array(
    vec3<f32>(1.0, 1.0, 1.0), vec3<f32>(-1.0, -1.0, 1.0),
    vec3<f32>(-1.0, 1.0, -1.0), vec3<f32>(1.0, -1.0, -1.0),
);

fn tetrahedron_projections(p: vec3<f32>) -> vec4<f32> {
    return vec4<f32>(dot(p, TETRAHEDRON_CORNERS[0]), dot(p, TETRAHEDRON_CORNERS[1]),
        dot(p, TETRAHEDRON_CORNERS[2]), dot(p, TETRAHEDRON_CORNERS[3]));
}

fn sierpinski_distance(p: vec3<f32>, depth: u32) -> f32 {
    let inv_sqrt3 = inverseSqrt(3.0);
    // Rotate the canonical tetrahedron so a vertex points up and the base lies flat.
    var point = p.x * vec3<f32>(1.0, 0.0, -1.0) * inverseSqrt(2.0)
        + p.y * vec3<f32>(1.0) * inv_sqrt3
        + p.z * vec3<f32>(1.0, -2.0, 1.0) * inverseSqrt(6.0);
    var scale = 1.0;
    for (var level = 0u; level < depth; level++) {
        // The four half-size copies are symmetric across their Voronoi boundaries.
        // Map the nearest corner copy back to the full-size tetrahedron.
        let projection = tetrahedron_projections(point);
        let first = select(TETRAHEDRON_CORNERS[1], TETRAHEDRON_CORNERS[0], projection.x >= projection.y);
        let second = select(TETRAHEDRON_CORNERS[3], TETRAHEDRON_CORNERS[2], projection.z >= projection.w);
        let corner = select(second, first, max(projection.x, projection.y) >= max(projection.z, projection.w));
        point = 2.0 * point - corner;
        scale *= 0.5;
    }
    // The maximum signed face-plane distance is a conservative step outside.
    let projection = tetrahedron_projections(point);
    return (-min(min(projection.x, projection.y), min(projection.z, projection.w)) - 1.0) * inv_sqrt3 * scale;
}

fn four_branch_distance(p: vec3<f32>, settings: vec4<f32>, sine: f32) -> f32 {
    let depth = min(u32(settings.x), 14u);
    let thickness = settings.y;
    let spread = settings.z;
    let cosine = settings.w;
    let shrink = 0.34;
    let child_radius = spread * shrink / (1.0 - shrink);
    let unit = inverseSqrt(3.0);
    var point = p;
    var scale = 1.0;
    var twist = -sine;
    var distance = 1e20;
    for (var level = 0u; level <= depth; level++) {
        // Equal arm lengths make the largest projection the nearest capsule.
        let projection = tetrahedron_projections(point);
        let first = max(projection.x, projection.y);
        let second = max(projection.z, projection.w);
        let axis_a = select(TETRAHEDRON_CORNERS[1], TETRAHEDRON_CORNERS[0], projection.x >= projection.y);
        let axis_b = select(TETRAHEDRON_CORNERS[3], TETRAHEDRON_CORNERS[2], projection.z >= projection.w);
        let axis = select(axis_b, axis_a, first >= second) * unit;
        let axial = max(first, second) * unit;
        distance = min(distance, scale * (length(point - axis * clamp(axial, 0.0, spread)) - thickness));
        if (level == depth) { break; }

        let from_tip = point - spread * axis;
        let nearest_bound = scale * (length(from_tip) - child_radius);
        if (nearest_bound >= distance) { break; }

        // Child bounding spheres are disjoint. Keep a lower bound for the
        // skipped copies, so ray marching cannot step through one of them.
        let runner_up = select(max(first, min(projection.z, projection.w)),
            max(second, min(projection.x, projection.y)), first >= second) * unit;
        let runner_up_length = sqrt(max(0.0, dot(point, point) + spread * (spread - 2.0 * runner_up)));
        distance = min(distance, scale * (runner_up_length - child_radius));

        // Apply the inverse similarity transform of the nearest child.
        point = (cosine * from_tip + twist * cross(axis, from_tip)
            + (1.0 - cosine) * dot(axis, from_tip) * axis) / shrink;
        scale *= shrink;
        twist = -twist;
    }
    return distance;
}

// Pseudo-Kleinian by Knighty and Theli-at.
// Box fold and sphere inversion adapted from Mandelbulber v2's
// PseudoKleinianIteration (Copyright (C) 2017 Mandelbulber Team, GPLv3).
// https://github.com/buddhi1980/mandelbulber2
// https://sources.debian.org/src/mandelbulber2/2.13.2-5/mandelbulber2/formula/opencl/pseudo_kleinian.cl
// Adapted to WGSL for SDF_Fractal on 2026-11-19. This variant uses a signed
// shell field with adjustable thickness to support tracing from either side.
fn pseudo_kleinian_distance(p: vec3<f32>, iterations: i32, settings: vec4<f32>) -> f32 {
    let fold_limit = vec3<f32>(settings.x);
    let inversion_radius_squared = settings.y * settings.y;
    let offset = vec3<f32>(0.0, 0.0, settings.w);
    // Keep the shared default camera off the inversion axis.
    var z = p + settings.x * vec3<f32>(0.8125, 0.5625, 0.0);
    var inverse_derivative = 1.0;
    for (var i = 0; i < min(iterations, 22); i++) {
        z = 2.0 * clamp(z, -fold_limit, fold_limit) - z;
        let gain = max(inversion_radius_squared / max(dot(z, z), 1e-8), 1.0);
        z = z * gain + offset;
        inverse_derivative /= gain;
    }
    let radial = length(z.xy);
    let projected_height = abs(z.z) * radial / max(length(z), 0.00001);
    let shell = max(radial - 0.65 * settings.y, projected_height - settings.z);
    return 0.7 * shell * inverse_derivative;
}

