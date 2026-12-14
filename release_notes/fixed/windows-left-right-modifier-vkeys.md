gpui_platform_windows: Emit `ModifiersChanged` events for left and right Shift
and Control virtual keys (`VK_LSHIFT`, `VK_RSHIFT`, `VK_LCONTROL`, and
`VK_RCONTROL`). Key messages carrying those side-specific virtual keys were
previously dropped instead of updating modifier state.
