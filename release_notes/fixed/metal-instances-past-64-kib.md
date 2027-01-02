gpui_renderer_metal: Text, icons, quads and other primitives no longer disappear
on NVIDIA Kepler GPUs when a window draws many of them. These GPUs read only the
first 64 KiB of a buffer bound as `constant`, which is 585 glyphs.
