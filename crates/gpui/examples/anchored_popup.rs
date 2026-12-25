#![cfg_attr(target_family = "wasm", no_main)]

use gpui::{
    AnyWindowHandle, App, Bounds, Context, Decorations, FocusHandle, KeyDownEvent, MouseButton,
    MouseDownEvent, Pixels, SharedString, Task, Window, WindowBounds, WindowHandle, WindowKind,
    WindowOptions, div, point,
    popup::{PopupAnchor, PopupConstraintAdjustment, PopupGravity, PopupOptions},
    prelude::*,
    px, rgb, size,
};
use gpui_platform::application;

const BUTTON: Bounds<Pixels> = Bounds {
    origin: point(px(24.), px(24.)),
    size: size(px(120.), px(32.)),
};
const HINT: Bounds<Pixels> = Bounds {
    origin: point(px(160.), px(24.)),
    size: size(px(120.), px(32.)),
};
const ITEM_HEIGHT: Pixels = px(28.);
const MENU_WIDTH: Pixels = px(180.);

struct Example {
    menu: Option<AnyWindowHandle>,
    tooltip: Option<AnyWindowHandle>,
    tooltip_visible: bool,
    status: SharedString,
}

impl Example {
    fn open_menu(&mut self, options: PopupOptions, cx: &mut Context<Self>) {
        self.close_menu(cx);
        let menu = open_menu(options, cx);
        cx.spawn(async move |this, cx| {
            let menu = menu.await;
            this.update(cx, |this, cx| {
                match menu {
                    Ok(menu) => {
                        this.menu = Some(menu.into());
                        this.status = "Menu open".into();
                    }
                    Err(error) => this.status = error.to_string().into(),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn close_menu(&mut self, cx: &mut Context<Self>) {
        if let Some(menu) = self.menu.take() {
            menu.update(cx, |_, window, _| window.remove_window()).ok();
        }
    }

    fn set_tooltip(&mut self, visible: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.tooltip_visible = visible;
        if let Some(tooltip) = self.tooltip.take() {
            tooltip
                .update(cx, |_, window, _| window.remove_window())
                .ok();
        }
        if !visible {
            return;
        }
        let options = WindowOptions {
            kind: WindowKind::AnchoredPopup(PopupOptions {
                parent: window.window_handle(),
                anchor_rect: HINT,
                anchor: PopupAnchor::Bottom,
                gravity: PopupGravity::Bottom,
                constraint_adjustment: PopupConstraintAdjustment::FLIP_Y
                    | PopupConstraintAdjustment::SLIDE_X,
                offset: point(px(0.), px(6.)),
                grab: false,
            }),
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(0.), px(0.)),
                size(px(200.), px(32.)),
            ))),
            titlebar: None,
            ..Default::default()
        };
        let tooltip = cx.open_window(options, |_, cx| cx.new(|_| Tooltip));
        cx.spawn(async move |this, cx| {
            let Ok(tooltip) = tooltip.await else {
                return;
            };
            this.update(cx, |this, cx| {
                if this.tooltip_visible {
                    this.tooltip = Some(tooltip.into());
                } else {
                    tooltip
                        .update(cx, |_, window, _| window.remove_window())
                        .ok();
                }
            })
            .ok();
        })
        .detach();
    }
}

impl Render for Example {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let parent = window.window_handle();
        let button = |bounds: Bounds<Pixels>, label: &'static str| {
            div()
                .absolute()
                .left(bounds.origin.x)
                .top(bounds.origin.y)
                .w(bounds.size.width)
                .h(bounds.size.height)
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .bg(rgb(0x3574f0))
                .child(label)
        };
        div()
            .size_full()
            .bg(rgb(0x1e1f22))
            .text_color(rgb(0xdfe1e5))
            .text_sm()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.close_menu(cx);
                    this.status = "Right-click anywhere for a context menu".into();
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.open_menu(
                        PopupOptions {
                            parent,
                            anchor_rect: Bounds::new(event.position, size(px(0.), px(0.))),
                            anchor: PopupAnchor::BottomRight,
                            gravity: PopupGravity::BottomRight,
                            constraint_adjustment: PopupConstraintAdjustment::FLIP_X
                                | PopupConstraintAdjustment::FLIP_Y
                                | PopupConstraintAdjustment::SLIDE_X
                                | PopupConstraintAdjustment::SLIDE_Y,
                            offset: point(px(0.), px(0.)),
                            grab: true,
                        },
                        cx,
                    );
                }),
            )
            .child(button(BUTTON, "Menu").id("menu").on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.open_menu(
                        PopupOptions {
                            parent,
                            anchor_rect: BUTTON,
                            anchor: PopupAnchor::BottomLeft,
                            gravity: PopupGravity::BottomRight,
                            constraint_adjustment: PopupConstraintAdjustment::FLIP_Y
                                | PopupConstraintAdjustment::SLIDE_X,
                            offset: point(px(0.), px(4.)),
                            grab: true,
                        },
                        cx,
                    );
                }),
            ))
            .child(button(HINT, "Hover me").id("hint").on_hover(
                cx.listener(|this, hovered, window, cx| this.set_tooltip(*hovered, window, cx)),
            ))
            .child(
                div()
                    .absolute()
                    .left(px(24.))
                    .top(px(80.))
                    .child(self.status.clone()),
            )
    }
}

const ITEMS: [&str; 3] = ["Cut", "Copy", "Paste"];

fn open_menu(popup: PopupOptions, cx: &mut App) -> Task<anyhow::Result<WindowHandle<Menu>>> {
    let options = WindowOptions {
        kind: WindowKind::AnchoredPopup(popup),
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.), px(0.)),
            size(MENU_WIDTH, ITEM_HEIGHT * ITEMS.len() as f32 + px(10.)),
        ))),
        titlebar: None,
        ..Default::default()
    };
    cx.open_window(options, move |window, cx| {
        cx.new(|cx| {
            let focus_handle = cx.focus_handle();
            window.focus(&focus_handle, cx);
            Menu {
                selected: None,
                focus_handle,
            }
        })
    })
}

struct Menu {
    selected: Option<usize>,
    focus_handle: FocusHandle,
}

impl Menu {
    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let rows = ITEMS.len();
        match event.keystroke.key.as_str() {
            "down" => self.selected = Some(self.selected.map_or(0, |index| (index + 1) % rows)),
            "up" => {
                self.selected = Some(
                    self.selected
                        .map_or(rows - 1, |index| (index + rows - 1) % rows),
                )
            }
            "enter" if self.selected.is_some() => window.remove_window(),
            "escape" => window.remove_window(),
            _ => return,
        }
        cx.notify();
    }
}

impl Render for Menu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .py_1()
            .when(draws_decorations(window), |menu| {
                menu.rounded_lg().border_1().border_color(rgb(0x43454a))
            })
            .bg(rgb(0x2b2d30))
            .text_color(rgb(0xdfe1e5))
            .text_sm()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::key_down))
            .children(ITEMS.iter().enumerate().map(|(index, label)| {
                div()
                    .id(index)
                    .h(ITEM_HEIGHT)
                    .px_3()
                    .flex()
                    .items_center()
                    .hover(|style| style.bg(rgb(0x2e436e)))
                    .when(self.selected == Some(index), |item| item.bg(rgb(0x2e436e)))
                    .on_click(|_, window, _| window.remove_window())
                    .child(*label)
            }))
    }
}

fn draws_decorations(window: &Window) -> bool {
    match window.window_decorations() {
        Decorations::Client { .. } => true,
        Decorations::Server => false,
    }
}

struct Tooltip;

impl Render for Tooltip {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .when(draws_decorations(window), |tooltip| {
                tooltip.rounded_md().border_1().border_color(rgb(0x4e5157))
            })
            .bg(rgb(0x393b40))
            .text_color(rgb(0xdfe1e5))
            .text_sm()
            .child("A popup without a grab")
    }
}

fn run_example() {
    application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(480.), px(320.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| {
                cx.new(|_| Example {
                    menu: None,
                    tooltip: None,
                    tooltip_visible: false,
                    status: "Right-click anywhere for a context menu".into(),
                })
            },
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
