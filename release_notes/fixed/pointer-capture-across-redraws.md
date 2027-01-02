gpui: `Window::capture_pointer` keeps the capture when the captured element is
drawn again, as long as it has an id. Each prepaint gives an element a new hitbox,
so the capture used to end at the first redraw.
