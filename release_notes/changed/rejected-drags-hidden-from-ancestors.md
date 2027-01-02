gpui: While the pointer is over an element whose `can_drop` rejects the drag,
`drag_over` and `group_drag_over` styles for the elements behind it, such as its
ancestors, no longer apply. Those elements already didn't receive the drop.
