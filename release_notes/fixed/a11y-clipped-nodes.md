gpui: Hide accessibility nodes whose bounds lie wholly outside the current content
mask, so assistive technology no longer reports controls scrolled out of view. A
clipped ancestor stays visible when a descendant is visible, and a focused node
stays reachable.
