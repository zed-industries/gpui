gpui: Choose when a key binding waits for a longer one that starts with the same
keys. By default, GPUI waits if the longer binding matches a deeper context or
was added later. Call `cx.set_key_sequence_precedence` with
`KeySequencePrecedence::DeepestThenLatest` to let the shorter binding run
immediately whenever its context is deeper.
