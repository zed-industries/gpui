#![cfg_attr(target_family = "wasm", no_main)]

//! Drags a picture out of the window as a file, with the picture under the pointer the whole
//! way: the drag view draws it inside the window, and the platform draws the same picture,
//! from a [`DragImage`], once the drag leaves.

#[path = "example_support/fonts.rs"]
mod example_support;

use std::{path::PathBuf, sync::Arc};

use gpui::{
    App, Bounds, Context, DragImage, ExternalDragPayload, FileDragPaths, Pixels, Point,
    RenderImage, Size, Window, WindowBounds, WindowOptions, div, img, point, prelude::*, px, rgb,
    size,
};
use gpui_platform::application;

/// How big the picture is under the pointer.
fn drag_size() -> Size<Pixels> {
    size(px(96.), px(96.))
}

/// Where the picture's top-left corner is from the pointer, inside the window and out.
fn drag_offset() -> Point<Pixels> {
    point(px(-48.), px(-48.))
}

/// A file being dragged.
struct DraggedFile {
    path: PathBuf,
    image: Arc<RenderImage>,
}

/// The drag view: the picture, under the pointer.
struct DragPreview {
    image: Arc<RenderImage>,
    pointer: Point<Pixels>,
}

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // The drag view is placed at the dragged element's top-left corner; `pointer` is where
        // the pointer is within it.
        div()
            .pl(self.pointer.x + drag_offset().x)
            .pt(self.pointer.y + drag_offset().y)
            .child(
                img(self.image.clone())
                    .w(drag_size().width)
                    .h(drag_size().height)
                    .rounded_lg()
                    .opacity(0.8),
            )
    }
}

struct DragOut {
    path: PathBuf,
    image: Arc<RenderImage>,
}

impl Render for DragOut {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let dragged = Arc::new(DraggedFile {
            path: self.path.clone(),
            image: self.image.clone(),
        });

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_4()
            .justify_center()
            .items_center()
            .bg(gpui::white())
            .text_color(rgb(0x333333))
            .child(
                div()
                    .id("picture")
                    .cursor_grab()
                    .child(img(self.image.clone()).size_32())
                    .on_drag(dragged, |file: &Arc<DraggedFile>, pointer, _, cx| {
                        cx.new(|_| DragPreview {
                            image: file.image.clone(),
                            pointer,
                        })
                    })
                    .external_drag_payload(|file: &Arc<DraggedFile>, _, _| {
                        let image =
                            DragImage::new(file.image.clone(), drag_size()).offset(drag_offset());
                        Some(ExternalDragPayload::Files(
                            FileDragPaths::new([(file.path.clone(), false)]).with_image(image),
                        ))
                    }),
            )
            .child("Drag the picture out of the window, onto the desktop or into a folder.")
    }
}

/// The picture as a [`RenderImage`]: BGRA, as GPUI keeps images.
fn load_image(path: &PathBuf) -> anyhow::Result<Arc<RenderImage>> {
    let mut buffer = image::open(path)?.into_rgba8();
    for pixel in buffer.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Ok(Arc::new(RenderImage::new([image::Frame::new(buffer)])))
}

fn run_example() {
    application().run(|cx: &mut App| {
        if !example_support::load_fonts(cx) {
            return;
        }
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/image/app-icon.png");
        let image = match load_image(&path) {
            Ok(image) => image,
            Err(error) => {
                eprintln!("couldn't load {}: {error}", path.display());
                return;
            }
        };
        let bounds = Bounds::centered(None, size(px(600.), px(400.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| cx.new(|_| DragOut { path, image }),
        )
        .detach_and_log_err(cx);

        cx.activate(true);
    });
}

#[cfg(not(target_family = "wasm"))]
fn main() {
    run_example();
}

#[cfg(target_family = "wasm")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    gpui_platform::web_init();
    run_example();
}
