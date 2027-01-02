gpui: `Canvas` now respects `.invisible()`, `.hidden()`, `.opacity()`,
`.overflow_hidden()`, and text styles. Previously these `Styled` builders were
accepted but ignored during prepaint and paint.
