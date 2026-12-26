gpui: `Window::focus_next` and `Window::focus_prev` no longer get stuck on a
`FocusHandle` registered by multiple elements in the same frame. Each focus
handle now keeps one canonical tab stop updated to its latest registration,
while preserving full frame history for cached view replay.
