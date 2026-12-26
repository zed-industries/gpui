gpui_platform_windows: `NativeView` composites a child window, given by its
`HWND`, beneath a window's GPUI content on Windows, as it does an `NSView` on
macOS. Once a window has a native view, its GPUI content is composed above all
of its child windows. See the `NativeView` docs for how input differs from
macOS.
