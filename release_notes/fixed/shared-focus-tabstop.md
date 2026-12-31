gpui: `Window::focus_next` and `Window::focus_prev` no longer get stuck on a
`FocusHandle` registered by multiple elements in the same frame. Each focus
handle now has a single tab stop, taken from its latest registration.
