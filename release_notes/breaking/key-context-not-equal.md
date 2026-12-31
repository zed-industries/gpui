gpui: `a != b` in a key context predicate now means `!(a == b)`. It no longer
matches when any context from the window's root to the focused element has
`a = b`. Before, it looked at one element at a time, so `mode != full` matched in
a menu inside an editor with `mode = full`. To ignore elements outside a parent,
put the comparison below that parent, as in `Pane > mode != full`.
`KeyBindingContextPredicate::NotEqual(a, b)` is gone. Use `Not` around `Equal`.
