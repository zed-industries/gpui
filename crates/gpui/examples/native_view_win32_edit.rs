//! Shows a Win32 edit control composited into a GPUI window on Windows.
//!
//! Things to try:
//! - Type in the edit control, then click the button on the card that overlaps it.
//!   The button takes the click, and the control keeps its text and caret.
//! - Press `ctrl-shift-p` while typing in the control. The binding is reserved, so it
//!   hides and shows the card whatever the control does with keys.
//! - Click the bar at the top, which takes keyboard input from the control, then
//!   click back into the control.
//! - Resize the window. The controls follow their elements.
//!
//! A second, smaller edit control is painted after the first, so it shows above
//! it, and its element is larger than the box that clips it.

#[cfg(target_os = "windows")]
#[path = "example_support/fonts.rs"]
mod example_support;

#[cfg(target_os = "windows")]
mod example {
    use gpui::{
        App, Context, FocusHandle, Focusable as _, KeyBinding, NativeView, TaskExt as _, Window,
        WindowOptions, actions, div, prelude::*, px, rgb, rgba,
    };
    use std::ptr::NonNull;
    use windows::{
        Win32::{
            Foundation::COLORREF,
            UI::WindowsAndMessaging::{
                CreateWindowExW, ES_AUTOVSCROLL, ES_MULTILINE, ES_WANTRETURN, LWA_ALPHA,
                SetLayeredWindowAttributes, WINDOW_STYLE, WS_EX_LAYERED, WS_POPUP,
            },
        },
        core::{PCWSTR, w},
    };

    actions!(native_view_win32_edit_example, [ToggleCard]);

    struct Example {
        edit: NativeView,
        note: NativeView,
        bar_focus: FocusHandle,
        shows_card: bool,
        clicks: usize,
    }

    fn edit_control(text: PCWSTR, window: &mut Window, cx: &mut App) -> NativeView {
        let style = WS_POPUP | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32);
        // A GPUI window has no surface for its child windows to paint on, so a
        // control that paints with GDI needs one of its own, which a layered
        // window has. A window that presents a swap chain doesn't.
        //
        // SAFETY: This creates a window of a system class from static strings,
        // on the thread that runs the app. It has no parent yet, and stays
        // hidden until GPUI shows it.
        let edit = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED,
                w!("EDIT"),
                text,
                style,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )
        }
        .expect("creating the edit control");
        // SAFETY: The edit control is live and layered.
        unsafe { SetLayeredWindowAttributes(edit, COLORREF(0), 255, LWA_ALPHA) }
            .expect("making the edit control opaque");
        let edit = NonNull::new(edit.0).expect("the edit control has a handle");
        // SAFETY: The handle is the live edit control, which this thread created.
        unsafe { NativeView::new(edit, window, cx) }
            .expect("this example needs DirectComposition, which composites native views")
    }

    impl Example {
        fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
            let edit = edit_control(
                w!("A Win32 edit control, beneath GPUI's content.\r\n\r\nType here."),
                window,
                cx,
            );
            let note = edit_control(
                w!("A second control, above the first and clipped by its box."),
                window,
                cx,
            );
            edit.reserve_action::<ToggleCard>();
            edit.set_background(rgb(0xffffff), cx);
            window.focus(&edit.focus_handle(cx), cx);

            Self {
                edit,
                note,
                bar_focus: cx.focus_handle(),
                shows_card: true,
                clicks: 0,
            }
        }
    }

    impl Render for Example {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let keyboard_input = if self.edit.focus_handle(cx).is_focused(window)
                || self.note.focus_handle(cx).is_focused(window)
            {
                "an edit control"
            } else {
                "GPUI"
            };
            div()
                .size_full()
                .flex()
                .flex_col()
                .bg(rgb(0x202428))
                .text_color(rgb(0xdddddd))
                .on_action(cx.listener(|this, _: &ToggleCard, _, cx| {
                    this.shows_card = !this.shows_card;
                    cx.notify();
                }))
                .child(
                    div()
                        .id("bar")
                        .track_focus(&self.bar_focus)
                        .p(px(8.))
                        .child(format!(
                            "Keyboard input is with {keyboard_input}. ctrl-shift-p toggles the card."
                        )),
                )
                .child(
                    div()
                        .flex_1()
                        .m(px(16.))
                        .relative()
                        .child(self.edit.clone())
                        .child(
                            div()
                                .absolute()
                                .left(px(24.))
                                .bottom(px(24.))
                                .w(px(220.))
                                .h(px(72.))
                                .overflow_hidden()
                                .child(div().w(px(320.)).h(px(120.)).child(self.note.clone())),
                        )
                        .when(self.shows_card, |this| {
                            this.child(
                                div()
                                    .absolute()
                                    .top(px(48.))
                                    .right(px(-8.))
                                    .w(px(280.))
                                    .p(px(12.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.))
                                    .rounded(px(8.))
                                    .bg(rgba(0x2d6cdfd0))
                                    .occlude()
                                    .child("GPUI draws this card over the edit control.")
                                    .child(
                                        div()
                                            .id("button")
                                            .px(px(8.))
                                            .py(px(4.))
                                            .rounded(px(4.))
                                            .bg(rgb(0x14315f))
                                            .hover(|style| style.bg(rgb(0x1d4687)))
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.clicks += 1;
                                                cx.notify();
                                            }))
                                            .child(format!("Clicked {} times", self.clicks)),
                                    ),
                            )
                        }),
                )
        }
    }

    pub(crate) fn run() {
        gpui_platform::application().run(|cx: &mut App| {
            if !crate::example_support::load_fonts(cx) {
                return;
            }
            cx.bind_keys([KeyBinding::new("ctrl-shift-p", ToggleCard, None)]);
            cx.open_window(WindowOptions::default(), |window, cx| {
                cx.new(|cx| Example::new(window, cx))
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
    }
}

#[cfg(target_os = "windows")]
fn main() {
    example::run();
}

#[cfg(not(target_os = "windows"))]
fn main() {
    eprintln!("This example shows a Win32 control, so it only runs on Windows.");
}
