//! Sessions, which own the local futures of one thread.
//!
//! A [`LocalSession`] holds its futures and is `!Send`, so only its own thread
//! can poll or drop them. Other threads reach it through its inbox, which
//! carries wakes, cancellations and `Send` closures that create new futures.

mod inbox;
mod task;
#[cfg(test)]
mod tests;

pub(crate) use inbox::SessionHandle;
pub use inbox::{NextIdleTurn, TurnKind, WakeStatus};
pub(crate) use task::{PanicTarget, SessionTask};

#[cfg(not(target_family = "wasm"))]
use crate::Instant;
use crate::{
    Clock, LocalDispatch, LocalExecutor, RunnableMeta, Scheduler, SessionId,
    local_session::{
        inbox::{DroppedTasks, Inbox, Next, QueuedTask, RearmOrWake, RearmWake},
        task::TaskHeader,
    },
};
use std::{
    cell::Cell, future::Future, marker::PhantomData, mem::DropGuard, ptr::NonNull, rc::Rc,
    sync::Arc,
};
#[cfg(not(target_family = "wasm"))]
use std::{pin::Pin, task::Context, time::Duration};

mod sealed {
    pub trait Sealed {}
}

/// Marker trait for a [`LocalSession`]'s wake notification mode.
pub trait NotifyMode: sealed::Sealed + 'static {}

/// Notification mode that calls `notify(LocalDispatch)` once for every queued turn.
pub struct PerTurn(());

impl sealed::Sealed for PerTurn {}
impl NotifyMode for PerTurn {}

/// Notification mode that calls `wake()` once on the idle-to-busy edge until
/// [`LocalSession::rearm_wake`] re-arms it.
pub struct Coalesced(());

impl sealed::Sealed for Coalesced {}
impl NotifyMode for Coalesced {}

#[must_use = "dropping an unstarted session cancels its work"]
pub(crate) struct UnstartedSession<M: NotifyMode = PerTurn> {
    inbox: DropGuard<Arc<Inbox>, fn(Arc<Inbox>)>,
    _mode: PhantomData<fn() -> M>,
}

impl UnstartedSession<PerTurn> {
    pub(crate) fn new(
        clock: Arc<dyn Clock>,
        notify: impl Fn(LocalDispatch) + Send + Sync + 'static,
    ) -> (SessionHandle, Self) {
        Self::from_inbox(Inbox::new(clock, notify))
    }
}

impl UnstartedSession<Coalesced> {
    fn with_wake(
        clock: Arc<dyn Clock>,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> (SessionHandle, Self) {
        Self::from_inbox(Inbox::with_wake(clock, wake))
    }
}

impl<M: NotifyMode> UnstartedSession<M> {
    fn from_inbox(inbox: Arc<Inbox>) -> (SessionHandle, Self) {
        let handle = inbox.handle();
        let unstarted = Self {
            inbox: DropGuard::new(inbox, |inbox| inbox.close(|| DroppedTasks::None)),
            _mode: PhantomData,
        };
        (handle, unstarted)
    }

    pub(crate) fn start(
        self,
        session_id: SessionId,
        scheduler: Arc<dyn Scheduler>,
        host: Box<dyn SessionHost>,
    ) -> LocalSession<M> {
        let inbox = DropGuard::dismiss(self.inbox);
        LocalSession::from_inbox(session_id, scheduler, host, Lifetime::Work, inbox)
    }
}

/// A dedicated session that hasn't reached its thread yet, created alongside a
/// [`DedicatedExecutor`](crate::DedicatedExecutor) by
/// [`DedicatedExecutor::with_notify`](crate::DedicatedExecutor::with_notify) or
/// [`DedicatedExecutor::with_wake`](crate::DedicatedExecutor::with_wake).
///
/// It already accepts work, which waits for [`Self::start`]. Dropping the seed
/// cancels that work.
#[must_use = "dropping the seed cancels the session's work"]
pub struct SessionSeed<M: NotifyMode = PerTurn> {
    session_id: SessionId,
    scheduler: Arc<dyn Scheduler>,
    unstarted: UnstartedSession<M>,
}

impl SessionSeed<PerTurn> {
    pub(crate) fn new(
        session_id: SessionId,
        scheduler: Arc<dyn Scheduler>,
        notify: impl Fn(LocalDispatch) + Send + Sync + 'static,
    ) -> (SessionHandle, Self) {
        let (handle, unstarted) = UnstartedSession::new(scheduler.clock(), notify);
        (
            handle,
            Self {
                session_id,
                scheduler,
                unstarted,
            },
        )
    }
}

impl SessionSeed<Coalesced> {
    pub(crate) fn with_wake(
        session_id: SessionId,
        scheduler: Arc<dyn Scheduler>,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> (SessionHandle, Self) {
        let (handle, unstarted) = UnstartedSession::with_wake(scheduler.clock(), wake);
        (
            handle,
            Self {
                session_id,
                scheduler,
                unstarted,
            },
        )
    }
}

impl<M: NotifyMode> SessionSeed<M> {
    pub fn session_id(&self) -> SessionId {
        self.session_id
    }

    /// Binds the session to the current thread, which must belong to the seed's
    /// scheduler.
    ///
    /// The session closes at the end of the turn that leaves it without tasks,
    /// executors and other ways to submit work.
    pub fn start(self) -> LocalSession<M> {
        self.unstarted
            .start(self.session_id, self.scheduler, Box::new(ThreadHost))
    }
}

/// When a session closes by itself.
#[derive(Clone, Copy)]
pub(crate) enum Lifetime {
    /// Never. Its owner can create an executor for new work at any time.
    Owner,
    /// At the end of a turn after which nothing can submit work.
    Work,
}

/// Adapts a [`LocalSession`] to the event loop driving its turns.
pub(crate) trait SessionHost {
    /// Whether panics in [`PanicTarget::Awaiter`] tasks unwind out of
    /// [`LocalSession::turn`] instead of propagating to the task's awaiter.
    fn unwinds_panics(&self) -> bool;

    /// Blocks `session_id` (or all sessions if `None`) until `future` completes
    /// or `timeout` elapses.
    #[cfg(not(target_family = "wasm"))]
    fn block(
        &self,
        scheduler: &dyn Scheduler,
        session_id: Option<SessionId>,
        future: Pin<&mut dyn Future<Output = ()>>,
        timeout: Option<Duration>,
    );
}

/// Zero-sized host for sessions driven on a real OS thread.
struct ThreadHost;

impl SessionHost for ThreadHost {
    fn unwinds_panics(&self) -> bool {
        false
    }

    #[cfg(not(target_family = "wasm"))]
    fn block(
        &self,
        scheduler: &dyn Scheduler,
        _session_id: Option<SessionId>,
        mut future: Pin<&mut dyn Future<Output = ()>>,
        timeout: Option<Duration>,
    ) {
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
        let mut timed_park_guard = None;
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
                    Some(remaining) => {
                        let _guard =
                            timed_park_guard.get_or_insert_with(|| scheduler.prepare_timed_park());
                        thread::park_timeout(remaining);
                    }
                    None => thread::park(),
                }
            }
        }
    }
}

/// Owns the local futures of one session.
///
/// It is `!Send`, so its futures are always polled and dropped on the thread
/// that created it. Dropping it cancels all of its tasks.
///
/// An event loop owns the session and gives it one turn for each notification:
///
/// ```ignore
/// let session = LocalSession::new(scheduler, move |_dispatch| sender.send(()).unwrap());
/// let executor = session.executor();
/// for () in receiver {
///     session.turn();
/// }
/// ```
pub struct LocalSession<M: NotifyMode = PerTurn>(Rc<SessionState>, PhantomData<fn() -> M>);

#[derive(Clone, Copy)]
struct TaskList {
    head: Option<NonNull<TaskHeader>>,
    tail: Option<NonNull<TaskHeader>>,
    len: usize,
}

impl TaskList {
    const fn new() -> Self {
        Self {
            head: None,
            tail: None,
            len: 0,
        }
    }

    const fn is_empty(self) -> bool {
        self.len == 0
    }
}

/// The part of a session that its executors share.
pub(crate) struct SessionState {
    session_id: SessionId,
    scheduler: Arc<dyn Scheduler>,
    host: Box<dyn SessionHost>,
    lifetime: Lifetime,
    inbox: Arc<Inbox>,
    closed: Cell<bool>,
    tasks: Cell<TaskList>,
}

impl LocalSession<PerTurn> {
    /// Creates a session on the current thread, which must belong to `scheduler`.
    ///
    /// `notify` is called once for each turn the session needs, with the policy
    /// to schedule that turn with. It can be called on any thread, including
    /// inside a wake callback or a turn, so it must not block or take the turn
    /// itself. The session drops it when it closes.
    ///
    /// The session stays open without work, until it is dropped or [closed](Self::close).
    pub fn new(
        scheduler: Arc<dyn Scheduler>,
        notify: impl Fn(LocalDispatch) + Send + Sync + 'static,
    ) -> Self {
        Self::with_host(
            SessionId::next(),
            scheduler,
            Box::new(ThreadHost),
            Lifetime::Owner,
            notify,
        )
    }

    pub(crate) fn with_host(
        session_id: SessionId,
        scheduler: Arc<dyn Scheduler>,
        host: Box<dyn SessionHost>,
        lifetime: Lifetime,
        notify: impl Fn(LocalDispatch) + Send + Sync + 'static,
    ) -> Self {
        let inbox = Inbox::new(scheduler.clock(), notify);
        Self::from_inbox(session_id, scheduler, host, lifetime, inbox)
    }
}

impl LocalSession<Coalesced> {
    /// Creates a session on the current thread that coalesces wake notifications.
    ///
    /// `wake` is called only when work arrives while no wake is in flight. After
    /// draining turns, call [`Self::rearm_wake`] to re-arm `wake` atomically if
    /// the inbox is empty, or [`Self::rearm_or_wake`] when yielding back to an
    /// event loop while work may remain. `wake` may be called from any thread,
    /// including while a task is being polled, and must not block on the session.
    pub fn with_wake(
        scheduler: Arc<dyn Scheduler>,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let inbox = Inbox::with_wake(scheduler.clock(), wake);
        Self::from_inbox(
            SessionId::next(),
            scheduler,
            Box::new(ThreadHost),
            Lifetime::Owner,
            inbox,
        )
    }

    fn close_when_unused(&self) -> bool {
        match self.0.lifetime {
            Lifetime::Owner => false,
            Lifetime::Work => Rc::strong_count(&self.0) == 1 && self.0.tasks.get().is_empty(),
        }
    }

    /// Re-arms a coalesced wake notification if no turns remain queued.
    pub fn rearm_wake(&self) -> WakeStatus {
        match self.0.inbox.rearm_wake(self.close_when_unused()) {
            RearmWake::Rearmed => WakeStatus::Rearmed,
            RearmWake::MoreWork => WakeStatus::MoreWork,
            RearmWake::Unused => {
                self.close();
                WakeStatus::Rearmed
            }
        }
    }

    /// Re-arms a coalesced wake notification if no turns remain queued, or calls
    /// `wake` to schedule another slice when work remains.
    pub fn rearm_or_wake(&self) {
        match self.0.inbox.rearm_or_wake(self.close_when_unused()) {
            RearmOrWake::Done(call) => call.fire(),
            RearmOrWake::Unused => self.close(),
        }
    }
}

impl<M: NotifyMode> LocalSession<M> {
    fn from_inbox(
        session_id: SessionId,
        scheduler: Arc<dyn Scheduler>,
        host: Box<dyn SessionHost>,
        lifetime: Lifetime,
        inbox: Arc<Inbox>,
    ) -> Self {
        let closed = inbox.is_closed();
        Self(
            Rc::new(SessionState {
                session_id,
                scheduler,
                host,
                lifetime,
                inbox,
                closed: Cell::new(closed),
                tasks: Cell::new(TaskList::new()),
            }),
            PhantomData,
        )
    }

    /// Creates an executor that spawns onto this session. If the session is
    /// closed, the executor's tasks are cancelled right away.
    pub fn executor(&self) -> LocalExecutor {
        LocalExecutor::new(self.0.clone())
    }

    /// Takes a turn of any kind, which polls at most one task.
    #[inline]
    pub fn turn(&self) {
        if let Some(turn) = self.next_turn(TurnKind::Any) {
            turn.run();
        }
    }

    /// Takes the next work of the given kind without running it yet, so that a
    /// profiler can see what is about to run. Turns can be nested in a poll.
    ///
    /// Threads with idle time request [`TurnKind::Normal`] and
    /// [`TurnKind::Idle`] to match the policy of each notification. Others
    /// request [`TurnKind::Any`].
    #[inline]
    pub fn next_turn(&self, kind: TurnKind) -> Option<Turn<'_>> {
        match self.0.inbox.next(kind) {
            Next::Task(queued) => return Some(Turn::new(&self.0, queued)),
            Next::Empty => self.0.end_turn(),
            Next::Closing => self.close(),
            Next::Closed => {}
        }
        None
    }

    /// Returns the number of turns currently queued in this session's inbox.
    pub fn pending_turns(&self) -> usize {
        self.0.inbox.len()
    }

    /// Returns the number of [`LocalDispatch::WhenIdle`] turns currently queued
    /// in this session's inbox.
    pub fn pending_idle_turns(&self) -> usize {
        self.0.inbox.pending_idle_turns()
    }

    /// Returns the earliest [`LocalDispatch::WhenIdle`] turn queued in this
    /// session's inbox on the scheduler's [`Clock`].
    pub fn next_idle_turn(&self) -> NextIdleTurn {
        self.0.inbox.next_idle_turn()
    }

    /// Returns whether the session has been closed.
    pub fn is_closed(&self) -> bool {
        self.0.is_closed() || self.0.inbox.is_closed()
    }

    /// Whether the session is closed, or could be without cancelling anything.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn is_finished(&self) -> bool {
        self.0.is_closed() || self.0.inbox.is_closed() || self.0.is_out_of_work()
    }

    /// Cancels every task without polling it and rejects new ones. A task that
    /// is being polled is dropped when that poll returns.
    pub fn close(&self) {
        self.0.close();
    }
}

/// Work that a session is about to do. Borrows the session, so it can only run
/// on its thread.
///
/// Dropping it without running it puts the work back and requests another turn.
#[must_use = "dropping a turn puts its work back"]
pub struct Turn<'a> {
    session: &'a Rc<SessionState>,
    /// The reference keeps the session from closing for lack of work.
    work: DropGuard<PendingWork, fn(PendingWork)>,
}

type PendingWork = (Rc<SessionState>, QueuedTask);

impl<'a> Turn<'a> {
    #[inline]
    fn new(session: &'a Rc<SessionState>, queued: QueuedTask) -> Self {
        Self {
            session,
            work: DropGuard::new((session.clone(), queued), |(state, queued)| {
                state.inbox.put_back(queued);
            }),
        }
    }

    /// Describes the task that this turn is for.
    pub fn metadata(&self) -> &RunnableMeta {
        let (_, queued) = &*self.work;
        queued.task.metadata()
    }

    /// Polls the task, or drops it if it was cancelled or can't be woken anymore.
    #[inline]
    pub fn run(self) {
        let Self { session, work } = self;
        let (state, queued) = DropGuard::dismiss(work);
        queued.task.run(&state);
        drop(state);
        session.end_turn();
    }
}

impl<M: NotifyMode> Drop for LocalSession<M> {
    fn drop(&mut self) {
        self.close();
    }
}

impl SessionState {
    pub(crate) fn session_id(&self) -> SessionId {
        self.session_id
    }

    pub(crate) fn scheduler(&self) -> &Arc<dyn Scheduler> {
        &self.scheduler
    }

    pub(super) fn unwinds_panics(&self) -> bool {
        self.host.unwinds_panics()
    }

    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn block(
        &self,
        future: Pin<&mut dyn Future<Output = ()>>,
        timeout: Option<Duration>,
    ) {
        self.host.block(
            self.scheduler.as_ref(),
            Some(self.session_id),
            future,
            timeout,
        );
    }

    #[cfg(all(not(target_family = "wasm"), any(test, feature = "test-support")))]
    pub(crate) fn block_all(&self, future: Pin<&mut dyn Future<Output = ()>>) {
        self.host.block(self.scheduler.as_ref(), None, future, None);
    }

    pub(crate) fn handle(&self) -> SessionHandle {
        self.inbox.handle()
    }

    #[inline]
    fn inbox(&self) -> &Arc<Inbox> {
        &self.inbox
    }

    #[inline]
    fn is_closed(&self) -> bool {
        self.closed.get()
    }

    /// Spawns a future that is already on this session's thread.
    #[track_caller]
    pub(crate) fn spawn<F>(&self, future: F, dispatch: LocalDispatch) -> SessionTask<F::Output>
    where
        F: Future + 'static,
        F::Output: 'static,
    {
        TaskHeader::spawn_local(self, future, dispatch)
    }

    /// Appends `raw` to `self.tasks`.
    ///
    /// # Safety
    ///
    /// `raw` must point to the `TaskHeader` of a live, currently unlinked `TaskCell` belonging to
    /// `self` (`Arc::ptr_eq(&self.inbox, &header.inbox)`), with `SESSION_OWNED` set in `state`.
    unsafe fn link(&self, raw: NonNull<TaskHeader>) {
        let mut list = self.tasks.get();
        // SAFETY: Caller guarantees `raw` is a live unlinked `TaskHeader` belonging to `self`,
        // and `prev`, `next`, and `linked` are only accessed on this `!Send` session's thread.
        unsafe {
            let header = raw.as_ref();
            debug_assert!(Arc::ptr_eq(&self.inbox, &header.inbox));
            debug_assert!(!*header.linked.get());
            *header.linked.get() = true;
            *header.prev.get() = list.tail;
            *header.next.get() = None;
            match list.tail {
                Some(tail) => *tail.as_ref().next.get() = Some(raw),
                None => list.head = Some(raw),
            }
        }
        list.tail = Some(raw);
        list.len += 1;
        self.tasks.set(list);
    }

    /// Removes `raw` from `self.tasks` if currently linked, returning `true` when it was linked.
    ///
    /// # Safety
    ///
    /// `raw` must point to the `TaskHeader` of a live `TaskCell` belonging to `self`
    /// (`Arc::ptr_eq(&self.inbox, &header.inbox)`). When this returns `true`, ownership of `raw`'s
    /// `SESSION_OWNED` token transfers to the caller.
    unsafe fn unlink(&self, raw: NonNull<TaskHeader>) -> bool {
        // SAFETY: Caller guarantees `raw` is a live `TaskHeader` belonging to `self`,
        // and `prev`, `next`, and `linked` are only accessed on this `!Send` session's thread.
        unsafe {
            let header = raw.as_ref();
            debug_assert!(Arc::ptr_eq(&self.inbox, &header.inbox));
            if !*header.linked.get() {
                return false;
            }
            *header.linked.get() = false;
            let prev = (*header.prev.get()).take();
            let next = (*header.next.get()).take();
            let mut list = self.tasks.get();
            match prev {
                Some(prev) => *prev.as_ref().next.get() = next,
                None => list.head = next,
            }
            match next {
                Some(next) => *next.as_ref().prev.get() = prev,
                None => list.tail = prev,
            }
            list.len -= 1;
            self.tasks.set(list);
            true
        }
    }

    /// Whether nothing is left to do and nothing but the session's owner can
    /// submit more work.
    fn is_out_of_work(self: &Rc<Self>) -> bool {
        Rc::strong_count(self) == 1 && self.tasks.get().is_empty() && self.inbox.is_unused()
    }

    #[inline]
    fn end_turn(self: &Rc<Self>) {
        match self.lifetime {
            Lifetime::Owner => {}
            Lifetime::Work => {
                if self.is_out_of_work() {
                    self.close();
                }
            }
        }
    }

    pub(crate) fn drop_executor(self: &Rc<Self>) {
        match self.lifetime {
            Lifetime::Owner => {}
            Lifetime::Work => {
                if !self.is_closed()
                    && Rc::strong_count(self) == 2
                    && self.tasks.get().is_empty()
                    && self.inbox.is_unused()
                {
                    self.close();
                }
            }
        }
    }

    fn close(&self) {
        self.closed.set(true);
        self.inbox.close(|| {
            let mut dropped = DroppedTasks::None;
            while let Some(head) = self.tasks.get().head {
                // SAFETY: `head` was linked into `self.tasks` with `SESSION_OWNED` on `self`.
                let was_linked = unsafe { self.unlink(head) };
                debug_assert!(was_linked);
                dropped = DroppedTasks::Some;
                // SAFETY: `unlink` removed `head` from `self.tasks` and transfers `SESSION_OWNED`.
                unsafe { TaskHeader::close_in_session(head, self) };
            }
            dropped
        });
    }
}
