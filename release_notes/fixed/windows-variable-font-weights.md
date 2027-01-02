gpui_platform_windows: Draw variable fonts, including fallback fonts, at the
requested weight. Weights between a font's named instances used to snap to one
of them, and fonts without named instances were drawn at their default weight
or with simulated bold. A weight past the end of a font's axis now uses the
end of the axis without simulated bold.
