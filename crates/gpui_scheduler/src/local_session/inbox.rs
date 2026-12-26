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
    collections::VecDeque,
    future::Future,
    mem,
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

type Notify = Arc<dyn Fn(LocalDispatch) + Send + Sync>;

/// Holds the notifier, so that a closed session can't request turns and lets go
/// of what the notifier captures.
enum Phase {
    Open(Notify),
    /// The next turn cancels every task.
    CancelRequested(Notify),
    /// `Inbox::close` is actively draining tasks and queued work.
    Draining,
    /// The session dropped its futures and rejects messages.
    Closed,
}

struct Queue {
    messages: VecDeque<QueuedTask>,
    /// Tracks whether any [`SessionHandle`] is alive to submit new work.
    handles: Weak<HandleGuard>,
    phase: Phase,
}

impl Queue {
    fn pop(&mut self, kind: TurnKind) -> Option<QueuedTask> {
        let index = match kind {
            TurnKind::Any => return self.messages.pop_front(),
            TurnKind::Normal => self.messages.iter().position(|queued| match queued.lane {
                Lane::Normal => true,
                Lane::Idle { deadline: _ } => false,
            })?,
            TurnKind::Idle => {
                let deadlines = self.messages.iter().enumerate();
                let (index, _) = deadlines
                    .filter_map(|(index, queued)| match queued.lane {
                        Lane::Normal => None,
                        Lane::Idle { deadline } => Some((index, deadline)),
                    })
                    .min_by_key(|(_, deadline)| (deadline.is_none(), *deadline))?;
                index
            }
        };
        self.messages.remove(index)
    }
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
        Arc::new(Self {
            queue: Mutex::new(Queue {
                messages: VecDeque::new(),
                handles: Weak::new(),
                phase: Phase::Open(Arc::new(notify)),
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
        self.enqueue(QueuedTask { task, lane }, dispatch, VecDeque::push_back);
    }

    /// Returns a task whose turn didn't run, ahead of the work queued after
    /// it, and requests another turn. Drops it if the session is closed.
    pub(super) fn put_back(&self, queued: QueuedTask) {
        let dispatch = queued.lane.dispatch(|| self.clock.now());
        self.enqueue(queued, dispatch, VecDeque::push_front);
    }

    #[inline]
    fn enqueue(
        &self,
        queued: QueuedTask,
        notify_dispatch: LocalDispatch,
        insert: impl Fn(&mut VecDeque<QueuedTask>, QueuedTask),
    ) {
        let action = {
            let mut queue = self.queue.lock();
            match &queue.phase {
                Phase::Open(notify) | Phase::CancelRequested(notify) => {
                    let notify = notify.clone();
                    insert(&mut queue.messages, queued);
                    Ok(Some(notify))
                }
                Phase::Draining => {
                    insert(&mut queue.messages, queued);
                    Ok(None)
                }
                Phase::Closed => Err(queued),
            }
        };
        match action {
            Ok(Some(notify)) => notify(notify_dispatch),
            Ok(None) => {}
            Err(queued) => drop(queued),
        }
    }

    pub(super) fn next(&self, kind: TurnKind) -> Next {
        let mut queue = self.queue.lock();
        match &queue.phase {
            Phase::Open(_) => queue.pop(kind).map_or(Next::Empty, Next::Task),
            Phase::CancelRequested(_) => Next::Closing,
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

    /// Whether nothing is queued and no [`SessionHandle`] can queue anything.
    pub(super) fn is_unused(&self) -> bool {
        let queue = self.queue.lock();
        queue.handles.strong_count() == 0 && queue.messages.is_empty()
    }

    /// Returns the notifier if this call is what makes the session start closing.
    fn start_closing(&self) -> Option<Notify> {
        self.accepts_output.store(false, Release);
        let mut queue = self.queue.lock();
        match &queue.phase {
            Phase::Open(notify) => {
                let notify = notify.clone();
                queue.phase = Phase::CancelRequested(notify.clone());
                Some(notify)
            }
            Phase::CancelRequested(_) | Phase::Draining | Phase::Closed => None,
        }
    }

    /// Drops everything the session owns, including what those destructors
    /// submit, then rejects further messages and drops the notifier.
    pub(super) fn close(&self, drop_tasks: impl FnMut() -> DroppedTasks) {
        self.accepts_output.store(false, Release);
        let notify = {
            let mut queue = self.queue.lock();
            match mem::replace(&mut queue.phase, Phase::Draining) {
                Phase::Open(notify) | Phase::CancelRequested(notify) => notify,
                Phase::Draining => return,
                Phase::Closed => {
                    queue.phase = Phase::Closed;
                    return;
                }
            }
        };

        let mut finish_on_unwind = mem::DropGuard::new(
            (self, drop_tasks, Some(notify)),
            |(inbox, mut drop_tasks, mut notify)| {
                inbox.drain_until_closed(&mut drop_tasks, &mut notify);
            },
        );
        let (inbox, drop_tasks, notify) = &mut *finish_on_unwind;
        inbox.drain_until_closed(drop_tasks, notify);
        mem::DropGuard::dismiss(finish_on_unwind);
    }

    fn drain_until_closed(
        &self,
        drop_tasks: &mut impl FnMut() -> DroppedTasks,
        notify: &mut Option<Notify>,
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
                        let notify = notify.take();
                        drop(queue);
                        drop(notify);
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
        let notify = {
            let queue = self.0.queue.lock();
            let may_be_finished = queue.handles.strong_count() == 0 && queue.messages.is_empty();
            match &queue.phase {
                Phase::Open(notify) if may_be_finished => Some(notify.clone()),
                Phase::Open(_) | Phase::CancelRequested(_) | Phase::Draining | Phase::Closed => {
                    None
                }
            }
        };
        if let Some(notify) = notify {
            notify(LocalDispatch::Normal);
        }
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
        if let Some(notify) = self.0.0.start_closing() {
            notify(LocalDispatch::Normal);
        }
    }
}
