import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput;

@group(0) @binding(0) var screen_texture: texture_2d<f32>;
@group(0) @binding(1) var screen_sampler: sampler;

struct FlashGuardSettings {
    // 0.0 = 不干预（完全放行），1.0 = 最大防频闪保护
    attenuation: f32,
    // 保护全开时的目标相对亮度软上限（WCAG 线性亮度空间）
    max_luminance: f32,
    // 饱和红闪压制强度（0.0..1.0）
    red_suppression: f32,
    // 分屏对比线归一化 X 坐标：<= 0.0 全屏开启；>= 1.0 全屏关闭；0.5 左原图右滤波
    split_x: f32,
}

@group(0) @binding(2) var<uniform> settings: FlashGuardSettings;

// WCAG 2.2 线性相对亮度权重（Bevy 屏幕纹理采样已在 sRGB -> Linear 线性空间）
fn relative_luminance(rgb: vec3<f32>) -> f32 {
    return dot(rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
}

// 软膝盖压缩：超过 ceiling 时平滑衰减，避免硬截断导致色块发灰
fn soft_compress(lum: f32, ceiling: f32) -> f32 {
    if lum <= ceiling {
        return lum;
    }
    let excess = lum - ceiling;
    let knee = 0.25;
    return ceiling + (excess * knee) / (excess + knee);
}

@fragment
fn fragment(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let src = textureSample(screen_texture, screen_sampler, in.uv);

    // 分屏对比辅助线（2px 宽中性亮灰线）
    if settings.split_x > 0.01 && settings.split_x < 0.99 {
        let dist = abs(in.uv.x - settings.split_x);
        if dist < 0.0018 {
            return vec4<f32>(0.85, 0.85, 0.88, 1.0);
        }
        // 左侧展示未经滤波的原始画面
        if in.uv.x < settings.split_x {
            return src;
        }
    }

    let atten = clamp(settings.attenuation, 0.0, 1.0);
    if atten <= 0.001 {
        return src;
    }

    var rgb = max(src.rgb, vec3<f32>(0.0));

    // 1. 饱和红闪专项压制（WCAG 2.2 饱和红阈值：R / (R + G + B) >= 0.8）
    let channel_sum = rgb.r + rgb.g + rgb.b + 0.0001;
    let red_ratio = rgb.r / channel_sum;
    let red_excess = smoothstep(0.68, 0.85, red_ratio);
    if red_excess > 0.001 {
        let lum_before = relative_luminance(rgb);
        // 仅在触发频闪保护时向同亮度中性暖色回拉，降低饱和红对比跳变
        let desat_target = vec3<f32>(lum_before * 1.05, lum_before * 0.92, lum_before * 0.86);
        let red_mix = red_excess * atten * settings.red_suppression;
        rgb = mix(rgb, desat_target, clamp(red_mix, 0.0, 0.72));
    }

    // 2. 高亮突变软膝盖压缩：把超出动态上限的爆炸白闪压回安全区间
    let lum = relative_luminance(rgb);
    let dynamic_ceiling = mix(1.0, settings.max_luminance, atten);
    if lum > dynamic_ceiling && lum > 0.0001 {
        let target_lum = soft_compress(lum, dynamic_ceiling);
        let scale = target_lum / lum;
        rgb = rgb * scale;
    }

    return vec4<f32>(rgb, src.a);
}
