gpui: Fix multi-key bindings that could never run. If `Editor` binds
`ctrl-k ctrl-s` and an outer context binds `ctrl-k` later, `ctrl-k` in the editor
waits for the next key instead of running immediately. A `null` or `Unbind` for
the same keys no longer blocks a multi-key binding that it doesn't disable.
