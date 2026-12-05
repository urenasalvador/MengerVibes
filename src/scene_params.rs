// SPDX-License-Identifier: GPL-3.0-only

use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Fractal {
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
    pub(crate) const ALL: [Self; 8] = [Self::Mandelbulb, Self::Mandelbox, Self::Menger, Self::Kifs, Self::AmazingSurface, Self::PseudoKleinian, Self::Sierpinski, Self::FourBranch];

    pub(crate) fn name(self) -> &'static str {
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

    pub(crate) fn value(self) -> f32 { self as u8 as f32 }

    pub(crate) fn from_value(value: f32) -> Option<Self> {
        Self::ALL.into_iter().find(|formula| formula.value() == value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FourBranchParameters {
    pub(crate) depth: u32,
    pub(crate) thickness: f32,
    pub(crate) spread: f32,
    pub(crate) twist: f32,
}

impl Default for FourBranchParameters {
    fn default() -> Self {
        Self { depth: 5, thickness: 0.16, spread: 1.05, twist: 32.0 }
    }
}

impl FourBranchParameters {
    pub(crate) const MAX_DEPTH: u32 = MAX_FORMULA_DEPTH;
    pub(crate) const THICKNESS: std::ops::RangeInclusive<f32> = 0.055..=0.24;
    pub(crate) const SPREAD: std::ops::RangeInclusive<f32> = 0.72..=1.35;
    pub(crate) const TWIST: std::ops::RangeInclusive<f32> = -90.0..=90.0;

    pub(crate) fn values(self) -> [f32; 4] { [self.depth as f32, self.thickness, self.spread, self.twist] }

    pub(crate) fn uniforms(self) -> [f32; 5] {
        let (sine, cosine) = self.twist.to_radians().sin_cos();
        [self.depth as f32, self.thickness, self.spread, cosine, sine]
    }

    pub(crate) fn from_preset(values: Option<&[f32]>) -> Self {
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
pub(crate) struct SierpinskiParameters {
    pub(crate) depth: u32,
}

impl Default for SierpinskiParameters {
    fn default() -> Self { Self { depth: 5 } }
}

impl SierpinskiParameters {
    pub(crate) const MAX_DEPTH: u32 = MAX_FORMULA_DEPTH;

    pub(crate) fn from_preset(depth: Option<&f32>) -> Self {
        Self { depth: depth.map_or(Self::default().depth, |depth| (*depth as u32).min(Self::MAX_DEPTH)) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OrbitDepths(pub(crate) [u32; 4]);

impl Default for OrbitDepths {
    fn default() -> Self { Self([Self::DEFAULT; 4]) }
}

impl OrbitDepths {
    pub(crate) const DEFAULT: u32 = 11;
    pub(crate) const RANGE: std::ops::RangeInclusive<u32> = 2..=MAX_FORMULA_DEPTH;

    pub(crate) fn index(formula: Fractal) -> Option<usize> {
        match formula {
            Fractal::Mandelbulb => Some(0),
            Fractal::Mandelbox => Some(1),
            Fractal::AmazingSurface => Some(2),
            Fractal::PseudoKleinian => Some(3),
            _ => None,
        }
    }

    pub(crate) fn values(self) -> [f32; 4] { self.0.map(|depth| depth as f32) }

    pub(crate) fn offsets(self) -> [f32; 4] { self.values().map(|depth| depth - Self::DEFAULT as f32) }

    pub(crate) fn from_preset(values: Option<&[f32]>) -> Self {
        let Some([bulb, mandelbox, surface, kleinian]) = values else { return Self::default(); };
        Self([*bulb, *mandelbox, *surface, *kleinian].map(|depth|
            (depth as u32).clamp(*Self::RANGE.start(), *Self::RANGE.end())))
    }
}

#[derive(Debug, PartialEq)]
pub(crate) struct FoldParameters {
    pub(crate) kifs: [f32; 4],
    pub(crate) amazing_surface: [f32; 4],
    pub(crate) pseudo_kleinian: [f32; 4],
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
    pub(crate) const LEGACY_SURFACE_DEFAULTS: [f32; 4] = [-1.8, 1.0, 0.5, 0.0];
    pub(crate) const LEGACY_KLEINIAN_DEFAULTS: [f32; 4] = [0.80, 1.0, 0.12, 0.08];
    pub(crate) const KIFS_RANGES: [std::ops::RangeInclusive<f32>; 4] = [2.0..=MAX_FORMULA_DEPTH as f32, 2.0..=3.5, -180.0..=180.0, 0.3..=1.5];
    pub(crate) const SURFACE_RANGES: [std::ops::RangeInclusive<f32>; 4] = [-3.0..=-1.2, 0.25..=2.0, 0.2..=0.95, -0.2..=0.2];
    pub(crate) const KLEINIAN_RANGES: [std::ops::RangeInclusive<f32>; 4] = [0.2..=1.5, 0.35..=2.0, 0.02..=0.4, -0.5..=0.5];

    pub(crate) fn values(&self) -> [f32; 12] {
        let [depth, scale, rotation, radius] = self.kifs;
        let [surface_scale, fold, inner, variation] = self.amazing_surface;
        let [limit, inversion, thickness, offset] = self.pseudo_kleinian;
        [depth, scale, rotation, radius, surface_scale, fold, inner, variation, limit, inversion, thickness, offset]
    }

    pub(crate) fn uniforms(&self) -> [f32; 12] {
        let mut values = self.values();
        values[2] = values[2].to_radians();
        values[6] *= values[6];
        values
    }

    pub(crate) fn from_preset(values: &[f32], kleinian: &[f32]) -> Self {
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
pub(crate) struct MengerParameters {
    pub(crate) depth: u32,
    pub(crate) tunnel_width: f32,
    pub(crate) rotation: [f32; 3],
}

impl Default for MengerParameters {
    fn default() -> Self {
        Self { depth: 5, tunnel_width: 1.0, rotation: [0.0; 3] }
    }
}

impl MengerParameters {
    pub(crate) const DEPTH: std::ops::RangeInclusive<u32> = 1..=mengervibes::math_graph::MAX_MENGER_DEPTH;
    pub(crate) const TUNNEL_WIDTH: std::ops::RangeInclusive<f32> = 0.6..=1.4;
    pub(crate) const ROTATION: std::ops::RangeInclusive<f32> = -360.0..=360.0;

    pub(crate) fn values(&self) -> [f32; 5] {
        let [x, y, z] = self.rotation;
        // Keep Z in the original preset slot.
        [self.depth as f32, self.tunnel_width, z, x, y]
    }

    pub(crate) fn uniforms(&self) -> [f32; 16] {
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

    pub(crate) fn from_preset(values: &[f32]) -> Self {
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
pub(crate) struct MandelboxParameters {
    pub(crate) scale: f32,
    pub(crate) fold_limit: f32,
    pub(crate) inner_radius: f32,
    pub(crate) outer_radius: f32,
}

impl Default for MandelboxParameters {
    fn default() -> Self {
        Self { scale: -1.8, fold_limit: 1.0, inner_radius: 0.5, outer_radius: 1.0 }
    }
}

impl MandelboxParameters {
    pub(crate) const LEGACY_SCALE: f32 = -1.5;
    pub(crate) const SCALE: std::ops::RangeInclusive<f32> = -2.5..=-1.15;
    pub(crate) const FOLD_LIMIT: std::ops::RangeInclusive<f32> = 0.25..=2.0;
    pub(crate) const MIN_INNER_RADIUS: f32 = 0.2;
    pub(crate) const MIN_OUTER_RADIUS: f32 = 0.5;
    pub(crate) const MAX_OUTER_RADIUS: f32 = 1.5;

    pub(crate) fn values(&self) -> [f32; 4] {
        [self.scale, self.fold_limit, self.inner_radius, self.outer_radius]
    }

    pub(crate) fn uniforms(&self) -> [f32; 4] {
        let outer_squared = self.outer_radius * self.outer_radius;
        let inner_squared = self.inner_radius * self.inner_radius;
        [self.scale, self.fold_limit, outer_squared, outer_squared / inner_squared]
    }

    pub(crate) fn from_preset(values: &[f32]) -> Self {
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
pub(crate) struct MandelbulbParameters {
    pub(crate) polar_offset: f32,
    pub(crate) azimuth_twist: f32,
    pub(crate) seed_offset: f32,
}

impl MandelbulbParameters {
    pub(crate) const POLAR_OFFSET: std::ops::RangeInclusive<f32> = -1.5..=1.5;
    pub(crate) const AZIMUTH_TWIST: std::ops::RangeInclusive<f32> = -4.0..=4.0;
    pub(crate) const SEED_OFFSET: std::ops::RangeInclusive<f32> = -1.0..=1.0;

    pub(crate) fn values(&self) -> [f32; 3] {
        [self.polar_offset, self.azimuth_twist, self.seed_offset]
    }

    pub(crate) fn from_preset(values: &[f32]) -> Self {
        let [polar, twist, seed] = values else { return Self::default(); };
        Self {
            polar_offset: polar.clamp(*Self::POLAR_OFFSET.start(), *Self::POLAR_OFFSET.end()),
            azimuth_twist: twist.clamp(*Self::AZIMUTH_TWIST.start(), *Self::AZIMUTH_TWIST.end()),
            seed_offset: seed.clamp(*Self::SEED_OFFSET.start(), *Self::SEED_OFFSET.end()),
        }
    }
}

#[derive(Debug, PartialEq)]
pub(crate) struct MutationStage {
    pub(crate) formula: Option<Fractal>,
    pub(crate) weight: f32,
    pub(crate) box_parameters: MandelboxParameters,
    pub(crate) bulb_parameters: MandelbulbParameters,
    pub(crate) bulb_power: f32,
    pub(crate) menger_parameters: MengerParameters,
    pub(crate) fold_parameters: FoldParameters,
    pub(crate) sierpinski: SierpinskiParameters,
    pub(crate) four_branch: FourBranchParameters,
    pub(crate) orbit_depths: OrbitDepths,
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
    pub(crate) fn selected(&self, base: Fractal) -> Option<Fractal> {
        self.formula.filter(|formula| *formula != base)
    }

    pub(crate) fn values(&self) -> [f32; 16] {
        // The third slot held the legacy repeat count.
        let [scale, fold, inner, outer] = self.box_parameters.values();
        let [polar, twist, seed] = self.bulb_parameters.values();
        let [depth, width, z, x, y] = self.menger_parameters.values();
        [self.formula.map_or(-1.0, Fractal::value), self.weight, 1.0,
         scale, fold, inner, outer, polar, twist, seed, self.bulb_power, depth, width, z, x, y]
    }

    pub(crate) fn field_uniforms(&self, formula: Fractal, coefficient: f32) -> [f32; EXTRA_MUTATION_UNIFORMS] {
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

    pub(crate) fn stacked_preset_values(&self) -> [f32; MUTATION_PRESET_FIELDS] {
        let mut values = [0.0; MUTATION_PRESET_FIELDS];
        values[..16].copy_from_slice(&self.values());
        values[16..].copy_from_slice(&self.fold_parameters.values());
        values
    }

    pub(crate) fn from_preset(values: &[f32]) -> Self {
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
