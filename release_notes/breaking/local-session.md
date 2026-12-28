gpui_scheduler, gpui: Local futures now live in `!Send` `LocalSession`s owned
by the thread that polls them, and `!Send` `TestDriver` drives test sessions in
place of `Arc<TestScheduler>`. `Scheduler::schedule_local`, `Scheduler::block`,
`LocalExecutor::new`, `LocalExecutor::for_session`, `SessionId::new`,
`gpui::ForegroundExecutor::new(dispatcher)`, `gpui_scheduler::Yield`,
`TestAppBuilder::with_scheduler` and the `advance_clock`, `tick` and
`run_until_parked` methods on `TestBackgroundExecutorExt` are removed, and
`Clock` now requires `Send + Sync`.
[Migrate local sessions and test drivers](#migration).

## Own local futures with `LocalSession` and drive tests with `TestDriver`

Application code that spawns tasks through `App`, `Window`, `ForegroundExecutor`
or `BackgroundExecutor` and tests using `#[gpui::test]` or
`#[gpui::property_test]` don't need changes unless they construct custom
schedulers, platform dispatchers, local executors or shared-scheduler
`TestAppContext`s directly.

If you created a `LocalExecutor` (or `gpui::ForegroundExecutor`) directly,
create a `LocalSession` (or `gpui::ForegroundSession`) on the thread that owns
its futures and give it one turn per `notify` callback:

```rust
let session = LocalSession::new(scheduler, move |dispatch| {
    wake_event_loop(dispatch);
});
let local = session.executor();
// In your event loop:
session.turn();
```

Event loops with separate normal and idle queues can inspect task metadata and
poll each lane with `session.next_turn(TurnKind::Normal)` and
`session.next_turn(TurnKind::Idle)` (`session.next_idle_turn()` reports the
earliest queued idle deadline). Event loops that drain turns after a single
edge-triggered wake can use `LocalSession::with_wake(scheduler, wake)`
(`LocalSession<Coalesced>`) and check `session.rearm_wake() == WakeStatus::Rearmed`
before sleeping, or call `session.rearm_or_wake()` when yielding with turns
remaining. Dropping or calling `session.close()` cancels all remaining local
tasks on that thread.

If you implement `gpui_scheduler::Scheduler`, remove `schedule_local` and
`block` (and if you implement `PlatformDispatcher`, remove
`dispatch_on_main_thread` and `dispatch_on_main_thread_when_idle` and drive a
`ForegroundSession` on the main thread). `Scheduler` now handles `Send`
background work, blocking work, timers, clocks (`Clock` now requires
`Send + Sync`) and dedicated thread startup
(`DedicatedExecutor::start_thread(self, options, spawn_thread)`), and
`SessionId`s are assigned internally instead of `SessionId::new`. Implement
`Scheduler::prepare_timed_park` if timed thread parking needs a platform guard
such as raised timer resolution. `gpui_scheduler` now re-exports only `Runnable`
from `async_task` (`Timer::runnable()` creates a timer paired with its
completion `Runnable<RunnableMeta>`), and `RunnableMeta` and `SpawnTime` expose
read-only `location()`, `spawned()` and `instant()` methods instead of public
fields.

In tests and benchmarks:

- `TestRuntime::driver()` returns a `!Send` `TestDriver` that owns the test's
  local sessions and provides `foreground()`, `run()`, `tick()`,
  `advance_clock()` and `block_on()`. It dereferences to `Arc<TestScheduler>`,
  which remains `Send + Sync` for background work, `clock()` and `rng()`.
- `TestScheduler::once` and `TestScheduler::many` now pass a `TestDriver`. Change
  helpers that take `&Arc<TestScheduler>` and create local executors or run tasks
  to take `&TestDriver`, and pass `cx.driver()` instead of `cx.scheduler()`. Pass
  `driver.scheduler().clone()` where an `Arc<TestScheduler>` is still needed.
- Synchronous test code that called `Scheduler::block` needs a `TestDriver` or a
  `LocalExecutor` to call `block_on()` on. Neither is `Send`, so pass one in
  where the code only holds a `BackgroundExecutor`.
- Replace `TestAppContext::builder().with_scheduler(cx.scheduler().clone())`
  with `TestAppContext::builder().with_driver(cx.driver().clone())` (or
  `cx.new_app_builder()` to share runtime ownership).
- Replace `executor.advance_clock(d)`, `executor.tick()` and
  `executor.run_until_parked()` on `BackgroundExecutor` with the same methods on
  `TestAppContext` (or `TestDriver`).
- `TestBackgroundExecutorExt::simulate_random_delay` and
  `TestScheduler::yield_random` now return `impl Future<Output = ()> + Send + Sync`
  instead of `gpui_scheduler::Yield`.
- `ThreadedDispatcher::foreground_session` creates a
  `ForegroundSession<Coalesced>` passed to `run_until_idle` and
  `run_ready_main_tasks`. If you only need background work, replace
  `ForegroundExecutor::new(dispatcher).background_executor()` with
  `ThreadedDispatcher::background_executor()`.
