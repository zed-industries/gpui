gpui: Scroll a `List` from its new position when the wheel moves between
`ListState::scroll_to`, `splice` or other position changes and the next draw,
instead of returning to the previous position or jumping to the end.
