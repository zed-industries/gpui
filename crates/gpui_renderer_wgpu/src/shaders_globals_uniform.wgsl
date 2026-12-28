@group(0) @binding(0) var<uniform> globals: GlobalParams;
@group(0) @binding(1) var<uniform> gamma_params: GammaParams;

fn global_viewport_size() -> vec2<f32> {
    return globals.viewport_size;
}

fn global_path_paint_base() -> u32 {
    return globals.path_paint_base;
}

fn global_path_curve_base() -> u32 {
    return globals.path_curve_base;
}

fn global_depth_scale() -> f32 {
    return globals.depth_scale;
}

fn global_quad_count() -> u32 {
    return globals.quad_count;
}

fn global_premultiplied_alpha() -> u32 {
    return globals.premultiplied_alpha;
}

fn gamma_ratios() -> vec4<f32> {
    return gamma_params.gamma_ratios;
}

fn gamma_grayscale_enhanced_contrast() -> f32 {
    return gamma_params.grayscale_enhanced_contrast;
}

fn gamma_subpixel_enhanced_contrast() -> f32 {
    return gamma_params.subpixel_enhanced_contrast;
}

fn gamma_is_bgr() -> u32 {
    return gamma_params.is_bgr;
}
