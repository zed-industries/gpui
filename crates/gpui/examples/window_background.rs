#![cfg_attr(target_family = "wasm", no_main)]

#[path = "example_support/fonts.rs"]
mod example_support;

use gpui::{
    App, Bounds, Context, Window, WindowBackgroundAppearance, WindowBounds, WindowOptions, div,
    prelude::*, px, rgb, rgba, size,
};
use gpui_platform::application;

struct ExampleWindow {
    mode: WindowBackgroundAppearance,
}

impl ExampleWindow {
    fn mode_button(
        label: &'static str,
        mode: WindowBackgroundAppearance,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(label)
            .px_2()
            .bg(rgb(0xf7f7f7))
            .text_color(rgb(0x1e1e2e))
            .active(|this| this.opacity(0.85))
            .rounded_sm()
            .cursor_pointer()
            .child(label)
            .on_click(cx.listener(move |this, _, window, cx| {
                window.set_background_appearance(mode);
                this.mode = mode;
                cx.notify();
            }))
    }
}

impl Render for ExampleWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_3()
            // Half-transparent, so the window background mode shows through.
            .bg(rgba(0x1e1e2e80))
            .size_full()
            .justify_center()
            .items_center()
            .text_lg()
            .text_color(rgb(0xffffff))
            .child(format!("Mode: {:?}", self.mode))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(Self::mode_button(
                        "Opaque",
                        WindowBackgroundAppearance::Opaque,
                        cx,
                    ))
                    .child(Self::mode_button(
                        "Transparent",
                        WindowBackgroundAppearance::Transparent,
                        cx,
                    ))
                    .child(Self::mode_button(
                        "Blurred",
                        WindowBackgroundAppearance::Blurred,
                        cx,
                    )),
            )
    }
}

fn starting_mode() -> WindowBackgroundAppearance {
    match std::env::args().nth(1).as_deref() {
        None | Some("opaque") => WindowBackgroundAppearance::Opaque,
        Some("transparent") => WindowBackgroundAppearance::Transparent,
        Some("blurred") => WindowBackgroundAppearance::Blurred,
        Some(other) => panic!("unknown mode {other:?}: use opaque, transparent or blurred"),
    }
}

fn run_example() {
    let mode = starting_mode();
    application().run(move |cx: &mut App| {
        if !example_support::load_fonts(cx) {
            return;
        }
        let bounds = Bounds::centered(None, size(px(480.), px(280.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_background: mode,
                ..Default::default()
            },
            move |_, cx| cx.new(|_| ExampleWindow { mode }),
        )
        .detach_and_log_err(cx);
    });
}

#[cfg(not(target_family = "wasm"))]
fn main() {
    env_logger::init();
    run_example();
}

#[cfg(target_family = "wasm")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    gpui_platform::web_init();
    run_example();
}
