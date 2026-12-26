#![cfg_attr(target_family = "wasm", no_main)]

#[path = "example_support/fonts.rs"]
mod example_support;

use gpui::{
    App, Bounds, Context, CursorId, CursorImage, CursorStyle, Result, ScrollEvent, Window,
    WindowBounds, WindowOptions, div, point, prelude::*, px, rgb, size,
};
use gpui_platform::application;

const MIN_DIAMETER: f32 = 8.;
const MAX_DIAMETER: f32 = 96.;

struct CustomCursorExample {
    diameter: f32,
    brush: CursorId,
}

impl CustomCursorExample {
    fn new(cx: &mut App) -> Result<Self> {
        let diameter = 32.;
        Ok(Self {
            diameter,
            brush: register_brush(diameter, cx)?,
        })
    }

    fn resize_brush(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let delta = event
            .delta
            .pixel_delta(px(4.), window.viewport_size())
            .y
            .as_f32();
        let diameter = (self.diameter + delta).clamp(MIN_DIAMETER, MAX_DIAMETER);
        if diameter == self.diameter {
            return;
        }
        match register_brush(diameter, cx) {
            Ok(brush) => {
                cx.remove_cursor(std::mem::replace(&mut self.brush, brush));
                self.diameter = diameter;
                cx.notify();
            }
            Err(error) => eprintln!("failed to register the brush: {error:#}"),
        }
    }
}

fn register_brush(diameter: f32, cx: &mut App) -> Result<CursorId> {
    let center = diameter / 2.;
    let radius = center - 1.5;
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{diameter}" height="{diameter}">
            <g fill="none" stroke-width="1" transform="translate({center} {center})">
                <circle r="{radius}" stroke="#000"/>
                <circle r="{}" stroke="#fff"/>
                <path d="M-2 0H2M0 -2V2" stroke="#f06"/>
            </g>
        </svg>"##,
        radius - 1.,
    );
    cx.register_cursor(CursorImage {
        image: cx.svg_renderer().render_single_frame(svg.as_bytes(), 1.)?,
        hotspot: point(px(center), px(center)),
    })
}

impl Render for CustomCursorExample {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("canvas")
            .flex()
            .size_full()
            .items_center()
            .justify_center()
            .bg(rgb(0x808080))
            .text_color(rgb(0xffffff))
            .cursor(CursorStyle::Custom(self.brush))
            .on_scroll(cx.listener(Self::resize_brush))
            .child(format!("Scroll to resize the {:.0}px brush", self.diameter))
    }
}

fn run_example() {
    application().run(|cx: &mut App| {
        if !example_support::load_fonts(cx) {
            return;
        }
        let example = CustomCursorExample::new(cx).expect("the brush is a valid cursor");
        let bounds = Bounds::centered(None, size(px(500.), px(500.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| cx.new(|_| example),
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
