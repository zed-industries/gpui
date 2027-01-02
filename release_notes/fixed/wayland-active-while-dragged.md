gpui_platform_linux: On Wayland, a window stays active while the user moves or
resizes it. Mutter takes the keyboard focus from the window for the duration, so
`Window::is_window_active` used to return `false` until the pointer was released.
