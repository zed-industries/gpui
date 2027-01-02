gpui: Keep the pointer captured by `Window::capture_pointer` when the element
that captured it is redrawn. Previously, its listeners stopped receiving moves
outside of the element after the first redraw. If several hitboxes share an
element ID, insert the one to capture inside `Window::with_id`.
`Window::captured_hitbox` returns the element's current hitbox, which can differ
from the ID passed to `capture_pointer`.
