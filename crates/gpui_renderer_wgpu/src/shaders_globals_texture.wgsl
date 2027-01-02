// Qualcomm Adreno 5xx Vulkan drivers intermittently read uniform buffers as
// zeros in GPUI's render pass. A 4x1 Rgba32Uint texture holds GlobalParams in
// texels 0..1 and GammaParams in texels 2..3 instead.
@group(0) @binding(0) var t_globals: texture_2d<u32>;

fn global_viewport_size() -> vec2<f32> {
    let texel = textureLoad(t_globals, vec2<i32>(0, 0), 0);
    return vec2<f32>(bitcast<f32>(texel.x), bitcast<f32>(texel.y));
}

fn global_path_paint_base() -> u32 {
    return textureLoad(t_globals, vec2<i32>(0, 0), 0).z;
}

fn global_path_curve_base() -> u32 {
    return textureLoad(t_globals, vec2<i32>(0, 0), 0).w;
}

fn global_depth_scale() -> f32 {
    return bitcast<f32>(textureLoad(t_globals, vec2<i32>(1, 0), 0).x);
}

fn global_quad_count() -> u32 {
    return textureLoad(t_globals, vec2<i32>(1, 0), 0).y;
}

fn global_premultiplied_alpha() -> u32 {
    return textureLoad(t_globals, vec2<i32>(1, 0), 0).z;
}

fn gamma_ratios() -> vec4<f32> {
    let texel = textureLoad(t_globals, vec2<i32>(2, 0), 0);
    return vec4<f32>(
        bitcast<f32>(texel.x),
        bitcast<f32>(texel.y),
        bitcast<f32>(texel.z),
        bitcast<f32>(texel.w),
    );
}

fn gamma_grayscale_enhanced_contrast() -> f32 {
    return bitcast<f32>(textureLoad(t_globals, vec2<i32>(3, 0), 0).x);
}

fn gamma_subpixel_enhanced_contrast() -> f32 {
    return bitcast<f32>(textureLoad(t_globals, vec2<i32>(3, 0), 0).y);
}

fn gamma_is_bgr() -> u32 {
    return textureLoad(t_globals, vec2<i32>(3, 0), 0).z;
}
