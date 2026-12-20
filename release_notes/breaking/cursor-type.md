gpui: `Style::mouse_cursor`, `AnyDrag::cursor_style`,
`App::active_drag_cursor_style` and `Platform::set_cursor_style` use the new
`Cursor` enum instead of `CursorStyle`, so that they can hold a custom cursor.
Wrap a style with `CursorStyle::IBeam.into()`, or match on `Cursor::Style`.
Methods that set a cursor still take a `CursorStyle`.
