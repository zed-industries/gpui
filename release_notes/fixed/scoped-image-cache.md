gpui: Use the same image cache throughout layout, prepaint and paint,
including for deferred elements. Redraw cached views when their inherited
image cache changes.
