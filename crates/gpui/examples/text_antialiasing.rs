use std::sync::Arc;

use gpui::{
    App, Application, Bounds, Context, PlatformTextSystem, TextRenderingMode, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, rgb, size,
};

struct TextAntialiasing {
    text_system: Arc<dyn PlatformTextSystem>,
}

fn samples() -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .p_5()
        .children([12., 14., 16., 20.].map(|size| {
            div().text_size(px(size)).child(format!(
                "{size} px    The quick brown fox jumps over the lazy dog.  0123456789"
            ))
        }))
}

impl Render for TextAntialiasing {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let font = cx.text_system().resolve_font(&window.text_style().font());
        let recommended = self.text_system.recommended_rendering_mode(font, px(16.));
        log::debug!(
            "Platform recommends {recommended:?}, selected {:?}",
            cx.text_rendering_mode()
        );
        let modes = [
            ("Platform default", TextRenderingMode::PlatformDefault),
            ("Greyscale", TextRenderingMode::Grayscale),
            ("Subpixel", TextRenderingMode::Subpixel),
        ];

        div()
            .size_full()
            .bg(rgb(0x202124))
            .text_color(rgb(0xf5f5f5))
            .text_size(px(14.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .p_4()
                    .children(modes.map(|(label, mode)| {
                        div()
                            .id(label)
                            .rounded_md()
                            .px_3()
                            .py_2()
                            .bg(rgb(0x353639))
                            .when(cx.text_rendering_mode() == mode, |button| {
                                button.bg(rgb(0x285cb8))
                            })
                            .cursor_pointer()
                            .on_click(move |_, _, cx| {
                                cx.set_text_rendering_mode(mode);
                                cx.refresh_windows();
                            })
                            .child(label)
                    }))
                    .child(
                        div()
                            .ml_auto()
                            .child(format!("Platform recommends {recommended:?}")),
                    ),
            )
            .child(
                div()
                    .bg(rgb(0xffffff))
                    .text_color(rgb(0x101010))
                    .child(samples()),
            )
            .child(samples())
    }
}

fn main() {
    env_logger::init();
    let platform = gpui_platform::current_platform(false);
    let text_system = platform.text_system();
    Application::with_platform(platform).run(move |cx: &mut App| {
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        let bounds = Bounds::centered(None, size(px(700.), px(410.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |window, cx| {
                window.set_window_title("GPUI text antialiasing");
                cx.new(|_| TextAntialiasing { text_system })
            },
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
