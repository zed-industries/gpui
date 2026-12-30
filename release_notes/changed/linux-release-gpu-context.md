gpui_platform_linux: Release the shared GPU context when the last window
closes, so that the GPU memory of an app that keeps running without windows, such
as one in the system tray, can be freed. The next window creates a new context.
