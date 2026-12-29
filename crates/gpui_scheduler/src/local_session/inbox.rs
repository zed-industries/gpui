//! The queue through which any thread reaches a session.

#[cfg(doc)]
use crate::LocalSession;
use crate::{
    Clock, Instant, LocalDispatch,
    local_session::{
        SessionState,
        task::{PanicTarget, SessionTask, TaskHeader, TaskRef},
    },
};
use std::{
    collections::{BTreeMap, VecDeque},
    future::Future,
    mem,
    ptr::NonNull,
    rc::Rc,
    sync::{
        Arc, Weak,
        atomic::{
            AtomicBool,
            Ordering::{Acquire, Release},
        },
    },
};

// The browser's main thread can't park while the session's worker holds the lock.
cfg_select! {
    target_family = "wasm" => {
        use spin::Mutex;
    }
    _ => {
        use parking_lot::Mutex;
    }
}

pub(super) struct QueuedTask {
    pub(super) task: TaskRef,
    lane: Lane,
}

#[derive(Clone, Copy)]
enum Lane {
    Normal,
    /// The deadline is when the platform stops waiting for idle time, if ever.
    Idle {
        deadline: Option<Instant>,
    },
}

impl Lane {
    fn from_dispatch(dispatch: LocalDispatch, now: impl FnOnce() -> Instant) -> Self {
        match dispatch {
            LocalDispatch::Normal => Self::Normal,
            LocalDispatch::WhenIdle { timeout } => Self::Idle {
                deadline: timeout.and_then(|timeout| now().checked_add(timeout)),
            },
        }
    }

    /// The policy for another turn, which waits no longer than the first one.
    fn dispatch(self, now: impl FnOnce() -> Instant) -> LocalDispatch {
        match self {
            Self::Normal => LocalDispatch::Normal,
            Self::Idle { deadline } => LocalDispatch::WhenIdle {
                timeout: deadline.map(|deadline| deadline.saturating_duration_since(now())),
            },
        }
    }
}

/// Which work [`LocalSession::next_turn`] takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnKind {
    /// Everything in the order it was queued, for threads without idle time.
    Any,
    /// Work queued with [`LocalDispatch::Normal`], in order.
    Normal,
    /// Work queued with [`LocalDispatch::WhenIdle`], earliest timeout first.
    Idle,
}

/// Earliest idle work queued in a [`LocalSession`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NextIdleTurn {
    /// No [`LocalDispatch::WhenIdle`] turns are queued.
    Empty,
    /// At least one [`LocalDispatch::WhenIdle`] turn is queued, and none have a timeout.
    Untimed,
    /// At least one [`LocalDispatch::WhenIdle`] turn has a timeout, and the earliest expires at this instant.
    Deadline(Instant),
}

/// Outcome of [`LocalSession::rearm_wake`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum WakeStatus {
    /// The inbox was empty (or closed); future submissions will call `wake` again.
    Rearmed,
    /// Turns remain queued, so the wake stays coalesced and the caller must keep draining or repost.
    MoreWork,
}

type NotifyFn = Arc<dyn Fn(LocalDispatch) + Send + Sync>;
type WakeFn = Arc<dyn Fn() + Send + Sync>;

pub(super) enum NotifyCall {
    None,
    PerTurn(NotifyFn, LocalDispatch),
    Wake(WakeFn),
}

impl NotifyCall {
    #[inline]
    pub(super) fn fire(self) {
        match self {
            Self::None => {}
            Self::PerTurn(notify, dispatch) => notify(dispatch),
            Self::Wake(wake) => wake(),
        }
    }
}

pub(super) enum RearmWake {
    Rearmed,
    MoreWork,
    Unused,
}

pub(super) enum RearmOrWake {
    Done(NotifyCall),
    Unused,
}

/// Flattens lifecycle state and wake coalescing into one discriminant so
/// [`Inbox::enqueue`] dispatches in a single branch and drops the notifier on close.
enum Phase {
    /// Fires `notify(dispatch)` for every queued turn.
    PerTurnOpen(NotifyFn),
    /// The next turn cancels every task; fires `notify(dispatch)` for new submissions.
    PerTurnClosing(NotifyFn),
    /// Fires `wake()` on the next submission and moves to [`Self::WakePending`].
    WakeArmed(WakeFn),
    /// A wake is already in flight; submissions only enqueue until [`Inbox::rearm_wake`].
    WakePending(WakeFn),
    /// The next turn cancels every task; a wake is already in flight.
    WakeClosing(WakeFn),
    /// `Inbox::close` is actively draining tasks and queued work.
    Draining,
    /// The session dropped its futures and rejects messages.
    Closed,
}

const _: () = {
    assert!(mem::size_of::<Phase>() == 3 * mem::size_of::<usize>());
};

#[derive(Default)]
struct TurnQueue {
    normal: VecDeque<(i64, TaskRef)>,
    idle_untimed: VecDeque<(i64, TaskRef)>,
    idle_timed_by_deadline: BTreeMap<(Instant, i64), TaskRef>,
    idle_timed_by_order: BTreeMap<i64, Instant>,
    next_back: i64,
    next_front: i64,
}

impl TurnQueue {
    #[inline]
    fn push_back(&mut self, queued: QueuedTask) {
        let QueuedTask { task, lane } = queued;
        let order = self.next_back;
        self.next_back += 1;
        match lane {
            Lane::Normal => self.normal.push_back((order, task)),
            Lane::Idle { deadline: None } => self.idle_untimed.push_back((order, task)),
            Lane::Idle {
                deadline: Some(deadline),
            } => {
                self.idle_timed_by_deadline.insert((deadline, order), task);
                self.idle_timed_by_order.insert(order, deadline);
            }
        }
    }

    fn push_front(&mut self, queued: QueuedTask) {
        let QueuedTask { task, lane } = queued;
        self.next_front -= 1;
        let order = self.next_front;
        match lane {
            Lane::Normal => self.normal.push_front((order, task)),
            Lane::Idle { deadline: None } => self.idle_untimed.push_front((order, task)),
            Lane::Idle {
                deadline: Some(deadline),
            } => {
                self.idle_timed_by_deadline.insert((deadline, order), task);
                self.idle_timed_by_order.insert(order, deadline);
            }
        }
    }

    #[inline]
    fn pop(&mut self, kind: TurnKind) -> Option<QueuedTask> {
        match kind {
            TurnKind::Normal => self.normal.pop_front().map(|(_, task)| QueuedTask {
                task,
                lane: Lane::Normal,
            }),
            TurnKind::Idle => {
                if let Some(((deadline, order), task)) = self.idle_timed_by_deadline.pop_first() {
                    self.idle_timed_by_order.remove(&order);
                    return Some(QueuedTask {
                        task,
                        lane: Lane::Idle {
                            deadline: Some(deadline),
                        },
                    });
                }
                self.idle_untimed.pop_front().map(|(_, task)| QueuedTask {
                    task,
                    lane: Lane::Idle { deadline: None },
                })
            }
            TurnKind::Any => {
                if self.idle_untimed.is_empty() && self.idle_timed_by_deadline.is_empty() {
                    return self.normal.pop_front().map(|(_, task)| QueuedTask {
                        task,
                        lane: Lane::Normal,
                    });
                }
                self.pop_any_mixed()
            }
        }
    }

    #[cold]
    fn pop_any_mixed(&mut self) -> Option<QueuedTask> {
        #[derive(Clone, Copy)]
        enum Winner {
            Normal,
            IdleUntimed,
            IdleTimed,
        }

        let mut best: Option<(i64, Winner)> = None;
        if let Some(&(order, _)) = self.normal.front() {
            best = Some((order, Winner::Normal));
        }
        if let Some(&(order, _)) = self.idle_untimed.front()
            && best.is_none_or(|(best_order, _)| order < best_order)
        {
            best = Some((order, Winner::IdleUntimed));
        }
        if let Some((&order, _)) = self.idle_timed_by_order.first_key_value()
            && best.is_none_or(|(best_order, _)| order < best_order)
        {
            best = Some((order, Winner::IdleTimed));
        }

        let (_, winner) = best?;
        match winner {
            Winner::Normal => self.normal.pop_front().map(|(_, task)| QueuedTask {
                task,
                lane: Lane::Normal,
            }),
            Winner::IdleUntimed => self.idle_untimed.pop_front().map(|(_, task)| QueuedTask {
                task,
                lane: Lane::Idle { deadline: None },
            }),
            Winner::IdleTimed => {
                let (order, deadline) = self.idle_timed_by_order.pop_first()?;
                let task = self.idle_timed_by_deadline.remove(&(deadline, order))?;
                Some(QueuedTask {
                    task,
                    lane: Lane::Idle {
                        deadline: Some(deadline),
                    },
                })
            }
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.normal.len() + self.idle_untimed.len() + self.idle_timed_by_deadline.len()
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.normal.is_empty()
            && self.idle_untimed.is_empty()
            && self.idle_timed_by_deadline.is_empty()
    }

    #[inline]
    fn pending_idle_turns(&self) -> usize {
        self.idle_untimed.len() + self.idle_timed_by_deadline.len()
    }

    #[inline]
    fn next_idle_turn(&self) -> NextIdleTurn {
        if let Some(((deadline, _), _)) = self.idle_timed_by_deadline.first_key_value() {
            NextIdleTurn::Deadline(*deadline)
        } else if !self.idle_untimed.is_empty() {
            NextIdleTurn::Untimed
        } else {
            NextIdleTurn::Empty
        }
    }

    fn promote_idle_to_normal(&mut self, raw: NonNull<TaskHeader>) -> bool {
        if let Some(index) = self
            .idle_untimed
            .iter()
            .position(|(_, task)| task.ptr_eq(raw))
        {
            let (order, task) = self
                .idle_untimed
                .remove(index)
                .expect("position returned a valid index");
            self.insert_normal_ordered(order, task);
            return true;
        }
        let timed_key = self
            .idle_timed_by_deadline
            .iter()
            .find_map(|(&key, task)| task.ptr_eq(raw).then_some(key));
        if let Some((deadline, order)) = timed_key {
            let task = self
                .idle_timed_by_deadline
                .remove(&(deadline, order))
                .expect("timed key came from map");
            self.idle_timed_by_order.remove(&order);
            self.insert_normal_ordered(order, task);
            return true;
        }
        false
    }

    fn insert_normal_ordered(&mut self, order: i64, task: TaskRef) {
        let index = self
            .normal
            .partition_point(|&(existing_order, _)| existing_order < order);
        self.normal.insert(index, (order, task));
    }
}

struct Queue {
    messages: TurnQueue,
    /// Tracks whether any [`SessionHandle`] is alive to submit new work.
    handles: Weak<HandleGuard>,
    phase: Phase,
}

/// What a session finds when it looks for work.
pub(super) enum Next {
    Task(QueuedTask),
    Empty,
    /// Every task must be cancelled.
    Closing,
    Closed,
}

/// Thread-safe turn queue and lifecycle state for a [`LocalSession`].
///
/// Queued tasks and `notify` run outside the queue lock because task destructors
/// and the notifier can re-enter the inbox.
pub(super) struct Inbox {
    queue: Mutex<Queue>,
    clock: Arc<dyn Clock>,
    accepts_output: AtomicBool,
    closed: AtomicBool,
}

impl Inbox {
    /// Creates an open inbox that calls `notify` with a [`LocalDispatch`] policy
    /// whenever the session needs a turn.
    pub(super) fn new(
        clock: Arc<dyn Clock>,
        notify: impl Fn(LocalDispatch) + Send + Sync + 'static,
    ) -> Arc<Self> {
        Self::with_phase(clock, Phase::PerTurnOpen(Arc::new(notify)))
    }

    /// Creates an open inbox that calls `wake` only when transitioning from
    /// idle to having pending work, until [`Self::rearm_wake`] re-arms it.
    pub(super) fn with_wake(
        clock: Arc<dyn Clock>,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Arc<Self> {
        Self::with_phase(clock, Phase::WakeArmed(Arc::new(wake)))
    }

    fn with_phase(clock: Arc<dyn Clock>, phase: Phase) -> Arc<Self> {
        Arc::new(Self {
            queue: Mutex::new(Queue {
                messages: TurnQueue::default(),
                handles: Weak::new(),
                phase,
            }),
            clock,
            accepts_output: AtomicBool::new(true),
            closed: AtomicBool::new(false),
        })
    }

    pub(super) fn handle(self: &Arc<Self>) -> SessionHandle {
        let mut queue = self.queue.lock();
        if let Some(guard) = queue.handles.upgrade() {
            return SessionHandle(guard);
        }
        let guard = Arc::new(HandleGuard(self.clone()));
        queue.handles = Arc::downgrade(&guard);
        SessionHandle(guard)
    }

    /// Queues a task and requests a turn for it, or drops the queued token if closed.
    pub(super) fn push(&self, task: TaskRef) {
        let dispatch = task.dispatch();
        let lane = Lane::from_dispatch(dispatch, || self.clock.now());
        self.enqueue(QueuedTask { task, lane }, dispatch, TurnQueue::push_back);
    }

    /// Returns a task whose turn didn't run, ahead of the work queued after
    /// it, and requests another turn. Drops it if the session is closed.
    pub(super) fn put_back(&self, mut queued: QueuedTask) {
        if queued.task.needs_normal_teardown() {
            queued.lane = Lane::Normal;
        }
        let dispatch = queued.lane.dispatch(|| self.clock.now());
        self.enqueue(queued, dispatch, TurnQueue::push_front);
    }

    /// Moves an already-queued idle task to the normal lane so cancellation
    /// runs without waiting for idle time.
    pub(super) fn promote_to_normal(&self, raw: NonNull<TaskHeader>) {
        let call = {
            let mut queue = self.queue.lock();
            let Queue {
                messages,
                handles: _,
                phase,
            } = &mut *queue;
            match phase {
                Phase::PerTurnOpen(notify) => {
                    if messages.promote_idle_to_normal(raw) {
                        NotifyCall::PerTurn(notify.clone(), LocalDispatch::Normal)
                    } else {
                        NotifyCall::None
                    }
                }
                Phase::WakeArmed(_) => {
                    if messages.promote_idle_to_normal(raw) {
                        let Phase::WakeArmed(wake) = mem::replace(phase, Phase::Draining) else {
                            unreachable!();
                        };
                        let call = NotifyCall::Wake(wake.clone());
                        *phase = Phase::WakePending(wake);
                        call
                    } else {
                        NotifyCall::None
                    }
                }
                Phase::WakePending(_) => {
                    messages.promote_idle_to_normal(raw);
                    NotifyCall::None
                }
                Phase::PerTurnClosing(_)
                | Phase::WakeClosing(_)
                | Phase::Draining
                | Phase::Closed => NotifyCall::None,
            }
        };
        call.fire();
    }

    #[inline]
    fn enqueue(
        &self,
        queued: QueuedTask,
        notify_dispatch: LocalDispatch,
        insert: impl Fn(&mut TurnQueue, QueuedTask),
    ) {
        let action = {
            let mut queue = self.queue.lock();
            let Queue {
                messages,
                handles: _,
                phase,
            } = &mut *queue;
            match phase {
                Phase::PerTurnOpen(notify) | Phase::PerTurnClosing(notify) => {
                    insert(messages, queued);
                    Ok(NotifyCall::PerTurn(notify.clone(), notify_dispatch))
                }
                Phase::WakePending(_) | Phase::WakeClosing(_) | Phase::Draining => {
                    insert(messages, queued);
                    Ok(NotifyCall::None)
                }
                Phase::WakeArmed(_) => {
                    let Phase::WakeArmed(wake) = mem::replace(phase, Phase::Draining) else {
                        unreachable!();
                    };
                    insert(messages, queued);
                    let call = NotifyCall::Wake(wake.clone());
                    *phase = Phase::WakePending(wake);
                    Ok(call)
                }
                Phase::Closed => Err(queued),
            }
        };
        match action {
            Ok(call) => call.fire(),
            Err(queued) => drop(queued),
        }
    }

    pub(super) fn next(&self, kind: TurnKind) -> Next {
        let mut queue = self.queue.lock();
        match &queue.phase {
            Phase::PerTurnOpen(_) | Phase::WakeArmed(_) | Phase::WakePending(_) => {
                queue.messages.pop(kind).map_or(Next::Empty, Next::Task)
            }
            Phase::PerTurnClosing(_) | Phase::WakeClosing(_) => Next::Closing,
            Phase::Draining | Phase::Closed => Next::Closed,
        }
    }

    /// Whether tasks can still produce output.
    #[inline]
    pub(super) fn accepts_output(&self) -> bool {
        self.accepts_output.load(Acquire)
    }

    #[inline]
    pub(super) fn is_closed(&self) -> bool {
        self.closed.load(Acquire)
    }

    /// Returns the number of turns currently queued in the inbox.
    pub(super) fn len(&self) -> usize {
        let queue = self.queue.lock();
        match &queue.phase {
            Phase::PerTurnOpen(_) | Phase::WakeArmed(_) | Phase::WakePending(_) => {
                queue.messages.len()
            }
            Phase::PerTurnClosing(_) | Phase::WakeClosing(_) => 1,
            Phase::Draining | Phase::Closed => 0,
        }
    }

    /// Returns the number of idle turns currently queued in the inbox.
    pub(super) fn pending_idle_turns(&self) -> usize {
        let queue = self.queue.lock();
        match &queue.phase {
            Phase::PerTurnOpen(_) | Phase::WakeArmed(_) | Phase::WakePending(_) => {
                queue.messages.pending_idle_turns()
            }
            Phase::PerTurnClosing(_) | Phase::WakeClosing(_) | Phase::Draining | Phase::Closed => 0,
        }
    }

    /// Returns the earliest idle turn queued in the inbox.
    pub(super) fn next_idle_turn(&self) -> NextIdleTurn {
        let queue = self.queue.lock();
        match &queue.phase {
            Phase::PerTurnOpen(_) | Phase::WakeArmed(_) | Phase::WakePending(_) => {
                queue.messages.next_idle_turn()
            }
            Phase::PerTurnClosing(_) | Phase::WakeClosing(_) | Phase::Draining | Phase::Closed => {
                NextIdleTurn::Empty
            }
        }
    }

    /// Re-arms a coalesced wake notification if no turns remain queued.
    pub(super) fn rearm_wake(&self, close_when_unused: bool) -> RearmWake {
        let mut queue = self.queue.lock();
        let Queue {
            messages,
            handles,
            phase,
        } = &mut *queue;
        match phase {
            Phase::WakeArmed(_) | Phase::WakePending(_) => {
                if !messages.is_empty() {
                    if let Phase::WakeArmed(_) = phase {
                        let Phase::WakeArmed(wake) = mem::replace(phase, Phase::Draining) else {
                            unreachable!();
                        };
                        *phase = Phase::WakePending(wake);
                    }
                    return RearmWake::MoreWork;
                }
                if close_when_unused && handles.strong_count() == 0 {
                    return RearmWake::Unused;
                }
                if let Phase::WakePending(_) = phase {
                    let Phase::WakePending(wake) = mem::replace(phase, Phase::Draining) else {
                        unreachable!();
                    };
                    *phase = Phase::WakeArmed(wake);
                }
                RearmWake::Rearmed
            }
            Phase::WakeClosing(_) => RearmWake::MoreWork,
            Phase::Draining | Phase::Closed => RearmWake::Rearmed,
            Phase::PerTurnOpen(_) | Phase::PerTurnClosing(_) => {
                unreachable!("rearm_wake is only callable on Coalesced sessions")
            }
        }
    }

    /// Re-arms a coalesced wake if no turns remain queued, or invokes `wake`
    /// immediately to schedule another slice when turns remain.
    pub(super) fn rearm_or_wake(&self, close_when_unused: bool) -> RearmOrWake {
        let mut queue = self.queue.lock();
        let Queue {
            messages,
            handles,
            phase,
        } = &mut *queue;
        match phase {
            Phase::WakeArmed(_) | Phase::WakePending(_) => {
                if !messages.is_empty() {
                    let wake = match mem::replace(phase, Phase::Draining) {
                        Phase::WakeArmed(wake) | Phase::WakePending(wake) => wake,
                        Phase::PerTurnOpen(_)
                        | Phase::PerTurnClosing(_)
                        | Phase::WakeClosing(_)
                        | Phase::Draining
                        | Phase::Closed => unreachable!(),
                    };
                    let call = NotifyCall::Wake(wake.clone());
                    *phase = Phase::WakePending(wake);
                    return RearmOrWake::Done(call);
                }
                if close_when_unused && handles.strong_count() == 0 {
                    return RearmOrWake::Unused;
                }
                if let Phase::WakePending(_) = phase {
                    let Phase::WakePending(wake) = mem::replace(phase, Phase::Draining) else {
                        unreachable!();
                    };
                    *phase = Phase::WakeArmed(wake);
                }
                RearmOrWake::Done(NotifyCall::None)
            }
            Phase::WakeClosing(wake) => RearmOrWake::Done(NotifyCall::Wake(wake.clone())),
            Phase::Draining | Phase::Closed => RearmOrWake::Done(NotifyCall::None),
            Phase::PerTurnOpen(_) | Phase::PerTurnClosing(_) => {
                unreachable!("rearm_or_wake is only callable on Coalesced sessions")
            }
        }
    }

    /// Whether nothing is queued and no [`SessionHandle`] can queue anything.
    pub(super) fn is_unused(&self) -> bool {
        let queue = self.queue.lock();
        queue.handles.strong_count() == 0 && queue.messages.is_empty()
    }

    /// Requests a wake if this call is what makes the session start closing.
    fn start_closing(&self) -> NotifyCall {
        self.accepts_output.store(false, Release);
        let mut queue = self.queue.lock();
        match mem::replace(&mut queue.phase, Phase::Draining) {
            Phase::PerTurnOpen(notify) => {
                let call = NotifyCall::PerTurn(notify.clone(), LocalDispatch::Normal);
                queue.phase = Phase::PerTurnClosing(notify);
                call
            }
            Phase::WakeArmed(wake) => {
                let call = NotifyCall::Wake(wake.clone());
                queue.phase = Phase::WakeClosing(wake);
                call
            }
            Phase::WakePending(wake) => {
                queue.phase = Phase::WakeClosing(wake);
                NotifyCall::None
            }
            same @ (Phase::PerTurnClosing(_)
            | Phase::WakeClosing(_)
            | Phase::Draining
            | Phase::Closed) => {
                queue.phase = same;
                NotifyCall::None
            }
        }
    }

    fn notify_if_maybe_finished(&self) -> NotifyCall {
        let mut queue = self.queue.lock();
        let Queue {
            messages,
            handles,
            phase,
        } = &mut *queue;
        let may_be_finished = handles.strong_count() == 0 && messages.is_empty();
        if !may_be_finished {
            return NotifyCall::None;
        }
        match phase {
            Phase::PerTurnOpen(notify) => {
                NotifyCall::PerTurn(notify.clone(), LocalDispatch::Normal)
            }
            Phase::WakeArmed(_) => {
                let Phase::WakeArmed(wake) = mem::replace(phase, Phase::Draining) else {
                    unreachable!();
                };
                let call = NotifyCall::Wake(wake.clone());
                *phase = Phase::WakePending(wake);
                call
            }
            Phase::WakePending(_)
            | Phase::PerTurnClosing(_)
            | Phase::WakeClosing(_)
            | Phase::Draining
            | Phase::Closed => NotifyCall::None,
        }
    }

    /// Drops everything the session owns, including what those destructors
    /// submit, then rejects further messages and drops the notifier.
    pub(super) fn close(&self, drop_tasks: impl FnMut() -> DroppedTasks) {
        self.accepts_output.store(false, Release);
        let notifier = {
            let mut queue = self.queue.lock();
            match mem::replace(&mut queue.phase, Phase::Draining) {
                notifier @ (Phase::PerTurnOpen(_)
                | Phase::PerTurnClosing(_)
                | Phase::WakeArmed(_)
                | Phase::WakePending(_)
                | Phase::WakeClosing(_)) => notifier,
                Phase::Draining => return,
                Phase::Closed => {
                    queue.phase = Phase::Closed;
                    return;
                }
            }
        };

        let mut finish_on_unwind = mem::DropGuard::new(
            (self, drop_tasks, Some(notifier)),
            |(inbox, mut drop_tasks, mut notifier)| {
                inbox.drain_until_closed(&mut drop_tasks, &mut notifier);
            },
        );
        let (inbox, drop_tasks, notifier) = &mut *finish_on_unwind;
        inbox.drain_until_closed(drop_tasks, notifier);
        mem::DropGuard::dismiss(finish_on_unwind);
    }

    fn drain_until_closed(
        &self,
        drop_tasks: &mut impl FnMut() -> DroppedTasks,
        notifier: &mut Option<Phase>,
    ) {
        loop {
            let dropped = drop_tasks();
            let messages = {
                let mut queue = self.queue.lock();
                let messages = mem::take(&mut queue.messages);
                match dropped {
                    DroppedTasks::None if messages.is_empty() => {
                        self.closed.store(true, Release);
                        queue.phase = Phase::Closed;
                        let notifier = notifier.take();
                        drop(queue);
                        drop(notifier);
                        return;
                    }
                    DroppedTasks::None | DroppedTasks::Some => messages,
                }
            };
            drop(messages);
        }
    }
}

pub(super) enum DroppedTasks {
    None,
    Some,
}

/// Shared by live [`SessionHandle`] clones so `Arc` tracks external submitters
/// without locking the inbox on every clone or non-final drop.
struct HandleGuard(Arc<Inbox>);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        self.0.notify_if_maybe_finished().fire();
    }
}

/// Submits work to a session from any thread. The session stays available
/// until every handle is dropped.
#[derive(Clone)]
pub(crate) struct SessionHandle(Arc<HandleGuard>);

impl SessionHandle {
    /// Creates a task whose future is built by `start` on the session's thread,
    /// and never leaves it. If the task is cancelled before its first turn,
    /// `start` is dropped without being called.
    #[track_caller]
    pub(crate) fn spawn<F>(
        &self,
        panic_target: PanicTarget,
        start: impl FnOnce(&Rc<SessionState>) -> F + Send + 'static,
    ) -> SessionTask<F::Output>
    where
        F: Future + 'static,
        F::Output: Send + 'static,
    {
        TaskHeader::spawn_remote(&self.0.0, panic_target, start)
    }

    /// Cancels every task. Their futures are dropped in the session's next turn.
    pub(crate) fn cancel_all(self) {
        self.0.0.start_closing().fire();
    }
}
