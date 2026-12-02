// SPDX-License-Identifier: GPL-3.0-only

// The standalone evaluator leaves this at zero. The viewport sets it for each ray sample.
var<private> mv_detail_offset: f32;

fn mv_fractal_mandelbulb(p: vec3<f32>, depth: i32, power: f32, polar: f32, twist: f32, seed: f32) -> f32 {
    let settings = vec4<f32>(clamp(polar, -1.5, 1.5), clamp(twist, -4.0, 4.0),
        clamp(seed, -1.0, 1.0), clamp(power, 2.0, 23.0));
    let steps = clamp(depth, 2, 14) + i32(floor(mv_detail_offset));
    let a = bulb_distance(p, steps, settings);
    let fraction = fract(mv_detail_offset);
    if (fraction < 0.0001) { return a; }
    return mix(a, bulb_distance(p, steps + 1, settings), smoothstep(0.0, 1.0, fraction));
}

fn mv_fractal_mandelbox(p: vec3<f32>, depth: i32, scale: f32, limit: f32, inner: f32, outer: f32) -> f32 {
    let radius = clamp(outer, 0.5, 1.5);
    let inner_radius = clamp(inner, 0.2, radius);
    let outer_squared = radius * radius;
    let settings = vec4<f32>(clamp(scale, -2.5, -1.15), clamp(limit, 0.25, 2.0),
        outer_squared, outer_squared / (inner_radius * inner_radius));
    let steps = clamp(depth, 2, 14) + i32(floor(mv_detail_offset));
    let a = box_distance(p, steps, settings);
    let fraction = fract(mv_detail_offset);
    if (fraction < 0.0001) { return a; }
    return mix(a, box_distance(p, steps + 1, settings), smoothstep(0.0, 1.0, fraction));
}

fn mv_fractal_kifs(p: vec3<f32>, depth: i32, scale: f32, rotation: f32, seed_radius: f32) -> f32 {
    return kifs_distance(p, vec4<f32>(f32(clamp(depth, 2, 14)), clamp(scale, 2.0, 3.5),
        radians(clamp(rotation, -180.0, 180.0)), clamp(seed_radius, 0.3, 1.5)));
}

fn mv_fractal_amazing_surface(p: vec3<f32>, depth: i32, scale: f32, limit: f32, inner: f32, variation: f32) -> f32 {
    let radius = clamp(inner, 0.2, 0.95);
    let settings = vec4<f32>(clamp(scale, -3.0, -1.2), clamp(limit, 0.25, 2.0),
        radius * radius, clamp(variation, -0.2, 0.2));
    return amazing_surface_distance(p, clamp(depth, 2, 14) + i32(round(11.0 + mv_detail_offset)) - 11, settings);
}

fn mv_fractal_pseudo_kleinian(p: vec3<f32>, depth: i32, limit: f32, inversion: f32, wall: f32, offset: f32) -> f32 {
    let settings = vec4<f32>(clamp(limit, 0.2, 1.5), clamp(inversion, 0.35, 2.0),
        clamp(wall, 0.02, 0.4), clamp(offset, -0.5, 0.5));
    return pseudo_kleinian_distance(p, clamp(depth, 2, 14) + i32(round(11.0 + mv_detail_offset)) - 11, settings);
}

fn mv_fractal_sierpinski(p: vec3<f32>, depth: i32) -> f32 {
    return sierpinski_distance(p, u32(clamp(depth, 0, 14)));
}

fn mv_fractal_four_branch(p: vec3<f32>, depth: i32, thickness: f32, spread: f32, twist: f32) -> f32 {
    let angle = radians(clamp(twist, -90.0, 90.0));
    let settings = vec4<f32>(f32(clamp(depth, 0, 14)), clamp(thickness, 0.055, 0.24),
        clamp(spread, 0.72, 1.35), cos(angle));
    return four_branch_distance(p, settings, sin(angle));
}
