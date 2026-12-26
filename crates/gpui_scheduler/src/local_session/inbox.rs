//! The queue through which any thread reaches a session.

#[cfg(doc)]
use crate::LocalSession;
use crate::{
    Instant, LocalDispatch, RunnableMeta,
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
        Arc,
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

impl From<LocalDispatch> for Lane {
    fn from(dispatch: LocalDispatch) -> Self {
        match dispatch {
            LocalDispatch::Normal => Self::Normal,
            LocalDispatch::WhenIdle { timeout } => Self::Idle {
                deadline: timeout.and_then(|timeout| Instant::now().checked_add(timeout)),
            },
        }
    }
}

impl Lane {
    /// The policy for another turn, which waits no longer than the first one.
    fn dispatch(self) -> LocalDispatch {
        match self {
            Self::Normal => LocalDispatch::Normal,
            Self::Idle { deadline } => LocalDispatch::WhenIdle {
                timeout: deadline
                    .map(|deadline| deadline.saturating_duration_since(Instant::now())),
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
    Draining(Option<Notify>),
    /// The session dropped its futures and rejects messages.
    Closed,
}

struct Queue {
    messages: VecDeque<QueuedTask>,
    /// Live [`SessionHandle`]s, each of which can still submit work.
    handles: usize,
    phase: Phase,
}

impl Queue {
    fn pop(&mut self, kind: TurnKind) -> Option<QueuedTask> {
        let index = match kind {
            TurnKind::Any => 0,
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

/// The thread-safe side of a session.
///
/// Queued tasks can run arbitrary destructors and the notifier is foreign code, so
/// neither is dropped or called with the queue locked.
pub(super) struct Inbox {
    queue: Mutex<Queue>,
    accepts_output: AtomicBool,
    closed: AtomicBool,
}

impl Inbox {
    pub(super) fn new(notify: impl Fn(LocalDispatch) + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            queue: Mutex::new(Queue {
                messages: VecDeque::new(),
                handles: 0,
                phase: Phase::Open(Arc::new(notify)),
            }),
            accepts_output: AtomicBool::new(true),
            closed: AtomicBool::new(false),
        })
    }

    /// Queues a task and requests a turn for it, or drops the queued token if closed.
    pub(super) fn push(&self, task: TaskRef, dispatch: LocalDispatch) {
        let lane = Lane::from(dispatch);
        self.enqueue(QueuedTask { task, lane }, dispatch, VecDeque::push_back);
    }

    /// Returns a task whose turn didn't run, ahead of the work queued after
    /// it, and requests another turn. Drops it if the session is closed.
    pub(super) fn put_back(&self, queued: QueuedTask) {
        let dispatch = queued.lane.dispatch();
        self.enqueue(queued, dispatch, VecDeque::push_front);
    }

    fn enqueue(
        &self,
        queued: QueuedTask,
        dispatch: LocalDispatch,
        insert: fn(&mut VecDeque<QueuedTask>, QueuedTask),
    ) {
        let action = {
            let mut queue = self.queue.lock();
            match &queue.phase {
                Phase::Open(notify) | Phase::CancelRequested(notify) => {
                    let notify = notify.clone();
                    insert(&mut queue.messages, queued);
                    Ok(Some(notify))
                }
                Phase::Draining(_) => {
                    insert(&mut queue.messages, queued);
                    Ok(None)
                }
                Phase::Closed => Err(queued),
            }
        };
        match action {
            Ok(Some(notify)) => notify(dispatch),
            Ok(None) => {}
            Err(queued) => drop(queued),
        }
    }

    pub(super) fn next(&self, kind: TurnKind) -> Next {
        let mut queue = self.queue.lock();
        match &queue.phase {
            Phase::Open(_) => queue.pop(kind).map_or(Next::Empty, Next::Task),
            Phase::CancelRequested(_) => Next::Closing,
            Phase::Draining(_) | Phase::Closed => Next::Closed,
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
        queue.handles == 0 && queue.messages.is_empty()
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
            Phase::CancelRequested(_) | Phase::Draining(_) | Phase::Closed => None,
        }
    }

    /// Drops everything the session owns, including what those destructors
    /// submit, then rejects further messages and drops the notifier.
    pub(super) fn close(&self, mut drop_tasks: impl FnMut() -> DroppedTasks) {
        self.accepts_output.store(false, Release);
        {
            let mut queue = self.queue.lock();
            match mem::replace(&mut queue.phase, Phase::Closed) {
                Phase::Open(notify) | Phase::CancelRequested(notify) => {
                    queue.phase = Phase::Draining(Some(notify));
                }
                Phase::Draining(notify) => {
                    queue.phase = Phase::Draining(notify);
                    return;
                }
                Phase::Closed => return,
            }
        }

        let restore_on_unwind = mem::DropGuard::new(self, |inbox| {
            let mut queue = inbox.queue.lock();
            if let Phase::Draining(notify) = mem::replace(&mut queue.phase, Phase::Closed) {
                match notify {
                    Some(notify) => queue.phase = Phase::CancelRequested(notify),
                    None => inbox.closed.store(true, Release),
                }
            }
        });

        loop {
            let dropped = drop_tasks();
            let messages = {
                let mut queue = self.queue.lock();
                let messages = mem::take(&mut queue.messages);
                match dropped {
                    DroppedTasks::None if messages.is_empty() => {
                        self.closed.store(true, Release);
                        let closing = mem::replace(&mut queue.phase, Phase::Closed);
                        drop(queue);
                        mem::DropGuard::dismiss(restore_on_unwind);
                        drop(closing);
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

/// Submits work to a session from any thread. The session stays available
/// until every handle is dropped.
pub(crate) struct SessionHandle(Arc<Inbox>);

impl SessionHandle {
    pub(super) fn new(inbox: Arc<Inbox>) -> Self {
        inbox.queue.lock().handles += 1;
        Self(inbox)
    }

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
        TaskHeader::spawn_remote(&self.0, panic_target, start)
    }

    /// Cancels every task. Their futures are dropped in the session's next turn.
    pub(crate) fn cancel_all(self) {
        if let Some(notify) = self.0.start_closing() {
            notify(LocalDispatch::Normal);
        }
    }
}

impl Clone for SessionHandle {
    fn clone(&self) -> Self {
        Self::new(self.0.clone())
    }
}

impl Drop for SessionHandle {
    fn drop(&mut self) {
        let notify = {
            let mut queue = self.0.queue.lock();
            queue.handles -= 1;
            let may_be_finished = queue.handles == 0 && queue.messages.is_empty();
            match &queue.phase {
                Phase::Open(notify) if may_be_finished => Some(notify.clone()),
                Phase::Open(_) | Phase::CancelRequested(_) | Phase::Draining(_) | Phase::Closed => {
                    None
                }
            }
        };
        if let Some(notify) = notify {
            notify(LocalDispatch::Normal);
        }
    }
}

impl QueuedTask {
    pub(super) fn metadata(&self) -> &RunnableMeta {
        self.task.metadata()
    }
}
