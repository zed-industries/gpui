gpui_renderer_wgpu, gpui_renderer_metal, gpui_renderer_d3d11: The first texture
shared by images, and the first shared by color emoji, is 512x512 instead of
1024x1024. A window that draws few of them allocates 3 MiB less for each. A
window that fills the first texture allocates up to 1 MiB more. On Vulkan, wgpu
reserves memory in larger blocks, so the total may stay the same.
