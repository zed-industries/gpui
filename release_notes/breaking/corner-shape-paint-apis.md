gpui: `Window::paint_drop_shadows`, `Window::paint_inset_shadows`, and
`Window::paint_image` now take a `corner_shapes: Corners<CornerShape>`
parameter, and `PaintQuad`, `Quad`, `Shadow`, and `PolychromeSprite` include a
`corner_shapes` field. Pass `Corners::default()` for standard circular corners.
