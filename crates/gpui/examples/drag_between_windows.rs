//! Shows a tile dragged from one window of an application to another. The window the drag
//! started in shows how the drag ended. Where the platform doesn't support such a drag, the
//! tile stays in its window.
//!
//! To run:  cargo run -p gpui --example drag_between_windows

#![cfg_attr(target_family = "wasm", no_main)]

#[path = "example_support/fonts.rs"]
mod example_support;

use gpui::{
    App, Bounds, Context, DispatchPhase, ExternalDragPayload, ExternalDragResult, FileDropEvent,
    Hsla, SharedString, WeakEntity, Window, WindowBounds, WindowOptions, canvas, div, point,
    prelude::*, px, rgb, size,
};
use gpui_platform::application;

#[derive(Clone)]
struct Tile {
    label: SharedString,
    color: Hsla,
    source: WeakEntity<Board>,
}

impl Render for Tile {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .justify_center()
            .items_center()
            .size_32()
            .bg(self.color.opacity(0.5))
            .text_color(gpui::white())
            .text_xs()
            .shadow_md()
            .child(self.label.clone())
    }
}

struct Board {
    title: SharedString,
    tiles: Vec<(SharedString, Hsla)>,
    ended_drags: usize,
    last_result: Option<ExternalDragResult>,
}

impl Board {
    fn new(title: &'static str, tiles: &[(&'static str, Hsla)]) -> Self {
        Self {
            title: title.into(),
            tiles: tiles
                .iter()
                .map(|(label, color)| ((*label).into(), *color))
                .collect(),
            ended_drags: 0,
            last_result: None,
        }
    }
}

impl Render for Board {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let board = cx.weak_entity();
        let last_result = match self.last_result {
            Some(result) => format!("Drag {} from this window: {result:?}", self.ended_drags),
            None => "Drag a tile to the other window".to_string(),
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_5()
            .p_5()
            .bg(gpui::white())
            .text_color(rgb(0x333333))
            .child(div().text_xl().child(self.title.clone()))
            .child(div().flex().flex_row().flex_wrap().gap_4().children(
                self.tiles.iter().enumerate().map(|(ix, (label, color))| {
                    let tile = Tile {
                        label: label.clone(),
                        color: *color,
                        source: board.clone(),
                    };

                    div()
                        .id(("tile", ix))
                        .size_32()
                        .flex()
                        .justify_center()
                        .items_center()
                        .border_2()
                        .border_color(*color)
                        .text_color(*color)
                        // Sets the cursor of the drag, because a drag takes the cursor of the
                        // element's base style. The hover style sets the cursor before the drag.
                        .cursor_move()
                        .hover(|this| this.bg(color.opacity(0.2)).cursor_pointer())
                        .child(label.clone())
                        .on_drag(tile, |tile: &Tile, _, _, cx| cx.new(|_| tile.clone()))
                        .external_drag_payload(|_: &Tile, _, _| {
                            Some(ExternalDragPayload::DraggedValue)
                        })
                }),
            ))
            .child(div().text_sm().child(last_result))
            .on_drop(cx.listener(|this, tile: &Tile, _, cx| {
                let Some(source) = tile.source.upgrade() else {
                    return;
                };
                if source.entity_id() == cx.entity_id() {
                    return;
                }
                source.update(cx, |source, cx| {
                    source.tiles.retain(|(label, _)| *label != tile.label);
                    cx.notify();
                });
                this.tiles.push((tile.label.clone(), tile.color));
                cx.notify();
            }))
            // Listens with `Window::on_mouse_event` because elements don't have a listener for
            // `FileDropEvent::Ended`.
            .child(canvas(
                |_, _, _| {},
                move |_, _, window, _| {
                    window.on_mouse_event(move |event: &FileDropEvent, phase, _, cx| {
                        if phase == DispatchPhase::Bubble
                            && let FileDropEvent::Ended { result } = event
                        {
                            board
                                .update(cx, |board, cx| {
                                    board.ended_drags += 1;
                                    board.last_result = Some(*result);
                                    cx.notify();
                                })
                                .ok();
                        }
                    });
                },
            ))
    }
}

fn run_example() {
    application().run(|cx: &mut App| {
        if !example_support::load_fonts(cx) {
            return;
        }
        let bounds = Bounds::centered(None, size(px(480.), px(360.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds + point(px(-260.), px(0.)))),
                ..Default::default()
            },
            |_, cx| {
                cx.new(|_| {
                    Board::new(
                        "Window A",
                        &[
                            ("Blue", gpui::blue()),
                            ("Red", gpui::red()),
                            ("Green", gpui::green()),
                        ],
                    )
                })
            },
        )
        .detach_and_log_err(cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds + point(px(260.), px(0.)))),
                ..Default::default()
            },
            |_, cx| cx.new(|_| Board::new("Window B", &[])),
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
