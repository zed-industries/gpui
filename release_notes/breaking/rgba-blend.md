gpui: `Rgba::blend` and `Hsla::blend` now blend colors correctly over
transparent and translucent backgrounds. This breaks color schemes tuned to the
previous blending behavior. Review affected colors and adjust their opacity as
needed to preserve the intended appearance.
