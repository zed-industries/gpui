#![cfg_attr(target_family = "wasm", no_main)]

#[path = "example_support/fonts.rs"]
mod example_support;

use gpui::{
    App, Bounds, Context, Pixels, Window, WindowBounds, WindowOptions, black, div, hsla,
    prelude::*, px, size, white,
};
use gpui_platform::application;

struct BackdropBlurExample {
    blurred: bool,
}

impl BackdropBlurExample {
    fn panel(&self, radius: Pixels) -> impl IntoElement {
        div()
            .flex_1()
            .flex()
            .flex_col()
            .justify_center()
            .items_center()
            .rounded_xl()
            .border_1()
            .border_color(white().opacity(0.6))
            .bg(white().opacity(0.25))
            .when(self.blurred, |panel| panel.backdrop_blur(radius))
            .child(format!("{radius}"))
    }
}

impl Render for BackdropBlurExample {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let stripes = (0..16).map(|row| {
            div()
                .flex_1()
                .flex()
                .items_center()
                .overflow_hidden()
                .whitespace_nowrap()
                .bg(hsla(row as f32 / 16., 0.8, 0.6, 1.))
                .child("The quick brown fox jumps over the lazy dog. ".repeat(4))
        });

        div()
            .id("backdrop-blur")
            .relative()
            .size_full()
            .text_color(black())
            .on_click(cx.listener(|this, _, _, cx| {
                this.blurred = !this.blurred;
                cx.notify();
            }))
            .child(div().size_full().flex().flex_col().children(stripes))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .p_8()
                    .flex()
                    .flex_col()
                    .gap_8()
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .gap_8()
                            .text_xl()
                            .children([2., 8., 24.].map(|radius| self.panel(px(radius)))),
                    )
                    .child(
                        div()
                            .p_2()
                            .rounded_md()
                            .bg(white())
                            .child("Click to turn the blur on or off."),
                    ),
            )
    }
}

fn run_example() {
    application().run(|cx: &mut App| {
        if !example_support::load_fonts(cx) {
            return;
        }
        let bounds = Bounds::centered(None, size(px(720.), px(420.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| cx.new(|_| BackdropBlurExample { blurred: true }),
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
