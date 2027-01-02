gpui: Fix stack overflows when `KeyContext::parse` or
`KeyBindingContextPredicate::parse` gets a very long or deeply nested source.
`KeyBindingContextPredicate::parse` now returns an error for a predicate with
more than 256 binary operators, or with `!` and parentheses nested more than 16
levels deep. `KeyBinding::new` panics for such a predicate.
