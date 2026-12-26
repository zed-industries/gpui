gpui_platform_windows: Apps start about 10 ms sooner. The shell's drag image
helper is now created on the first drag over a window, which takes that much
longer. If the helper can't be created, drags work without an image. Before, the
app didn't start.
