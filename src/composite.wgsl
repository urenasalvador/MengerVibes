// SPDX-License-Identifier: GPL-3.0-only

@group(0) @binding(0) var accumulated: texture_2d<f32>;
@group(0) @binding(1) var<uniform> camera: array<vec4<f32>, 88>;

fn curve(value: f32, channel: u32) -> f32 {
    let scaled = clamp(value, 0.0, 1.0) * 8.0;
    let lower = min(u32(scaled), 7u);
    return value + mix(camera[79u + lower][channel], camera[80u + lower][channel], scaled - f32(lower));
}

fn srgb_encode(rgb: vec3<f32>) -> vec3<f32> {
    let value = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    return select(1.055 * pow(value, vec3<f32>(1.0 / 2.4)) - 0.055, 12.92 * value, value <= vec3<f32>(0.0031308));
}

fn srgb_decode(value: vec3<f32>) -> vec3<f32> {
    return select(pow((value + 0.055) / 1.055, vec3<f32>(2.4)), value / 12.92, value <= vec3<f32>(0.04045));
}

fn grade(rgb: vec3<f32>, alpha: f32) -> vec4<f32> {
    let code = u32(round(camera[75].z));
    let balanced = rgb * (vec3<f32>(1.0) + camera[78].xyz);
    var graded = vec3<f32>(curve(curve(balanced.r, 0u), 1u), curve(curve(balanced.g, 0u), 2u), curve(curve(balanced.b, 0u), 3u));
    if (code == 2u) {
        let y = dot(graded, vec3<f32>(0.2126, 0.7152, 0.0722));
        graded = vec3<f32>(0.0);
        if (y >= 0.000001) { graded = vec3<f32>(0.0, 0.0, 1.0); }
        if (y >= 0.0005) { graded = vec3<f32>(0.0, 0.25, 1.0); }
        if (y >= 0.005) { graded = vec3<f32>(0.0, 1.0, 1.0); }
        if (y >= 0.05) { graded = vec3<f32>(0.0, 1.0, 0.35); }
        if (y >= 0.16) { graded = vec3<f32>(0.18); }
        if (y >= 0.22) { graded = vec3<f32>(0.35, 1.0, 0.0); }
        if (y >= 0.35) { graded = vec3<f32>(1.0, 1.0, 0.0); }
        if (y >= 0.55) { graded = vec3<f32>(1.0, 0.35, 0.0); }
        if (y >= 0.8) { graded = vec3<f32>(1.0, 0.0, 0.0); }
        if (y >= 0.97) { graded = vec3<f32>(1.0); }
    }
    let tone = display_tone(vec4<f32>(graded, alpha), camera[12].w, code == 1u);
    let gamma = 1.0 + camera[78].w;
    if (gamma == 1.0) { return tone; }
    return vec4<f32>(srgb_decode(pow(srgb_encode(tone.rgb), vec3<f32>(1.0 / max(gamma, 0.1)))), alpha);
}

@vertex fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    return vec4<f32>(p[i], 0.0, 1.0);
}

@fragment fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let preview_size = vec2<f32>(camera[13].w, camera[20].w);
    var color: vec3<f32>;
    if (preview_size.x > 0.0) {
        let size = vec2<f32>(textureDimensions(accumulated));
        let uv = clamp(position.xy * preview_size / size - 0.5, vec2<f32>(0.0), preview_size - 1.0);
        let low = vec2<i32>(floor(uv));
        let high = min(low + 1, vec2<i32>(preview_size) - 1);
        let fraction = fract(uv);
        let top = mix(textureLoad(accumulated, low, 0).rgb,
                      textureLoad(accumulated, vec2<i32>(high.x, low.y), 0).rgb, fraction.x);
        let bottom = mix(textureLoad(accumulated, vec2<i32>(low.x, high.y), 0).rgb,
                         textureLoad(accumulated, high, 0).rgb, fraction.x);
        color = mix(top, bottom, fraction.y);
    } else {
        color = textureLoad(accumulated, vec2<i32>(position.xy), 0).rgb;
    }
    // Ray-traced AO can leave a negative average while few samples are in.
    color = max(color, vec3<f32>(0.0));
    let coverage = textureLoad(accumulated, vec2<i32>(position.xy), 0).a;
    let transparent = camera[75].y > 0.5;
    let alpha = select(1.0, clamp(coverage, 0.0, 1.0), transparent);
    let rgb = select(color, color / max(alpha, 0.00001), transparent);
    return grade(rgb, alpha);
}
