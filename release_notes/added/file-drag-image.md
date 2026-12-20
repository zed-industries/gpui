gpui: `FileDragPaths::with_image` takes a `DragImage`, shown under the pointer
once a file drag leaves the window, so the dragged item looks the same outside
as inside. macOS, Windows and Wayland show it; X11 drags have no picture.
