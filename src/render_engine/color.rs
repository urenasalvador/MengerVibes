// SPDX-License-Identifier: GPL-3.0-only

pub fn luma(rgb: [f32; 3]) -> f32 {
    rgb[0] * 0.2126 + rgb[1] * 0.7152 + rgb[2] * 0.0722
}

fn encoded(value: f32) -> f32 {
    let value = value.clamp(0.0, 1.0);
    if value <= 0.0031308 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

pub fn encode(rgb: [f32; 3], contrast: f32, packet: &[f32]) -> [u8; 3] {
    let code = packet[super::camera::SCENE_OPTIONS_UNIFORM + 2]
        .round()
        .max(0.0) as u32;
    let params = &packet[super::camera::SCENE_COLOR_UNIFORM..super::camera::GRAPH_PARAMETER_OFFSET];
    let bend = |x: f32, channel: usize| {
        let p = x.clamp(0.0, 1.0) * 8.0;
        let i = (p.floor() as usize).min(7);
        let start = params[4 + 4 * i + channel];
        let end = params[8 + 4 * i + channel];
        x + start + (end - start) * (p - i as f32)
    };
    let mut rgb = std::array::from_fn(|i| bend(bend(rgb[i] * (params[i] + 1.0), 0), i + 1));
    if code == 1 {
        rgb = rgb.map(|channel| channel.max(0.0) / (1.0 + channel.max(0.0)));
    } else if code == 2 {
        let y = luma(rgb);
        rgb = if y < 0.000001 {
            [0.0, 0.0, 0.0]
        } else if y < 0.0005 {
            [0.0, 0.0, 1.0]
        } else if y < 0.005 {
            [0.0, 0.25, 1.0]
        } else if y < 0.05 {
            [0.0, 1.0, 1.0]
        } else if y < 0.16 {
            [0.0, 1.0, 0.35]
        } else if y < 0.22 {
            [0.18; 3]
        } else if y < 0.35 {
            [0.35, 1.0, 0.0]
        } else if y < 0.55 {
            [1.0, 1.0, 0.0]
        } else if y < 0.8 {
            [1.0, 0.35, 0.0]
        } else if y < 0.97 {
            [1.0, 0.0, 0.0]
        } else {
            [1.0; 3]
        };
    }
    let contrast_gain = if contrast > 0.0 && contrast != 1.0 {
        let y = luma(rgb).max(0.00001);
        let t = ((y - 0.35) / 0.65).clamp(0.0, 1.0);
        let blend = t * t * (3.0 - 2.0 * t);
        ((y / 0.18).clamp(0.0001, 3.0) * (1.0 - blend) + blend).powf(contrast - 1.0)
    } else {
        1.0
    };
    let gamma = 1.0 + params[3];
    rgb.map(|value| {
        (255.0 * encoded(value * contrast_gain).powf(1.0 / gamma.max(0.1))).round() as u8
    })
}
