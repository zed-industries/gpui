gpui_platform_linux: On Wayland and X11, windows redraw and present only the region that changed since the last frame, and skip presenting frames where nothing changed, lowering GPU usage.
