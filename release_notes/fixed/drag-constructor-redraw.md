gpui: Fix a panic when the view constructor passed to `on_drag` redraws the
window, for example through `Window::draw` or `Window::dispatch_keystroke`, and
the element also uses `on_hover`.
