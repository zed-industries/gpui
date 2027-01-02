//! Explicitly discard the images painted by the last frame, as when
//! replacing a tiled view at a different zoom level.
use std::{sync::Arc, time::Duration};

use gpui::{
    BenchAppContext, Bounds, Context, ImageFrame, IntoElement, Render, RenderImage, Styled as _,
    Task, Window, canvas, point, px, size,
};

struct Tiles(Vec<Arc<RenderImage>>);

impl Render for Tiles {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let images = self.0.clone();
        canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                for (index, image) in images.into_iter().enumerate() {
                    let origin = point(px((index % 32 * 8) as f32), px((index / 32 * 8) as f32));
                    let bounds = Bounds::new(origin, size(px(8.), px(8.)));
                    window
                        .paint_image(bounds, bounds, Default::default(), image, 0, false)
                        .unwrap();
                }
            },
        )
        .size_full()
    }
}

#[gpui::bench(
    inputs = [32, 128, 512],
    input_name = "images",
    group = "drop_painted_images",
    fps = 120
)]
fn drop_images(count: &usize, cx: &mut BenchAppContext) {
    assert!(!cfg!(debug_assertions), "use an optimized profile");
    let mut window = cx.add_empty_window();
    let view = window.update(|window, cx| window.replace_root(cx, |_, _| Tiles(vec![])));
    let handle = window.window_handle();
    cx.bench_batched_task(
        |cx| {
            handle
                .update(cx, |_, window, cx| {
                    let images = (0..*count)
                        .map(|_| {
                            let frame = ImageFrame::from_bgra(8, 8, vec![255; 256], Duration::ZERO)
                                .unwrap();
                            Arc::new(RenderImage::from_frames([frame]))
                        })
                        .collect();
                    view.update(cx, |view, cx| {
                        view.0 = images;
                        cx.notify();
                    });
                    window.draw(cx).clear(cx);
                    assert_eq!(window.rendered_scene().polychrome_sprites.len(), *count);
                    let images = view.update(cx, |view, _| std::mem::take(&mut view.0));
                    assert!(images.iter().all(|image| Arc::strong_count(image) == 1));
                    images
                })
                .unwrap()
        },
        |images, cx| {
            handle
                .update(cx, |_, window, _| {
                    for image in images.drain(..) {
                        window.drop_image(image).unwrap();
                    }
                })
                .unwrap();
            Task::ready(())
        },
    );
}

gpui::bench_group! {
    name = benches;
    config = criterion::Criterion::default()
        .sample_size(10)
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3))
        .without_plots();
    targets = drop_images
}
gpui::bench_main!(benches);
