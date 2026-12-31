gpui: Stop showing multi-key shortcuts that can't be reached because a shorter
binding runs first. `Window::bindings_for_action`,
`Window::possible_bindings_for_input` and related methods leave them out.
