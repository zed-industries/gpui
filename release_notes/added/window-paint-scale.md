gpui: Add `Window::with_paint_scale` to paint a subtree scaled about a point, like
`transform: scale` in CSS. Quads, shadows, paths, text, SVGs and images are scaled
as they are painted. Layout and hit testing keep the unscaled geometry.
