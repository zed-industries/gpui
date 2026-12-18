gpui_platform_linux: Stop an idle X11 window's refresh timer, which woke the
main thread at the display's refresh rate while nothing changed. A frame request
starts it again.
