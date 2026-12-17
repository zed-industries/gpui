gpui_platform_linux: Set `KeyDownEvent::is_held` to `true` for repeated key
presses on X11. Previously, X11 hardcoded `is_held` to `false` on every
`KeyDownEvent`.
