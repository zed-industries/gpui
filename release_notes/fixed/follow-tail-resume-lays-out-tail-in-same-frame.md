gpui: Lay out the tail in the same frame when `FollowMode::Tail` resumes. A
list scrolled back to within 1px of its end no longer shifts its rows by the
remaining fraction on the next redraw.
