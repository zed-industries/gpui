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
pub use inbox::TurnKind;
pub(crate) use task::{PanicTarget, SessionTask};

#[cfg(not(target_family = "wasm"))]
use crate::Instant;
use crate::{
    LocalDispatch, LocalExecutor, RunnableMeta, Scheduler, SessionId,
    local_session::{
        inbox::{DroppedTasks, Inbox, Next, QueuedTask},
        task::TaskHeader,
    },
};
use std::{cell::Cell, future::Future, mem::DropGuard, ptr::NonNull, rc::Rc, sync::Arc};
#[cfg(not(target_family = "wasm"))]
use std::{pin::Pin, task::Context, time::Duration};

/// A dedicated session that hasn't reached its thread yet, created alongside a
/// [`DedicatedExecutor`](crate::DedicatedExecutor) by
/// [`DedicatedExecutor::with_notify`](crate::DedicatedExecutor::with_notify).
///
/// It already accepts work, which waits for [`Self::start`]. Dropping the seed
/// cancels that work.
#[must_use = "dropping the seed cancels the session's work"]
pub struct SessionSeed {
    session_id: SessionId,
    scheduler: Arc<dyn Scheduler>,
    inbox: DropGuard<Arc<Inbox>, fn(Arc<Inbox>)>,
}

impl SessionSeed {
    pub(crate) fn new(
        session_id: SessionId,
        scheduler: Arc<dyn Scheduler>,
        notify: impl Fn(LocalDispatch) + Send + Sync + 'static,
    ) -> (SessionHandle, Self) {
        let inbox = Inbox::new(scheduler.clock(), notify);
        let handle = inbox.handle();
        let seed = Self {
            session_id,
            scheduler,
            inbox: DropGuard::new(inbox, |inbox| inbox.close(|| DroppedTasks::None)),
        };
        (handle, seed)
    }

    pub fn session_id(&self) -> SessionId {
        self.session_id
    }

    /// Binds the session to the current thread, which must belong to the seed's
    /// scheduler.
    ///
    /// The session closes at the end of the turn that leaves it without tasks,
    /// executors and other ways to submit work.
    pub fn start(self) -> LocalSession {
        self.start_with_host(Box::new(ThreadHost))
    }

    pub(crate) fn start_with_host(self, host: Box<dyn SessionHost>) -> LocalSession {
        let inbox = DropGuard::dismiss(self.inbox);
        LocalSession::from_inbox(self.session_id, self.scheduler, host, Lifetime::Work, inbox)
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

    /// Blocks `session_id` until `future` completes or `timeout` elapses.
    #[cfg(not(target_family = "wasm"))]
    fn block(
        &self,
        session_id: SessionId,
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
        _session_id: SessionId,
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
pub struct LocalSession(Rc<SessionState>);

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

impl LocalSession {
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

    fn from_inbox(
        session_id: SessionId,
        scheduler: Arc<dyn Scheduler>,
        host: Box<dyn SessionHost>,
        lifetime: Lifetime,
        inbox: Arc<Inbox>,
    ) -> Self {
        let closed = inbox.is_closed();
        Self(Rc::new(SessionState {
            session_id,
            scheduler,
            host,
            lifetime,
            inbox,
            closed: Cell::new(closed),
            tasks: Cell::new(TaskList::new()),
        }))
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

impl Drop for LocalSession {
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
        self.host.block(self.session_id, future, timeout);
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
