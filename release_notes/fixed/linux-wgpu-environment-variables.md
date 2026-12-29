gpui_renderer_wgpu: On Linux, honor `WGPU_BACKEND` (`vulkan`, `gl` or both),
`WGPU_ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER` and `wgpu`'s other instance flags and
backend options. With `WGPU_BACKEND` set, GPUI doesn't try Vulkan on its own first.
