gpui: `AnimationExt::with_animations` no longer panics when given an empty
animation list. Instead, `AnimationElement` renders the inner element
unmodified without calling the animator or scheduling animation frames.
