gpui_platform_linux: Closing a window on Wayland now destroys its fractional
scale object. Previously, the app and the compositor kept one for every closed
window and popup until the app quit.
