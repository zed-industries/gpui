gpui_platform_windows: Drop a minimized window's saved frame callback on close
so a restore message before HWND destruction cannot re-install and run it.
