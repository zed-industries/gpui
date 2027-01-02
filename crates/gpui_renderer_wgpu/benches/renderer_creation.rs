//! The renderer's share of opening a window after the first, when the GPU device exists.

use criterion::{Criterion, criterion_group, criterion_main};
use gpui_renderer_wgpu::WgpuHeadlessRenderer;

fn renderer_creation(c: &mut Criterion) {
    // The first renderer creates the device that later ones share.
    let _first = WgpuHeadlessRenderer::new().expect("a GPU adapter is required");
    c.bench_function("renderer_creation", |b| {
        b.iter(|| WgpuHeadlessRenderer::new().expect("failed to create a renderer"));
    });
}

criterion_group!(benches, renderer_creation);
criterion_main!(benches);
