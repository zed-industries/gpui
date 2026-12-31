gpui: Fix a panic when a `group_hover` or `group_drag_over` style shows a `div`
hidden with `hidden()` that has children. `group_hover` shows the children only
if the `div` has an element ID, and `group_drag_over` never does.
