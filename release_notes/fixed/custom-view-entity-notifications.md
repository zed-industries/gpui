gpui: Custom `View` implementations that return `Some(entity_id)` from
`View::entity_id` now subscribe their window to notifications on that entity
even when their `render` method does not read or update it directly.
