#[cfg(not(target_family = "wasm"))]
use crate::local_session::Host;
use crate::{
    DedicatedOptions, Instant, LocalDispatch, Priority, RunnableMeta, Scheduler, SessionId,
    SystemTime, ThreadPriority, Timer,
    local_session::{PanicTarget, SessionHandle, SessionSeed, SessionState, SessionTask},
};
use async_task::Runnable;
use std::{
    future::Future,
    mem::DropGuard,
    pin::Pin,
    rc::Rc,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

/// Spawns futures onto a [`LocalSession`], which polls them in order on its thread.
///
/// It is `!Send`, like the session: the futures it accepts need not be `Send`, so
/// they must already be on the thread that polls and drops them. Use
/// [`Self::to_send`] to submit work from other threads.
///
/// [`LocalSession`]: crate::LocalSession
#[derive(Clone)]
pub struct LocalExecutor {
    session: Rc<SessionState>,
}

impl LocalExecutor {
    pub(crate) fn new(session: Rc<SessionState>) -> Self {
        Self { session }
    }

    /// Creates a thread-safe handle that submits `Send` futures to this executor's session.
    pub fn to_send(&self) -> SendLocalExecutor {
        SendLocalExecutor {
            _scheduler: self.scheduler().clone(),
            session: self.session.handle(),
        }
    }

    pub fn session_id(&self) -> SessionId {
        self.session.session_id()
    }

    pub fn scheduler(&self) -> &Arc<dyn Scheduler> {
        self.session.scheduler()
    }

    /// Whether this executor runs on a `TestScheduler`.
    pub fn is_test(&self) -> bool {
        self.scheduler().is_test()
    }

    #[track_caller]
    pub fn spawn<F>(&self, future: F) -> Task<F::Output>
    where
        F: Future + 'static,
        F::Output: 'static,
    {
        Task(TaskState::Session(
            self.session.spawn(future, LocalDispatch::Normal),
        ))
    }

    /// Requests idle polls. Threads without idle time, such as dedicated ones,
    /// treat them as ordinary local work.
    #[track_caller]
    pub fn spawn_when_idle<F>(&self, timeout: Option<Duration>, future: F) -> Task<F::Output>
    where
        F: Future + 'static,
        F::Output: 'static,
    {
        let dispatch = LocalDispatch::WhenIdle { timeout };
        Task(TaskState::Session(self.session.spawn(future, dispatch)))
    }

    /// Blocks the thread until the future completes. This session doesn't get
    /// turns meanwhile, so waiting for one of its own tasks deadlocks.
    #[cfg(not(target_family = "wasm"))]
    pub fn block_on<Fut: Future>(&self, future: Fut) -> Fut::Output {
        use std::cell::Cell;

        let output = Cell::new(None);
        let future = async {
            output.set(Some(future.await));
        };
        let mut future = std::pin::pin!(future);

        self.block(future.as_mut(), None);

        output.take().expect("block_on future did not complete")
    }

    /// Block until the future completes or timeout occurs.
    /// Returns Ok(output) if completed, Err(future) if timed out.
    #[cfg(not(target_family = "wasm"))]
    pub fn block_with_timeout<Fut: Future>(
        &self,
        timeout: Duration,
        future: Fut,
    ) -> Result<Fut::Output, impl Future<Output = Fut::Output> + use<Fut>> {
        use std::cell::Cell;

        let output = Cell::new(None);
        let mut future = Box::pin(future);

        {
            let future_ref = &mut future;
            let wrapper = async {
                output.set(Some(future_ref.await));
            };
            let mut wrapper = std::pin::pin!(wrapper);

            self.block(wrapper.as_mut(), Some(timeout));
        }

        match output.take() {
            Some(value) => Ok(value),
            None => Err(future),
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn block(&self, future: Pin<&mut dyn Future<Output = ()>>, timeout: Option<Duration>) {
        match self.session.host() {
            Host::Thread => block_thread(future, timeout),
            #[cfg(any(test, feature = "test-support"))]
            Host::Test(driver) => {
                driver.block(Some(self.session_id()), future, timeout);
            }
        }
    }

    /// Starts a timer now. A zero duration is immediately ready.
    #[track_caller]
    pub fn timer(&self, duration: Duration) -> Timer {
        Timer::after(self.scheduler().as_ref(), duration)
    }

    pub fn now(&self) -> Instant {
        self.scheduler().clock().now()
    }

    /// Spawn a closure on a fresh session pinned to its own [`LocalExecutor`].
    /// The closure runs on a new OS thread under `PlatformScheduler`, or on
    /// the test scheduler's loop under `TestScheduler`.
    ///
    /// The returned `Task` represents the dedicated work: dropping it cancels
    /// the dedicated closure, `.await`ing it yields the closure's return
    /// value, `.detach()`ing it lets the dedicated work run independently of
    /// the caller.
    #[track_caller]
    pub fn spawn_dedicated<F, Fut>(&self, f: F) -> Task<Fut::Output>
    where
        F: FnOnce(LocalExecutor) -> Fut + Send + 'static,
        Fut: Future + 'static,
        Fut::Output: Send + 'static,
    {
        self.dedicated().spawn(f)
    }

    /// Returns a builder for dedicated work, which can name the thread it runs on.
    pub fn dedicated(&self) -> DedicatedBuilder {
        DedicatedBuilder::new(self.scheduler().clone())
    }
}

/// Submits `Send` futures from any thread to a [`LocalExecutor`]'s session.
///
/// Retains the scheduler and the session independently of the original executor.
#[derive(Clone)]
pub struct SendLocalExecutor {
    _scheduler: Arc<dyn Scheduler>,
    session: SessionHandle,
}

impl SendLocalExecutor {
    /// Spawns a future whose polls run on the original executor's thread.
    #[track_caller]
    pub fn spawn<F>(&self, future: F) -> Task<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        Task(TaskState::Session(
            self.session.spawn(PanicTarget::Session, |_| future),
        ))
    }
}

/// Parks the current thread until the future completes or the timeout elapses.
#[cfg(not(target_family = "wasm"))]
fn block_thread(mut future: Pin<&mut dyn Future<Output = ()>>, timeout: Option<Duration>) {
    use std::{
        sync::atomic::{AtomicBool, Ordering::SeqCst},
        task::{Wake, Waker},
        thread::{self, Thread},
    };

    struct Unpark {
        thread: Thread,
        // Nested blocks share the thread's token, so each tracks its own wakes.
        woken: AtomicBool,
    }

    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.woken.store(true, SeqCst);
            self.thread.unpark();
        }
    }

    let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
    let unpark = Arc::new(Unpark {
        thread: thread::current(),
        woken: AtomicBool::new(false),
    });
    let waker = Waker::from(unpark.clone());
    let mut cx = Context::from_waker(&waker);
    while future.as_mut().poll(&mut cx).is_pending() {
        loop {
            // Checked even after a wake, as a busy future may never stop waking itself.
            let remaining =
                deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
            if remaining.is_some_and(|remaining| remaining.is_zero()) {
                return;
            }
            if unpark.woken.swap(false, SeqCst) {
                break;
            }
            match remaining {
                Some(remaining) => thread::park_timeout(remaining),
                None => thread::park(),
            }
        }
    }
}

/// Configures dedicated work before spawning it, like [`std::thread::Builder`].
///
/// Returned by [`LocalExecutor::dedicated`] and [`BackgroundExecutor::dedicated`].
/// [`spawn`](Self::spawn) behaves like `spawn_dedicated` on those executors.
#[must_use = "dedicated work only starts when `spawn` or `executor` is called"]
pub struct DedicatedBuilder {
    scheduler: Arc<dyn Scheduler>,
    options: DedicatedOptions,
}

impl DedicatedBuilder {
    fn new(scheduler: Arc<dyn Scheduler>) -> Self {
        Self {
            scheduler,
            options: DedicatedOptions::default(),
        }
    }

    /// Names the thread the work runs on, as shown in debuggers, profilers and
    /// crash reports. Schedulers that don't create a thread, such as
    /// `TestScheduler`, ignore the name.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.options.name = Some(name.into());
        self
    }

    /// Sets the scheduling priority of the dedicated thread.
    ///
    /// Prefer [`ThreadPriority`]. For compatibility, [`Priority::High`] and
    /// [`Priority::Low`] map to [`ThreadPriority::UserInteractive`] and
    /// [`ThreadPriority::Utility`], respectively.
    pub fn priority(mut self, priority: impl Into<ThreadPriority>) -> Self {
        self.options.priority = priority.into();
        self
    }

    /// Starts a long-lived [`DedicatedExecutor`] with these options.
    ///
    /// Under `TestScheduler` the session runs on the deterministic test loop
    /// and thread options such as name and priority are ignored.
    #[track_caller]
    pub fn executor(self) -> DedicatedExecutor {
        self.scheduler.start_dedicated_session(self.options)
    }

    /// Spawns `f` on a fresh session pinned to its own [`LocalExecutor`]. See
    /// [`BackgroundExecutor::spawn_dedicated`].
    #[track_caller]
    pub fn spawn<F, Fut>(self, f: F) -> Task<Fut::Output>
    where
        F: FnOnce(LocalExecutor) -> Fut + Send + 'static,
        Fut: Future + 'static,
        Fut::Output: Send + 'static,
    {
        let DedicatedExecutor { session } =
            self.scheduler.clone().start_dedicated_session(self.options);
        // The task outlives this handle, so dropping it must not cancel the session.
        let session = DropGuard::dismiss(session);
        Task(TaskState::Session(session.spawn(
            PanicTarget::Awaiter,
            |state| {
                let local = LocalExecutor::new(state.clone());
                async move { f(local).await }
            },
        )))
    }
}

#[derive(Clone)]
pub struct BackgroundExecutor {
    scheduler: Arc<dyn Scheduler>,
}

impl BackgroundExecutor {
    pub fn new(scheduler: Arc<dyn Scheduler>) -> Self {
        Self { scheduler }
    }

    #[track_caller]
    pub fn spawn<F>(&self, future: F) -> Task<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.spawn_with_priority(Priority::default(), future)
    }

    #[track_caller]
    pub fn spawn_with_priority<F>(&self, priority: Priority, future: F) -> Task<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        #[allow(deprecated)]
        if priority == Priority::RealtimeAudio {
            return self.spawn_realtime(future);
        }
        self.spawn_with_dispatch(future, move |scheduler, runnable| {
            scheduler.schedule_background_with_priority(runnable, priority);
        })
    }

    /// Runs synchronous work through [`Scheduler::schedule_blocking`].
    /// Dropping the task cannot interrupt a closure that has started.
    ///
    /// `TestScheduler` queues the closure on its own thread by default.
    /// A synchronous wait for another task or timer on that scheduler can deadlock.
    /// Await dependencies first, or opt into `TestScheduler::allow_blocking_threads`
    /// in native tests that require concurrency.
    #[track_caller]
    pub fn spawn_blocking<R: Send + 'static>(
        &self,
        work: impl FnOnce() -> R + Send + 'static,
    ) -> Task<R> {
        self.spawn_with_dispatch(async move { work() }, |scheduler, runnable| {
            scheduler.schedule_blocking(runnable);
        })
    }

    #[track_caller]
    fn spawn_with_dispatch<F>(
        &self,
        future: F,
        dispatch: impl Fn(&dyn Scheduler, Runnable<RunnableMeta>) + Send + Sync + 'static,
    ) -> Task<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let scheduler = Arc::downgrade(&self.scheduler);
        let schedule = move |runnable| {
            if let Some(scheduler) = scheduler.upgrade() {
                dispatch(scheduler.as_ref(), runnable);
            }
        };
        let (runnable, task) = async_task::Builder::new()
            .metadata(RunnableMeta::new_with_callers_location())
            .spawn(move |_| future, schedule);
        runnable.schedule();
        Task(TaskState::Spawned(task))
    }

    /// Spawns a future on a dedicated realtime thread for audio processing.
    #[deprecated(
        since = "0.4.0",
        note = "use spawn_dedicated_with_priority(ThreadPriority::High, ...) instead"
    )]
    #[track_caller]
    pub fn spawn_realtime<F>(&self, future: F) -> Task<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.spawn_dedicated_with_priority(ThreadPriority::High, move |_| future)
    }

    /// Starts a timer now. A zero duration is immediately ready.
    #[track_caller]
    pub fn timer(&self, duration: Duration) -> Timer {
        Timer::after(self.scheduler.as_ref(), duration)
    }

    pub fn now(&self) -> Instant {
        self.scheduler.clock().now()
    }

    /// Returns UTC wall-clock time, using the virtual clock in tests.
    pub fn utc_now(&self) -> SystemTime {
        self.scheduler.clock().utc_now()
    }

    pub fn scheduler(&self) -> &Arc<dyn Scheduler> {
        &self.scheduler
    }

    /// Whether this executor runs on a `TestScheduler`.
    pub fn is_test(&self) -> bool {
        self.scheduler.is_test()
    }

    /// Spawn a closure on a fresh session pinned to its own [`LocalExecutor`].
    /// The closure runs on a new OS thread under `PlatformScheduler`, or on
    /// the test scheduler's loop under `TestScheduler`.
    ///
    /// The returned `Task` represents the dedicated work: dropping it cancels
    /// the dedicated closure, `.await`ing it yields the closure's return
    /// value, `.detach()`ing it lets the dedicated work run independently of
    /// the caller.
    #[track_caller]
    pub fn spawn_dedicated<F, Fut>(&self, f: F) -> Task<Fut::Output>
    where
        F: FnOnce(LocalExecutor) -> Fut + Send + 'static,
        Fut: Future + 'static,
        Fut::Output: Send + 'static,
    {
        self.dedicated().spawn(f)
    }

    /// Like [`Self::spawn_dedicated`], requesting an OS scheduling priority.
    /// The test scheduler runs the session deterministically and ignores priority.
    #[track_caller]
    pub fn spawn_dedicated_with_priority<F, Fut>(
        &self,
        priority: ThreadPriority,
        f: F,
    ) -> Task<Fut::Output>
    where
        F: FnOnce(LocalExecutor) -> Fut + Send + 'static,
        Fut: Future + 'static,
        Fut::Output: Send + 'static,
    {
        self.dedicated().priority(priority).spawn(f)
    }

    /// Returns a builder for dedicated work, which can name the thread it runs on.
    pub fn dedicated(&self) -> DedicatedBuilder {
        DedicatedBuilder::new(self.scheduler.clone())
    }
}

/// A long-lived handle to one dedicated session: every future spawned on it
/// runs on that session's single thread, never on the background pool.
///
/// Use this when tasks rely on thread-local state being coherent across
/// spawns, or when the per-thread setup cost of the work is high enough that
/// it should be paid once. Creating the session costs a thread (on the web, a
/// worker — expensive); later spawns share its queue.
///
/// Dropping this handle cancels all unfinished tasks spawned on it, including
/// detached ones. Their futures are dropped on the session's thread, after the
/// current poll if one is running. The drop doesn't wait for that.
pub struct DedicatedExecutor {
    session: DropGuard<SessionHandle, fn(SessionHandle)>,
}

impl DedicatedExecutor {
    /// Starts a dedicated session on `executor` and returns a handle that
    /// spawns futures onto it. Under `TestScheduler` the session runs on the
    /// deterministic test loop; no real thread is created.
    #[track_caller]
    pub fn new(executor: &BackgroundExecutor) -> Self {
        executor.dedicated().executor()
    }

    /// Creates a session for a custom event loop on another thread. Send the seed
    /// there and start it, then give the session one turn for each `notify`. The
    /// session drops `notify` when it is done, so a channel it sends to closes.
    /// See [`LocalSession::new`] for what `notify` may do.
    ///
    /// [`LocalSession::new`]: crate::LocalSession::new
    pub fn with_notify(
        notify: impl Fn(LocalDispatch) + Send + Sync + 'static,
    ) -> (Self, SessionSeed) {
        Self::with_session_id(SessionId::next(), notify)
    }

    pub(crate) fn with_session_id(
        session_id: SessionId,
        notify: impl Fn(LocalDispatch) + Send + Sync + 'static,
    ) -> (Self, SessionSeed) {
        let seed = SessionSeed::new(session_id, notify);
        let executor = Self {
            session: DropGuard::new(seed.handle(), SessionHandle::cancel_all),
        };
        (executor, seed)
    }

    /// Starts a session on its own thread. `spawn_thread` receives the thread's
    /// name, its priority to apply where supported, and the body to run on it.
    /// It must not block until the body runs. Dropping the body cancels the work.
    /// The caller can submit work immediately, before the thread starts.
    pub fn start_thread(
        scheduler: Arc<dyn Scheduler>,
        options: DedicatedOptions,
        spawn_thread: impl FnOnce(String, ThreadPriority, Box<dyn FnOnce() + Send>),
    ) -> Self {
        use futures::{StreamExt, channel::mpsc, executor::block_on};
        let DedicatedOptions { name, priority } = options;
        // One message for each turn. The session holds the work, and drops the
        // sender when it closes.
        let (sender, mut turns) = mpsc::unbounded::<()>();
        let (executor, seed) = Self::with_notify(move |_| {
            // Fails if the thread is gone, which closed the session.
            sender.unbounded_send(()).ok();
        });
        let name =
            name.unwrap_or_else(|| format!("spawn_dedicated session {:?}", seed.session_id()));
        spawn_thread(
            name,
            priority,
            Box::new(move || {
                let session = seed.start(scheduler);
                while let Some(()) = block_on(turns.next()) {
                    session.turn();
                }
            }),
        );
        executor
    }

    /// Spawns a future onto the dedicated session's thread.
    ///
    /// The returned task has the usual semantics: dropping it cancels the
    /// future, `.await`ing it yields the output, `.detach()`ing it lets it
    /// run without the handle for as long as this executor exists. Awaiting a
    /// task that was cancelled by dropping the executor panics. Use
    /// [`Task::fallible`] to handle that. Worker panics propagate to the task's
    /// awaiter. Under `TestScheduler`, panics unwind the scheduler itself so
    /// assertions in detached tasks fail the test.
    #[track_caller]
    pub fn spawn<F>(&self, future: F) -> Task<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        Task(TaskState::Session(
            self.session.spawn(PanicTarget::Awaiter, |_| future),
        ))
    }
}

/// Task is a primitive that allows work to happen in the background.
///
/// It implements [`Future`] so you can `.await` on it.
///
/// If you drop a task it will be cancelled immediately. Calling [`Task::detach`] allows
/// the task to continue running, but with no way to return a value.
#[must_use]
pub struct Task<T>(TaskState<T>);

enum TaskState<T> {
    /// A task that is ready to return a value
    Ready(Option<T>),

    /// An `async_task` task, such as background work. Its queued runnable owns the
    /// future, so whichever thread gets the runnable polls or drops it.
    Spawned(async_task::Task<T, RunnableMeta>),

    /// A task on a [`LocalSession`](crate::LocalSession), which owns the future.
    /// Only the session's thread can poll or drop it.
    Session(SessionTask<T>),
}

impl<T> Task<T> {
    /// Creates a new task that will resolve with the value
    pub fn ready(val: T) -> Self {
        Task(TaskState::Ready(Some(val)))
    }

    /// Creates a Task from an [`AsyncTask`](crate::AsyncTask).
    pub fn from_async_task(task: async_task::Task<T, RunnableMeta>) -> Self {
        Task(TaskState::Spawned(task))
    }

    pub fn is_ready(&self) -> bool {
        match &self.0 {
            TaskState::Ready(_) => true,
            TaskState::Spawned(task) => task.is_finished(),
            TaskState::Session(task) => task.is_finished(),
        }
    }

    /// Detaching a task runs it to completion in the background
    pub fn detach(self) {
        match self {
            Task(TaskState::Ready(_)) => {}
            Task(TaskState::Spawned(task)) => task.detach(),
            Task(TaskState::Session(task)) => task.detach(),
        }
    }

    /// Converts this task into a fallible task that returns `Option<T>`.
    pub fn fallible(self) -> FallibleTask<T> {
        FallibleTask(match self.0 {
            TaskState::Ready(val) => FallibleTaskState::Ready(val),
            TaskState::Spawned(task) => FallibleTaskState::Spawned(task.fallible()),
            TaskState::Session(task) => FallibleTaskState::Session(task),
        })
    }
}

impl<T> std::fmt::Debug for Task<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            TaskState::Ready(_) => f.debug_tuple("Task::Ready").finish(),
            TaskState::Spawned(task) => f.debug_tuple("Task::Spawned").field(task).finish(),
            TaskState::Session(_) => f.debug_tuple("Task::Session").finish(),
        }
    }
}

/// A task that returns `Option<T>` instead of panicking when cancelled.
#[must_use]
pub struct FallibleTask<T>(FallibleTaskState<T>);

enum FallibleTaskState<T> {
    /// A task that is ready to return a value
    Ready(Option<T>),

    /// See [`TaskState::Spawned`].
    Spawned(async_task::FallibleTask<T, RunnableMeta>),

    /// See [`TaskState::Session`].
    Session(SessionTask<T>),
}

impl<T> FallibleTask<T> {
    /// Creates a new fallible task that will resolve with the value.
    pub fn ready(val: T) -> Self {
        FallibleTask(FallibleTaskState::Ready(Some(val)))
    }

    /// Detaching a task runs it to completion in the background.
    pub fn detach(self) {
        match self.0 {
            FallibleTaskState::Ready(_) => {}
            FallibleTaskState::Spawned(task) => task.detach(),
            FallibleTaskState::Session(task) => task.detach(),
        }
    }
}

impl<T> Unpin for FallibleTask<T> {}

impl<T> Future for FallibleTask<T> {
    type Output = Option<T>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context) -> Poll<Self::Output> {
        match &mut self.get_mut().0 {
            FallibleTaskState::Ready(val) => Poll::Ready(val.take()),
            FallibleTaskState::Spawned(task) => Pin::new(task).poll(cx),
            FallibleTaskState::Session(task) => task.poll_output(cx),
        }
    }
}

impl<T> std::fmt::Debug for FallibleTask<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            FallibleTaskState::Ready(_) => f.debug_tuple("FallibleTask::Ready").finish(),
            FallibleTaskState::Spawned(task) => {
                f.debug_tuple("FallibleTask::Spawned").field(task).finish()
            }
            FallibleTaskState::Session(_) => f.debug_tuple("FallibleTask::Session").finish(),
        }
    }
}

impl<T> Unpin for Task<T> {}

impl<T> Future for Task<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context) -> Poll<Self::Output> {
        match &mut self.get_mut().0 {
            TaskState::Ready(val) => Poll::Ready(val.take().unwrap()),
            TaskState::Spawned(task) => Pin::new(task).poll(cx),
            TaskState::Session(task) => task
                .poll_output(cx)
                .map(|output| output.expect("task was polled after it was cancelled")),
        }
    }
}
