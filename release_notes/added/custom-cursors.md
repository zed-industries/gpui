gpui: Show a cursor your application drew. Register its pixels with
`CustomCursor::register` and pass the handle to `.cursor()`, as you would a
`CursorStyle`. Each cursor has a system cursor to fall back to. iOS ignores it, as
it does other cursors.
