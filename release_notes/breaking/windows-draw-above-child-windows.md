gpui: Set `WindowOptions::draw_above_child_windows` to draw GPUI content above
native child windows on Windows, which then show only where GPUI content is
transparent. Other platforms ignore it. Add `draw_above_child_windows: false` to
`WindowOptions` literals that list every field, and to `WindowParams` literals on
Windows, to keep the current behavior.
