// SPDX-License-Identifier: GPL-3.0-only

use crate::legacy_preset::MAX_MUTATIONS;

pub const GRAPH_PARAMETER_WORDS: usize = 96;
pub const EXTRA_MUTATION_UNIFORMS: usize = 20;
pub const LIGHTING_UNIFORM_OFFSET: usize = 100 + MAX_MUTATIONS * EXTRA_MUTATION_UNIFORMS;
pub const PATH_UNIFORM_OFFSET: usize = LIGHTING_UNIFORM_OFFSET + 4;
pub const SURFACE_UNIFORM_OFFSET: usize = PATH_UNIFORM_OFFSET + 8;
pub const SIERPINSKI_UNIFORM_OFFSET: usize = SURFACE_UNIFORM_OFFSET + 8;
pub const ORBIT_DEPTH_UNIFORM_OFFSET: usize = SIERPINSKI_UNIFORM_OFFSET + 4;
pub const FOUR_BRANCH_UNIFORM_OFFSET: usize = ORBIT_DEPTH_UNIFORM_OFFSET + 4;
pub const FULL_PRECISION_PREVIEW_UNIFORM: usize = FOUR_BRANCH_UNIFORM_OFFSET + 5;
pub const PIXEL_SAMPLING_UNIFORM: usize = FOUR_BRANCH_UNIFORM_OFFSET + 6;
pub const NAVIGATION_SAMPLE_UNIFORM: usize = FOUR_BRANCH_UNIFORM_OFFSET + 7;
pub const NOISE_SAMPLING_UNIFORM: usize = FOUR_BRANCH_UNIFORM_OFFSET + 8;
pub const BOKEH_UNIFORM_OFFSET: usize = NOISE_SAMPLING_UNIFORM + 1;
pub const SCENE_OPTIONS_UNIFORM: usize = NOISE_SAMPLING_UNIFORM + 4;
pub const SCENE_CROP_UNIFORM: usize = SCENE_OPTIONS_UNIFORM + 4;
pub const SCENE_BACKGROUND_UNIFORM: usize = SCENE_CROP_UNIFORM + 4;
pub const SCENE_COLOR_UNIFORM: usize = SCENE_BACKGROUND_UNIFORM + 4;
pub const GRAPH_PARAMETER_OFFSET: usize = SCENE_COLOR_UNIFORM + 40;
pub const CAMERA_UNIFORM_FLOATS: usize = GRAPH_PARAMETER_OFFSET + GRAPH_PARAMETER_WORDS;

pub const DEFAULT_BACKGROUND: [f32; 3] = [0.015, 0.02, 0.04];
pub const HDRI_ENVIRONMENT: usize = 10;

pub fn basis(yaw: f32, pitch: f32, roll: f32) -> [[f32; 3]; 3] {
    let (sin_yaw, cos_yaw) = yaw.sin_cos();
    let (sin_pitch, cos_pitch) = pitch.sin_cos();
    let forward = [sin_yaw * cos_pitch, sin_pitch, -cos_yaw * cos_pitch];
    let base_right = [cos_yaw, 0.0, sin_yaw];
    let base_up = [-sin_yaw * sin_pitch, cos_pitch, cos_yaw * sin_pitch];
    let (sin_roll, cos_roll) = roll.sin_cos();
    let right = std::array::from_fn(|i| base_right[i] * cos_roll + base_up[i] * sin_roll);
    let up = std::array::from_fn(|i| base_up[i] * cos_roll - base_right[i] * sin_roll);
    [forward, right, up]
}

pub fn world_point_at_depth(uniforms: &[f32], uv: [f32; 2], depth: f32) -> [f32; 3] {
    let uv = cropped_uv(uniforms, uv);
    let (sin_yaw, cos_yaw) = uniforms[4].sin_cos();
    let (sin_pitch, cos_pitch) = uniforms[5].sin_cos();
    let (sin_roll, cos_roll) = uniforms[21].sin_cos();
    let forward = [sin_yaw * cos_pitch, sin_pitch, -cos_yaw * cos_pitch];
    let base_right = [cos_yaw, 0.0, sin_yaw];
    let base_up = [-sin_yaw * sin_pitch, cos_pitch, cos_yaw * sin_pitch];
    let focal = if uniforms[40] > 0.0 {
        uniforms[40]
    } else {
        1.8
    };
    let ortho = uniforms.get(SCENE_OPTIONS_UNIFORM).copied().unwrap_or(0.0);
    std::array::from_fn(|i| {
        let right = base_right[i] * cos_roll + base_up[i] * sin_roll;
        let up = base_up[i] * cos_roll - base_right[i] * sin_roll;
        let lateral = right * uv[0] * uniforms[3] + up * uv[1];
        uniforms[i] + depth * forward[i] + lateral * if ortho > 0.0 { ortho } else { depth / focal }
    })
}

fn cropped_uv(uniforms: &[f32], uv: [f32; 2]) -> [f32; 2] {
    let offset = SCENE_CROP_UNIFORM;
    if let Some([left, bottom, right, top]) = uniforms.get(offset..offset + 4)
        && right > left
        && top > bottom
    {
        return [
            uv[0] * (right - left) + left + right - 1.0,
            uv[1] * (top - bottom) + bottom + top - 1.0,
        ];
    }
    uv
}
