// SPDX-License-Identifier: GPL-3.0-only

use super::{
    Constant, FractalField, MathType, Precision,
    cpu_ops::{Float, NumericError, parts},
};

pub(super) fn evaluate(
    field: FractalField,
    args: &[&Constant],
    output: &MathType,
    detail: f32,
) -> Result<Constant, NumericError> {
    match output.precision().unwrap() {
        Precision::Fp32 => evaluate_as::<f32>(field, args, detail).checked(),
        Precision::Fp64 => evaluate_as::<f64>(field, args, detail).checked(),
    }
}

fn evaluate_as<T: Float>(field: FractalField, args: &[&Constant], detail: f32) -> T {
    let position = parts(args[0]);
    let p = std::array::from_fn(|i| T::from_constant(&position[i]));
    let Constant::I32(depth) = *args[1] else {
        unreachable!("typed depth")
    };
    let controls = std::array::from_fn(|i| args.get(i + 2).map_or(T::ZERO, |value| T::from_constant(value)));
    evaluate_typed(field, p, depth, controls, detail)
}

/// Shared by the interpreter and the specialised CPU field so both give the same distance.
pub(super) fn evaluate_typed<T: Float>(field: FractalField, p: [T; 3], depth: i32, controls: [T; 4], detail: f32) -> T {
    use FractalField::*;
    let orbit = depth.clamp(2, 14);
    let copies = depth.clamp(0, 14);
    let arg = |i: usize, min, max| bounded(controls[i], min, max);
    match field {
        Mandelbulb => blend_orbit(orbit, detail, |steps| bulb(
            p,
            steps,
            arg(0, 2.0, 23.0),
            arg(1, -1.5, 1.5),
            arg(2, -4.0, 4.0),
            arg(3, -1.0, 1.0),
        )),
        Mandelbox => {
            let outer = arg(3, 0.5, 1.5);
            let inner = arg(2, 0.2, 1.5).min(outer);
            blend_orbit(orbit, detail, |steps| mandelbox(
                p,
                steps,
                arg(0, -2.5, -1.15),
                arg(1, 0.25, 2.0),
                inner,
                outer,
            ))
        }
        Kifs => kifs(
            p,
            orbit,
            arg(0, 2.0, 3.5),
            radians(arg(1, -180.0, 180.0)),
            arg(2, 0.3, 1.5),
        ),
        AmazingSurface => amazing(
            p,
            orbit + (11.0 + detail).round_ties_even() as i32 - 11,
            arg(0, -3.0, -1.2),
            arg(1, 0.25, 2.0),
            arg(2, 0.2, 0.95),
            arg(3, -0.2, 0.2),
        ),
        PseudoKleinian => kleinian(
            p,
            orbit + (11.0 + detail).round_ties_even() as i32 - 11,
            arg(0, 0.2, 1.5),
            arg(1, 0.35, 2.0),
            arg(2, 0.02, 0.4),
            arg(3, -0.5, 0.5),
        ),
        Sierpinski => sierpinski(p, copies),
        FourBranch => four_branch(
            p,
            copies,
            arg(0, 0.055, 0.24),
            arg(1, 0.72, 1.35),
            radians(arg(2, -90.0, 90.0)),
        ),
    }
}

pub fn mandelbox_fp32(point: [f32; 3], depth: i32, [ratio, limit, inner, outer]: [f32; 4]) -> f32 {
    mandelbox_native(point, depth, [ratio, limit, inner, outer], 0.0)
}

pub(super) fn mandelbox_native<T: Float>(point: [T; 3], depth: i32, [ratio, limit, inner, outer]: [T; 4], detail: f32) -> T {
    let outer = bounded(outer, 0.5, 1.5);
    blend_orbit(depth.clamp(2, 14), detail, |steps| {
        mandelbox(point, steps, bounded(ratio, -2.5, -1.15), bounded(limit, 0.25, 2.0), bounded(inner, 0.2, 1.5).min(outer), outer)
    })
}

fn blend_orbit<T: Float>(depth: i32, detail: f32, orbit: impl Fn(i32) -> T) -> T {
    let steps = depth + detail.floor() as i32;
    let first = orbit(steps);
    let fraction = detail.fract();
    if fraction < 0.0001 {
        return first;
    }
    let fraction = T::literal(f64::from(fraction));
    let weight = fraction * fraction * (T::literal(3.0) - T::literal(2.0) * fraction);
    first * (T::literal(1.0) - weight) + orbit(steps + 1) * weight
}

type Point<T> = [T; 3];

fn bounded<T: Float>(value: T, min: f64, max: f64) -> T {
    value.max(T::literal(min)).min(T::literal(max))
}

fn radians<T: Float>(degrees: T) -> T {
    degrees * T::literal(std::f64::consts::PI / 180.0)
}

fn dot<T: Float>(a: Point<T>, b: Point<T>) -> T {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn length<T: Float>(v: Point<T>) -> T {
    dot(v, v).sqrt()
}

fn add<T: Float>(a: Point<T>, b: Point<T>) -> Point<T> {
    std::array::from_fn(|i| a[i] + b[i])
}

fn subtract<T: Float>(a: Point<T>, b: Point<T>) -> Point<T> {
    std::array::from_fn(|i| a[i] - b[i])
}

fn scale<T: Float>(v: Point<T>, factor: T) -> Point<T> {
    v.map(|part| part * factor)
}

fn box_fold<T: Float>(value: T, limit: T) -> T {
    T::literal(2.0) * value.max(-limit).min(limit) - value
}

fn bulb<T: Float>(
    p: Point<T>,
    depth: i32,
    power: T,
    polar_offset: T,
    twist: T,
    seed_offset: T,
) -> T {
    let n = T::literal;
    let seed = [p[0] + seed_offset, p[1], p[2]];
    let mut z = p;
    let mut derivative = n(1.0);
    let mut radius = T::ZERO;
    for _ in 0..depth.min(22) {
        radius = length(z);
        if radius > n(4.0) {
            break;
        }
        let r = radius.max(n(0.00001));
        let axis = bounded(z[2] / r, -1.0, 1.0);
        let polar = axis.acos() * power + polar_offset * (n(1.0) - axis * axis).max(T::ZERO).sqrt();
        let azimuth = z[1].atan2(z[0]) * power + twist * r;
        let radial = r.pow(power - n(1.0));
        derivative = radial * (power + polar_offset.abs() + twist.abs() * r) * derivative + n(1.0);
        let direction = [
            polar.sin() * azimuth.cos(),
            polar.sin() * azimuth.sin(),
            polar.cos(),
        ];
        z = add(scale(direction, radial * r), seed);
    }
    n(0.5) * radius.max(n(0.00001)).ln() * radius / derivative
}

fn mandelbox<T: Float>(p: Point<T>, depth: i32, ratio: T, limit: T, inner: T, outer: T) -> T {
    let n = T::literal;
    let outer_squared = outer * outer;
    let mut z = p;
    let mut derivative = n(1.0);
    for _ in 0..(depth + 3).min(25) {
        let folded = z.map(|v| box_fold(v, limit));
        let factor = (outer_squared / dot(folded, folded).max(n(0.000001)))
            .max(n(1.0))
            .min(outer_squared / (inner * inner));
        z = add(scale(scale(folded, factor), ratio), p);
        derivative = derivative * factor * ratio.abs() + n(1.0);
    }
    length(z) / derivative.abs()
}

fn kifs<T: Float>(mut z: Point<T>, depth: i32, ratio: T, angle: T, radius: T) -> T {
    let n = T::literal;
    let offset = ratio - n(1.0);
    let height = n(0.5) * offset * n(0.85);
    let mut inverse_scale = n(1.0);
    let (c, s) = (angle.cos(), angle.sin());
    for _ in 0..depth {
        if dot(z, z) > n(16.0) {
            return (length(z) - n(2.0)) * inverse_scale;
        }
        let [x, y, z_rotated] = [c * z[0] + s * z[2], z[1], c * z[2] - s * z[0]].map(T::abs);
        let largest = x.max(y.max(z_rotated));
        let smallest = x.min(y.min(z_rotated));
        let middle = x.min(y).max(x.max(y).min(z_rotated));
        z = [
            ratio * largest - offset,
            ratio * middle - offset,
            (ratio * smallest - height).abs() - height,
        ];
        inverse_scale = inverse_scale / ratio;
    }
    (length(z) - radius) * inverse_scale
}

// Amazing Surface by Kali. Written from the formula description, with Mandelbulber v2's
// GPLv3 implementation (Copyright (C) 2017 Mandelbulber Team) as a reference.
// The same mathematics as `amazing_surface_distance` in `fractal_kernels.wgsl`.
fn amazing<T: Float>(p: Point<T>, depth: i32, initial: T, limit: T, radius: T, variation: T) -> T {
    let n = T::literal;
    let inner = radius * radius;
    let seed = [p[1], p[0], p[2]];
    let mut z = p;
    let mut derivative = n(1.0);
    let mut ratio = initial;
    for _ in 0..(depth + 2).min(22) {
        if dot(z, z) > n(256.0) {
            break;
        }
        let folded = [box_fold(z[0], limit), box_fold(z[1], limit), z[2]];
        let r2 = folded[0] * folded[0] + folded[1] * folded[1];
        let gain = ratio / r2.max(inner).min(n(1.0));
        let mut stretch = gain.abs();
        if r2 > inner && r2 < n(1.0) {
            stretch = stretch * (n(1.0) + n(2.0) * z[2].abs() / r2.sqrt());
        }
        derivative = (derivative * stretch + n(1.0)).min(n(1e30));
        z = add(scale(folded, gain), seed);
        ratio = initial + variation * (ratio.abs() - n(1.0));
    }
    n(0.65) * length(z) / derivative
}

// Pseudo-Kleinian by Knighty and Theli-at. Box fold and sphere inversion adapted from
// Mandelbulber v2's PseudoKleinianIteration (Copyright (C) 2017 Mandelbulber Team, GPLv3).
// The same mathematics as `pseudo_kleinian_distance` in `fractal_kernels.wgsl`.
fn kleinian<T: Float>(p: Point<T>, depth: i32, limit: T, radius: T, wall: T, offset: T) -> T {
    let n = T::literal;
    let mut z = add(p, scale([n(0.8125), n(0.5625), T::ZERO], limit));
    let mut inverse_derivative = n(1.0);
    for _ in 0..depth.min(22) {
        z = z.map(|v| box_fold(v, limit));
        let gain = (radius * radius / dot(z, z).max(n(1e-8))).max(n(1.0));
        z = add(scale(z, gain), [T::ZERO, T::ZERO, offset]);
        inverse_derivative = inverse_derivative / gain;
    }
    let radial = (z[0] * z[0] + z[1] * z[1]).sqrt();
    let height = z[2].abs() * radial / length(z).max(n(0.00001));
    n(0.7) * (radial - n(0.65) * radius).max(height - wall) * inverse_derivative
}

fn corners<T: Float>() -> [Point<T>; 4] {
    [
        [1.0, 1.0, 1.0],
        [-1.0, -1.0, 1.0],
        [-1.0, 1.0, -1.0],
        [1.0, -1.0, -1.0],
    ]
    .map(|corner| corner.map(T::literal))
}

fn nearest<T: Float>(projection: [T; 4]) -> (usize, T, T) {
    let [x, y, z, w] = projection;
    let first = x.max(y);
    let second = z.max(w);
    if first >= second {
        (usize::from(x < y), first, second.max(x.min(y)))
    } else {
        (2 + usize::from(z < w), second, first.max(z.min(w)))
    }
}

fn sierpinski<T: Float>(p: Point<T>, depth: i32) -> T {
    let n = T::literal;
    let unit = n(1.0) / n(3.0).sqrt();
    let mut point = add(
        add(
            scale([n(1.0), T::ZERO, n(-1.0)], p[0] / n(2.0).sqrt()),
            [p[1] * unit; 3],
        ),
        scale([n(1.0), n(-2.0), n(1.0)], p[2] / n(6.0).sqrt()),
    );
    let corners = corners();
    let mut size = n(1.0);
    for _ in 0..depth {
        let (index, _, _) = nearest(corners.map(|corner| dot(point, corner)));
        point = subtract(scale(point, n(2.0)), corners[index]);
        size = size * n(0.5);
    }
    let [a, b, c, d] = corners.map(|corner| dot(point, corner));
    (-a.min(b).min(c.min(d)) - n(1.0)) * unit * size
}

fn four_branch<T: Float>(mut point: Point<T>, depth: i32, thickness: T, spread: T, angle: T) -> T {
    let n = T::literal;
    let unit = n(1.0) / n(3.0).sqrt();
    let shrink = n(0.34);
    let child_radius = spread * shrink / (n(1.0) - shrink);
    let cosine = angle.cos();
    let mut twist = -angle.sin();
    let mut size = n(1.0);
    let mut distance = n(1e20);
    let corners = corners();
    for level in 0..=depth {
        let (index, axial, runner_up) = nearest(corners.map(|corner| dot(point, corner)));
        let axis = scale(corners[index], unit);
        let on_arm = scale(axis, (axial * unit).max(T::ZERO).min(spread));
        distance = distance.min(size * (length(subtract(point, on_arm)) - thickness));
        if level == depth {
            break;
        }
        let tip = subtract(point, scale(axis, spread));
        if size * (length(tip) - child_radius) >= distance {
            break;
        }
        let runner = (dot(point, point) + spread * (spread - n(2.0) * runner_up * unit))
            .max(T::ZERO)
            .sqrt();
        distance = distance.min(size * (runner - child_radius));
        let cross = std::array::from_fn(|i| {
            axis[(i + 1) % 3] * tip[(i + 2) % 3] - axis[(i + 2) % 3] * tip[(i + 1) % 3]
        });
        point = add(
            add(scale(tip, cosine), scale(cross, twist)),
            scale(axis, (n(1.0) - cosine) * dot(axis, tip)),
        )
        .map(|part| part / shrink);
        size = size * shrink;
        twist = -twist;
    }
    distance
}
