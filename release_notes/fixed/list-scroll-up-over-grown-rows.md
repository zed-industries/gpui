gpui: Scrolling a `list` up moves by the scroll delta when rows above the view
changed height after they were measured, such as rows whose content loads in a
task. Rows in the leading overdraw are laid out every frame, which also keeps
their element state alive.
