// SPDX-License-Identifier: GPL-3.0-only

use std::path::PathBuf;

pub const MAX_MUTATIONS: usize = 8;
pub const MUTATION_PRESET_FIELDS: usize = 28;
pub const BASE_PRESET_FIELDS: usize = 103;
pub const CASCADE_PRESET_FIELDS: usize =
    BASE_PRESET_FIELDS + 1 + (MAX_MUTATIONS - 1) * MUTATION_PRESET_FIELDS;
pub const PRESET_LIGHT_FLAGS: usize = CASCADE_PRESET_FIELDS + 2;
pub const PRESET_ENVIRONMENT_FIELDS: usize = PRESET_LIGHT_FLAGS + 2;
pub const PRESET_PATH_FIELDS: usize = PRESET_ENVIRONMENT_FIELDS + 4;
pub const PRESET_MOVING_SAMPLES: usize = PRESET_PATH_FIELDS + 6;
pub const PRESET_MOVING_BOUNCES: usize = PRESET_MOVING_SAMPLES + 1;
pub const PRESET_SURFACE_FIELDS: usize = PRESET_MOVING_BOUNCES + 1;
pub const PRESET_PRINCIPLED_FIELDS: usize = PRESET_SURFACE_FIELDS + 5;
pub const PRESET_MATCAP_FIELDS: usize = PRESET_PRINCIPLED_FIELDS + 16;
pub const PRESET_SIERPINSKI_FIELDS: usize = PRESET_MATCAP_FIELDS + 12;
pub const PRESET_ORBIT_DEPTH_FIELDS: usize = PRESET_SIERPINSKI_FIELDS + 1 + MAX_MUTATIONS;
pub const PRESET_FOUR_BRANCH_FIELDS: usize = PRESET_ORBIT_DEPTH_FIELDS + 4 * (1 + MAX_MUTATIONS);
pub const PRESET_BOKEH_FIELDS: usize = PRESET_FOUR_BRANCH_FIELDS + 4 * (1 + MAX_MUTATIONS);
pub const PRESET_VALUE_COUNT: usize = PRESET_BOKEH_FIELDS + 2;
pub const MATCAP_MATERIAL: u32 = 11;
pub const LEGACY_MATERIAL_COUNT: usize = 11;

pub fn parse(text: &str) -> Result<(Vec<f32>, Option<PathBuf>), String> {
    let mut lines = text.lines();
    let hdri = lines
        .clone()
        .next()
        .and_then(|line| line.strip_prefix("HDRI="))
        .map(PathBuf::from);
    if hdri.is_some() {
        lines.next();
    }
    let mut values = lines
        .map(str::parse)
        .collect::<Result<Vec<f32>, _>>()
        .map_err(|_| "Invalid preset values".to_owned())?;
    // One historical writer duplicated the sample count before lighting.
    if values.len() == 36 && values[21] == values[35] {
        values.remove(21);
    }
    validate_values(&values)?;
    Ok((values, hdri))
}

pub fn validate_values(v: &[f32]) -> Result<(), String> {
    let material = v.get(11).copied().unwrap_or(-1.0);
    let valid_material = (0.0..LEGACY_MATERIAL_COUNT as f32).contains(&material)
        || (v.len() >= PRESET_SIERPINSKI_FIELDS && material == MATCAP_MATERIAL as f32);
    let valid_length = matches!(
        v.len(),
        17..=21 | 33..=35 | 43 | 45..=48 | 52 | 55 | 58 | 60 | 63 | 74 | 79 | 95
    ) || [
        BASE_PRESET_FIELDS,
        CASCADE_PRESET_FIELDS,
        PRESET_LIGHT_FLAGS,
        PRESET_ENVIRONMENT_FIELDS,
        PRESET_PATH_FIELDS,
        PRESET_MOVING_SAMPLES,
        PRESET_MOVING_BOUNCES,
        PRESET_SURFACE_FIELDS,
        PRESET_PRINCIPLED_FIELDS,
        PRESET_MATCAP_FIELDS,
        PRESET_SIERPINSKI_FIELDS,
        PRESET_ORBIT_DEPTH_FIELDS,
        PRESET_FOUR_BRANCH_FIELDS,
        PRESET_BOKEH_FIELDS,
        PRESET_VALUE_COUNT,
    ]
    .contains(&v.len());
    if !valid_length
        || !valid_material
        || material.fract() != 0.0
        || v.iter().any(|x| !x.is_finite())
    {
        return Err("Invalid preset".into());
    }
    Ok(())
}
