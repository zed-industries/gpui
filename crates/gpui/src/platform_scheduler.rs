use crate::{ForegroundExecutor, PlatformDispatcher, RunnableMeta};
use gpui_scheduler::{
    Clock, Coalesced, DedicatedExecutor, DedicatedOptions, Instant, LocalDispatch, LocalSession,
    NextIdleTurn, NotifyMode, ParkGuard, PerTurn, Priority, Runnable, Scheduler, SystemTime, Timer,
    TurnKind, WakeStatus,
};
use std::{cell::Cell, rc::Rc, sync::Arc, time::Duration};

/// Owns the main thread's local futures and runs turns with GPUI task profiling.
///
/// Dropping or closing the session cancels all remaining main-thread tasks on
/// the thread that owns it. See [`Self::close`] for what their awaiters find.
pub struct ForegroundSession<M: NotifyMode = PerTurn> {
    session: Rc<LocalSession<M>>,
}

impl ForegroundSession<PerTurn> {
    /// Creates a session that `driver` gives its turns.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn for_test(driver: &gpui_scheduler::TestDriver) -> Self {
        Self {
            session: driver.foreground_session(),
        }
    }

    /// Creates a foreground session on the current thread backed by `dispatcher`.
    ///
    /// `notify` is called once for each turn the session needs, with its
    /// [`LocalDispatch`] policy, from whichever thread scheduled the turn. The
    /// platform's event loop answers each call with one [`Self::turn_kind`] or
    /// [`Self::turn`] on this thread.
    ///
    /// `notify` should not panic, as that leaves a turn queued that the event
    /// loop never hears of. A call that another thread had already begun can
    /// still arrive after [`Self::close`] returns.
    pub fn new(
        dispatcher: Arc<dyn PlatformDispatcher>,
        notify: impl Fn(LocalDispatch) + Send + Sync + 'static,
    ) -> Self {
        let scheduler: Arc<dyn Scheduler> = Arc::new(PlatformScheduler::new(dispatcher));
        Self::from_session(LocalSession::new(scheduler, notify))
    }

    /// Returns the number of [`LocalDispatch::WhenIdle`] turns currently queued
    /// in this session's inbox.
    pub fn pending_idle_turns(&self) -> usize {
        self.session.pending_idle_turns()
    }

    /// Returns the earliest [`LocalDispatch::WhenIdle`] turn queued in this
    /// session's inbox on the scheduler's [`Clock`].
    pub fn next_idle_turn(&self) -> NextIdleTurn {
        self.session.next_idle_turn()
    }

    /// Runs at most one queued turn matching `kind`, returning whether one ran.
    pub fn turn_kind(&self, kind: TurnKind) -> bool {
        self.session.turn_kind_with(kind, profile_turn)
    }
}

impl ForegroundSession<Coalesced> {
    /// Creates a foreground session on the current thread that coalesces wake
    /// notifications until [`Self::rearm_wake`] re-arms them.
    ///
    /// `wake` is called from whichever thread queues work while no wake is in
    /// flight. The platform's event loop answers it with a [`Self::slice`] on
    /// this thread. An event loop that takes single turns instead calls
    /// [`Self::turn`] until it returns `false`, then [`Self::rearm_wake`], or
    /// [`Self::rearm_or_wake`] to yield with turns still queued.
    ///
    /// A task that wakes itself while it is being polled yields to the event
    /// loop. [`Self::turn`] skips it until [`Self::rearm_wake`] returns
    /// [`WakeStatus::Yielded`], or [`Self::rearm_or_wake`] or
    /// [`Self::resume_yielded`] is called.
    ///
    /// `wake` should not panic. If it does, the work stays queued and the next
    /// submission calls `wake` again. A call that another thread had already
    /// begun can still arrive after [`Self::close`] returns.
    pub fn with_wake(
        dispatcher: Arc<dyn PlatformDispatcher>,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let scheduler: Arc<dyn Scheduler> = Arc::new(PlatformScheduler::new(dispatcher));
        Self::from_session(LocalSession::with_wake(scheduler, wake))
    }

    /// Starts a slice, in which the event loop runs turns for about `budget`
    /// before it handles other events.
    pub fn slice(&self, budget: Duration) -> ForegroundSlice<'_> {
        let now = crate::profiler::begin_slice();
        ForegroundSlice {
            session: self,
            ends_at: now.checked_add(budget),
            now,
            out_of_time: false,
            ended: None,
        }
    }

    /// Lets turns take the tasks that yielded, for an event loop that has had a
    /// pass and takes more turns without calling [`Self::rearm_wake`] or
    /// [`Self::rearm_or_wake`] first.
    pub fn resume_yielded(&self) {
        self.session.resume_yielded();
    }

    /// Re-arms a coalesced wake notification if no turns remain queued.
    pub fn rearm_wake(&self) -> WakeStatus {
        self.session.rearm_wake()
    }

    /// Re-arms a coalesced wake notification if no turns remain queued, or calls
    /// `wake` to schedule another slice when work remains.
    pub fn rearm_or_wake(&self) {
        self.session.rearm_or_wake();
    }
}

impl<M: NotifyMode> ForegroundSession<M> {
    fn from_session(session: LocalSession<M>) -> Self {
        let session = Rc::new(session);
        #[cfg(feature = "profiler")]
        crate::profiler::journal::register_foreground_session(&session);
        Self { session }
    }

    /// Creates a [`ForegroundExecutor`] that spawns onto this session.
    pub fn executor(&self) -> ForegroundExecutor {
        self.session.executor().into()
    }

    /// Returns the number of turns currently queued in this session's inbox.
    pub fn pending_turns(&self) -> usize {
        self.session.pending_turns()
    }

    /// Returns whether at least one turn is queued in this session's inbox.
    pub fn has_pending_turns(&self) -> bool {
        self.pending_turns() > 0
    }

    /// Runs at most one queued turn of any kind, returning whether one ran.
    pub fn turn(&self) -> bool {
        self.session.turn_with(profile_turn)
    }

    /// Cancels every task without polling it and rejects new ones.
    ///
    /// The main thread closes its session when the application quits, while
    /// background work keeps running until the process exits. Awaiting one of
    /// the cancelled [`Task`](crate::Task)s, or one spawned on this session
    /// later, therefore stays pending instead of panicking as it does for other
    /// sessions. [`Task::fallible`](crate::Task::fallible) resolves to `None`.
    pub fn close(&self) {
        self.session.close_at_exit();
    }
}

/// Consecutive turns of a [`ForegroundSession`] in one pass of the event loop.
///
/// Each turn is taken to start when the previous one ended, so that a turn
/// reads the clock only once. Call [`Self::did_other_work`] after doing anything
/// else between two turns.
pub struct ForegroundSlice<'a> {
    session: &'a ForegroundSession<Coalesced>,
    /// `None` if the budget is too long to ever run out.
    ends_at: Option<Instant>,
    /// When the slice last read the clock.
    now: Instant,
    out_of_time: bool,
    /// How the slice ended, once it has.
    ended: Option<SliceTurn>,
}

/// What [`ForegroundSlice::turn`] did.
#[must_use]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SliceTurn {
    /// A turn ran, and the slice may have another.
    Ran,
    /// The slice is over, with no wake armed. Its budget is used up or only
    /// tasks that yielded to the event loop are left. Call
    /// [`ForegroundSession::rearm_or_wake`] to continue after the next pass of
    /// the event loop.
    Yielded,
    /// The slice is over, as no work is left. The next wake is armed.
    Empty,
}

impl ForegroundSlice<'_> {
    /// Runs the next turn, if the slice has one. The first turn runs however
    /// small the budget is.
    pub fn turn(&mut self) -> SliceTurn {
        self.turn_with(|turn| {
            turn.run();
        })
    }

    /// Like [`Self::turn`], with `around` called to run the turn. The time
    /// `around` takes counts as part of the task's poll.
    ///
    /// `around` is called again if work arrives just as the session runs out.
    pub fn turn_with(&mut self, mut around: impl FnMut(QueuedTurn<'_>)) -> SliceTurn {
        if let Some(ended) = self.ended {
            return ended;
        }
        if self.out_of_time {
            log::debug!("foreground task slice budget reached");
            return self.end(SliceTurn::Yielded);
        }
        if self.try_turn(&mut around) {
            return SliceTurn::Ran;
        }
        match self.session.rearm_wake() {
            WakeStatus::Rearmed => self.end(SliceTurn::Empty),
            WakeStatus::MoreWork if self.try_turn(&mut around) => SliceTurn::Ran,
            WakeStatus::MoreWork => self.end(SliceTurn::Empty),
            WakeStatus::Yielded => self.end(SliceTurn::Yielded),
        }
    }

    fn end(&mut self, how: SliceTurn) -> SliceTurn {
        self.ended = Some(how);
        crate::profiler::end_slice(self.now);
        how
    }

    /// Keeps the time since the last turn out of the next task's poll. It still
    /// counts towards the budget.
    pub fn did_other_work(&mut self) {
        self.set_now(crate::profiler::read_clock_before_poll());
    }

    fn set_now(&mut self, now: Instant) {
        self.now = now;
        self.out_of_time = self.ends_at.is_some_and(|ends_at| now >= ends_at);
    }

    fn try_turn(&mut self, around: &mut impl FnMut(QueuedTurn<'_>)) -> bool {
        let started = Cell::new(false);
        let turn = QueuedTurn {
            session: self.session,
            starts_at: self.now,
            started: &started,
        };
        // Also runs if the poll or `around` unwinds.
        let _end_poll = gpui_util::defer(|| {
            if started.get() {
                self.set_now(Instant::now());
                crate::profiler::save_slice_poll(self.now);
            }
        });
        around(turn);
        started.get()
    }
}

impl Drop for ForegroundSlice<'_> {
    fn drop(&mut self) {
        if self.ended.is_none() {
            crate::profiler::end_slice(self.now);
        }
    }
}

/// A turn that [`ForegroundSlice::turn_with`] hands out to be run.
pub struct QueuedTurn<'a> {
    session: &'a ForegroundSession<Coalesced>,
    starts_at: Instant,
    started: &'a Cell<bool>,
}

impl QueuedTurn<'_> {
    /// Runs the turn, returning `false` if no task was ready for it.
    pub fn run(self) -> bool {
        self.session.session.turn_with(|metadata| {
            crate::profiler::start_slice_poll(&metadata, self.starts_at);
            self.started.set(true);
        })
    }
}

fn profile_turn(metadata: RunnableMeta) -> impl Drop {
    crate::profiler::update_running_task(&metadata);
    gpui_util::defer(|| {
        crate::profiler::save_task_timing();
    })
}

impl<M: NotifyMode> Drop for ForegroundSession<M> {
    fn drop(&mut self) {
        self.close();
    }
}

/// A production implementation of [`Scheduler`] that wraps a [`PlatformDispatcher`].
///
/// This allows GPUI to use the gpui_scheduler crate's executor types with the platform's
/// native dispatch mechanisms (e.g., Grand Central Dispatch on macOS).
pub(crate) struct PlatformScheduler {
    dispatcher: Arc<dyn PlatformDispatcher>,
    clock: Arc<PlatformClock>,
}

impl PlatformScheduler {
    pub(crate) fn new(dispatcher: Arc<dyn PlatformDispatcher>) -> Self {
        Self {
            dispatcher: dispatcher.clone(),
            clock: Arc::new(PlatformClock { dispatcher }),
        }
    }
}

impl Scheduler for PlatformScheduler {
    fn is_main_thread(&self) -> bool {
        self.dispatcher.is_main_thread()
    }

    fn num_cpus(&self) -> usize {
        num_cpus::get()
    }

    fn idle_time_remaining(&self) -> Option<Duration> {
        self.dispatcher.idle_time_remaining()
    }

    fn prepare_timed_park(&self) -> Option<ParkGuard> {
        self.dispatcher.increase_timer_resolution()
    }

    fn schedule_background_with_priority(
        &self,
        runnable: Runnable<RunnableMeta>,
        priority: Priority,
    ) {
        self.dispatcher.dispatch(runnable, priority);
    }

    fn schedule_blocking(&self, runnable: Runnable<RunnableMeta>) {
        self.dispatcher.dispatch_blocking(runnable);
    }

    #[track_caller]
    fn timer(&self, duration: Duration) -> Timer {
        let (timer, runnable) = Timer::runnable();
        timer.cancel_on_drop(self.dispatcher.dispatch_after(duration, runnable))
    }

    fn clock(&self) -> Arc<dyn Clock> {
        self.clock.clone()
    }

    fn start_dedicated_session(self: Arc<Self>, options: DedicatedOptions) -> DedicatedExecutor {
        let dispatcher = self.dispatcher.clone();
        DedicatedExecutor::start_thread(self, options, move |name, priority, body| {
            dispatcher
                .spawn_dedicated_thread(name, priority, body)
                .expect("failed to spawn dedicated thread")
        })
    }
}

/// A production clock that uses the platform dispatcher's time.
struct PlatformClock {
    dispatcher: Arc<dyn PlatformDispatcher>,
}

impl Clock for PlatformClock {
    fn utc_now(&self) -> SystemTime {
        SystemTime::now()
    }

    fn now(&self) -> Instant {
        self.dispatcher.now()
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use crate::RunnableVariant;
    use futures::channel::oneshot;
    use gpui_scheduler::{BackgroundExecutor, ThreadPriority, TimerGuard};

    #[derive(Default)]
    struct SmokeDispatcher {
        expected_priority: ThreadPriority,
        delayed_start: Option<std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>>>,
        timers: Arc<parking_lot::Mutex<Vec<(usize, Option<RunnableVariant>)>>>,
        next_timer: std::sync::atomic::AtomicUsize,
        timer_resolution_acquires: std::sync::atomic::AtomicUsize,
        timer_resolution_releases: Arc<std::sync::atomic::AtomicUsize>,
    }

    fn background_executor(expected_priority: ThreadPriority) -> BackgroundExecutor {
        let dispatcher = Arc::new(SmokeDispatcher {
            expected_priority,
            ..Default::default()
        });
        BackgroundExecutor::new(Arc::new(PlatformScheduler::new(dispatcher)))
    }

    impl PlatformDispatcher for SmokeDispatcher {
        fn is_main_thread(&self) -> bool {
            false
        }
        fn dispatch(&self, _runnable: RunnableVariant, _priority: Priority) {
            panic!("SmokeDispatcher should not be asked to dispatch in this test");
        }
        fn idle_time_remaining(&self) -> Option<Duration> {
            Some(Duration::from_millis(5))
        }
        fn dispatch_after(&self, _duration: Duration, runnable: RunnableVariant) -> TimerGuard {
            let id = self
                .next_timer
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.timers.lock().push((id, Some(runnable)));
            let timers = self.timers.clone();
            TimerGuard::new(std::mem::DropGuard::new((timers, id), |(timers, id)| {
                timers.lock().retain(|(timer, _)| *timer != id);
            }))
        }
        fn spawn_dedicated_thread(
            &self,
            name: String,
            priority: ThreadPriority,
            body: Box<dyn FnOnce() + Send>,
        ) -> anyhow::Result<()> {
            assert_eq!(priority, self.expected_priority);
            if let Some(delayed) = &self.delayed_start {
                delayed.send(body).unwrap();
                return Ok(());
            }
            std::thread::Builder::new().name(name).spawn(body)?;
            Ok(())
        }
        fn increase_timer_resolution(&self) -> Option<ParkGuard> {
            use std::sync::atomic::Ordering::SeqCst;
            self.timer_resolution_acquires.fetch_add(1, SeqCst);
            let releases = self.timer_resolution_releases.clone();
            Some(ParkGuard::new(std::mem::DropGuard::new(
                releases,
                |releases| {
                    releases.fetch_add(1, SeqCst);
                },
            )))
        }
    }

    #[test]
    fn idle_polls_forward_timeout_and_budget_on_every_wake() {
        let dispatcher = Arc::new(SmokeDispatcher::default());
        let idle = Arc::new(parking_lot::Mutex::new(None));
        let session = ForegroundSession::new(dispatcher, {
            let idle = idle.clone();
            move |dispatch| {
                assert!(idle.lock().replace(dispatch).is_none());
            }
        });
        let foreground = session.executor();
        let timeout = Some(Duration::from_millis(100));
        let (tx, rx) = oneshot::channel();
        let executor = foreground.clone();
        let task = foreground.spawn_when_idle(timeout, async move {
            rx.await.unwrap();
            executor.idle_time_remaining()
        });
        let poll = || {
            let dispatch = idle.lock().take().unwrap();
            assert_eq!(dispatch, LocalDispatch::WhenIdle { timeout });
            assert!(session.turn_kind(TurnKind::Idle));
        };
        poll();
        assert!(!task.is_ready());
        tx.send(()).unwrap();
        poll();
        assert_eq!(
            futures::executor::block_on(task),
            Some(Duration::from_millis(5))
        );
    }

    #[test]
    fn high_priority_reaches_the_platform_and_pins_local_work() {
        let session = ForegroundSession::new(
            Arc::new(SmokeDispatcher {
                expected_priority: ThreadPriority::High,
                ..Default::default()
            }),
            |_| {},
        );
        let foreground = session.executor();
        let task = foreground
            .background_executor()
            .spawn_dedicated_with_priority(ThreadPriority::High, |local| async move {
                let thread = std::thread::current().id();
                let child = local.spawn(async { std::thread::current().id() }).await;
                let idle = local
                    .spawn_when_idle(None, async { std::thread::current().id() })
                    .await;
                assert_eq!(idle, thread);
                (thread, child)
            });
        let (thread, child) = futures::executor::block_on(task);
        assert_ne!(thread, std::thread::current().id());
        assert_eq!(child, thread);
    }

    #[test]
    fn a_timer_cancels_its_platform_timer_when_dropped_or_completed() {
        use futures::{FutureExt as _, task::ArcWake};
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

        struct Woken(AtomicBool);
        impl ArcWake for Woken {
            fn wake_by_ref(this: &Arc<Self>) {
                this.0.store(true, SeqCst);
            }
        }

        let dispatcher = Arc::new(SmokeDispatcher::default());
        let background =
            BackgroundExecutor::new(Arc::new(PlatformScheduler::new(dispatcher.clone())));
        let delay = Duration::from_secs(1);
        let pending = || dispatcher.timers.lock().len();

        let mut dropped = background.timer(delay);
        let woken = Arc::new(Woken(AtomicBool::new(false)));
        let waker = futures::task::waker(woken.clone());
        let mut cx = std::task::Context::from_waker(&waker);
        assert!(dropped.poll_unpin(&mut cx).is_pending());
        assert_eq!(pending(), 1);
        drop(dropped);
        assert_eq!(pending(), 0);
        assert!(!woken.0.load(SeqCst), "nothing waits for a dropped timer");

        let mut completed = background.timer(delay);
        let runnable = dispatcher.timers.lock()[0].1.take().unwrap();
        runnable.run();
        assert_eq!(pending(), 1);
        assert_eq!((&mut completed).now_or_never(), Some(()));
        assert_eq!(pending(), 0, "a completed timer needs no platform timer");
        assert_eq!(completed.now_or_never(), Some(()));
    }

    #[test]
    fn spawn_blocking_uses_a_separate_pool() {
        let session = ForegroundSession::new(Arc::new(SmokeDispatcher::default()), |_| {});
        let background = session.executor().background_executor();
        let task = background.spawn_blocking(|| (std::thread::current().id(), 42));
        let (worker, result) = futures::executor::block_on(task);
        assert_ne!(worker, std::thread::current().id());
        assert_eq!(result, 42);
    }

    #[test]
    fn platform_executors_share_scheduler() {
        let session = ForegroundSession::new(Arc::new(SmokeDispatcher::default()), |_| {});
        let foreground = session.executor();
        let background = foreground.background_executor();
        assert!(Arc::ptr_eq(
            foreground.as_ref().scheduler(),
            background.as_ref().scheduler(),
        ));
    }

    #[test]
    fn dedicated_executor_tasks_share_one_thread() {
        let session = ForegroundSession::new(Arc::new(SmokeDispatcher::default()), |_| {});
        let dedicated = session
            .executor()
            .background_executor()
            .dedicated_executor();

        let first = dedicated.spawn(async { std::thread::current().id() });
        let second = dedicated.spawn(async { std::thread::current().id() });

        let first = futures::executor::block_on(first);
        let second = futures::executor::block_on(second);

        assert_eq!(first, second, "tasks must share the dedicated thread");
        assert_ne!(
            first,
            std::thread::current().id(),
            "dedicated tasks must not run on the spawning thread"
        );
    }

    #[test]
    fn dropping_a_dedicated_executor_cancels_parked_work_on_the_worker() {
        let background = background_executor(ThreadPriority::Normal);
        let dedicated = background.dedicated().executor();
        let (notify, dropped) = std::sync::mpsc::channel();
        let (_wake, woken) = futures::channel::oneshot::channel::<()>();
        let parked = dedicated.spawn(async move {
            let _guard = std::mem::DropGuard::new(notify, |tx| {
                let _ = tx.send(std::thread::current().id());
            });
            woken.await.ok();
        });
        parked.detach();
        let worker =
            futures::executor::block_on(dedicated.spawn(async { std::thread::current().id() }));
        drop(dedicated);
        assert_eq!(
            dropped.recv_timeout(Duration::from_secs(2)).unwrap(),
            worker
        );
    }

    #[test]
    fn dropping_a_dedicated_executor_cancels_the_queue_behind_an_active_poll() {
        let background = background_executor(ThreadPriority::Normal);
        let dedicated = background.dedicated().executor();
        let (entered, started) = std::sync::mpsc::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let active = dedicated.spawn(async move {
            entered.send(()).unwrap();
            gate.recv().unwrap();
        });
        started.recv().unwrap();
        let queued = dedicated.spawn(async { 42 });
        drop(dedicated);
        release.send(()).unwrap();
        // The active poll finishes, but its task was already cancelled.
        assert_eq!(futures::executor::block_on(active.fallible()), None);
        assert_eq!(futures::executor::block_on(queued.fallible()), None);
    }

    fn delayed_worker() -> (
        BackgroundExecutor,
        std::sync::mpsc::Receiver<Box<dyn FnOnce() + Send>>,
    ) {
        let (sender, receiver) = std::sync::mpsc::channel();
        let dispatcher = Arc::new(SmokeDispatcher {
            delayed_start: Some(sender),
            ..Default::default()
        });
        let background = BackgroundExecutor::new(Arc::new(PlatformScheduler::new(dispatcher)));
        (background, receiver)
    }

    #[test]
    fn discarded_worker_start_cancels_the_submitted_task() {
        use futures::FutureExt;
        let (background, receiver) = delayed_worker();
        let task = background.spawn_dedicated(|_| async { 42 });
        assert!(!task.is_ready());
        drop(receiver.try_recv().unwrap());
        assert_eq!(task.fallible().now_or_never(), Some(None));
    }

    #[test]
    fn cancelling_before_worker_start_skips_the_local_future_factory() {
        let (background, receiver) = delayed_worker();
        let (called, calls) = std::sync::mpsc::channel();
        let task = background.spawn_dedicated(move |_| {
            called.send(()).unwrap();
            async {}
        });
        let start = receiver.try_recv().unwrap();
        drop(task);
        start();
        assert_eq!(
            calls.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        );
    }

    #[test]
    fn spawn_dedicated_runs_on_a_real_separate_thread() {
        let background = background_executor(ThreadPriority::Normal);
        let task = background.spawn_dedicated(|_executor| async move {
            let thread_id_before = std::thread::current().id();
            futures::future::ready(()).await;
            let thread_id_after = std::thread::current().id();
            assert_eq!(thread_id_before, thread_id_after);
            (thread_id_before, "ran")
        });
        let (dedicated_thread_id, message) = futures::executor::block_on(task);
        assert_eq!(message, "ran");
        assert_ne!(
            dedicated_thread_id,
            std::thread::current().id(),
            "dedicated future ran on the test thread"
        );
    }

    #[test]
    fn dedicated_builder_names_the_thread() {
        let background = background_executor(ThreadPriority::Normal);
        let task = background
            .dedicated()
            .name("named-dedicated")
            .spawn(|_executor| async move { std::thread::current().name().map(str::to_owned) });
        let name = futures::executor::block_on(task);
        assert_eq!(name.as_deref(), Some("named-dedicated"));
    }

    #[test]
    fn dedicated_builder_executor_uses_configured_name_and_priority() {
        let background = background_executor(ThreadPriority::UserInteractive);
        let dedicated = background
            .dedicated()
            .name("named-executor")
            .priority(ThreadPriority::UserInteractive)
            .executor();
        let name = futures::executor::block_on(
            dedicated.spawn(async { std::thread::current().name().map(str::to_owned) }),
        );
        assert_eq!(name.as_deref(), Some("named-executor"));
    }

    #[test]
    fn spawn_dedicated_returns_not_send_future_output() {
        // The whole point of `spawn_dedicated` is that the future can be
        // `!Send`. Constructing one with `Rc<RefCell<_>>` ensures the
        // signature actually permits it.
        use std::cell::RefCell;
        use std::rc::Rc;

        let background = background_executor(ThreadPriority::Normal);
        let task = background.spawn_dedicated(|_executor| async move {
            let state = Rc::new(RefCell::new(0_i32));
            for _ in 0..3 {
                *state.borrow_mut() += 1;
            }
            *state.borrow()
        });
        let output = futures::executor::block_on(task);
        assert_eq!(output, 3);
    }

    #[test]
    fn cancelling_parked_non_send_root_drops_it_on_the_worker() {
        let background = background_executor(ThreadPriority::Normal);
        let (wake, wait) = oneshot::channel::<()>();
        let (parked, started) = std::sync::mpsc::channel();
        let (notify, dropped) = std::sync::mpsc::channel();
        let root = background.spawn_dedicated(move |local| async move {
            let guard = std::rc::Rc::new(std::mem::DropGuard::new(notify, |tx| {
                let _ = tx.send(std::thread::current().id());
            }));
            // This child can only run once the root has returned Pending.
            local
                .spawn(async move {
                    parked.send(std::thread::current().id()).unwrap();
                })
                .detach();
            let _ = wait.await;
            drop(guard);
        });
        let worker = started.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_ne!(worker, std::thread::current().id());
        drop(root);
        assert_eq!(
            dropped.recv_timeout(Duration::from_secs(2)).unwrap(),
            worker
        );
        drop(wake);
    }

    #[test]
    fn spawn_dedicated_dropping_task_cancels_future() {
        use parking_lot::Mutex;
        use std::sync::mpsc;

        let background = background_executor(ThreadPriority::Normal);

        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (after_park_tx, after_park_rx) = mpsc::channel::<()>();
        let observed_post_await_write = Arc::new(Mutex::new(false));

        let task = {
            let observed_post_await_write = observed_post_await_write.clone();
            background.spawn_dedicated(move |_executor| async move {
                // Announce that the future is live on the dedicated thread.
                started_tx
                    .send(())
                    .expect("started signal must be received");
                // Park forever. Dropping the `Task` must cancel us here so
                // the code below this `await` never runs.
                futures::future::pending::<()>().await;
                *observed_post_await_write.lock() = true;
                after_park_tx
                    .send(())
                    .expect("after-park signal must be received");
            })
        };

        // Wait until the dedicated future is actually parked at the await.
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("dedicated future failed to start");

        // Drop the root Task: this must cancel the future.
        drop(task);

        // If cancellation works, the future never advances past `pending`,
        // so this recv must time out.
        assert!(
            after_park_rx
                .recv_timeout(Duration::from_millis(100))
                .is_err(),
            "dedicated future advanced past the await after its Task was dropped"
        );
        assert!(
            !*observed_post_await_write.lock(),
            "dedicated future ran code past the cancellation point"
        );
    }

    #[test]
    fn spawn_dedicated_thread_tears_down_after_work_completes() {
        use std::sync::mpsc;

        // Fires from `Drop` so we observe teardown of the dedicated future's
        // captured state on whichever thread runs its destructor.
        struct DropSignal {
            tx: Option<mpsc::Sender<std::thread::ThreadId>>,
        }
        impl Drop for DropSignal {
            fn drop(&mut self) {
                if let Some(tx) = self.tx.take() {
                    let _ = tx.send(std::thread::current().id());
                }
            }
        }

        let background = background_executor(ThreadPriority::Normal);
        let (started_tx, started_rx) = mpsc::channel::<std::thread::ThreadId>();
        let (drop_tx, drop_rx) = mpsc::channel::<std::thread::ThreadId>();

        let task = background.spawn_dedicated(move |_executor| async move {
            // Captured by the future's state. When the future completes and
            // its state is dropped on the dedicated thread, this guard's
            // `Drop` fires and reports the thread id it ran on.
            let _guard = DropSignal { tx: Some(drop_tx) };
            started_tx
                .send(std::thread::current().id())
                .expect("started signal must be received");
            // Future returns immediately. The dedicated thread should then
            // drop the future (firing _guard), exit the recv loop, and exit.
        });

        let dedicated_thread_id = started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("dedicated future failed to start");
        assert_ne!(
            dedicated_thread_id,
            std::thread::current().id(),
            "dedicated future ran on the test thread"
        );

        // Drive the root task to completion so its body finishes.
        futures::executor::block_on(task);

        // The guard's drop runs from the dedicated thread as it tears down
        // the future's captured state. If the executor/recv-loop were
        // keeping the future alive past task completion, this would hang.
        let drop_thread_id = drop_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("dedicated future's captured state was not dropped after task completion");
        assert_eq!(
            drop_thread_id, dedicated_thread_id,
            "dedicated future's captured state must be dropped on the dedicated thread, not elsewhere"
        );
    }

    #[test]
    fn spawn_dedicated_detached_child_outlives_root() {
        use std::sync::mpsc;

        let background = background_executor(ThreadPriority::Normal);

        // `gate_rx` lets the detached child park until the test explicitly
        // releases it — after we've already observed the root completing.
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let (child_done_tx, child_done_rx) = mpsc::channel::<std::thread::ThreadId>();

        let task = background.spawn_dedicated(move |executor| async move {
            executor
                .spawn(async move {
                    // Blocking on `recv` is normally wrong inside an
                    // executor, but the dedicated thread is exclusive to
                    // this session, so blocking the only future on it is
                    // fine — this is the property `spawn_dedicated` is
                    // designed to provide.
                    gate_rx
                        .recv()
                        .expect("gate sender dropped before child resumed");
                    child_done_tx
                        .send(std::thread::current().id())
                        .expect("child_done receiver dropped");
                })
                .detach();
            // Root finishes here. The detached child must keep the
            // dedicated thread alive until it completes.
        });

        futures::executor::block_on(task);

        // Negative assertion: the child has not finished, because the gate
        // hasn't been released yet.
        assert!(
            child_done_rx
                .recv_timeout(Duration::from_millis(50))
                .is_err(),
            "detached child finished before being released"
        );

        // Release the gate. The detached child should now complete on the
        // dedicated thread.
        gate_tx.send(()).expect("gate receiver dropped");

        let child_thread_id = child_done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("detached child failed to complete after gate was released");
        assert_ne!(
            child_thread_id,
            std::thread::current().id(),
            "detached child ran on the test thread instead of the dedicated thread"
        );
    }

    #[test]
    fn timed_blocking_acquires_timer_resolution_only_when_parking() {
        use std::sync::atomic::Ordering::SeqCst;

        let dispatcher = Arc::new(SmokeDispatcher::default());
        let session = ForegroundSession::new(dispatcher.clone(), |_| {});
        let foreground = session.executor();

        assert_eq!(
            foreground
                .block_with_timeout(Duration::from_secs(1), async { 7 })
                .ok(),
            Some(7),
        );
        assert_eq!(dispatcher.timer_resolution_acquires.load(SeqCst), 0);

        assert!(
            foreground
                .block_with_timeout(Duration::from_millis(2), futures::future::pending::<()>())
                .is_err()
        );
        assert_eq!(dispatcher.timer_resolution_acquires.load(SeqCst), 1);
        assert_eq!(dispatcher.timer_resolution_releases.load(SeqCst), 1);
    }

    #[test]
    fn default_dispatcher_has_no_timed_park_guard() {
        struct DefaultDispatcher;

        impl PlatformDispatcher for DefaultDispatcher {
            fn is_main_thread(&self) -> bool {
                true
            }
            fn dispatch(&self, _runnable: RunnableVariant, _priority: Priority) {}
            fn dispatch_after(
                &self,
                _duration: Duration,
                _runnable: RunnableVariant,
            ) -> TimerGuard {
                TimerGuard::new(())
            }
            fn spawn_dedicated_thread(
                &self,
                _name: String,
                _priority: ThreadPriority,
                _body: Box<dyn FnOnce() + Send>,
            ) -> anyhow::Result<()> {
                Ok(())
            }
        }

        let scheduler = PlatformScheduler::new(Arc::new(DefaultDispatcher));
        assert!(scheduler.prepare_timed_park().is_none());
    }

    #[cfg(feature = "profiler")]
    #[test]
    fn foreground_session_emits_idle_boundaries_only_when_inbox_drains() {
        use crate::profiler::ActionTiming;
        use crate::profiler::journal::{
            ForegroundJournalEntry, IntervalBoundary, install_test_foreground_journal,
            record_action, test_executor,
        };

        let (executor, clock) = test_executor();
        let (journal, _guard) = install_test_foreground_journal(64, 4, executor);
        let mut collector = journal.collector();

        let unpolled = ForegroundSession::new(Arc::new(SmokeDispatcher::default()), |_| {});
        for _ in 0..3 {
            unpolled.executor().spawn(async {}).detach();
        }
        drop(unpolled);

        let active = ForegroundSession::new(Arc::new(SmokeDispatcher::default()), |_| {});
        let record_work = move || {
            let start = clock.now();
            clock.advance(Duration::from_millis(5));
            record_action(ActionTiming {
                name: "test",
                start,
                end: clock.now(),
            });
        };

        let first_work = record_work.clone();
        active
            .executor()
            .spawn(async move {
                first_work();
            })
            .detach();
        let send_executor = active.executor().to_send();
        active
            .executor()
            .spawn(async move {
                // Dropping the last `SendForegroundExecutor` handle inside a turn must not
                // keep `end_turn` from observing zero pending turns and emitting
                // `IntervalBoundary::Idle`.
                drop(send_executor);
                record_work();
            })
            .detach();

        assert!(active.turn());
        let after_first = collector.collect_unseen().entries;
        assert!(
            !after_first.iter().any(|entry| matches!(
                entry,
                ForegroundJournalEntry::Boundary(IntervalBoundary::Idle { .. })
            )),
            "queued second turn must suppress Idle boundary after first turn, got {after_first:?}"
        );

        assert!(active.turn());
        let after_second = collector.collect_unseen().entries;
        assert!(
            after_second.iter().any(|entry| matches!(
                entry,
                ForegroundJournalEntry::Boundary(IntervalBoundary::Idle { .. })
            )),
            "expected an Idle boundary once the active session's inbox is empty, got {after_second:?}"
        );
    }

    fn coalesced_session() -> (ForegroundSession<Coalesced>, Rc<dyn Fn() -> usize>) {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let wakes = Arc::new(AtomicUsize::new(0));
        let session = ForegroundSession::with_wake(Arc::new(SmokeDispatcher::default()), {
            let wakes = wakes.clone();
            move || {
                wakes.fetch_add(1, SeqCst);
            }
        });
        (session, Rc::new(move || wakes.swap(0, SeqCst)))
    }

    #[test]
    fn a_slice_ends_when_it_runs_out_of_work_or_time() {
        let (session, take_wakes) = coalesced_session();
        let executor = session.executor();
        let spawn = || executor.spawn(async {}).detach();

        spawn();
        spawn();
        assert_eq!(take_wakes(), 1);
        let mut slice = session.slice(Duration::MAX);
        assert_eq!(slice.turn(), SliceTurn::Ran);
        assert_eq!(slice.turn(), SliceTurn::Ran);
        assert_eq!(slice.turn(), SliceTurn::Empty);
        assert_eq!(take_wakes(), 0);

        // The empty slice armed the next wake. Without a budget, one turn runs.
        spawn();
        spawn();
        assert_eq!(take_wakes(), 1);
        let mut slice = session.slice(Duration::ZERO);
        assert_eq!(slice.turn(), SliceTurn::Ran);
        assert_eq!(slice.turn(), SliceTurn::Yielded);
        assert_eq!(session.pending_turns(), 1);
        assert_eq!(take_wakes(), 0);
        session.rearm_or_wake();
        assert_eq!(take_wakes(), 1);

        // Work that arrives just as the session runs out still gets a turn.
        let mut slice = session.slice(Duration::MAX);
        assert_eq!(slice.turn(), SliceTurn::Ran);
        let mut ran = Vec::new();
        let turn = slice.turn_with(|turn| {
            let first = ran.is_empty();
            ran.push(turn.run());
            if first {
                spawn();
            }
        });
        assert_eq!(turn, SliceTurn::Ran);
        assert_eq!(ran, [false, true]);
        assert_eq!(slice.turn(), SliceTurn::Empty);

        // A task that yields waits for the event loop, whatever the budget.
        executor.spawn(crate::yield_now()).detach();
        let mut slice = session.slice(Duration::MAX);
        assert_eq!(slice.turn(), SliceTurn::Ran);
        assert_eq!(slice.turn(), SliceTurn::Yielded);
        session.rearm_or_wake();
        let mut slice = session.slice(Duration::MAX);
        assert_eq!(slice.turn(), SliceTurn::Ran);
        assert_eq!(slice.turn(), SliceTurn::Empty);
    }

    #[test]
    #[cfg(feature = "profiler")]
    fn polls_in_a_slice_are_timed_back_to_back() {
        use crate::{TasksIncluded, profiler};
        const WORK: Duration = Duration::from_millis(2);

        let _guard = profiler::TraceTestGuard::new();
        let _trace = profiler::trace_scope();
        let (session, _) = coalesced_session();
        let executor = session.executor();
        for _ in 0..4 {
            executor.spawn(async {}).detach();
        }

        let mut slice = session.slice(Duration::MAX);
        assert_eq!(slice.turn(), SliceTurn::Ran);
        // What is done around a turn is part of it, like draining the objects
        // that the task left in an autorelease pool.
        let turn = slice.turn_with(|turn| {
            assert!(turn.run());
            std::thread::sleep(WORK);
        });
        assert_eq!(turn, SliceTurn::Ran);
        assert_eq!(slice.turn(), SliceTurn::Ran);
        std::thread::sleep(WORK);
        slice.did_other_work();
        assert_eq!(slice.turn(), SliceTurn::Ran);

        let timings = profiler::get_current_thread_task_timings(TasksIncluded::OnlyCompleted);
        let [first, second, third, fourth] = timings.timings[..] else {
            panic!("expected four polls, got {timings:?}");
        };
        assert_eq!(second.start, first.end.0);
        assert!(second.poll_duration() >= WORK);
        assert_eq!(third.start, second.end.0);
        assert!(fourth.start - third.end.0 >= WORK);
    }

    #[test]
    #[cfg(feature = "profiler")]
    fn a_suspend_drops_only_the_poll_it_happened_in() {
        use crate::profiler::journal::{
            ForegroundEvent, ForegroundJournalEntry, advance_test_suspended_time,
            install_test_foreground_journal, test_executor,
        };
        // Long enough for the journal to record the poll by itself.
        const POLL: Duration = Duration::from_millis(1);
        const SUSPEND: Duration = Duration::from_secs(2);

        let (journal, _guard) = install_test_foreground_journal(32, 4, test_executor().0);
        let mut collector = journal.collector();
        let (session, _) = coalesced_session();
        let executor = session.executor();
        let poll = || async { std::thread::sleep(POLL) };
        executor.spawn(poll()).detach();
        executor
            .spawn(async {
                std::thread::sleep(POLL);
                advance_test_suspended_time(SUSPEND);
            })
            .detach();
        executor.spawn(poll()).detach();

        // A suspend before the slice doesn't count against its first poll.
        advance_test_suspended_time(SUSPEND);
        let mut slice = session.slice(Duration::MAX);
        let mut recorded = Vec::new();
        while slice.turn() == SliceTurn::Ran {
            let entries = collector.collect_unseen().entries;
            recorded.push(entries.iter().any(|entry| {
                matches!(
                    entry,
                    ForegroundJournalEntry::Event(ForegroundEvent::TaskPoll(_))
                )
            }));
        }
        assert_eq!(recorded, [true, false, true]);
    }

    #[test]
    #[cfg(feature = "profiler")]
    fn a_slice_seals_an_interval_only_when_it_ends() {
        use crate::profiler::journal::{
            ForegroundJournalEntry, IntervalBoundary, advance_test_suspended_time,
            install_test_foreground_journal, test_executor,
        };
        let (journal, _guard) = install_test_foreground_journal(32, 4, test_executor().0);
        let mut collector = journal.collector();
        let mut new_boundaries = || {
            let entries = collector.collect_unseen().entries;
            entries
                .into_iter()
                .filter_map(|entry| match entry {
                    ForegroundJournalEntry::Boundary(boundary) => Some(boundary),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let (session, _) = coalesced_session();
        let executor = session.executor();
        // Long enough for the journal to record the poll by itself.
        let long_poll = || async { std::thread::sleep(Duration::from_millis(1)) };

        executor.spawn(long_poll()).detach();
        let mut slice = session.slice(Duration::MAX);
        assert_eq!(slice.turn(), SliceTurn::Ran);
        assert!(new_boundaries().is_empty());
        assert_eq!(slice.turn(), SliceTurn::Empty);
        assert!(matches!(
            new_boundaries()[..],
            [IntervalBoundary::Idle { .. }]
        ));
        drop(slice);
        assert!(new_boundaries().is_empty());

        // A slice that is dropped early ends too.
        executor.spawn(long_poll()).detach();
        let mut slice = session.slice(Duration::MAX);
        assert_eq!(slice.turn(), SliceTurn::Ran);
        drop(slice);
        assert!(matches!(
            new_boundaries()[..],
            [IntervalBoundary::Idle { .. }]
        ));
        session.rearm_or_wake();

        // A suspend during a short poll is found once, when the slice ends.
        executor
            .spawn(async { advance_test_suspended_time(Duration::from_secs(2)) })
            .detach();
        let mut slice = session.slice(Duration::MAX);
        assert_eq!(slice.turn(), SliceTurn::Ran);
        assert!(new_boundaries().is_empty());
        assert_eq!(slice.turn(), SliceTurn::Empty);
        assert!(matches!(
            new_boundaries()[..],
            [IntervalBoundary::PowerTransition { .. }]
        ));
        assert_eq!(session.slice(Duration::MAX).turn(), SliceTurn::Empty);
        assert!(new_boundaries().is_empty());
    }
}
