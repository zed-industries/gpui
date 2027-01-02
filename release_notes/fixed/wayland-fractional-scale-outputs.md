gpui_platform_linux: On Wayland compositors with fractional scaling and
`wl_compositor` version 5 or older, such as COSMIC, windows keep their fractional
scale when they enter or leave an output. Previously, they switched to the
output's integer scale, which blurred text and images.
