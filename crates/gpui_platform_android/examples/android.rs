//! Native Android smoke application for GPUI.
//!
//! The activity is `dev.zed.gpui.GpuiActivity`, whose natives report the
//! insets and show the soft keyboard. It calls `android_main`, which hands its
//! app to the Android platform and then runs the same application entry point
//! as desktop GPUI apps. `examples/android/build-apk.sh` packages it.

#[cfg(target_os = "android")]
use std::ops::Range;

#[cfg(target_os = "android")]
use gpui::{
    App, Bounds, Context, Element, ElementId, ElementInputHandler, Entity, EntityInputHandler,
    FocusHandle, Focusable, GlobalElementId, LayoutId, MouseButton, MouseDownEvent, PaintQuad,
    Pixels, Point, ShapedLine, Style, TextInputConfiguration, TextRun, UTF16Selection,
    UnderlineStyle, Window, WindowOptions, div, fill, hsla, point, prelude::*, px, relative, rgb,
    rgba, size,
};

#[cfg(target_os = "android")]
struct AndroidExample {
    tap_count: usize,
    keyboard_shown: bool,
    text_field: Entity<TextField>,
}

#[cfg(target_os = "android")]
impl Render for AndroidExample {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let insets = window.insets();
        let safe = insets.safe_area;
        let insets_text = format!(
            "safe area {:.0}/{:.0}/{:.0}/{:.0}, keyboard {:.0}",
            f32::from(safe.top),
            f32::from(safe.right),
            f32::from(safe.bottom),
            f32::from(safe.left),
            f32::from(insets.ime.bottom),
        );
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_start()
            .gap_6()
            .pt(safe.top + px(48.))
            .pr(safe.right)
            .pb(safe.bottom)
            .pl(safe.left)
            .bg(rgb(0x101622))
            .text_color(rgb(0xf5f7ff))
            .child(div().text_3xl().child("GPUI on Android"))
            .child(div().id("insets").child(insets_text))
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
                    .id("keyboard-toggle")
                    .px_6()
                    .py_3()
                    .rounded_lg()
                    .bg(rgb(0x246bfd))
                    .text_xl()
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.keyboard_shown = !this.keyboard_shown;
                        if this.keyboard_shown {
                            window.request_virtual_keyboard();
                        } else {
                            window.dismiss_virtual_keyboard();
                        }
                        cx.notify();
                    }))
                    .child("Keyboard"),
            )
            .child(self.text_field.clone())
            .child(
                div()
                    .max_w(px(320.))
                    .text_center()
                    .child("Rust app in GpuiActivity, GPUI rendering"),
            )
    }
}

#[cfg(target_os = "android")]
const PLACEHOLDER: &str = "Type here";

/// A single-line field that the soft keyboard edits. It answers the platform's
/// text input queries and shows the text, the caret, the selection and the
/// composing text.
#[cfg(target_os = "android")]
struct TextField {
    focus_handle: FocusHandle,
    content: String,
    selected_range: Range<usize>,
    marked_range: Option<Range<usize>>,
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
}

#[cfg(target_os = "android")]
impl TextField {
    fn offset_to_utf16(&self, offset: usize) -> usize {
        self.content[..offset].encode_utf16().count()
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let (mut utf8, mut utf16) = (0, 0);
        for ch in self.content.chars() {
            if utf16 >= offset {
                break;
            }
            utf8 += ch.len_utf8();
            utf16 += ch.len_utf16();
        }
        utf8
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range.start)..self.offset_from_utf16(range.end)
    }

    /// The range an edit replaces: the given range, else the composing text, else the selection.
    fn edit_range(&self, range_utf16: Option<Range<usize>>) -> Range<usize> {
        range_utf16
            .map(|range| self.range_from_utf16(&range))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone())
    }

    fn on_mouse_down(&mut self, _: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        window.request_virtual_keyboard();
    }
}

#[cfg(target_os = "android")]
impl EntityInputHandler for TextField {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: false,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_range = self.range_from_utf16(&range_utf16);
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.content.encode_utf16().count())
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.edit_range(range_utf16);
        self.content.replace_range(range.clone(), new_text);
        let caret = range.start + new_text.len();
        self.selected_range = caret..caret;
        self.marked_range = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.edit_range(range_utf16);
        self.content.replace_range(range.clone(), new_text);
        let inserted = new_text.len();
        self.marked_range = (inserted > 0).then(|| range.start..range.start + inserted);
        self.selected_range = match new_selected_range_utf16 {
            Some(selected) => {
                let start = self.offset_to_utf16(range.start);
                let units = new_text.encode_utf16().count();
                self.range_from_utf16(
                    &(start + selected.start.min(units)..start + selected.end.min(units)),
                )
            }
            None => range.start + inserted..range.start + inserted,
        };
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.last_layout.as_ref()?;
        if &*layout.text != self.content.as_str() {
            return None;
        }
        let range = self.range_from_utf16(&range_utf16);
        Some(Bounds::from_corners(
            point(
                bounds.left() + layout.x_for_index(range.start),
                bounds.top(),
            ),
            point(
                bounds.left() + layout.x_for_index(range.end),
                bounds.bottom(),
            ),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let line_point = self.last_bounds?.localize(&point)?;
        let layout = self.last_layout.as_ref()?;
        if &*layout.text != self.content.as_str() {
            return None;
        }
        Some(self.offset_to_utf16(layout.closest_index_for_x(line_point.x)))
    }

    fn text_input_configuration(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> TextInputConfiguration {
        TextInputConfiguration {
            suggestions: true,
            ..TextInputConfiguration::default()
        }
    }
}

#[cfg(target_os = "android")]
impl Focusable for TextField {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

#[cfg(target_os = "android")]
impl Render for TextField {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.range_to_utf16(&self.selected_range);
        let marked = self.marked_range.as_ref().map_or_else(
            || "none".to_string(),
            |range| {
                let range = self.range_to_utf16(range);
                format!("{}..{}", range.start, range.end)
            },
        );
        let debug = format!(
            "text=\"{}\" sel={}..{} marked={marked}",
            self.content, selected.start, selected.end
        );
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .track_focus(&self.focus_handle)
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
                    .w_full()
                    .h(px(48.))
                    .px_3()
                    .flex()
                    .items_center()
                    .rounded_md()
                    .bg(rgb(0xffffff))
                    .text_color(rgb(0x101622))
                    .text_xl()
                    .child(TextElement { input: cx.entity() }),
            )
            .child(div().text_sm().child(debug))
    }
}

#[cfg(target_os = "android")]
struct TextElement {
    input: Entity<TextField>,
}

#[cfg(target_os = "android")]
struct TextPrepaint {
    line: Option<ShapedLine>,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
}

#[cfg(target_os = "android")]
impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = TextPrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> TextPrepaint {
        let field = self.input.read(cx);
        let content = field.content.clone();
        let selected = field.selected_range.clone();
        let marked = field.marked_range.clone();
        let style = window.text_style();

        let showing_text = !content.is_empty();
        let (text, color) = if showing_text {
            (content, style.color)
        } else {
            (PLACEHOLDER.to_string(), hsla(0., 0., 0., 0.35))
        };
        let base = TextRun {
            len: text.len(),
            font: style.font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = match marked.filter(|_| showing_text) {
            Some(marked) => [
                TextRun {
                    len: marked.start,
                    ..base.clone()
                },
                TextRun {
                    len: marked.end - marked.start,
                    underline: Some(UnderlineStyle {
                        color: Some(color),
                        thickness: px(1.),
                        wavy: false,
                    }),
                    ..base.clone()
                },
                TextRun {
                    len: text.len() - marked.end,
                    ..base
                },
            ]
            .into_iter()
            .filter(|run| run.len > 0)
            .collect(),
            None => vec![base],
        };

        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(text.into(), font_size, &runs, None);

        let (selection, cursor) = if selected.is_empty() {
            let caret = bounds.left() + line.x_for_index(selected.start);
            (
                None,
                Some(fill(
                    Bounds::new(
                        point(caret, bounds.top()),
                        size(px(2.), bounds.bottom() - bounds.top()),
                    ),
                    gpui::blue(),
                )),
            )
        } else {
            (
                Some(fill(
                    Bounds::from_corners(
                        point(
                            bounds.left() + line.x_for_index(selected.start),
                            bounds.top(),
                        ),
                        point(
                            bounds.left() + line.x_for_index(selected.end),
                            bounds.bottom(),
                        ),
                    ),
                    rgba(0x3311ff30),
                )),
                None,
            )
        };
        TextPrepaint {
            line: Some(line),
            cursor,
            selection,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        prepaint: &mut TextPrepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        if let Some(selection) = prepaint.selection.take() {
            window.paint_quad(selection);
        }
        if let Some(line) = prepaint.line.take() {
            if let Err(error) = line.paint(
                bounds.origin,
                window.line_height(),
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            ) {
                log::error!("painting the text field failed: {error}");
            }
            self.input.update(cx, |field, _| {
                field.last_layout = Some(line);
                field.last_bounds = Some(bounds);
            });
        }
        if focus_handle.is_focused(window)
            && let Some(cursor) = prepaint.cursor.take()
        {
            window.paint_quad(cursor);
        }
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: android_activity::AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("gpui_android_example"),
    );
    gpui_platform_android::init(app);
    gpui_platform::application().run(|cx| {
        cx.open_window(WindowOptions::default(), |_, cx| {
            cx.new(|cx| AndroidExample {
                tap_count: 0,
                keyboard_shown: false,
                text_field: cx.new(|cx| TextField {
                    focus_handle: cx.focus_handle(),
                    content: String::new(),
                    selected_range: 0..0,
                    marked_range: None,
                    last_layout: None,
                    last_bounds: None,
                }),
            })
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
