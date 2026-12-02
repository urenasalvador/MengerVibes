// SPDX-License-Identifier: GPL-3.0-only

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum PixelSampling {
    #[default]
    R2,
    Sobol,
    Stbn,
}

pub const MASK: &[u8; 32 * 16 * 16 * 4] = include_bytes!("../../assets/stbn-16x16x32.bin");

impl PixelSampling {
    pub const ALL: [Self; 3] = [Self::R2, Self::Sobol, Self::Stbn];

    pub fn label(self) -> &'static str {
        match self {
            Self::R2 => "R2 (original)",
            Self::Sobol => "Sobol",
            Self::Stbn => "STBN (blue noise)",
        }
    }

    pub fn uniform(self) -> f32 {
        self as u8 as f32
    }

    pub fn from_uniform(value: f32) -> Self {
        Self::ALL.get(value as usize).copied().unwrap_or_default()
    }

    // Match primary_offset in pixel_sampling.wgsl.
    pub fn offset(self, pixel: [u32; 2], index: u32) -> [f32; 2] {
        match self {
            Self::R2 => [0.754_877_666_f32, 0.569_840_296]
                .map(|step| (0.5 + index as f32 * step).fract() - 0.5),
            Self::Sobol => {
                let mut directions = [0x8000_0000_u32; 2];
                let mut bits = index ^ (index >> 1);
                let mut point = [0; 2];
                while bits != 0 {
                    if bits & 1 != 0 {
                        point[0] ^= directions[0];
                        point[1] ^= directions[1];
                    }
                    directions = [directions[0] >> 1, directions[1] ^ (directions[1] >> 1)];
                    bits >>= 1;
                }
                let seed = pixel[0].wrapping_add(13_763_u32.wrapping_mul(pixel[1]));
                let shifts = [6_143, 67_391].map(|offset| pixel_hash(seed.wrapping_add(offset)));
                std::array::from_fn(|axis| {
                    (((point[axis] ^ shifts[axis]) >> 8) as f32 + 0.5) / 16_777_216.0 - 0.5
                })
            }
            Self::Stbn => {
                let cycle = index >> 5;
                let x = pixel[0].wrapping_add(cycle.wrapping_mul(5)) & 15;
                let y = pixel[1].wrapping_add(cycle.wrapping_mul(9)) & 15;
                let start = (((index & 31) * 16 + y) * 16 + x) as usize * 4;
                let ranks = [
                    u16::from_le_bytes([MASK[start], MASK[start + 1]]),
                    u16::from_le_bytes([MASK[start + 2], MASK[start + 3]]),
                ];
                let within_rank = if cycle == 0 {
                    [0.5; 2]
                } else {
                    [13, 23].map(|step| ((cycle.wrapping_mul(step) & 31) as f32 + 0.5) / 32.0)
                };
                std::array::from_fn(|axis| {
                    (f32::from(ranks[axis]) + within_rank[axis]) / 8192.0 - 0.5
                })
            }
        }
    }
}

pub fn pixel_hash(seed: u32) -> u32 {
    let bits = (seed ^ (seed >> 16)).wrapping_mul(0x7feb_352d);
    let bits = (bits ^ (bits >> 15)).wrapping_mul(0x846c_a68b);
    bits ^ (bits >> 16)
}
