#![cfg_attr(target_family = "wasm", no_main)]

#[path = "example_support/fonts.rs"]
mod example_support;

use gpui::{
    App, Bounds, Context, CursorImage, CursorStyle, CustomCursor, CustomCursorSpec, DevicePixels,
    Window, WindowBounds, WindowOptions, div, point, prelude::*, px, rgb, size,
};
use gpui_platform::application;

/// Draws a ring with a dot in the middle, dark on the outside so it shows on any background.
fn ring(diameter: i32, scale: i32) -> CursorImage {
    let length = diameter * scale;
    let center = length as f32 / 2.;
    let mut rgba = Vec::with_capacity((length * length * 4) as usize);
    for y in 0..length {
        for x in 0..length {
            let distance = (x as f32 + 0.5 - center).hypot(y as f32 + 0.5 - center) / scale as f32;
            let from_edge = diameter as f32 / 2. - distance;
            rgba.extend(if distance < 1.5 || (1. ..2.5).contains(&from_edge) {
                [0xff, 0x60, 0x40, 0xff]
            } else if (0. ..1.).contains(&from_edge) {
                [0x00, 0x00, 0x00, 0xa0]
            } else {
                [0; 4]
            });
        }
    }
    CursorImage {
        size: size(DevicePixels(length), DevicePixels(length)),
        rgba,
    }
}

fn brush(diameter: i32) -> anyhow::Result<CustomCursor> {
    let length = px(diameter as f32);
    CustomCursor::register(CustomCursorSpec {
        size: size(length, length),
        hotspot: point(length / 2., length / 2.),
        images: vec![ring(diameter, 1), ring(diameter, 2)],
        fallback: CursorStyle::Crosshair,
    })
}

struct CustomCursorExample {
    brushes: Vec<(i32, CustomCursor)>,
}

impl Render for CustomCursorExample {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .gap_4()
            .p_4()
            .size_full()
            .bg(rgb(0xffffff))
            .children(self.brushes.iter().map(|&(diameter, cursor)| {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgb(0xe0e8f0))
                    .cursor(cursor)
                    .child(format!("{diameter} px brush"))
            }))
    }
}

fn run_example() {
    application().run(|cx: &mut App| {
        if !example_support::load_fonts(cx) {
            return;
        }
        let brushes = [16, 32, 64]
            .into_iter()
            .map(|diameter| Ok((diameter, brush(diameter)?)))
            .collect::<anyhow::Result<Vec<_>>>()
            .expect("the brush sizes are valid");
        let bounds = Bounds::centered(None, size(px(600.), px(240.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| cx.new(|_| CustomCursorExample { brushes }),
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
