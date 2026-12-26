//! Sessions, which own the local futures of one thread.
//!
//! A [`LocalSession`] holds its futures and is `!Send`, so only its own thread
//! can poll or drop them. Other threads reach it through its inbox, which
//! carries wakes, cancellations and `Send` closures that create new futures.

mod inbox;
mod task;

pub(crate) use inbox::SessionHandle;
pub use inbox::TurnKind;
pub(crate) use task::{PanicTarget, SessionTask};

#[cfg(any(test, feature = "test-support"))]
use crate::TestDriver;
use crate::{
    LocalDispatch, LocalExecutor, RunnableMeta, Scheduler, SessionId,
    local_session::{
        inbox::{DroppedTasks, Inbox, Next, QueuedTask},
        task::{TaskHeader, increment_raw_ref},
    },
};
use std::{cell::Cell, future::Future, mem::DropGuard, ptr::NonNull, rc::Rc, sync::Arc};

/// A session that hasn't reached its thread yet.
///
/// It already accepts work, which waits for [`Self::start`]. Dropping the seed
/// cancels that work.
#[must_use = "dropping the seed cancels the session's work"]
pub struct SessionSeed {
    session_id: SessionId,
    inbox: DropGuard<Arc<Inbox>, fn(Arc<Inbox>)>,
}

impl SessionSeed {
    pub(crate) fn new(
        session_id: SessionId,
        notify: impl Fn(LocalDispatch) + Send + Sync + 'static,
    ) -> Self {
        let inbox = Inbox::new(notify);
        Self {
            session_id,
            inbox: DropGuard::new(inbox, |inbox| inbox.close(|| DroppedTasks::None)),
        }
    }

    pub(crate) fn handle(&self) -> SessionHandle {
        SessionHandle::new((*self.inbox).clone())
    }

    pub fn session_id(&self) -> SessionId {
        self.session_id
    }

    /// Binds the session to the current thread, which must belong to `scheduler`.
    ///
    /// The session closes at the end of the turn that leaves it without tasks,
    /// executors and other ways to submit work.
    pub fn start(self, scheduler: Arc<dyn Scheduler>) -> LocalSession {
        self.start_on(scheduler, Host::Thread, Lifetime::Work)
    }

    pub(crate) fn start_on(
        self,
        scheduler: Arc<dyn Scheduler>,
        host: Host,
        lifetime: Lifetime,
    ) -> LocalSession {
        let inbox = DropGuard::dismiss(self.inbox);
        let closed = inbox.is_closed();
        LocalSession(Rc::new(SessionState {
            session_id: self.session_id,
            scheduler,
            host,
            lifetime,
            inbox,
            closed: Cell::new(closed),
            tasks: Cell::new(TaskList::new()),
        }))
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

/// What runs a session, which decides how its executors block and where panics go.
pub(crate) enum Host {
    /// An event loop on a real thread. Blocking parks the thread.
    Thread,
    /// The test's event loop. Blocking runs other sessions and background tasks.
    #[cfg(any(test, feature = "test-support"))]
    Test(TestDriver),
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
    host: Host,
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
        SessionSeed::new(SessionId::next(), notify).start_on(
            scheduler,
            Host::Thread,
            Lifetime::Owner,
        )
    }

    /// Creates an executor that spawns onto this session. If the session is
    /// closed, the executor's tasks are cancelled right away.
    pub fn executor(&self) -> LocalExecutor {
        LocalExecutor::new(self.0.clone())
    }

    /// Takes a turn of any kind, which polls at most one task.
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
        queued.metadata()
    }

    /// Polls the task, or drops it if it was cancelled or can't be woken anymore.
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

    pub(crate) fn host(&self) -> &Host {
        &self.host
    }

    pub(crate) fn handle(&self) -> SessionHandle {
        SessionHandle::new(self.inbox.clone())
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

    fn link(&self, raw: NonNull<TaskHeader>) {
        increment_raw_ref(raw);
        self.link_with_existing_ref(raw);
    }

    fn link_with_existing_ref(&self, raw: NonNull<TaskHeader>) {
        let mut list = self.tasks.get();
        // SAFETY: `prev`, `next`, and `linked` are only accessed on this `!Send` session's thread.
        unsafe {
            let header = raw.as_ref();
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

    fn unlink(&self, raw: NonNull<TaskHeader>) -> bool {
        // SAFETY: `prev`, `next`, and `linked` are only accessed on this `!Send` session's thread.
        unsafe {
            let header = raw.as_ref();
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
                let was_linked = self.unlink(head);
                debug_assert!(was_linked);
                dropped = DroppedTasks::Some;
                TaskHeader::close_in_session(head);
            }
            dropped
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DedicatedExecutor, FallibleTask, Task, TestRuntime, TestScheduler};
    use futures::{FutureExt, channel::oneshot};
    use static_assertions::{assert_impl_all, assert_not_impl_any};
    use std::{
        cell::RefCell,
        panic::{self, AssertUnwindSafe},
        task::Poll,
        time::Duration,
    };

    // This is what keeps local futures on their thread.
    assert_not_impl_any!(LocalSession: Send, Sync);
    assert_not_impl_any!(Turn<'static>: Send, Sync);
    assert_not_impl_any!(LocalExecutor: Send, Sync);
    assert_impl_all!(SessionSeed: Send);
    assert_impl_all!(DedicatedExecutor: Send, Sync);
    assert_impl_all!(Task<i32>: Send, Sync, Unpin);
    assert_not_impl_any!(Task<Rc<i32>>: Send, Sync);
    assert_impl_all!(FallibleTask<i32>: Send, Sync, Unpin);
    assert_not_impl_any!(FallibleTask<Rc<i32>>: Send, Sync);

    fn scheduler() -> Arc<dyn Scheduler> {
        TestRuntime::new(Default::default()).scheduler().clone()
    }

    fn dedicated_session() -> (DedicatedExecutor, LocalSession) {
        let (dedicated, seed) = DedicatedExecutor::with_notify(|_| {});
        (dedicated, seed.start(scheduler()))
    }

    #[test]
    fn finished_and_cancelled_tasks_leave_the_session() {
        let (dedicated, session) = dedicated_session();
        let cancelled = dedicated.spawn(std::future::pending::<()>());
        dedicated.spawn(async {}).detach();
        let _parked = dedicated.spawn(std::future::pending::<()>());
        for expected in [1, 1, 2] {
            session.turn();
            assert_eq!(session.0.tasks.get().len, expected);
        }
        drop(cancelled);
        session.turn();
        assert_eq!(session.0.tasks.get().len, 1);
    }

    #[test]
    fn wake_handled_by_a_nested_turn_polls_the_task_again() {
        let session = Rc::new(LocalSession::new(scheduler(), |_| {}));
        let nested = Rc::downgrade(&session);
        let mut polls = 0;
        let task = session.executor().spawn(std::future::poll_fn(move |cx| {
            polls += 1;
            if polls == 2 {
                return Poll::Ready(());
            }
            cx.waker().wake_by_ref();
            nested.upgrade().unwrap().turn();
            Poll::Pending
        }));
        session.turn();
        assert!(!task.is_ready());
        session.turn();
        assert!(task.is_ready());
    }

    #[test]
    fn session_finishes_with_its_last_handle_and_executor() {
        let (notify, turns) = flume::unbounded();
        let session = LocalSession::new(scheduler(), move |dispatch| {
            notify.send(dispatch).ok();
        });
        assert!(session.is_finished());
        let executor = session.executor();
        let handle = executor.to_send();
        let second_handle = handle.clone();
        drop(handle);
        assert!(turns.is_empty());
        // The thread may be asleep, so it needs a turn to notice.
        drop(second_handle);
        assert_eq!(turns.len(), 1);
        assert!(!session.is_finished());
        drop(executor);
        assert!(session.is_finished());
    }

    #[test]
    fn seeded_session_closes_with_its_last_source_of_work() {
        let start = || {
            let (notify, turns) = flume::unbounded();
            let seed = SessionSeed::new(SessionId::next(), move |_| {
                notify.send(()).ok();
            });
            let handle = seed.handle();
            (handle, seed.start(scheduler()), turns)
        };

        // The task outlives the handle.
        let (handle, session, turns) = start();
        handle.spawn(PanicTarget::Session, |_| async {}).detach();
        drop(handle);
        assert!(!turns.is_disconnected());
        session.turn();
        assert!(turns.is_disconnected());

        // The handle outlives the task.
        let (handle, session, turns) = start();
        handle.spawn(PanicTarget::Session, |_| async {}).detach();
        session.turn();
        assert!(!turns.is_disconnected());
        drop(handle);
        session.turn();
        assert!(turns.is_disconnected());
    }

    #[test]
    fn owned_session_stays_open_without_work() {
        let session = LocalSession::new(scheduler(), |_| {});
        for _ in 0..2 {
            let task = session.executor().spawn(async { 42 });
            session.turn();
            assert_eq!(task.now_or_never(), Some(42));
            session.turn();
        }
    }

    #[test]
    fn task_that_finishes_after_cancelling_its_session_has_no_output() {
        let (dedicated, session) = dedicated_session();
        let (sender, receiver) = oneshot::channel::<DedicatedExecutor>();
        let task = dedicated.spawn(async move {
            drop(receiver.await.unwrap());
            42
        });
        sender.send(dedicated).ok().unwrap();
        session.turn();
        assert_eq!(task.fallible().now_or_never(), Some(None));
    }

    #[test]
    fn panicking_task_leaves_the_session() {
        let session = LocalSession::new(scheduler(), |_| {});
        let task = session.executor().spawn(async { panic!("expected panic") });
        panic::catch_unwind(AssertUnwindSafe(|| session.turn())).unwrap_err();
        assert!(session.0.tasks.get().is_empty());
        assert!(task.is_ready());
    }

    #[test]
    fn turns_match_the_policy_of_their_notification() {
        let (notify, turns) = flume::unbounded();
        let session = LocalSession::new(scheduler(), move |dispatch| {
            notify.send(dispatch).ok();
        });
        let executor = session.executor();
        let hour = Some(Duration::from_secs(60 * 60));
        let day = Some(Duration::from_secs(24 * 60 * 60));
        let (wake, woken) = oneshot::channel::<()>();
        let whenever = executor.spawn_when_idle(None, async {});
        let in_a_day = executor.spawn_when_idle(day, async {});
        let in_an_hour = executor.spawn_when_idle(hour, async { woken.await.unwrap() });
        let normal = executor.spawn(async {});
        let requested = |timeout| LocalDispatch::WhenIdle { timeout };
        assert_eq!(
            turns.drain().collect::<Vec<_>>(),
            [
                requested(None),
                requested(day),
                requested(hour),
                LocalDispatch::Normal
            ]
        );

        let turn = |kind| session.next_turn(kind).map(Turn::run).is_some();
        assert!(turn(TurnKind::Normal));
        assert!(normal.is_ready());
        assert!(!turn(TurnKind::Normal));

        // The task that waits for the shortest time parks, then wakes as idle work.
        assert!(turn(TurnKind::Idle));
        assert!(!in_an_hour.is_ready() && !in_a_day.is_ready() && !whenever.is_ready());
        wake.send(()).unwrap();
        assert_eq!(turns.try_recv(), Ok(requested(hour)));
        assert!(turn(TurnKind::Idle));
        assert!(in_an_hour.is_ready() && !in_a_day.is_ready());

        // Threads without idle time keep the submission order.
        assert!(turn(TurnKind::Any));
        assert!(whenever.is_ready() && !in_a_day.is_ready());
        assert!(turn(TurnKind::Any));
        assert!(in_a_day.is_ready());
        assert!(!turn(TurnKind::Any));
    }

    #[test]
    fn dropping_a_turn_puts_its_work_back() {
        let (notify, turns) = flume::unbounded();
        let session = LocalSession::new(scheduler(), move |dispatch| {
            notify.send(dispatch).ok();
        });
        let executor = session.executor();
        let order = Rc::new(RefCell::new(Vec::new()));
        let record = |name| {
            let order = order.clone();
            async move { order.borrow_mut().push(name) }
        };
        let first = executor.spawn(record("first"));
        let second = executor.spawn(record("second"));
        let hour = Duration::from_secs(60 * 60);
        let idle = executor.spawn_when_idle(Some(hour), record("idle"));
        turns.drain();

        drop(session.next_turn(TurnKind::Any).unwrap());
        assert_eq!(turns.try_recv(), Ok(LocalDispatch::Normal));
        drop(session.next_turn(TurnKind::Idle).unwrap());
        let Ok(LocalDispatch::WhenIdle { timeout }) = turns.try_recv() else {
            panic!("idle work must request an idle turn");
        };
        assert!(timeout.unwrap() <= hour);

        for _ in 0..2 {
            session.next_turn(TurnKind::Normal).unwrap().run();
        }
        assert!(first.is_ready() && second.is_ready() && !idle.is_ready());
        session.next_turn(TurnKind::Idle).unwrap().run();
        assert_eq!(*order.borrow(), ["first", "second", "idle"]);
    }

    #[test]
    fn work_put_back_after_the_session_closed_is_dropped() {
        let session = LocalSession::new(scheduler(), |_| {});
        let task = session.executor().spawn(async {});
        let turn = session.next_turn(TurnKind::Any).unwrap();
        session.close();
        drop(turn);
        assert!(session.next_turn(TurnKind::Any).is_none());
        assert_eq!(task.fallible().now_or_never(), Some(None));
    }

    #[test]
    fn running_a_turn_after_the_session_closed_drops_its_work() {
        let session = LocalSession::new(scheduler(), |_| {});
        let sender = session.executor().to_send();
        let task = sender.spawn(std::future::pending::<()>());
        let turn = session.next_turn(TurnKind::Any).unwrap();
        session.close();
        turn.run();
        assert!(session.0.tasks.get().is_empty());
        assert_eq!(task.fallible().now_or_never(), Some(None));
    }

    #[test]
    fn session_stays_open_while_a_turn_is_held() {
        let seed = SessionSeed::new(SessionId::next(), |_| {});
        let task = seed.handle().spawn(PanicTarget::Session, |_| async {});
        let session = seed.start(scheduler());
        let turn = session.next_turn(TurnKind::Any).unwrap();
        assert!(session.next_turn(TurnKind::Any).is_none());
        assert!(!session.0.inbox.is_closed());
        turn.run();
        assert!(task.is_finished());
        assert!(session.0.inbox.is_closed());
    }

    #[test]
    fn turns_know_where_their_task_was_spawned() {
        let (dedicated, session) = dedicated_session();
        let executor = session.executor();
        let sender = executor.to_send();
        let line = line!();
        executor.spawn(async {}).detach();
        executor.spawn_when_idle(None, async {}).detach();
        sender.spawn(async {}).detach();
        dedicated.spawn(async {}).detach();
        for offset in 1..=4 {
            let turn = session.next_turn(TurnKind::Any).unwrap();
            assert_eq!(turn.metadata().location.file(), file!());
            assert_eq!(turn.metadata().location.line(), line + offset);
            turn.run();
        }
    }

    #[test]
    fn simulated_sessions_end_with_their_work() {
        TestScheduler::once(async |driver| {
            for ix in 0..3 {
                let task = driver
                    .background()
                    .spawn_dedicated(async move |local| local.spawn(async move { ix }).await);
                assert_eq!(task.await, ix);
                assert_eq!(driver.foreground().spawn(async move { ix }).await, ix);
            }
            driver.run();
            let _executor = driver.foreground();
            assert_eq!(driver.live_session_count(), 1);
        });
    }

    #[test]
    fn cancelling_before_first_turn_skips_the_factory() {
        let called = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let seed = SessionSeed::new(SessionId::next(), |_| {});
        let called_flag = called.clone();
        let task = seed.handle().spawn(PanicTarget::Awaiter, move |_| {
            called_flag.store(true, std::sync::atomic::Ordering::SeqCst);
            async { 42 }
        });
        let session = seed.start(scheduler());
        drop(task);
        session.turn();
        assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
        assert!(session.0.tasks.get().is_empty());

        let seed = SessionSeed::new(SessionId::next(), |_| {});
        let called_flag = called.clone();
        let mut task = seed.handle().spawn(PanicTarget::Awaiter, move |_| {
            called_flag.store(true, std::sync::atomic::Ordering::SeqCst);
            async { 42 }
        });
        drop(seed);
        assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(
            std::future::poll_fn(|cx| task.poll_output(cx)).now_or_never(),
            Some(None)
        );
    }

    #[test]
    fn factory_panic_reaches_the_awaiter_without_stopping_the_session() {
        let (notify, turns) = flume::unbounded();
        let seed = SessionSeed::new(SessionId::next(), move |_| {
            notify.send(()).ok();
        });
        let handle = seed.handle();
        let session = seed.start(scheduler());

        let mut failed = handle.spawn(PanicTarget::Awaiter, |_| -> std::future::Ready<i32> {
            panic!("factory boom")
        });
        let mut succeeded = handle.spawn(PanicTarget::Awaiter, |_| async { 42 });
        drop(handle);

        for () in turns.drain() {
            session.turn();
        }
        assert_eq!(
            std::future::poll_fn(|cx| succeeded.poll_output(cx)).now_or_never(),
            Some(Some(42))
        );
        let err = panic::catch_unwind(AssertUnwindSafe(|| {
            std::future::poll_fn(|cx| failed.poll_output(cx)).now_or_never()
        }))
        .unwrap_err();
        assert_eq!(err.downcast_ref::<&str>(), Some(&"factory boom"));
    }

    #[test]
    fn non_send_outputs_drop_on_the_session_thread_across_every_exit() {
        struct ThreadBoundOutput {
            owner: std::thread::ThreadId,
            dropped_on: Arc<parking_lot::Mutex<Vec<std::thread::ThreadId>>>,
        }

        impl Drop for ThreadBoundOutput {
            fn drop(&mut self) {
                self.dropped_on.lock().push(std::thread::current().id());
            }
        }

        let owner = std::thread::current().id();
        let dropped_on = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let session = LocalSession::new(scheduler(), |_| {});
        let executor = session.executor();

        let make_task = || {
            let dropped_on = dropped_on.clone();
            let (waker_tx, waker_rx) = std::sync::mpsc::channel();
            let mut parked_once = false;
            let task = executor.spawn(std::future::poll_fn(move |cx| {
                if !parked_once {
                    parked_once = true;
                    waker_tx.send(cx.waker().clone()).unwrap();
                    cx.waker().wake_by_ref();
                    return Poll::Pending;
                }
                Poll::Ready(Rc::new(ThreadBoundOutput {
                    owner,
                    dropped_on: dropped_on.clone(),
                }))
            }));
            session.turn();
            let stale_waker = waker_rx.recv().unwrap();
            (task, stale_waker)
        };

        // 1. Completed and awaited, then stale waker dropped on another thread.
        let (task, stale_waker) = make_task();
        session.turn();
        let out = task.now_or_never().unwrap();
        assert_eq!(out.owner, owner);
        drop(out);
        std::thread::spawn(move || drop(stale_waker))
            .join()
            .unwrap();

        // 2. Completed, then Task dropped without awaiting before stale waker drops off-thread.
        let (task, stale_waker) = make_task();
        session.turn();
        assert!(task.is_ready());
        drop(task);
        std::thread::spawn(move || drop(stale_waker))
            .join()
            .unwrap();

        // 3. Completed, then Task detached before stale waker drops off-thread.
        let (task, stale_waker) = make_task();
        session.turn();
        assert!(task.is_ready());
        task.detach();
        std::thread::spawn(move || drop(stale_waker))
            .join()
            .unwrap();

        // 4. Task detached before completion, then completed, then stale waker drops off-thread.
        let (task, stale_waker) = make_task();
        task.detach();
        session.turn();
        std::thread::spawn(move || drop(stale_waker))
            .join()
            .unwrap();

        let recorded = std::mem::take(&mut *dropped_on.lock());
        assert_eq!(recorded, [owner, owner, owner, owner]);
    }

    #[test]
    fn detaching_a_parked_wakerless_task_reclaims_its_future() {
        let (notify, turns) = flume::unbounded();
        let session = LocalSession::new(scheduler(), move |_| {
            notify.send(()).ok();
        });
        let resource = Rc::new(());
        let weak = Rc::downgrade(&resource);
        let task = session.executor().spawn(async move {
            let _keep = resource;
            std::future::pending::<()>().await;
        });
        assert_eq!(turns.drain().count(), 1);
        session.turn();
        assert!(weak.upgrade().is_some());
        assert_eq!(session.0.tasks.get().len, 1);

        task.detach();
        assert_eq!(turns.drain().count(), 1);
        session.turn();
        assert!(weak.upgrade().is_none());
        assert!(session.0.tasks.get().is_empty());
    }

    #[test]
    fn self_cancelling_task_with_nested_turn_cleans_up_after_outer_poll() {
        for finish_poll in [false, true] {
            let session = Rc::new(LocalSession::new(scheduler(), |_| {}));
            let executor = session.executor();
            let self_handle: Rc<RefCell<Option<Task<i32>>>> = Rc::new(RefCell::new(None));
            let dropped = Rc::new(Cell::new(false));
            let dropped_for_guard = dropped.clone();
            let guard = DropGuard::new((), move |()| dropped_for_guard.set(true));

            let nested_session = Rc::downgrade(&session);
            let slot = self_handle.clone();
            let dropped_in_poll = dropped.clone();
            let task = executor.spawn(std::future::poll_fn(move |cx| {
                let _guard = &guard;
                let dropped_on_stack = dropped_in_poll.clone();
                drop(slot.borrow_mut().take().unwrap());
                cx.waker().wake_by_ref();
                nested_session.upgrade().unwrap().turn();
                assert!(
                    !dropped_on_stack.get(),
                    "active future must not be dropped during a nested turn"
                );
                if finish_poll {
                    Poll::Ready(99)
                } else {
                    Poll::Pending
                }
            }));
            *self_handle.borrow_mut() = Some(task);

            session.turn();
            assert!(dropped.get());
            assert!(session.0.tasks.get().is_empty());
            session.turn();
            assert!(session.0.tasks.get().is_empty());
        }
    }

    #[test]
    fn reentrant_close_and_spawn_inside_destructor_drains_cleanly() {
        let session = Rc::new(LocalSession::new(scheduler(), |_| {}));
        let executor = session.executor();
        let nested_polled = Rc::new(Cell::new(false));
        let nested_dropped = Rc::new(Cell::new(false));

        let session_for_drop = Rc::downgrade(&session);
        let executor_for_drop = executor.clone();
        let polled_flag = nested_polled.clone();
        let dropped_flag = nested_dropped.clone();
        let on_drop = DropGuard::new((), move |()| {
            if let Some(session) = session_for_drop.upgrade() {
                session.close();
            }
            let guard = DropGuard::new((), move |()| dropped_flag.set(true));
            executor_for_drop
                .spawn(async move {
                    let _guard = guard;
                    polled_flag.set(true);
                })
                .detach();
        });

        let (_tx, rx) = oneshot::channel::<()>();
        let task = executor.spawn(async move {
            let _on_drop = on_drop;
            rx.await.ok();
        });
        session.turn();
        session.close();

        assert!(nested_dropped.get());
        assert!(!nested_polled.get());
        assert_eq!(task.fallible().now_or_never(), Some(None));
        assert!(session.0.tasks.get().is_empty());
    }

    #[test]
    fn concurrent_off_thread_wakes_cancellations_and_spawns() {
        let (notify, turns) = flume::unbounded();
        let session = LocalSession::new(scheduler(), move |_| {
            notify.send(()).ok();
        });
        let executor = session.executor();
        let sender = executor.to_send();
        let owner_thread = std::thread::current().id();

        let iterations = if cfg!(miri) { 6 } else { 200 };
        let (waker_tx, waker_rx) = flume::unbounded::<std::task::Waker>();
        let mut local_tasks = Vec::new();
        for ix in 0..iterations {
            let mut waker_tx = Some(waker_tx.clone());
            let local_only = Rc::new(ix);
            let task = executor.spawn(std::future::poll_fn(move |cx| {
                assert_eq!(std::thread::current().id(), owner_thread);
                if let Some(waker_tx) = waker_tx.take() {
                    waker_tx.send(cx.waker().clone()).unwrap();
                    Poll::Pending
                } else {
                    Poll::Ready(*local_only)
                }
            }));
            local_tasks.push(task);
        }
        drop(waker_tx);

        let worker_a = std::thread::spawn(move || {
            for (ix, waker) in waker_rx.iter().enumerate() {
                if ix % 3 == 0 {
                    waker.wake_by_ref();
                    drop(waker);
                } else if ix % 3 == 1 {
                    let cloned = waker.clone();
                    waker.wake();
                    drop(cloned);
                } else {
                    waker.wake();
                }
            }
        });

        let worker_b = std::thread::spawn(move || {
            let mut remote = Vec::new();
            for ix in 0..iterations {
                let task = sender.spawn(async move { ix * 2 });
                if ix % 2 == 0 {
                    drop(task);
                } else {
                    remote.push((ix, task));
                }
            }
            remote
        });

        let mut completed_local = Vec::new();
        for (ix, task) in local_tasks.into_iter().enumerate() {
            if ix % 4 == 0 {
                drop(task);
            } else {
                completed_local.push((ix, task));
            }
        }

        let remote_tasks = worker_b.join().unwrap();
        // Pump until initial polls send all wakers so `worker_a` can finish.
        while !worker_a.is_finished() {
            if turns.try_recv().is_ok() {
                session.turn();
            } else {
                std::thread::yield_now();
            }
        }
        worker_a.join().unwrap();

        while turns.try_recv().is_ok() {
            session.turn();
        }

        for (ix, task) in completed_local {
            assert_eq!(task.now_or_never(), Some(ix));
        }
        for (ix, task) in remote_tasks {
            assert_eq!(task.now_or_never(), Some(ix * 2));
        }
        session.close();
        assert!(session.0.tasks.get().is_empty());
    }
}
