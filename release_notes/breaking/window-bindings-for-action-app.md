gpui: `Window::bindings_for_action`, `Window::bindings_for_action_in`,
`Window::highest_precedence_binding_for_action` and
`Window::highest_precedence_binding_for_action_in` take `cx: &App` as the last
argument, to check for global action handlers. Pass the `cx` you already have, as
in `window.bindings_for_action(&Save, cx)`.
