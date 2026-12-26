// Backdrop blur. `BlurParams` matches `gpui::BackdropBlurParams`.
//
// A blur reads a copy of the region of the frame it samples, shrinks it by
// `factor` with a box filter, blurs it with two separable Gaussian passes, and
// draws it back inside the blur's rounded bounds. Every pass uses the same
// parameter block.

struct BlurParams {
    // Where the blurred backdrop is shown, in device pixels: origin, size.
    bounds: vec4<f32>,
    // The content mask, in device pixels: origin, size.
    clip: vec4<f32>,
    // top left, top right, bottom right, bottom left.
    corner_radii: vec4<f32>,
    // The device position of texel (0, 0) of the copied region.
    sample_origin: vec2<f32>,
    // How many texels of this pass's source texture hold the region.
    source_size: vec2<f32>,
    // The full size of this pass's source texture.
    texture_size: vec2<f32>,
    // (1, 0) for the horizontal pass, (0, 1) for the vertical one.
    direction: vec2<f32>,
    // The size of the target of the composite pass.
    viewport: vec2<f32>,
    // The Gaussian standard deviation, in texels of the shrunk region.
    sigma: f32,
    // Device pixels per texel of the shrunk region.
    factor: f32,
    opacity: f32,
    premultiplied: u32,
    pad: vec2<f32>,
}

@group(0) @binding(0) var<uniform> params: BlurParams;
@group(0) @binding(1) var source: texture_2d<f32>;
@group(0) @binding(2) var source_sampler: sampler;

const MAX_KERNEL_RADIUS: i32 = 48;

@vertex
fn vs_blur_fullscreen(@builtin(vertex_index) vertex_id: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2<f32>(f32((vertex_id << 1u) & 2u), f32(vertex_id & 2u));
    return vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
}

fn load_clamped(position: vec2<i32>) -> vec4<f32> {
    let last = vec2<i32>(params.source_size) - vec2<i32>(1);
    return textureLoad(source, clamp(position, vec2<i32>(0), last), 0);
}

// Averages the `factor` by `factor` texels under each output texel.
@fragment
fn fs_blur_downsample(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let factor = max(i32(params.factor), 1);
    let origin = vec2<i32>(floor(position.xy)) * factor;
    var sum = vec4<f32>(0.0);
    for (var y = 0; y < factor; y += 1) {
        for (var x = 0; x < factor; x += 1) {
            sum += load_clamped(origin + vec2<i32>(x, y));
        }
    }
    return sum / f32(factor * factor);
}

// One direction of a separable Gaussian, with the edges of the region repeated.
@fragment
fn fs_blur_gaussian(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let center = vec2<i32>(floor(position.xy));
    let sigma = params.sigma;
    if (sigma <= 0.0) {
        return load_clamped(center);
    }
    let radius = min(i32(ceil(sigma * 3.0)), MAX_KERNEL_RADIUS);
    let step = vec2<i32>(params.direction);
    let falloff = -0.5 / (sigma * sigma);
    var sum = vec4<f32>(0.0);
    var weight_sum = 0.0;
    for (var offset = -radius; offset <= radius; offset += 1) {
        let distance = f32(offset);
        let weight = exp(distance * distance * falloff);
        sum += load_clamped(center + step * offset) * weight;
        weight_sum += weight;
    }
    return sum / weight_sum;
}

@vertex
fn vs_blur_composite(@builtin(vertex_index) vertex_id: u32) -> @builtin(position) vec4<f32> {
    // Only the part of the bounds inside the content mask is drawn.
    let top_left = max(params.bounds.xy, params.clip.xy);
    let bottom_right = min(params.bounds.xy + params.bounds.zw, params.clip.xy + params.clip.zw);
    let size = max(bottom_right - top_left, vec2<f32>(0.0));
    let unit = vec2<f32>(f32(vertex_id & 1u), 0.5 * f32(vertex_id & 2u));
    let device = top_left + unit * size;
    let ndc = device / params.viewport * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0);
    return vec4<f32>(ndc, 0.0, 1.0);
}

// Signed distance to the rounded bounds: negative inside.
fn blur_bounds_sdf(point: vec2<f32>) -> f32 {
    let half_size = params.bounds.zw * 0.5;
    let center_to_point = point - (params.bounds.xy + half_size);
    var radius: f32;
    if (center_to_point.x < 0.0) {
        radius = select(params.corner_radii.w, params.corner_radii.x, center_to_point.y < 0.0);
    } else {
        radius = select(params.corner_radii.z, params.corner_radii.y, center_to_point.y < 0.0);
    }
    let corner_center_to_point = abs(center_to_point) - half_size + radius;
    if (radius == 0.0) {
        return max(corner_center_to_point.x, corner_center_to_point.y);
    }
    let outside = length(max(vec2<f32>(0.0), corner_center_to_point));
    let inside = min(0.0, max(corner_center_to_point.x, corner_center_to_point.y));
    return outside + inside - radius;
}

@fragment
fn fs_blur_composite(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let coverage = saturate(0.5 - blur_bounds_sdf(position.xy));
    let alpha = coverage * params.opacity;
    if (alpha <= 0.0) {
        discard;
    }
    let texel = (position.xy - params.sample_origin) / params.factor;
    let clamped = clamp(texel, vec2<f32>(0.5), params.source_size - vec2<f32>(0.5));
    let color = textureSampleLevel(source, source_sampler, clamped / params.texture_size, 0.0);
    let multiplier = select(1.0, alpha, params.premultiplied != 0u);
    return vec4<f32>(color.rgb * multiplier, alpha);
}

// Copies a frame drawn off screen to the surface.
@fragment
fn fs_blur_present(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(source, vec2<i32>(floor(position.xy)), 0);
}
