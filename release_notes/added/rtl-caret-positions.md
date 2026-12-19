gpui: Add `LineLayout::caret_x_for_index` and `LineLayout::closest_caret_index_for_x`
to place a caret on the correct edge of right-to-left characters, such as Arabic.
`x_for_index` and `closest_index_for_x` still return glyph edges, which put a caret
one character off in right-to-left text.
