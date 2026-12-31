gpui_platform_apple, gpui_platform_windows, gpui_renderer_wgpu: Fix a deadlock
when a `MissingGlyphSink` calls back into the text system that reports to it.
