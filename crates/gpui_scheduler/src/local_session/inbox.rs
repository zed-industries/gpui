//! The queue through which any thread reaches a session.

use super::{
    Host, SessionState,
    task::{
        Completer, LocalFuture, PanicTarget, QueueState, SessionTask, TaskHeader, TaskId, complete,
    },
};
#[cfg(doc)]
use crate::LocalSession;
use crate::{Instant, LocalDispatch, RunnableMeta};
use std::{
    collections::VecDeque,
    future::Future,
    mem,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::SeqCst},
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

type StartFuture = Box<dyn FnOnce(&Rc<SessionState>) -> LocalFuture + Send>;

pub(super) enum Message {
    /// Poll a task, or drop it if it was cancelled.
    Poll(Arc<TaskHeader>),
    /// Create a task's future on the session's thread, then poll it.
    Spawn {
        header: Arc<TaskHeader>,
        start: StartFuture,
    },
    /// Drop a task that nothing can wake or await anymore.
    Abandoned { id: TaskId, metadata: RunnableMeta },
}

impl Message {
    pub(super) fn metadata(&self) -> &RunnableMeta {
        match self {
            Message::Poll(header) | Message::Spawn { header, start: _ } => &header.metadata,
            Message::Abandoned { id: _, metadata } => metadata,
        }
    }
}

pub(super) struct QueuedMessage {
    pub(super) message: Message,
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
    Closing(Notify),
    /// The session dropped its futures and rejects messages.
    Closed,
}

struct Queue {
    messages: VecDeque<QueuedMessage>,
    /// Live [`SessionHandle`]s, each of which can still submit work.
    handles: usize,
    phase: Phase,
}

impl Queue {
    fn pop(&mut self, kind: TurnKind) -> Option<QueuedMessage> {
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
    Message(QueuedMessage),
    Empty,
    /// Every task must be cancelled.
    Closing,
    Closed,
}

/// The thread-safe side of a session.
///
/// Messages can run arbitrary destructors and the notifier is foreign code, so
/// neither is dropped or called with the queue locked.
pub(super) struct Inbox {
    queue: Mutex<Queue>,
    next_task_id: AtomicU64,
}

impl Inbox {
    pub(super) fn new(notify: impl Fn(LocalDispatch) + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            queue: Mutex::new(Queue {
                messages: VecDeque::new(),
                handles: 0,
                phase: Phase::Open(Arc::new(notify)),
            }),
            next_task_id: AtomicU64::new(0),
        })
    }

    /// Queues a message and requests a turn for it, or drops it if the session is closed.
    pub(super) fn push(&self, message: Message, dispatch: LocalDispatch) {
        let lane = Lane::from(dispatch);
        self.enqueue(
            QueuedMessage { message, lane },
            dispatch,
            VecDeque::push_back,
        );
    }

    /// Returns a message whose turn didn't run, ahead of the work queued after
    /// it, and requests another turn. Drops it if the session is closed.
    pub(super) fn put_back(&self, queued: QueuedMessage) {
        let dispatch = queued.lane.dispatch();
        self.enqueue(queued, dispatch, VecDeque::push_front);
    }

    fn enqueue(
        &self,
        queued: QueuedMessage,
        dispatch: LocalDispatch,
        insert: fn(&mut VecDeque<QueuedMessage>, QueuedMessage),
    ) {
        let queued = {
            let mut queue = self.queue.lock();
            match &queue.phase {
                Phase::Open(notify) | Phase::Closing(notify) => {
                    let notify = notify.clone();
                    insert(&mut queue.messages, queued);
                    Ok(notify)
                }
                Phase::Closed => Err(queued),
            }
        };
        match queued {
            Ok(notify) => notify(dispatch),
            Err(queued) => drop(queued),
        }
    }

    pub(super) fn next(&self, kind: TurnKind) -> Next {
        let mut queue = self.queue.lock();
        match &queue.phase {
            Phase::Open(_) => queue.pop(kind).map_or(Next::Empty, Next::Message),
            Phase::Closing(_) => Next::Closing,
            Phase::Closed => Next::Closed,
        }
    }

    /// Whether tasks can still produce output.
    pub(super) fn accepts_output(&self) -> bool {
        match self.queue.lock().phase {
            Phase::Open(_) => true,
            Phase::Closing(_) | Phase::Closed => false,
        }
    }

    pub(super) fn is_closed(&self) -> bool {
        match self.queue.lock().phase {
            Phase::Open(_) | Phase::Closing(_) => false,
            Phase::Closed => true,
        }
    }

    /// Whether nothing is queued and no [`SessionHandle`] can queue anything.
    pub(super) fn is_unused(&self) -> bool {
        let queue = self.queue.lock();
        queue.handles == 0 && queue.messages.is_empty()
    }

    /// Returns the notifier if this call is what makes the session close.
    fn start_closing(&self) -> Option<Notify> {
        let mut queue = self.queue.lock();
        match &queue.phase {
            Phase::Open(notify) => {
                let notify = notify.clone();
                queue.phase = Phase::Closing(notify.clone());
                Some(notify)
            }
            Phase::Closing(_) | Phase::Closed => None,
        }
    }

    /// Drops everything the session owns, including what those destructors
    /// submit, then rejects further messages and drops the notifier.
    pub(super) fn close(&self, mut drop_tasks: impl FnMut() -> DroppedTasks) {
        self.start_closing();
        loop {
            let dropped = drop_tasks();
            let messages = {
                let mut queue = self.queue.lock();
                let messages = mem::take(&mut queue.messages);
                match dropped {
                    DroppedTasks::None if messages.is_empty() => {
                        let closing = mem::replace(&mut queue.phase, Phase::Closed);
                        drop(queue);
                        drop(closing);
                        return;
                    }
                    DroppedTasks::None | DroppedTasks::Some => messages,
                }
            };
            drop(messages);
        }
    }

    pub(super) fn next_task_id(&self) -> TaskId {
        TaskId(self.next_task_id.fetch_add(1, SeqCst))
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
    /// and never leaves it. A panic in `start` goes to the session, and `start`
    /// is called even if the task was cancelled, so only create the future there.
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
        let header = TaskHeader::new(&self.0, QueueState::Queued, LocalDispatch::Normal);
        let (completer, task) = Completer::new(&header);
        let work = (start, completer);
        let spawn = Message::Spawn {
            header,
            start: Box::new(move |state| {
                let (start, completer) = work;
                let panic_target = match state.host {
                    Host::Thread => panic_target,
                    #[cfg(any(test, feature = "test-support"))]
                    Host::Test(_) => PanicTarget::Session,
                };
                complete((start(state), completer), panic_target)
            }),
        };
        self.0.push(spawn, LocalDispatch::Normal);
        task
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
            // Queued messages and closing sessions already requested a turn.
            let may_be_finished = queue.handles == 0 && queue.messages.is_empty();
            match &queue.phase {
                Phase::Open(notify) if may_be_finished => Some(notify.clone()),
                Phase::Open(_) | Phase::Closing(_) | Phase::Closed => None,
            }
        };
        if let Some(notify) = notify {
            notify(LocalDispatch::Normal);
        }
    }
}
