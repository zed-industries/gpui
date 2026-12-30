gpui_platform_linux: Release the shared GPU context when the last window
closes, so that an app that keeps running without windows, such as one in the
system tray, frees its GPU memory. The next window creates a new context.
