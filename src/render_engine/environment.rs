// SPDX-License-Identifier: GPL-3.0-only

use std::sync::{Arc, OnceLock};

#[derive(Clone)]
pub struct Environment {
    light: Arc<image::Rgb32FImage>,
    background: Option<Arc<image::Rgb32FImage>>,
    importance: Arc<OnceLock<Option<Importance>>>,
    irradiance: Arc<OnceLock<Irradiance>>,
}

impl PartialEq for Environment {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.light, &other.light)
            && match (&self.background, &other.background) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
    }
}

impl Environment {
    pub fn new(
        light: Arc<image::Rgb32FImage>,
        background: Option<Arc<image::Rgb32FImage>>,
    ) -> Self {
        Self { light, background, importance: Arc::default(), irradiance: Arc::default() }
    }

    pub fn with_background(&self, background: Option<Arc<image::Rgb32FImage>>) -> Self {
        Self { background, ..self.clone() }
    }

    pub(crate) fn importance(&self) -> Option<&Importance> {
        self.importance.get_or_init(|| {
            let (width, height) = self.light.dimensions();
            let (columns, rows) = (width.min(512), height.min(256));
            let entries = importance_table(width, height, columns, rows, self.light.as_raw())?;
            (columns > 1).then_some(Importance { columns, rows, entries })
        }).as_ref()
    }

    /// Diffuse ambient light for a surface with this normal: the cosine-weighted average of the
    /// whole environment, read from a small map that is built once. Sampling a few directions
    /// of a full-resolution HDRI instead lights up isolated pixels whose normal happens to point
    /// at a small, very bright sun.
    pub(crate) fn irradiance(&self, normal: [f64; 3], rotation: f32) -> [f32; 3] {
        self.irradiance.get_or_init(|| irradiance_map(&self.light)).sample(normal, rotation)
    }

    /// The diffuse irradiance map as `(columns, rows, texels)`, in the same equirectangular
    /// layout as the panorama, for the GPU to upload.
    pub fn irradiance_texels(&self) -> (u32, u32, &[[f32; 3]]) {
        let map = self.irradiance.get_or_init(|| irradiance_map(&self.light));
        (IRRADIANCE_COLUMNS as u32, IRRADIANCE_ROWS as u32, &map.texels)
    }

    pub fn sample(&self, direction: [f64; 3], rotation: f32, background: bool) -> [f32; 3] {
        let pixels = if background {
            self.background.as_deref().unwrap_or(&self.light)
        } else {
            &self.light
        };
        let [x, y, z] = direction;
        let longitude = (x.atan2(-z) + f64::from(rotation)) / std::f64::consts::TAU + 0.5;
        let latitude = y.clamp(-1.0, 1.0).acos() / std::f64::consts::PI;
        let (width, height) = (i64::from(pixels.width()), i64::from(pixels.height()));
        let x = longitude.rem_euclid(1.0) * width as f64 - 0.5;
        let y = latitude * height as f64 - 0.5;
        let (column, row) = (x.floor() as i64, y.floor() as i64);
        let (fx, fy) = ((x - x.floor()) as f32, (y - y.floor()) as f32);
        let texel = |x: i64, y: i64| {
            pixels.get_pixel(x.rem_euclid(width) as u32, y.clamp(0, height - 1) as u32)
        };
        let [a, b, c, d] = [
            texel(column, row),
            texel(column + 1, row),
            texel(column, row + 1),
            texel(column + 1, row + 1),
        ];
        std::array::from_fn(|i| {
            (a[i] * (1.0 - fx) + b[i] * fx) * (1.0 - fy) + (c[i] * (1.0 - fx) + d[i] * fx) * fy
        })
    }
}

/// Radiance, before the tint, of the procedural lighting environments 1 to 9 (Studio, Pearl,
/// Copper, Nebula, Gold, Steel, Clay, Jade, Aurora): a dim fill plus three soft lobes (key,
/// fill, rim). It mirrors `environment_radiance` in `path_tracer.wgsl`, so CPU and GPU light a
/// path-traced scene the same way; the tint and strength are applied by the caller.
pub fn studio_radiance(style: u32, direction: [f64; 3], rotation: f32) -> [f32; 3] {
    let (sin, cos) = rotation.sin_cos();
    let [x, y, z] = direction.map(|value| value as f32);
    let ray = [x * cos - z * sin, y, z * cos + x * sin];
    let mut key: [f32; 3] = [1.0, 0.94, 0.83];
    let mut fill: [f32; 3] = [0.47, 0.64, 1.0];
    let mut rim: [f32; 3] = [0.65, 0.82, 1.0];
    match style {
        2 => { key = [1.0, 0.98, 0.95]; fill = [0.77, 0.87, 1.0]; }
        3 => { key = [1.0, 0.5, 0.27]; fill = [0.68, 0.25, 0.13]; rim = [1.0, 0.81, 0.58]; }
        4 => { key = [0.69, 0.31, 1.0]; fill = [0.13, 0.65, 1.0]; rim = [1.0, 0.31, 0.69]; }
        5 => { key = [1.0, 0.74, 0.27]; fill = [0.75, 0.46, 0.12]; rim = [1.0, 0.94, 0.7]; }
        6 => { key = [0.82, 0.89, 1.0]; fill = [0.22, 0.37, 0.65]; }
        7 => { key = [1.0, 0.74, 0.62]; fill = [0.67, 0.42, 0.29]; rim = key; }
        8 => { key = [0.66, 1.0, 0.82]; fill = [0.19, 0.74, 0.47]; rim = [0.73, 0.97, 1.0]; }
        9 => { key = [0.72, 0.4, 1.0]; fill = [0.08, 0.81, 0.68]; rim = [0.96, 0.46, 0.74]; }
        _ => {}
    }
    let lobe = |axis: [f32; 3], power: f32| {
        (ray[0] * axis[0] + ray[1] * axis[1] + ray[2] * axis[2]).max(0.0).powf(power)
    };
    let key_lobe = lobe([-0.6, 0.8, 0.0], 9.0);
    let fill_lobe = lobe([0.8, 0.0, 0.6], 3.0);
    let rim_lobe = lobe([0.0, 0.6, -0.8], 16.0);
    std::array::from_fn(|i| {
        0.18 * fill[i] + 4.0 * key[i] * key_lobe + 0.9 * fill[i] * fill_lobe + 2.0 * rim[i] * rim_lobe
    })
}

pub(crate) struct Importance {
    columns: u32,
    rows: u32,
    entries: Vec<[f32; 4]>,
}

impl Importance {
    pub(crate) fn sample(&self, rotation: f32, seed: &mut u32) -> ([f64; 3], f32) {
        let count = self.columns * self.rows;
        let cutoff = count.wrapping_neg() % count;
        let bucket = loop {
            let bits = random_bits(seed);
            if bits >= cutoff {
                break bits % count;
            }
        };
        let [threshold, alias, _, _] = self.entries[bucket as usize];
        let index = if random(seed) < threshold { bucket } else { alias as u32 };
        let column = index % self.columns;
        let row = index / self.columns;
        let angle = ((f64::from(column) + f64::from(random(seed))) / f64::from(self.columns) - 0.5)
            * std::f64::consts::TAU - f64::from(rotation);
        let step = std::f64::consts::PI / f64::from(self.rows);
        let north = (f64::from(row) * step).cos();
        let south = (f64::from(row + 1) * step).cos();
        let y = north + (south - north) * f64::from(random(seed));
        let radius = (1.0 - y * y).max(0.0).sqrt();
        ([radius * angle.sin(), y, -radius * angle.cos()], self.entries[index as usize][2])
    }

    pub(crate) fn pdf(&self, [x, y, z]: [f64; 3], rotation: f32) -> f32 {
        let u = ((x.atan2(-z) + f64::from(rotation)) / std::f64::consts::TAU + 0.5).rem_euclid(1.0);
        let v = y.clamp(-1.0, 1.0).acos() / std::f64::consts::PI;
        let column = ((u * f64::from(self.columns)) as u32).min(self.columns - 1);
        let row = ((v * f64::from(self.rows)) as u32).min(self.rows - 1);
        self.entries[(row * self.columns + column) as usize][2]
    }
}

fn random_bits(seed: &mut u32) -> u32 {
    *seed = seed.wrapping_add(0x9e37_79b9);
    super::sampling::pixel_hash(*seed)
}

pub(crate) fn random(seed: &mut u32) -> f32 {
    (random_bits(seed) >> 8) as f32 / 16_777_216.0
}

pub fn cell_solid_angle(row: u32, columns: u32, rows: u32) -> f64 {
    let step = std::f64::consts::PI / f64::from(rows);
    let polar = f64::from(row) * step;
    (std::f64::consts::TAU / f64::from(columns)) * (polar.cos() - (polar + step).cos())
}

pub fn importance_table(width: u32, height: u32, columns: u32, rows: u32, rgb: &[f32]) -> Option<Vec<[f32; 4]>> {
    if columns == 0 || rows == 0 {
        return None;
    }
    let count = (columns * rows) as usize;
    let mut flux = vec![0.0; count];
    let mut max_luminance = 0.0f64;
    for (y, scanline) in rgb.chunks_exact(width as usize * 3).enumerate() {
        let solid_angle = cell_solid_angle(y as u32, width, height);
        let row = y as u32 * rows / height;
        for (x, color) in scanline.chunks_exact(3).enumerate() {
            let luminance = f64::from(color[0]) * 0.2126 + f64::from(color[1]) * 0.7152 + f64::from(color[2]) * 0.0722;
            max_luminance = max_luminance.max(luminance);
            let column = x as u32 * columns / width;
            flux[(row * columns + column) as usize] += luminance * solid_angle;
        }
    }
    let total: f64 = flux.iter().sum();
    let sphere = 4.0 * std::f64::consts::PI;
    if count == 1 || !total.is_finite() || total <= 0.0 || max_luminance <= 1.25 * total / sphere {
        return None;
    }
    // Leave a small uniform component for directions outside bright cells.
    let mut entries = Vec::with_capacity(count);
    let mut scaled = Vec::with_capacity(count);
    let mut small = Vec::new();
    let mut large = Vec::new();
    for (index, flux) in flux.into_iter().enumerate() {
        let solid_angle = cell_solid_angle(index as u32 / columns, columns, rows);
        let mass = 0.98 * flux / total + 0.02 * solid_angle / sphere;
        entries.push([1.0, index as f32, (mass / solid_angle) as f32, 0.0]);
        let scaled_mass = mass * count as f64;
        scaled.push(scaled_mass);
        if scaled_mass < 1.0 { &mut small } else { &mut large }.push(index);
    }
    // Vose alias table: each bucket stores its acceptance probability, alias and solid-angle PDF.
    while !small.is_empty() && !large.is_empty() {
        let lower = small.pop().unwrap();
        let upper = large.pop().unwrap();
        entries[lower][0] = scaled[lower] as f32;
        entries[lower][1] = upper as f32;
        scaled[upper] -= 1.0 - scaled[lower];
        if scaled[upper] < 1.0 { &mut small } else { &mut large }.push(upper);
    }
    Some(entries)
}

const IRRADIANCE_COLUMNS: usize = 64;
const IRRADIANCE_ROWS: usize = 32;

pub(crate) struct Irradiance {
    texels: Vec<[f32; 3]>,
}

fn equirectangular_direction(column: usize, row: usize, columns: usize, rows: usize) -> [f64; 3] {
    // Same layout as `Environment::sample` with no rotation.
    let angle = ((column as f64 + 0.5) / columns as f64 - 0.5) * std::f64::consts::TAU;
    let polar = (row as f64 + 0.5) / rows as f64 * std::f64::consts::PI;
    [polar.sin() * angle.sin(), polar.cos(), -polar.sin() * angle.cos()]
}

fn irradiance_map(light: &image::Rgb32FImage) -> Irradiance {
    let (width, height) = (light.width() as usize, light.height() as usize);
    let (columns, rows) = (width.clamp(1, 128), height.clamp(1, 64));
    let mut sum = vec![[0.0f64; 3]; columns * rows];
    let mut count = vec![0.0f64; columns * rows];
    for (x, y, pixel) in light.enumerate_pixels() {
        let cell = (y as usize * rows / height) * columns + x as usize * columns / width;
        for channel in 0..3 {
            let value = f64::from(pixel[channel]);
            if value.is_finite() {
                sum[cell][channel] += value.max(0.0);
            }
        }
        count[cell] += 1.0;
    }
    let mut sources = Vec::with_capacity(columns * rows);
    for row in 0..rows {
        let solid_angle = cell_solid_angle(row as u32, columns as u32, rows as u32);
        for column in 0..columns {
            let cell = row * columns + column;
            let radiance = sum[cell].map(|channel| channel / count[cell].max(1.0));
            sources.push((equirectangular_direction(column, row, columns, rows), solid_angle, radiance));
        }
    }
    let mut texels = Vec::with_capacity(IRRADIANCE_COLUMNS * IRRADIANCE_ROWS);
    for row in 0..IRRADIANCE_ROWS {
        for column in 0..IRRADIANCE_COLUMNS {
            let normal = equirectangular_direction(column, row, IRRADIANCE_COLUMNS, IRRADIANCE_ROWS);
            let mut total = [0.0f64; 3];
            for (direction, solid_angle, radiance) in &sources {
                let cosine = normal[0] * direction[0] + normal[1] * direction[1] + normal[2] * direction[2];
                if cosine > 0.0 {
                    for channel in 0..3 {
                        total[channel] += radiance[channel] * cosine * solid_angle;
                    }
                }
            }
            texels.push(total.map(|channel| (channel / std::f64::consts::PI) as f32));
        }
    }
    Irradiance { texels }
}

impl Irradiance {
    fn sample(&self, direction: [f64; 3], rotation: f32) -> [f32; 3] {
        let [x, y, z] = direction;
        let longitude = (x.atan2(-z) + f64::from(rotation)) / std::f64::consts::TAU + 0.5;
        let latitude = y.clamp(-1.0, 1.0).acos() / std::f64::consts::PI;
        let u = longitude.rem_euclid(1.0) * IRRADIANCE_COLUMNS as f64 - 0.5;
        let v = latitude * IRRADIANCE_ROWS as f64 - 0.5;
        let (column, row) = (u.floor() as i64, v.floor() as i64);
        let (fx, fy) = ((u - u.floor()) as f32, (v - v.floor()) as f32);
        let texel = |column: i64, row: i64| {
            self.texels[row.clamp(0, IRRADIANCE_ROWS as i64 - 1) as usize * IRRADIANCE_COLUMNS
                + column.rem_euclid(IRRADIANCE_COLUMNS as i64) as usize]
        };
        let [a, b, c, d] = [texel(column, row), texel(column + 1, row), texel(column, row + 1), texel(column + 1, row + 1)];
        std::array::from_fn(|i| {
            (a[i] * (1.0 - fx) + b[i] * fx) * (1.0 - fy) + (c[i] * (1.0 - fx) + d[i] * fx) * fy
        })
    }
}

#[cfg(test)]
#[test]
fn irradiance_of_a_uniform_sky_equals_its_radiance_and_ignores_a_small_sun() {
    let uniform = Environment::new(Arc::new(image::Rgb32FImage::from_pixel(64, 32, image::Rgb([0.5; 3]))), None);
    for normal in [[0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.577, 0.577, 0.577]] {
        let value = uniform.irradiance(normal, 0.3);
        assert!(value.iter().all(|channel| (channel - 0.5).abs() < 0.03), "{normal:?}: {value:?}");
    }
    // One texel carrying 1e4 must not make any normal 100 times brighter than the sky.
    let sun = Environment::new(Arc::new(image::Rgb32FImage::from_fn(256, 128, |x, y| {
        image::Rgb(if (x, y) == (40, 30) { [1.0e4; 3] } else { [0.5; 3] })
    })), None);
    for normal in [[0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [-0.7, 0.3, 0.6]] {
        let value = sun.irradiance(normal, 0.0);
        assert!(value.iter().all(|channel| channel.is_finite() && *channel < 50.0), "{normal:?}: {value:?}");
    }
}

#[cfg(test)]
#[test]
fn importance_sampling_and_pdf_agree_after_rotation() {
    let image = image::Rgb32FImage::from_fn(8, 4, |x, y| {
        image::Rgb(if (x, y) == (1, 2) { [100.0; 3] } else { [0.01; 3] })
    });
    let environment = Environment::new(Arc::new(image), None);
    let importance = environment.importance().unwrap();
    let mut seed = 17;
    let mut bright_samples = 0;
    for _ in 0..256 {
        let (ray, pdf) = importance.sample(0.9, &mut seed);
        assert_eq!(pdf, importance.pdf(ray, 0.9));
        bright_samples += usize::from(pdf > 1.0);
    }
    assert!(bright_samples > 230);
}

#[cfg(test)]
#[test]
fn studio_environments_peak_at_the_key_light_and_differ_from_each_other() {
    // At the key axis the key lobe is 1 and the other two are almost zero.
    let key_axis = [-0.6, 0.8, 0.0];
    let peak = studio_radiance(1, key_axis, 0.0);
    for (value, expected) in peak.iter().zip([4.0846, 3.8752, 3.5]) {
        assert!((value - expected).abs() < 0.005, "{peak:?}");
    }
    // Turning the environment by an angle moves the peak by that angle, as in the shader.
    let turned = studio_radiance(1, [key_axis[0] * 0.5_f64.cos() - key_axis[2] * 0.5_f64.sin(), 0.8,
        key_axis[2] * 0.5_f64.cos() + key_axis[0] * 0.5_f64.sin()], -0.5);
    assert!(turned.iter().zip(peak).all(|(a, b)| (a - b).abs() < 0.01), "{turned:?} {peak:?}");
    // Styles 1 to 9 give nine different colours, all finite and not negative.
    let direction = [0.3, 0.7, 0.2];
    let colours: Vec<[f32; 3]> = (1..=9).map(|style| studio_radiance(style, direction, 0.4)).collect();
    for (index, colour) in colours.iter().enumerate() {
        assert!(colour.iter().all(|channel| channel.is_finite() && *channel >= 0.0), "{colour:?}");
        for other in &colours[..index] {
            assert_ne!(colour, other);
        }
    }
}
