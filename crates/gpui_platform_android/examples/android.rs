//! Native Android smoke application for GPUI: a tap counter.
//!
//! The app code is the same as on other platforms; only `android_main!` is
//! Android-specific. Build and run it with
//! `examples/android/build-emulator.sh --install`.

#![cfg(target_os = "android")]

use gpui::{ApplicationHandle, Context, Window, WindowOptions, div, prelude::*, px, rgb};

struct AndroidExample {
    tap_count: usize,
    logged_first_frame: bool,
}

impl Render for AndroidExample {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.logged_first_frame {
            self.logged_first_frame = true;
            log::info!("GPUI_ANDROID_FIRST_FRAME");
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_6()
            .bg(rgb(0x101622))
            .text_color(rgb(0xf5f7ff))
            .font_family("Roboto")
            .child(div().text_3xl().child("GPUI on Android"))
            .child(
                div()
                    .id("tap-counter")
                    .px_6()
                    .py_3()
                    .rounded_lg()
                    .bg(rgb(0x246bfd))
                    .text_xl()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.tap_count += 1;
                        log::info!("GPUI_ANDROID_TAPS {}", this.tap_count);
                        cx.notify();
                    }))
                    .child(format!("Taps: {}", self.tap_count)),
            )
            .child(
                div()
                    .max_w(px(320.))
                    .text_center()
                    .child("Rust app, Android looper, GPUI rendering"),
            )
    }
}

fn main() -> ApplicationHandle {
    gpui_platform::application().run_embedded(|cx| {
        cx.open_window(WindowOptions::default(), |_, cx| {
            cx.new(|_| AndroidExample {
                tap_count: 0,
                logged_first_frame: false,
            })
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    })
}

gpui_platform_android::android_main!(main);
