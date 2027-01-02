#![cfg_attr(target_family = "wasm", no_main)]

#[path = "example_support/fonts.rs"]
mod example_support;

use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, ClipboardKind, Context, CursorStyle, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, FocusHandle, Focusable, Font, GlobalElementId,
    Hsla, KeyBinding, Keystroke, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PaintQuad, Pixels, Point, ShapedLine, SharedString, Style, TextRun,
    UTF16Selection, UnderlineStyle, Window, WindowBounds, WindowOptions, actions, black, div, fill,
    hsla, opaque_grey, point, prelude::*, px, relative, rgb, rgba, size, white, yellow,
};
use gpui_platform::application;
use unicode_segmentation::*;

actions!(
    text_input,
    [
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        SelectAll,
        Home,
        End,
        Paste,
        Cut,
        Copy,
        Quit,
    ]
);

#[cfg(target_os = "macos")]
actions!(text_input, [ShowCharacterPalette]);

struct TextInput {
    focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    last_layout: Option<InputLine>,
    last_bounds: Option<Bounds<Pixels>>,
    visual_caret_x: Option<Pixels>,
    is_selecting: bool,
}

struct InputLine {
    shaped: ShapedLine,
    font: Font,
}

impl TextInput {
    fn left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        let (offset, caret_x) = if self.selected_range.is_empty() {
            self.visual_neighbor_position(false)
        } else {
            self.visual_selection_edge(false)
        };
        self.move_to_with_visual_x(offset, caret_x, window, cx);
    }

    fn right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        let (offset, caret_x) = if self.selected_range.is_empty() {
            self.visual_neighbor_position(true)
        } else {
            self.visual_selection_edge(true)
        };
        self.move_to_with_visual_x(offset, caret_x, window, cx);
    }

    fn select_left(&mut self, _: &SelectLeft, window: &mut Window, cx: &mut Context<Self>) {
        let (offset, caret_x) = self.visual_neighbor_position(false);
        self.select_to_with_visual_x(offset, caret_x, window, cx);
    }

    fn select_right(&mut self, _: &SelectRight, window: &mut Window, cx: &mut Context<Self>) {
        let (offset, caret_x) = self.visual_neighbor_position(true);
        self.select_to_with_visual_x(offset, caret_x, window, cx);
    }

    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
        self.select_to(self.content.len(), window, cx)
    }

    fn home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
    }

    fn end(&mut self, _: &End, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), window, cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let Some(range) = self.visual_deletion_range(false) else {
                window.play_system_bell();
                return;
            };
            self.selected_range = range;
            self.selection_reversed = false;
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let Some(range) = self.visual_deletion_range(true) else {
                window.play_system_bell();
                return;
            };
            self.selected_range = range;
            self.selection_reversed = false;
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_selecting = true;
        window.request_virtual_keyboard();

        let (offset, caret_x) = self.caret_for_mouse_position(event.position);
        if event.modifiers.shift {
            self.select_to_with_visual_x(offset, Some(caret_x), window, cx);
        } else {
            self.move_to_with_visual_x(offset, Some(caret_x), window, cx)
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_selecting {
            let (offset, caret_x) = self.caret_for_mouse_position(event.position);
            self.select_to_with_visual_x(offset, Some(caret_x), window, cx);
        }
    }

    #[cfg(target_os = "macos")]
    fn show_character_palette(
        &mut self,
        _: &ShowCharacterPalette,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        window.show_character_palette();
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx
            .read_clipboard(ClipboardKind::Standard)
            .and_then(|item| item.text())
        {
            self.replace_text_in_range(None, &text.replace("\n", " "), window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            cx.write_clipboard(
                ClipboardKind::Standard,
                ClipboardItem::new_string(self.content[self.selected_range.clone()].to_string()),
            );
        }
    }
    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            cx.write_clipboard(
                ClipboardKind::Standard,
                ClipboardItem::new_string(self.content[self.selected_range.clone()].to_string()),
            );
            self.replace_text_in_range(None, "", window, cx)
        }
    }

    fn move_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        self.move_to_with_visual_x(offset, None, window, cx);
    }

    fn move_to_with_visual_x(
        &mut self,
        offset: usize,
        visual_x: Option<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        self.visual_caret_x = visual_x;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify()
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn visual_neighbor_from(
        &self,
        cursor: usize,
        visual_x: Option<Pixels>,
        toward_right: bool,
    ) -> (usize, Option<Pixels>) {
        if let Some(line) = self.last_layout.as_ref().map(|line| &line.shaped)
            && line.text == self.content
        {
            let current_x = visual_x.unwrap_or_else(|| line.caret_x_for_index(cursor));
            if let Some((offset, x)) =
                line.visual_neighbor_for_caret(cursor, current_x, toward_right)
            {
                return (offset, Some(x));
            }
            let offset = line.visual_neighbor_index(cursor, toward_right);
            if offset != cursor {
                return (offset, Some(line.caret_x_for_index(offset)));
            }
            return (cursor, Some(current_x));
        }
        let offset = if toward_right {
            self.next_boundary(cursor)
        } else {
            self.previous_boundary(cursor)
        };
        (offset, None)
    }

    fn visual_neighbor_position(&self, toward_right: bool) -> (usize, Option<Pixels>) {
        self.visual_neighbor_from(self.cursor_offset(), self.visual_caret_x, toward_right)
    }

    fn visual_deletion_range(&self, toward_right: bool) -> Option<Range<usize>> {
        let cursor = self.cursor_offset();
        if let Some(line) = self.last_layout.as_ref().map(|line| &line.shaped)
            && line.text == self.content
        {
            let current_x = self
                .visual_caret_x
                .unwrap_or_else(|| line.caret_x_for_index(cursor));
            if let Some(range) =
                line.adjacent_grapheme_range_for_caret(cursor, current_x, toward_right)
            {
                return Some(range);
            }
            if line
                .visual_neighbor_for_caret(cursor, current_x, toward_right)
                .is_some()
            {
                return None;
            }
            let next = line.visual_neighbor_index(cursor, toward_right);
            return (next != cursor).then(|| next.min(cursor)..next.max(cursor));
        }
        let next = if toward_right {
            self.next_boundary(cursor)
        } else {
            self.previous_boundary(cursor)
        };
        (next != cursor).then(|| next.min(cursor)..next.max(cursor))
    }

    fn visual_selection_edge(&self, toward_right: bool) -> (usize, Option<Pixels>) {
        let Some(line) = self
            .last_layout
            .as_ref()
            .map(|line| &line.shaped)
            .filter(|line| line.text == self.content)
        else {
            return (
                if toward_right {
                    self.selected_range.end
                } else {
                    self.selected_range.start
                },
                None,
            );
        };
        let spans = selection_spans(line, self.selected_range.clone());
        let edge_x = if toward_right {
            spans
                .iter()
                .map(|span| span.end)
                .max_by(|a, b| a.partial_cmp(b).unwrap())
        } else {
            spans
                .iter()
                .map(|span| span.start)
                .min_by(|a, b| a.partial_cmp(b).unwrap())
        }
        .unwrap_or_else(|| {
            if toward_right {
                line.caret_x_for_index(self.selected_range.end)
            } else {
                line.caret_x_for_index(self.selected_range.start)
            }
        });
        let (offset, caret_x) = line.closest_caret_stop_for_x(edge_x);
        (offset, Some(caret_x))
    }

    fn caret_for_mouse_position(&self, position: Point<Pixels>) -> (usize, Pixels) {
        if self.content.is_empty() {
            return (0, Pixels::ZERO);
        }

        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return (0, Pixels::ZERO);
        };
        if position.y < bounds.top() {
            return (0, line.shaped.caret_x_for_index(0));
        }
        if position.y > bounds.bottom() {
            return (
                self.content.len(),
                line.shaped.caret_x_for_index(self.content.len()),
            );
        }
        line.shaped
            .closest_caret_stop_for_x(position.x - bounds.left())
    }

    fn select_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        self.select_to_with_visual_x(offset, None, window, cx);
    }

    fn select_to_with_visual_x(
        &mut self,
        offset: usize,
        visual_x: Option<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.selection_reversed {
            self.selected_range.start = offset
        } else {
            self.selected_range.end = offset
        };
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        self.visual_caret_x = visual_x;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify()
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;

        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }

        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;

        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }

        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .rev()
            .find_map(|(idx, _)| (idx < offset).then_some(idx))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(idx, _)| (idx > offset).then_some(idx))
            .unwrap_or(self.content.len())
    }

    fn reset(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.content = "".into();
        self.selected_range = 0..0;
        self.selection_reversed = false;
        self.marked_range = None;
        self.last_layout = None;
        self.last_bounds = None;
        self.visual_caret_x = None;
        self.is_selecting = false;
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn text_runs(&self, len: usize, font: Font, color: Hsla) -> Vec<TextRun> {
        let run = TextRun {
            len,
            font,
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let Some(marked_range) = &self.marked_range else {
            return vec![run];
        };
        [
            TextRun {
                len: marked_range.start,
                ..run.clone()
            },
            TextRun {
                len: marked_range.end - marked_range.start,
                underline: Some(UnderlineStyle {
                    color: Some(color),
                    thickness: px(1.0),
                    wavy: false,
                }),
                ..run.clone()
            },
            TextRun {
                len: len - marked_range.end,
                ..run
            },
        ]
        .into_iter()
        .filter(|run| run.len > 0)
        .collect()
    }
}

impl EntityInputHandler for TextInput {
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
            reversed: self.selection_reversed,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_range = self.range_from_utf16(&range_utf16);
        self.selection_reversed = false;
        self.visual_caret_x = None;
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
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());

        self.content =
            (self.content[0..range.start].to_owned() + new_text + &self.content[range.end..])
                .into();
        self.selected_range = range.start + new_text.len()..range.start + new_text.len();
        self.selection_reversed = false;
        self.visual_caret_x = None;
        self.marked_range.take();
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
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());

        self.content =
            (self.content[0..range.start].to_owned() + new_text + &self.content[range.end..])
                .into();
        if !new_text.is_empty() {
            self.marked_range = Some(range.start..range.start + new_text.len());
        } else {
            self.marked_range = None;
        }
        let insertion_start_utf16 = self.offset_to_utf16(range.start);
        let inserted_length_utf16 = new_text.encode_utf16().count();
        self.selected_range = new_selected_range_utf16
            .map(|selected| {
                self.range_from_utf16(
                    &(insertion_start_utf16 + selected.start.min(inserted_length_utf16)
                        ..insertion_start_utf16 + selected.end.min(inserted_length_utf16)),
                )
            })
            .unwrap_or_else(|| range.start + new_text.len()..range.start + new_text.len());
        self.selection_reversed = false;
        self.visual_caret_x = None;

        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        if self.content.is_empty() {
            return Some(Bounds::new(bounds.origin, size(px(0.), bounds.size.height)));
        }

        let InputLine { shaped, font } = self.last_layout.as_ref()?;
        // An IME can request bounds after changing the text, before the next paint.
        let refreshed_layout;
        let layout: &ShapedLine = if shaped.text == self.content {
            shaped
        } else {
            let runs = self.text_runs(self.content.len(), font.clone(), black());
            refreshed_layout = window.text_system().shape_line(
                self.content.clone(),
                shaped.font_size,
                &runs,
                None,
            );
            &refreshed_layout
        };
        let range = self.range_from_utf16(&range_utf16);
        // Mixed-direction ranges can be disjoint; report the box around them.
        let spans = selection_spans(layout, range);
        let start = spans.iter().map(|span| span.start).reduce(Pixels::min)?;
        let end = spans.iter().map(|span| span.end).reduce(Pixels::max)?;
        Some(Bounds::from_corners(
            point(bounds.left() + start, bounds.top()),
            point(bounds.left() + end, bounds.bottom()),
        ))
    }

    fn selection_bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        if self.content.is_empty() {
            return vec![Bounds::new(bounds.origin, size(px(0.), bounds.size.height))];
        }

        let Some(InputLine { shaped, font }) = self.last_layout.as_ref() else {
            return Vec::new();
        };
        // An IME can request selection geometry after changing the text, before paint.
        let refreshed_layout;
        let layout: &ShapedLine = if shaped.text == self.content {
            shaped
        } else {
            let runs = self.text_runs(self.content.len(), font.clone(), black());
            refreshed_layout = window.text_system().shape_line(
                self.content.clone(),
                shaped.font_size,
                &runs,
                None,
            );
            &refreshed_layout
        };
        let range = self.range_from_utf16(&range_utf16);
        selection_spans(layout, range)
            .into_iter()
            .map(|span| {
                Bounds::from_corners(
                    point(bounds.left() + span.start, bounds.top()),
                    point(bounds.left() + span.end, bounds.bottom()),
                )
            })
            .collect()
    }

    fn character_index_for_point(
        &mut self,
        point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let line_point = self.last_bounds?.localize(&point)?;
        let last_layout = &self.last_layout.as_ref()?.shaped;

        if last_layout.text != self.content {
            return None;
        }
        let (utf8_index, caret_x) = last_layout.closest_caret_stop_for_x(line_point.x);
        self.visual_caret_x = Some(caret_x);
        Some(self.offset_to_utf16(utf8_index))
    }
}

/// The visual x spans covering a byte range, in either text direction.
fn selection_spans(line: &ShapedLine, range: Range<usize>) -> Vec<Range<Pixels>> {
    if !range.is_empty()
        && let Some(spans) = line.bidi_x_ranges_for_range(range.clone())
        && !spans.is_empty()
    {
        return spans;
    }
    let start = line.caret_x_for_index(range.start);
    let end = line.caret_x_for_index(range.end);
    vec![start.min(end)..start.max(end)]
}

struct TextElement {
    input: Entity<TextInput>,
}

struct PrepaintState {
    line: Option<InputLine>,
    cursor: Option<PaintQuad>,
    selection: Vec<PaintQuad>,
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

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
    ) -> (LayoutId, Self::RequestLayoutState) {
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
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let content = input.content.clone();
        let selected_range = input.selected_range.clone();
        let cursor = input.cursor_offset();
        let style = window.text_style();

        let (display_text, text_color) = if content.is_empty() {
            (input.placeholder.clone(), hsla(0., 0., 0., 0.2))
        } else {
            (content, style.color)
        };

        let font = style.font();
        let runs = input.text_runs(display_text.len(), font.clone(), text_color);
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(display_text, font_size, &runs, None);

        let cursor_pos = if line.text == input.content {
            input
                .visual_caret_x
                .unwrap_or_else(|| line.caret_x_for_index(cursor))
        } else {
            line.caret_x_for_index(cursor)
        };
        let (selection, cursor) = if selected_range.is_empty() {
            (
                Vec::new(),
                Some(fill(
                    Bounds::new(
                        point(bounds.left() + cursor_pos, bounds.top()),
                        size(px(2.), bounds.bottom() - bounds.top()),
                    ),
                    gpui::blue(),
                )),
            )
        } else {
            let quads = selection_spans(&line, selected_range)
                .into_iter()
                .map(|span| {
                    fill(
                        Bounds::from_corners(
                            point(bounds.left() + span.start, bounds.top()),
                            point(bounds.left() + span.end, bounds.bottom()),
                        ),
                        rgba(0x3311ff30),
                    )
                })
                .collect();
            (quads, None)
        };
        PrepaintState {
            line: Some(InputLine { shaped: line, font }),
            cursor,
            selection,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        for selection in prepaint.selection.drain(..) {
            window.paint_quad(selection)
        }
        let layout = prepaint.line.take().unwrap();
        layout
            .shaped
            .paint(
                bounds.origin,
                window.line_height(),
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            )
            .unwrap();

        if focus_handle.is_focused(window)
            && let Some(cursor) = prepaint.cursor.take()
        {
            window.paint_quad(cursor);
        }

        self.input.update(cx, |input, _cx| {
            input.last_layout = Some(layout);
            input.last_bounds = Some(bounds);
        });
    }
}

impl Render for TextInput {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let input = div()
            .flex()
            .key_context("TextInput")
            .track_focus(&self.focus_handle(cx))
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end));
        #[cfg(target_os = "macos")]
        let input = input.on_action(cx.listener(Self::show_character_palette));
        input
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .bg(rgb(0xeeeeee))
            .line_height(px(30.))
            .text_size(px(24.))
            .child(
                div()
                    .h(px(30. + 4. * 2.))
                    .w_full()
                    .p(px(4.))
                    .bg(white())
                    .child(TextElement { input: cx.entity() }),
            )
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

struct InputExample {
    text_input: Entity<TextInput>,
    recent_keystrokes: Vec<Keystroke>,
    focus_handle: FocusHandle,
}

impl Focusable for InputExample {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl InputExample {
    fn on_reset_click(&mut self, _: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.recent_keystrokes.clear();
        self.text_input
            .update(cx, |text_input, cx| text_input.reset(window, cx));
        cx.notify();
    }
}

impl Render for InputExample {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .bg(rgb(0xaaaaaa))
            .track_focus(&self.focus_handle(cx))
            .flex()
            .flex_col()
            .size_full()
            .child(
                div()
                    .bg(white())
                    .border_b_1()
                    .border_color(black())
                    .flex()
                    .flex_row()
                    .justify_between()
                    .child(format!("Keyboard {}", cx.keyboard_layout().name()))
                    .child(
                        div()
                            .border_1()
                            .border_color(black())
                            .px_2()
                            .bg(yellow())
                            .child("Reset")
                            .hover(|style| {
                                style
                                    .bg(yellow().blend(opaque_grey(0.5, 0.5)))
                                    .cursor_pointer()
                            })
                            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_reset_click)),
                    ),
            )
            .child(self.text_input.clone())
            .children(self.recent_keystrokes.iter().rev().map(|ks| {
                format!(
                    "{:} {}",
                    ks.unparse(cx.platform_info().os),
                    if let Some(key_char) = ks.key_char.as_ref() {
                        format!("-> {:?}", key_char)
                    } else {
                        "".to_owned()
                    }
                )
            }))
    }
}

fn run_example() {
    application().run(|cx: &mut App| {
        if !example_support::load_fonts(cx) {
            return;
        }
        let bounds = Bounds::centered(None, size(px(300.0), px(300.0)), cx);
        cx.bind_keys([
            KeyBinding::new("backspace", Backspace, None),
            KeyBinding::new("delete", Delete, None),
            KeyBinding::new("left", Left, None),
            KeyBinding::new("right", Right, None),
            KeyBinding::new("shift-left", SelectLeft, None),
            KeyBinding::new("shift-right", SelectRight, None),
            KeyBinding::new("cmd-a", SelectAll, None),
            KeyBinding::new("cmd-v", Paste, None),
            KeyBinding::new("cmd-c", Copy, None),
            KeyBinding::new("cmd-x", Cut, None),
            KeyBinding::new("home", Home, None),
            KeyBinding::new("end", End, None),
            #[cfg(target_os = "macos")]
            KeyBinding::new("ctrl-cmd-space", ShowCharacterPalette, None),
        ]);

        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| {
                let text_input = cx.new(|cx| TextInput {
                    focus_handle: cx.focus_handle(),
                    content: "".into(),
                    placeholder: "Type here...".into(),
                    selected_range: 0..0,
                    selection_reversed: false,
                    marked_range: None,
                    last_layout: None,
                    last_bounds: None,
                    visual_caret_x: None,
                    is_selecting: false,
                });
                cx.new(|cx| InputExample {
                    text_input,
                    recent_keystrokes: vec![],
                    focus_handle: cx.focus_handle(),
                })
            },
        );
        cx.spawn(async move |cx| {
            let window = opening.await?;
            cx.update(|cx| {
                let view = window.update(cx, |_, _, cx| cx.entity())?;
                cx.observe_keystrokes(move |ev, _, cx| {
                    view.update(cx, |view, cx| {
                        view.recent_keystrokes.push(ev.keystroke.clone());
                        cx.notify();
                    })
                })
                .detach();
                cx.on_keyboard_layout_change(move |cx| {
                    if let Err(error) = window.update(cx, |_, _, cx| cx.notify()) {
                        log::error!(
                            "Failed to notify window after keyboard layout change: {error:#}"
                        );
                    }
                })
                .detach();

                window.update(cx, |view, window, cx| {
                    window.focus(&view.text_input.focus_handle(cx), cx);
                    cx.activate(true);
                })?;
                anyhow::Ok(())
            })
        })
        .detach_and_log_err(cx);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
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

#[cfg(test)]
#[cfg(feature = "test-support")]
mod tests {
    use super::*;
    use gpui::{PlatformWindow, TestAppContext};

    fn input(content: &'static str, cx: &mut Context<TextInput>) -> TextInput {
        TextInput {
            focus_handle: cx.focus_handle(),
            content: content.into(),
            placeholder: "".into(),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_layout: None,
            last_bounds: None,
            visual_caret_x: None,
            is_selecting: false,
        }
    }

    #[gpui::test]
    fn horizontal_keyboard_navigation_follows_visual_rtl_order(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, cx| input("אבג", cx));
        window
            .update(cx, |input, window, cx| {
                let style = window.text_style();
                let font = style.font();
                let runs = input.text_runs(input.content.len(), font.clone(), style.color);
                let shaped = window.text_system().shape_line(
                    input.content.clone(),
                    style.font_size.to_pixels(window.rem_size()),
                    &runs,
                    None,
                );
                input.last_layout = Some(InputLine { shaped, font });

                input.move_to(0, window, cx);
                input.left(&Left, window, cx);
                assert_eq!(input.cursor_offset(), 2);
                input.right(&Right, window, cx);
                assert_eq!(input.cursor_offset(), 0);

                input.selected_range = 0..4;
                input.selection_reversed = false;
                input.visual_caret_x = None;
                input.left(&Left, window, cx);
                assert_eq!(input.cursor_offset(), 4);
                input.selected_range = 0..4;
                input.selection_reversed = false;
                input.right(&Right, window, cx);
                assert_eq!(input.cursor_offset(), 0);
            })
            .unwrap();
    }

    #[gpui::test]
    fn mixed_direction_keyboard_navigation_preserves_caret_affinity(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, cx| input("a אב b", cx));
        window
            .update(cx, |input, window, cx| {
                let style = window.text_style();
                let font = style.font();
                let runs = input.text_runs(input.content.len(), font.clone(), style.color);
                let shaped = window.text_system().shape_line(
                    input.content.clone(),
                    style.font_size.to_pixels(window.rem_size()),
                    &runs,
                    None,
                );
                input.last_layout = Some(InputLine { shaped, font });
                let line = input.last_layout.as_ref().unwrap().shaped.clone();
                input.move_to(0, window, cx);

                let mut expected = Vec::new();
                let mut caret = (0, line.caret_x_for_index(0));
                while let Some(next) = line.visual_neighbor_for_caret(caret.0, caret.1, true) {
                    expected.push(next);
                    caret = next;
                    assert!(
                        expected.len() < 32,
                        "visual caret navigation must terminate"
                    );
                }
                assert!(expected.iter().enumerate().any(|(index, stop)| {
                    expected
                        .iter()
                        .skip(index + 1)
                        .any(|other| stop.0 == other.0 && stop.1 != other.1)
                }));

                for (expected_offset, expected_x) in &expected {
                    input.right(&Right, window, cx);
                    assert_eq!(input.cursor_offset(), *expected_offset);
                    assert_eq!(input.visual_caret_x, Some(*expected_x));
                }
                let initial_caret = (0, line.caret_x_for_index(0));
                let mut expected_left = Vec::new();
                let mut caret = *expected.last().expect("the line has visual caret stops");
                while let Some(previous) = line.visual_neighbor_for_caret(caret.0, caret.1, false) {
                    expected_left.push(previous);
                    caret = previous;
                    assert!(
                        expected_left.len() < 32,
                        "visual caret navigation must terminate"
                    );
                }
                for (expected_offset, expected_x) in expected_left {
                    input.left(&Left, window, cx);
                    assert_eq!(input.cursor_offset(), expected_offset);
                    assert_eq!(input.visual_caret_x, Some(expected_x));
                }
                input.left(&Left, window, cx);
                assert_eq!(input.cursor_offset(), initial_caret.0);
                assert_eq!(input.visual_caret_x, Some(initial_caret.1));
            })
            .unwrap();
    }

    #[gpui::test]
    fn mixed_direction_deletion_removes_the_adjacent_visual_grapheme(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, cx| input("a אב b", cx));
        window
            .update(cx, |input, window, cx| {
                let style = window.text_style();
                let font = style.font();
                let runs = input.text_runs(input.content.len(), font.clone(), style.color);
                let shaped = window.text_system().shape_line(
                    input.content.clone(),
                    style.font_size.to_pixels(window.rem_size()),
                    &runs,
                    None,
                );
                input.last_layout = Some(InputLine { shaped, font });
                let line = input.last_layout.as_ref().unwrap().shaped.clone();
                let after_ltr_space = line
                    .visual_neighbor_for_caret(1, line.caret_x_for_index(1), true)
                    .expect("the space has a visual trailing caret");
                assert_eq!(after_ltr_space.0, 2);

                input.move_to_with_visual_x(2, Some(after_ltr_space.1), window, cx);
                input.delete(&Delete, window, cx);
                assert_eq!(input.content, "a א b");

                input.content = "a אב b".into();
                let style = window.text_style();
                let font = style.font();
                let runs = input.text_runs(input.content.len(), font.clone(), style.color);
                let shaped = window.text_system().shape_line(
                    input.content.clone(),
                    style.font_size.to_pixels(window.rem_size()),
                    &runs,
                    None,
                );
                input.last_layout = Some(InputLine { shaped, font });
                let line = input.last_layout.as_ref().unwrap().shaped.clone();
                let after_ltr_space = line
                    .visual_neighbor_for_caret(1, line.caret_x_for_index(1), true)
                    .expect("the space has a visual trailing caret");
                input.move_to_with_visual_x(2, Some(after_ltr_space.1), window, cx);
                input.backspace(&Backspace, window, cx);
                assert_eq!(input.content, "aאב b");
            })
            .unwrap();
    }

    #[gpui::test]
    fn native_selection_and_length_use_utf16(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, cx| input("e🙂漢", cx));
        window
            .update(cx, |input, window, cx| {
                assert_eq!(input.text_length_utf16(window, cx), Some(4));
                input.set_selected_text_range(1..3, window, cx);
                assert_eq!(input.selected_range, 1..5);
                assert_eq!(
                    input.selected_text_range(false, window, cx).unwrap().range,
                    1..3
                );
                input.set_selected_text_range(3..99, window, cx);
                assert_eq!(input.selected_range, 5..8);
            })
            .unwrap();
    }

    #[gpui::test]
    fn marked_selection_is_relative_to_inserted_text(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, cx| input("A🙂Z", cx));
        window
            .update(cx, |input, window, cx| {
                input.replace_and_mark_text_in_range(Some(1..3), "é🙂", Some(1..3), window, cx);
                assert_eq!(input.content, "Aé🙂Z");
                assert_eq!(input.marked_range, Some(1..7));
                assert_eq!(input.selected_range, 3..7);

                input.replace_and_mark_text_in_range(None, "漢", Some(1..1), window, cx);
                assert_eq!(input.content, "A漢Z");
                assert_eq!(input.marked_range, Some(1..4));
                assert_eq!(input.selected_range, 4..4);

                input.replace_and_mark_text_in_range(None, "", Some(0..0), window, cx);
                assert_eq!(input.content, "AZ");
                assert_eq!(input.marked_range, None);
                assert_eq!(input.selected_range, 1..1);
            })
            .unwrap();
    }

    #[gpui::test]
    fn ime_bounds_follow_composition_before_the_next_frame(cx: &mut TestAppContext) {
        let (view, mut cx) = cx.add_window_view(|_, cx| {
            let mut input = input("", cx);
            input.placeholder = "Type here...".into();
            input
        });
        view.update_in(&mut cx, |input, window, cx| {
            window.focus(&input.focus_handle, cx);
        });
        cx.run_frame();

        let input_bounds = view.update(&mut cx, |input, _| input.last_bounds.unwrap());
        let mut platform = cx.platform_window();
        let mut handler = platform.take_input_handler().unwrap();
        let empty_caret = handler.bounds_for_range(0..0);
        handler.replace_and_mark_text_in_range(None, "あ", Some(1..1));
        let composing_caret = handler.bounds_for_range(1..1);
        platform.set_input_handler(handler);
        cx.run_frame();

        let mut handler = platform.take_input_handler().unwrap();
        let painted_caret = handler.bounds_for_range(1..1).unwrap();
        platform.set_input_handler(handler);

        assert_eq!(
            empty_caret,
            Some(Bounds::new(
                input_bounds.origin,
                size(px(0.), input_bounds.size.height)
            ))
        );
        assert!(painted_caret.left() > input_bounds.left());
        assert_eq!(composing_caret, Some(painted_caret));
    }

    #[gpui::test]
    fn mixed_direction_selection_collapses_to_visual_edges(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, cx| input("a אב b", cx));
        window
            .update(cx, |input, window, cx| {
                let style = window.text_style();
                let font = style.font();
                let runs = input.text_runs(input.content.len(), font.clone(), style.color);
                let shaped = window.text_system().shape_line(
                    input.content.clone(),
                    style.font_size.to_pixels(window.rem_size()),
                    &runs,
                    None,
                );
                input.last_layout = Some(InputLine { shaped, font });
                input.selected_range = 0..4;
                input.selection_reversed = false;
                input.visual_caret_x = None;

                input.left(&Left, window, cx);
                assert_eq!(input.cursor_offset(), 0);
                input.selected_range = 0..4;
                input.selection_reversed = false;
                input.visual_caret_x = None;
                input.right(&Right, window, cx);
                assert_eq!(input.cursor_offset(), 2);
            })
            .unwrap();
    }

    #[gpui::test]
    fn mixed_direction_native_selection_keeps_disjoint_bounds(cx: &mut TestAppContext) {
        let (view, mut cx) = cx.add_window_view(|_, cx| input("a אב b", cx));
        cx.run_frame();
        view.update_in(&mut cx, |input, window, cx| {
            let style = window.text_style();
            let font = style.font();
            let runs = input.text_runs(input.content.len(), font.clone(), style.color);
            let shaped = window.text_system().shape_line(
                input.content.clone(),
                style.font_size.to_pixels(window.rem_size()),
                &runs,
                None,
            );
            input.last_layout = Some(InputLine { shaped, font });
            let bounds = input.last_bounds.expect("input was painted");
            let rectangles = input.selection_bounds_for_range(0..3, bounds, window, cx);
            assert_eq!(rectangles.len(), 2);
            assert!(rectangles[0].right() < rectangles[1].left());
        });
    }

    #[gpui::test]
    fn long_single_line_selection_uses_one_geometry_fragment(cx: &mut TestAppContext) {
        let (view, mut cx) = cx.add_window_view(|_, cx| input("", cx));
        view.update(&mut cx, |input, cx| {
            input.content = "a".repeat(10_000).into();
            cx.notify();
        });
        cx.run_frame();
        view.update_in(&mut cx, |input, window, cx| {
            let bounds = input.last_bounds.expect("input was painted");
            let rectangles = input.selection_bounds_for_range(0..10_000, bounds, window, cx);
            assert_eq!(rectangles.len(), 1);
            assert!(rectangles[0].size.width > px(0.));
        });
    }
}
