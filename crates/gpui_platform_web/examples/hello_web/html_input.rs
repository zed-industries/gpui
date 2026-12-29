//! A browser text field with an overlapping GPUI button.

mod backend;

use gpui::{App, Context, Focusable, KeyBinding, NativeView, Window, div, prelude::*, px, rgb};
use std::borrow::Cow;
use wasm_bindgen::JsCast;

gpui::actions!(example, [Clear]);

struct Form {
    view: NativeView,
    field: web_sys::HtmlElement,
}

impl Form {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let document = web_sys::window().unwrap().document().unwrap();
        let field: web_sys::HtmlElement = document
            .create_element("div")
            .expect("create HTML field")
            .unchecked_into();

        field.set_content_editable("plaintext-only");
        field.style().set_css_text(
            "box-sizing: border-box;
             width: 100%;
             height: 100%;
             padding: 20px 110px 20px 20px;
             overflow: auto;
             background: white;
             color: #10151e;
             font: 18px system-ui;
             white-space: pre-wrap;",
        );

        let view =
            gpui_platform_web::native_view(field.clone(), window, cx).expect("mount HTML field");
        view.reserve_action::<Clear>();

        Self { view, field }
    }

    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.field.set_text_content(None);
        self.view.focus_handle(cx).focus(window, cx);
    }
}

impl Render for Form {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let clear = div()
            .id("clear")
            .occlude()
            .absolute()
            .top_4()
            .right_4()
            .px_4()
            .py_2()
            .rounded_md()
            .bg(rgb(0x2455cc))
            .cursor_pointer()
            .child("Clear")
            .on_click(cx.listener(|this, _, window, cx| this.clear(window, cx)));

        div()
            .size_full()
            .bg(rgb(0x10151e))
            .text_color(rgb(0xffffff))
            .p_6()
            .on_action(cx.listener(|this, _: &Clear, window, cx| this.clear(window, cx)))
            .child("Type in the HTML field. Click the GPUI button or press Ctrl+Enter to clear.")
            .child(
                div()
                    .relative()
                    .mt_4()
                    .h(px(240.))
                    .child(self.view.clone())
                    .child(clear),
            )
    }
}

fn main() {
    gpui_platform::web_init();

    let application = gpui_platform::application_with_web_backend(backend::requested_backend());
    application.run(|cx: &mut App| {
        cx.text_system()
            .add_fonts(vec![Cow::Borrowed(include_bytes!(
                "../../../../assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf"
            ))])
            .expect("load example font");

        cx.bind_keys([KeyBinding::new("ctrl-enter", Clear, None)]);

        cx.open_window(Default::default(), |window, cx| {
            cx.new(|cx| Form::new(window, cx))
        })
        .detach_and_log_err(cx);

        cx.activate(true);
    });
}
