gpui_platform_apple: Text that wasn't in the last frame, such as while scrolling, typing or
zooming, takes much less time to lay out on macOS and iOS. Core Text shapes a line only when it has
something new in it. Other lines are put together from pieces of earlier ones, with the same
result. This works for Latin text in fonts with OpenType layout tables. Lines with tabs, emoji or
other scripts, and fonts that use Apple's `morx` table instead, like Menlo and Helvetica, are laid
out as before.
