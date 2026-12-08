// SPDX-License-Identifier: GPL-3.0-only

//! Measurements of the CPU marcher (coarse start, step budget, primary rays). They only
//! observe the renderer; nothing here is used by the render itself.

use super::*;

/// One row of the coarse-start measurement; see `profile_coarse_start`.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct CoarseStartRow {
    pub divisor: u32,
    pub safety: f64,
    /// Mean field calls per fine ray with the normal marcher.
    pub baseline_calls: f64,
    /// Mean field calls per fine ray when it starts from the coarse depth.
    pub fine_calls: f64,
    /// Field calls of the coarse pass, per fine pixel.
    pub coarse_calls: f64,
    /// Fraction of fine rays whose hit depth differs by more than twice the tolerance.
    pub changed: f64,
    /// Fraction of fine rays that hit with the normal marcher and miss when started late.
    pub lost: f64,
}

#[allow(clippy::too_many_arguments)]
fn march_from(
    scene: &Scene,
    sampler: &mut DistanceSampler<'_>,
    quality: f64,
    origin: [f64; 3],
    ray: [f64; 3],
    start: f64,
) -> Result<(Option<f64>, usize), String> {
    let calls = std::cell::Cell::new(0_usize);
    let signed_field = sampler.is_signed();
    let mut sample = |point: [f64; 3]| -> Result<f64, String> {
        calls.set(calls.get() + 1);
        scene.sample_distance(sampler, point)
    };
    let first = if start == 0.0 || signed_field { Some(sample(origin)?) } else { None };
    let side = if signed_field && first.is_some_and(|value| value < 0.0) { -1.0 } else { 1.0 };
    let tolerance = |travel: f64| 0.00008 * travel.max(1.0) * distance_factor(travel) / quality;
    let mut travel = start;
    let mut closest = (f64::INFINITY, start);
    for step in 0..256 {
        let distance = side
            * match first {
                Some(value) if step == 0 && start == 0.0 => value,
                _ => sample(along(origin, ray, travel))?,
            };
        if distance < closest.0 {
            closest = (distance, travel);
        }
        if distance < tolerance(travel) {
            return Ok((Some(travel), calls.get()));
        }
        travel += distance * 0.8;
        if travel > MAX_DISTANCE {
            return Ok((None, calls.get()));
        }
    }
    let (distance, travel) = closest;
    Ok(((distance < 2.0 * tolerance(travel)).then_some(travel), calls.get()))
}

/// Measure how many field calls a moving-frame marcher would save if every ray started from
/// a depth found by a coarse pass (`divisor` times fewer rays per side, minimum depth over the
/// 3 x 3 neighbouring coarse rays, scaled by `safety`), and how often that changes the result.
/// The normal marcher is also run through `march_from` with no start to prove the copy agrees.
#[doc(hidden)]
pub fn profile_coarse_start(
    project: &Project,
    request: &Request,
    divisors: &[u32],
    safeties: &[f64],
) -> Result<(Vec<CoarseStartRow>, usize), String> {
    let field = prepare(
        project,
        project.render_tree().ok_or("Choose a render tree.")?,
        &request.uniforms,
        true,
    )?;
    let mut sampler = field.sampler();
    let scene = Scene::new(request);
    let quality = f64::from(request.uniforms[18].clamp(0.5, 8.0));
    let tolerance = |travel: f64| 0.00008 * travel.max(1.0) * distance_factor(travel) / quality;
    let (width, height) = (request.width, request.height);
    let ray_at = |x: f32, y: f32| {
        let uv = [2.0 * x / width as f32 - 1.0, 1.0 - 2.0 * y / height as f32];
        scene.camera_ray(uv, scene.lens_offset([x as u32, y as u32], 0))
    };
    // Fine rays on a regular grid, with the normal marcher as the baseline.
    let mut fine = Vec::new();
    for y in (4..height).step_by(8) {
        for x in (4..width).step_by(8) {
            let (origin, ray) = ray_at(x as f32 + 0.5, y as f32 + 0.5);
            let mut calls = 0;
            let signed = sampler.is_signed();
            let hit = scene.trace(
                signed,
                |point| {
                    calls += 1;
                    scene.sample_distance(&mut sampler, point)
                },
                origin,
                ray,
            )?;
            let (copy_hit, copy_calls) = march_from(&scene, &mut sampler, quality, origin, ray, 0.0)?;
            fine.push((x, y, origin, ray, hit, calls, copy_hit == hit && copy_calls == calls));
        }
    }
    if fine.is_empty() {
        return Err("No rays to profile".into());
    }
    let disagreements = fine.iter().filter(|entry| !entry.6).count();
    let baseline = fine.iter().map(|entry| entry.5 as f64).sum::<f64>() / fine.len() as f64;
    let mut rows = Vec::new();
    for &divisor in divisors {
        let (columns, rows_count) = (width.div_ceil(divisor) as usize, height.div_ceil(divisor) as usize);
        let mut depths = vec![None; columns * rows_count];
        let mut coarse_total = 0_usize;
        for cy in 0..rows_count {
            for cx in 0..columns {
                let x = ((cx as f32 + 0.5) * divisor as f32).min(width as f32 - 0.5);
                let y = ((cy as f32 + 0.5) * divisor as f32).min(height as f32 - 0.5);
                let (origin, ray) = ray_at(x, y);
                let (hit, calls) = march_from(&scene, &mut sampler, quality, origin, ray, 0.0)?;
                depths[cy * columns + cx] = hit;
                coarse_total += calls;
            }
        }
        for &safety in safeties {
            let (mut calls_total, mut changed, mut lost) = (0_usize, 0_usize, 0_usize);
            for &(x, y, origin, ray, hit, _, _) in &fine {
                let (cx, cy) = ((x / divisor) as i64, (y / divisor) as i64);
                let mut nearest = f64::INFINITY;
                let mut known = true;
                for dy in -1..=1_i64 {
                    for dx in -1..=1_i64 {
                        let (nx, ny) = ((cx + dx).clamp(0, columns as i64 - 1), (cy + dy).clamp(0, rows_count as i64 - 1));
                        match depths[ny as usize * columns + nx as usize] {
                            Some(depth) => nearest = nearest.min(depth),
                            None => known = false,
                        }
                    }
                }
                // A neighbourhood that contains a miss gives no safe start.
                let start = if known { safety * nearest } else { 0.0 };
                let (started, calls) = march_from(&scene, &mut sampler, quality, origin, ray, start)?;
                calls_total += calls;
                match (hit, started) {
                    (Some(a), Some(b)) if (a - b).abs() > 2.0 * tolerance(a) => changed += 1,
                    (Some(_), None) => {
                        changed += 1;
                        lost += 1;
                    }
                    (None, Some(_)) => changed += 1,
                    _ => {}
                }
            }
            rows.push(CoarseStartRow {
                divisor,
                safety,
                baseline_calls: baseline,
                fine_calls: calls_total as f64 / fine.len() as f64,
                coarse_calls: coarse_total as f64 / (width as f64 * height as f64),
                changed: changed as f64 / fine.len() as f64,
                lost: lost as f64 / fine.len() as f64,
            });
        }
    }
    Ok((rows, disagreements))
}

/// One row of the step-budget measurement; see `profile_march_budget`.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct BudgetRow {
    pub steps: usize,
    pub factor: f64,
    /// Mean field calls per ray.
    pub calls: f64,
    /// Shares of rays that end by hitting, by exhausting the budget and being accepted anyway,
    /// by exhausting it and being rejected, and by escaping.
    pub hit: f64,
    pub budget_accepted: f64,
    pub budget_rejected: f64,
    pub escaped: f64,
    /// Against the reference march: share whose hit depth moves by more than one pixel
    /// footprint, share that hit before and miss now, and share that miss before and hit now.
    pub moved: f64,
    pub lost: f64,
    pub gained: f64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RayEnd {
    Hit,
    BudgetAccepted,
    BudgetRejected,
    Escaped,
}

/// The moving-frame marcher of `Scene::trace` with the step budget and the fraction of the
/// distance estimate it advances as parameters.
fn march_budget(
    scene: &Scene,
    sampler: &mut DistanceSampler<'_>,
    quality: f64,
    origin: [f64; 3],
    ray: [f64; 3],
    steps: usize,
    factor: f64,
) -> Result<(Option<f64>, usize, RayEnd), String> {
    let first = scene.sample_distance(sampler, origin)?;
    let signed = sampler.is_signed() && first < 0.0;
    let side = if signed { -1.0 } else { 1.0 };
    let tolerance = |travel: f64| {
        let base = 0.00008 * travel.max(1.0) * distance_factor(travel) / quality;
        if scene.navigation { base.max(0.5 * scene.footprint(travel)) } else { base }
    };
    let mut calls = 1;
    let mut travel = 0.0;
    let mut closest = (f64::INFINITY, 0.0);
    for step in 0..steps {
        let distance = side
            * if step == 0 {
                first
            } else {
                calls += 1;
                scene.sample_distance(sampler, along(origin, ray, travel))?
            };
        if distance < closest.0 {
            closest = (distance, travel);
        }
        if distance < tolerance(travel) {
            return Ok((Some(travel), calls, RayEnd::Hit));
        }
        travel += distance * factor;
        if travel > MAX_DISTANCE {
            return Ok((None, calls, RayEnd::Escaped));
        }
    }
    let (distance, travel) = closest;
    if distance < 2.0 * tolerance(travel) {
        Ok((Some(travel), calls, RayEnd::BudgetAccepted))
    } else {
        Ok((None, calls, RayEnd::BudgetRejected))
    }
}

/// Measure how the step budget and the relaxation factor change the cost and the result of
/// a navigation frame. `request` has the size of the navigation frame (every pixel is
/// traced) and the march uses the navigation footprint tolerance like `paint` does. The
/// reference is 256 steps at factor 0.8, as `Scene::trace` uses for moving frames; the copy
/// is first checked against `Scene::trace` ray by ray.
#[doc(hidden)]
pub fn profile_march_budget(
    project: &Project,
    request: &Request,
    budgets: &[usize],
    factors: &[f64],
) -> Result<(Vec<BudgetRow>, usize), String> {
    let mut request = request.clone();
    request.uniforms[23] = 0.0;
    request.uniforms[PREVIEW_WIDTH_UNIFORM] = request.width as f32;
    let field = prepare(
        project,
        project.render_tree().ok_or("Choose a render tree.")?,
        &request.uniforms,
        false,
    )?;
    let mut sampler = field.sampler();
    let mut scene = Scene::new(&request);
    scene.navigation = true;
    let (width, height) = (request.width, request.height);
    let uv = |u: f32| [u, 0.0];
    let (origin_a, ray_a) = scene.camera_ray(uv(0.0), [0.0; 2]);
    let (origin_b, ray_b) = scene.camera_ray(uv(2.0 / width as f32), [0.0; 2]);
    let gap = |a: [f64; 3], b: [f64; 3]| (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f64>().sqrt();
    scene.pixel_footprint = [gap(ray_a, ray_b), gap(origin_a, origin_b)];
    let quality = f64::from(request.uniforms[18].clamp(0.5, 8.0));
    let mut rays = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let uv = [
                2.0 * (x as f32 + 0.5) / width as f32 - 1.0,
                1.0 - 2.0 * (y as f32 + 0.5) / height as f32,
            ];
            rays.push(scene.camera_ray(uv, scene.lens_offset([x, y], 0)));
        }
    }
    if rays.is_empty() {
        return Err("No rays to profile".into());
    }
    let mut reference = Vec::with_capacity(rays.len());
    let mut disagreements = 0;
    for &(origin, ray) in &rays {
        let signed = sampler.is_signed();
        let mut calls = 0;
        let hit = scene.trace(
            signed,
            |point| {
                calls += 1;
                scene.sample_distance(&mut sampler, point)
            },
            origin,
            ray,
        )?;
        let (copy_hit, copy_calls, _) = march_budget(&scene, &mut sampler, quality, origin, ray, 256, 0.8)?;
        disagreements += usize::from(copy_hit != hit || copy_calls != calls);
        reference.push(hit);
    }
    let mut rows = Vec::new();
    for &steps in budgets {
        for &factor in factors {
            let (mut calls_total, mut moved, mut lost, mut gained) = (0_usize, 0_usize, 0_usize, 0_usize);
            let mut ends = [0_usize; 4];
            for (&(origin, ray), &before) in rays.iter().zip(&reference) {
                let (after, calls, end) = march_budget(&scene, &mut sampler, quality, origin, ray, steps, factor)?;
                calls_total += calls;
                ends[end as usize] += 1;
                match (before, after) {
                    (Some(a), Some(b)) if (a - b).abs() > scene.footprint(a) => moved += 1,
                    (Some(_), None) => lost += 1,
                    (None, Some(_)) => gained += 1,
                    _ => {}
                }
            }
            let share = |count: usize| count as f64 / rays.len() as f64;
            rows.push(BudgetRow {
                steps,
                factor,
                calls: calls_total as f64 / rays.len() as f64,
                hit: share(ends[RayEnd::Hit as usize]),
                budget_accepted: share(ends[RayEnd::BudgetAccepted as usize]),
                budget_rejected: share(ends[RayEnd::BudgetRejected as usize]),
                escaped: share(ends[RayEnd::Escaped as usize]),
                moved: share(moved),
                lost: share(lost),
                gained: share(gained),
            });
        }
    }
    Ok((rows, disagreements))
}

/// Profile a regular grid of primary rays using the same marcher as the renderer.
#[doc(hidden)]
pub fn profile_primary_rays(
    project: &Project,
    request: &Request,
    compare: impl FnOnce(&[[f64; 3]], &mut DistanceSampler<'_>),
) -> Result<(), String> {
    let field = prepare(
        project,
        project.render_tree().ok_or("Choose a render tree.")?,
        &request.uniforms,
        true,
    )?;
    let mut sampler = field.sampler();
    let scene = Scene::new(request);
    let mut points = Vec::new();
    let mut counts = Vec::new();
    let mut hits = 0;
    let start = Instant::now();
    for y in (4..request.height).step_by(8) {
        for x in (4..request.width).step_by(8) {
            let pixel = [x, y];
            let uv = [
                2.0 * (x as f32 + 0.5) / request.width as f32 - 1.0,
                1.0 - 2.0 * (y as f32 + 0.5) / request.height as f32,
            ];
            let (origin, ray) = scene.camera_ray(uv, scene.lens_offset(pixel, 0));
            let previous = points.len();
            let hit = scene.trace(
                sampler.is_signed(),
                |point| {
                    points.push(point);
                    scene.sample_distance(&mut sampler, point)
                },
                origin,
                ray,
            )?;
            hits += usize::from(hit.is_some());
            counts.push(points.len() - previous);
        }
    }
    let trace = start.elapsed();
    let start = Instant::now();
    for &point in &points {
        std::hint::black_box(
            sampler
                .sample(std::hint::black_box(point))
                .map_err(|error| error.to_string())?,
        );
    }
    let evaluation = start.elapsed();
    counts.sort_unstable();
    let rays = counts.len();
    if rays == 0 {
        return Err("No rays to profile".into());
    }
    println!(
        "{rays} primary rays, {hits} hits, {} field calls: mean {:.2}, median {}, p95 {}, max {}",
        points.len(),
        points.len() as f64 / rays as f64,
        counts[rays / 2],
        counts[rays * 95 / 100],
        counts[rays - 1]
    );
    println!(
        "Primary trace incl. logging: {:.3} ms, field replay: {:.3} ms, {:.0} ns/call",
        trace.as_secs_f64() * 1e3,
        evaluation.as_secs_f64() * 1e3,
        evaluation.as_secs_f64() * 1e9 / points.len() as f64
    );
    compare(&points, &mut sampler);
    Ok(())
}
