gpui_platform_linux: Stop key repeat on Wayland when the focused window closes.
Before, the key that closed a window could keep repeating into the next window
to get the focus.
