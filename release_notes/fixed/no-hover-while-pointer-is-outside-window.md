gpui: Hover nothing while the pointer is outside the window. An element the
pointer left the window from no longer turns hovered again on the next
repaint, and nothing is hovered at the position the platform reported when a
window opens until the pointer enters it.
