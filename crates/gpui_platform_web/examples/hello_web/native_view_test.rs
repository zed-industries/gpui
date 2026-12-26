//! Exercises text on an opaque overlay as a native view appears and disappears.

mod backend;

use gpui::{
    App, Context, NativeView, TextRenderingMode, Window, WindowBackgroundAppearance, div,
    prelude::*, px, rgb,
};
use std::borrow::Cow;
use wasm_bindgen::JsCast;

struct Overlay {
    view: Option<NativeView>,
    visible: bool,
    transparent: bool,
}

impl Overlay {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let document = web_sys::window().unwrap().document().unwrap();
        let element: web_sys::HtmlElement = document
            .create_element("div")
            .expect("create backdrop")
            .unchecked_into();

        element.set_id("backdrop");
        element
            .style()
            .set_css_text("width: 100%; height: 100%; background: white;");

        let view = gpui_platform_web::native_view(element, window, cx).expect("mount backdrop");

        Self {
            view: Some(view),
            visible: false,
            transparent: false,
        }
    }
}

impl Render for Overlay {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("window")
            .relative()
            .size_full()
            .when(!self.transparent, |root| root.bg(rgb(0x303030)))
            .on_click(cx.listener(|this, event: &gpui::ClickEvent, window, cx| {
                if event.position().x < px(150.) {
                    this.visible = !this.visible;
                } else if event.position().x < px(300.) {
                    this.view = None;
                } else {
                    this.transparent = !this.transparent;
                    window.set_background_appearance(if this.transparent {
                        WindowBackgroundAppearance::Transparent
                    } else {
                        WindowBackgroundAppearance::Opaque
                    });
                }
                cx.notify();
            }))
            .when_some(self.view.clone().filter(|_| self.visible), |root, view| {
                root.child(
                    div()
                        .absolute()
                        .top(px(60.))
                        .w_full()
                        .h(px(100.))
                        .child(view),
                )
            })
            .child(
                div()
                    .absolute()
                    .top(px(80.))
                    .left(px(20.))
                    .bg(rgb(0xffffff))
                    .text_size(px(32.))
                    .text_color(rgb(0x192b42))
                    .child("Dark text"),
            )
    }
}

fn main() {
    gpui_platform::web_init();

    let app = gpui_platform::application_with_web_backend(backend::requested_backend());
    app.run(|cx: &mut App| {
        cx.text_system()
            .add_fonts(vec![Cow::Borrowed(include_bytes!(
                "../../../../assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf"
            ))])
            .expect("load example font");

        cx.set_text_rendering_mode(TextRenderingMode::Subpixel);

        cx.open_window(Default::default(), |window, cx| {
            cx.new(|cx| Overlay::new(window, cx))
        })
        .detach_and_log_err(cx);

        cx.activate(true);
    });
}
