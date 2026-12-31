gpui_platform_macos: Avoid crashing when AppKit passes a null `actualRange`
pointer or an overflowing `NSRange` to `NSTextInputClient` callbacks.
