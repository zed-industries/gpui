gpui: `em_width`, `em_advance`, `ch_width`, and `ch_advance` on `TextSystem`
and `em_layout_width` on `WindowTextSystem` now return `Pixels` instead of
`Result<Pixels>`. `em_*` no longer takes a `FontId` and now returns the font
size (the CSS `em`) instead of measuring `m`; use the new `m_width`,
`m_advance`, and `m_layout_width` for the previous `m` measurements.
`ch_width` and `ch_advance` now fall back to `0.5 * font_size` when `0` is
missing or measures zero. Update callers that used `em_*` for `m`
measurements to the corresponding `m_*` helper.
