gpui: `TestAppContext` exposes its simulated platform through `platform()`.
[Use `TestPlatform` and `TestWindow`](#migration) for low-level simulation and
inspection instead of forwarding methods on the app context.

## Migrate test platform and window calls

For platform-wide operations such as clipboard access, dialogs, display
changes, system notifications, and restart expectations, insert `platform()`
before the existing method name. For example, replace `cx.opened_url()` with
`cx.platform().opened_url()`. For clipboard access on either simulated or
native visual contexts, import `gpui::Platform as _` and call
`cx.platform().read_from_clipboard()` or `cx.platform().write_to_clipboard(item)`.

For window-specific operations, look up the window first and drop `window_`
from the simulation method name. For example, replace
`cx.simulate_window_resize(handle, size)` with:

```rust
cx.platform().window(handle).unwrap().simulate_resize(size);
```

`PlatformWindow::as_test` is removed. Use `cx.platform().window(handle)`
instead of downcasting. Convert a typed `WindowHandle` with `.into()`.
The lookup returns `None` if the window is no longer registered. On a
`VisualTestContext`, `cx.platform_window()` returns the window directly
and panics if it has closed.

`TestWindow::frame_scheduled()` reports whether a tick is pending.
`draw_count()` counts platform draw calls, not ticks or successful
presentations. To change displays, connect the display with
`cx.platform().simulate_display_added(id, interval)` and call
`cx.platform_window().simulate_move_to_display(id)` on the visual context.

Not every operation moved. Use `VisualTestContext::simulate_event` for
input and `VisualTestContext::simulate_close` to ask whether a window may
close, not to force a close. The raw close callback, inset and appearance
simulation, native-view hooks, virtual keyboard and text input logs, frame
wake counts, draw outcome injection, window-control hit testing and external
drag inspection are internal to GPUI tests.

High-level helpers such as `run_until_parked`, `dispatch_action`, and
`simulate_keystrokes` stay on `TestAppContext`.
