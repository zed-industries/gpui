//! Native Android smoke application for GPUI.
//!
//! Built as a `cdylib` (via `cargo ndk`): `NativeActivity` loads the resulting
//! `libgpui_android_example.so` and calls the `android-activity` glue entry
//! point, which in turn spawns a thread running `android_main` below.

#[cfg(target_os = "android")]
use gpui::{Context, Window, WindowOptions, div, prelude::*, px, rgb};

#[cfg(target_os = "android")]
struct AndroidExample {
    tap_count: usize,
}

#[cfg(target_os = "android")]
impl Render for AndroidExample {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_6()
            .bg(rgb(0x101622))
            .text_color(rgb(0xf5f7ff))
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
                        cx.notify();
                    }))
                    .child(format!("Taps: {}", self.tap_count)),
            )
            .child(
                div()
                    .max_w(px(320.))
                    .text_center()
                    .child("Rust app, native AndroidActivity loop, GPUI rendering"),
            )
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub fn android_main(app: gpui_platform_android::AndroidApp) {
    gpui_platform_android::run_android_app(app, || {
        gpui_platform::application().run(|cx| {
            cx.open_window(WindowOptions::default(), |_, cx| {
                cx.new(|_| AndroidExample { tap_count: 0 })
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
    });
}
