gpui: `InteractiveElement::capture_mouse(button)`: a press of that button on the
element captures the pointer for it, so its own `on_mouse_move` and `on_mouse_up`
listeners keep firing wherever the pointer goes, out of the window too, until the
release. For a scrollbar's thumb, a divider or a slider. The element needs an id.
