gpui_platform_linux: File drag and drop on X11 and Wayland now uses the same
URI list parser as the clipboard. It skips comments, accepts CRLF line endings,
and skips lines that aren't valid local file URIs. On X11, a dropped list
with invalid UTF-8 now sends `FileDropEvent::Entered` with the paths that
could be read. Before, it sent no event.
