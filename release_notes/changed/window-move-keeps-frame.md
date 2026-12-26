gpui: A window that only moves no longer redraws. When a move leaves the
window's size, scale factor, display, maximized, fullscreen and tiled state and
the pointer's position in the window unchanged, GPUI keeps the rendered frame
instead of invalidating every view. `Context::observe_window_bounds` observers
are still notified, so a view that draws the window's screen position should
call `cx.notify()` from one.
