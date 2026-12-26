gpui_platform_macos: Content no longer jumps while a window is resized from its
left or top edge. During a live resize, frames are now drawn only in AppKit's
display pass, so each one matches the window's new size.
