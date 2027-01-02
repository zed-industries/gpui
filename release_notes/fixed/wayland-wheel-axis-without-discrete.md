gpui_platform_linux: Scroll with the mouse wheel on Wayland compositors that
send `wl_pointer.axis` without `axis_discrete` or `axis_value120` events, or
send `axis` before `axis_source` in a frame.
