gpui: `TestAppContext` no longer exposes its hidden executor and dispatcher
fields. [Use executor methods and the test app builder](#migration) instead.

## Configure test scheduling and application sessions

Replace `cx.background_executor` and `cx.foreground_executor` with
`cx.background_executor()` and `cx.foreground_executor()`.
On `HeadlessAppContext`, make the same replacements. On `VisualTestAppContext`,
use `cx.application_handle().background_executor()` and
`cx.application_handle().foreground_executor()` for borrowed executors.

Import `gpui::prelude::*` or bring the extension traits you need into scope:

- `gpui::TestBackgroundExecutorExt` for clock and scheduler controls.
- `gpui::TestForegroundExecutorExt` for `block_test` on native platforms.
- `gpui::TestEntityExt` for `next_event`, `next_notification` and `condition`
  on entities.

Use `cx.new_app()` or `cx.new_app_builder().with_text_system(text).build()`
to create another application on the same scheduler. Setting `with_seed`
explicitly selects a new, independent scheduler.

The hidden `TestDispatcher` wrapper has been removed. Replace
`cx.dispatcher.scheduler()` with `cx.scheduler()` to share the same
`Arc<gpui_scheduler::TestScheduler>` with other test dependencies.
Replace `TestAppContext::build` and `build_with_text_system` with the
builder. To join an existing scheduler in a fresh foreground session:

```rust
let peer = gpui::TestAppContext::builder()
    .with_scheduler(cx.scheduler().clone())
    .build();
```

`run_test` and `run_test_once` pass `Arc<gpui_scheduler::TestScheduler>`
directly. On `VisualTestAppContext`, use `cx.advance_clock(...)` and
`cx.run_until_parked()` instead of `cx.platform().dispatcher()`. `wait_for`
now measures its timeout and polling intervals on the same virtual clock.
