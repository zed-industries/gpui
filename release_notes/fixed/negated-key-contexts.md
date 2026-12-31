gpui: Fix key bindings with a negated child context, such as `Pane > !Modal`.
They now work in a pane inside a modal that is itself inside another pane, and
no longer fire while a modal below the pane has focus. Because any matching
parent counts, chained exclusions like `Workspace > !Terminal > !Modal` can now
match inside a modal. Write `Workspace > (!Terminal && !Modal)` to exclude both.
