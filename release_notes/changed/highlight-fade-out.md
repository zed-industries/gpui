gpui: `HighlightStyle::highlight` and `combine_highlights` now apply each `fade_out` to the remaining text opacity. Overlapping highlights can make text more or less visible than before. [Check overlapping text fades](#migration).

## Check overlapping text fades

Check ranges where two or more highlights set `fade_out`. A single fade and direct calls to `Hsla::fade_out` are unchanged.

For example, a 60% fade followed by a 30% fade used to leave 22% of the original text opacity. It now leaves 28% (`0.4 * 0.7`). To keep the previous appearance, set `fade_out` to `Some(0.78)` on the merged style for just the overlap.

An initial `Some(0.0)` used to cancel later fades. If you relied on this to keep text fully visible, clear `fade_out` on the merged style for that range.
