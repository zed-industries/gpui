gpui: Test windows now draw on scheduled frames instead of after every update.
[Update your tests](#migration) to use scoped app access, drive frames and
import entity and executor helpers.

## Migrate tests using `test-support`

**Application access.** `TestAppContext` and
`VisualTestAppContext` no longer expose `.app`. Import `gpui::AppContext`
and replace `cx.app.borrow()` and `cx.app.borrow_mut()` with
`cx.read_app(|app| ...)` and `cx.update_app(|app| ...)`. To keep a handle
from a `TestAppContext`, use `cx.application_handle().clone()`.

Call `set_image_decoder`, `set_name`, `disable_accessibility` and
`refresh_windows` (formerly `refresh`) on the app inside `cx.update(...)`.

**Globals.** Import `gpui::AppContext` to use `cx.read_global(...)`. The other
global helpers remain available directly on the test context.

**Observation streams.** `cx.notifications(...)` and `cx.events(...)` return
`gpui::Observation` and unsubscribe when dropped. If you used receiver-specific
methods, import `futures::StreamExt` and use `next().await` to read each item.

**Entity and executor helpers.** If you import `gpui::prelude::*`, no new
imports are needed. Otherwise, import the traits you use:

- `gpui::TestEntityExt` for `next_event`, `next_notification` and `condition`.
- `gpui::TestBackgroundExecutorExt` for scheduler controls such as
  `advance_clock`, `run_until_parked` and `allow_parking`.
- `gpui::TestForegroundExecutorExt` for direct calls to `block_test`.

**Frame scheduling.** Remove calls to `TestAppContext::skip_drawing`.
Use `cx.run_until_parked()` for ready tasks, `cx.run_frame()` for a display
tick, or `cx.run_until_parked_with_frame()` for both. If a state-only test
needs a window but should not render its view, create the view as an entity
in an empty window instead of mounting it as the root.

**Input simulation.** `Window::simulate_mouse_move` is deprecated and no
longer reveals a hidden cursor. Use `VisualTestContext::simulate_mouse_move`
for platform input or `Window::dispatch_mouse_move` for direct dispatch
inside a window update. `VisualTestContext::simulate_event` now delivers a
pending frame before hit testing. `dispatch_action` on test contexts redraws
a dirty window before resolving the focused action handler. Use
`Window::dispatch_action` inside a window update to dispatch against the
last rendered tree instead. `simulate_input` types literal text without
extra leading or trailing key events. `simulate_keystrokes` accepts whitespace
between key names.

**State overrides.** Instead of the deprecated `Window::set_modifiers`, use
`VisualTestContext::simulate_modifiers_change` to send a modifier event.
Instead of `App::clear_globals`, use a fresh application for isolated state
or `App::remove_global` to remove one global and notify observers.
