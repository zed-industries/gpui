gpui_platform_windows: An app that keeps running without open windows no longer
freezes when `taskkill` without `/F` asks it to close. It now ignores the
request, which used to destroy the hidden window that wakes the foreground
executor.
