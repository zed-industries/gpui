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
use crate::{LocalDispatch, LocalExecutor, RunnableMeta, Scheduler, SessionId};
use inbox::{DroppedTasks, Inbox, Message, Next, QueuedMessage};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    future::Future,
    mem::{self, DropGuard},
    rc::Rc,
    sync::{Arc, atomic::Ordering::SeqCst},
    task::{Context, Poll, Waker},
};
use task::{Completer, LocalFuture, QueueState, TaskHeader, TaskId, complete};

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
        LocalSession(Rc::new(SessionState {
            session_id: self.session_id,
            scheduler,
            host,
            lifetime,
            inbox: DropGuard::dismiss(self.inbox),
            tasks: RefCell::default(),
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

/// The part of a session that its executors share.
pub(crate) struct SessionState {
    session_id: SessionId,
    scheduler: Arc<dyn Scheduler>,
    host: Host,
    lifetime: Lifetime,
    inbox: Arc<Inbox>,
    /// Never borrowed while a future is polled or dropped, as it may use the session.
    tasks: RefCell<BTreeMap<TaskId, Entry>>,
}

enum Entry {
    Idle(LocalFuture),
    /// The future is on the stack. A poll can run nested turns, which note here
    /// that the task needs another one.
    Running {
        woken: bool,
    },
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
            Next::Message(queued) => return Some(Turn::new(&self.0, queued)),
            Next::Empty => self.0.end_turn(),
            Next::Closing => self.close(),
            Next::Closed => {}
        }
        None
    }

    /// Whether the session is closed, or could be without cancelling anything.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn is_finished(&self) -> bool {
        self.0.inbox.is_closed() || self.0.is_out_of_work()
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

type PendingWork = (Rc<SessionState>, QueuedMessage);

impl<'a> Turn<'a> {
    fn new(session: &'a Rc<SessionState>, queued: QueuedMessage) -> Self {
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
        queued.message.metadata()
    }

    /// Polls the task, or drops it if it was cancelled or can't be woken anymore.
    pub fn run(self) {
        let Self { session, work } = self;
        let (state, queued) = DropGuard::dismiss(work);
        match queued.message {
            Message::Poll(header) => state.run(header),
            Message::Spawn { header, start } => {
                let future = start(&state);
                state.insert(header.id, future);
                state.run(header);
            }
            Message::Abandoned { id, metadata: _ } => state.remove(id),
        }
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

    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn host(&self) -> &Host {
        &self.host
    }

    pub(crate) fn handle(&self) -> SessionHandle {
        SessionHandle::new(self.inbox.clone())
    }

    /// Spawns a future that is already on this session's thread.
    #[track_caller]
    pub(crate) fn spawn<F>(&self, future: F, dispatch: LocalDispatch) -> SessionTask<F::Output>
    where
        F: Future + 'static,
    {
        let header = TaskHeader::new(&self.inbox, QueueState::Idle, dispatch);
        let (completer, task) = Completer::new(&header);
        let future = complete((future, completer), PanicTarget::Session);
        self.insert(header.id, future);
        header.schedule();
        task
    }

    /// Whether nothing is left to do and nothing but the session's owner can
    /// submit more work.
    fn is_out_of_work(self: &Rc<Self>) -> bool {
        // Besides the session itself, each executor and pending turn holds a reference.
        Rc::strong_count(self) == 1 && self.tasks.borrow().is_empty() && self.inbox.is_unused()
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
        self.inbox.close(|| {
            let tasks = mem::take(&mut *self.tasks.borrow_mut());
            if tasks.is_empty() {
                DroppedTasks::None
            } else {
                DroppedTasks::Some
            }
        });
    }

    /// Stores a new task's future, or drops it if the session is closed.
    fn insert(&self, id: TaskId, future: LocalFuture) {
        // Only this thread closes the session, so it can't close in between.
        if self.inbox.is_closed() {
            return;
        }
        self.tasks.borrow_mut().insert(id, Entry::Idle(future));
    }

    fn remove(&self, id: TaskId) {
        let entry = self.tasks.borrow_mut().remove(&id);
        drop(entry);
    }

    fn run(&self, header: Arc<TaskHeader>) {
        let id = header.id;
        // Cleared first, so that a cancellation or wake from here on queues another turn.
        header.queued.store(false, SeqCst);
        if header.cancelled.load(SeqCst) {
            return self.remove(id);
        }

        let mut future = {
            let mut tasks = self.tasks.borrow_mut();
            let Some(entry) = tasks.get_mut(&id) else {
                return;
            };
            match mem::replace(entry, Entry::Running { woken: false }) {
                Entry::Idle(future) => future,
                Entry::Running { woken: _ } => {
                    *entry = Entry::Running { woken: true };
                    return;
                }
            }
        };
        let remove_on_unwind = DropGuard::new(self, |state| state.remove(id));
        let waker = Waker::from(header.clone());
        let poll = future.as_mut().poll(&mut Context::from_waker(&waker));
        DropGuard::dismiss(remove_on_unwind);

        let mut tasks = self.tasks.borrow_mut();
        match poll {
            Poll::Ready(()) => {
                tasks.remove(&id);
            }
            Poll::Pending => {
                // Without an entry, the task was cancelled during the poll.
                if let Some(entry) = tasks.get_mut(&id) {
                    match mem::replace(entry, Entry::Idle(future)) {
                        Entry::Running { woken: false } => {}
                        Entry::Running { woken: true } => {
                            drop(tasks);
                            header.schedule();
                        }
                        Entry::Idle(_) => unreachable!("only this poll can restore the future"),
                    }
                    return;
                }
            }
        }
        drop(tasks);
        drop(future);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DedicatedExecutor, TestRuntime, TestScheduler};
    use futures::{FutureExt, channel::oneshot};
    use static_assertions::{assert_impl_all, assert_not_impl_any};
    use std::{
        panic::{self, AssertUnwindSafe},
        time::Duration,
    };

    // This is what keeps local futures on their thread.
    assert_not_impl_any!(LocalSession: Send, Sync);
    assert_not_impl_any!(Turn<'static>: Send, Sync);
    assert_not_impl_any!(LocalExecutor: Send, Sync);
    assert_impl_all!(SessionSeed: Send);
    assert_impl_all!(DedicatedExecutor: Send, Sync);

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
            assert_eq!(session.0.tasks.borrow().len(), expected);
        }
        drop(cancelled);
        session.turn();
        assert_eq!(session.0.tasks.borrow().len(), 1);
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
        assert!(session.0.tasks.borrow().is_empty());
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
        assert!(session.0.tasks.borrow().is_empty());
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
}
