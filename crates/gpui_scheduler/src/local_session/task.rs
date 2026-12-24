//! The parts of a task: its future, what wakes it and what awaits it.

use super::inbox::{Inbox, Message};
#[cfg(doc)]
use crate::LocalSession;
use crate::{LocalDispatch, RunnableMeta};
use futures::{FutureExt, channel::oneshot};
use std::{
    future::Future,
    mem::DropGuard,
    panic::{self, AssertUnwindSafe},
    pin::Pin,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    task::{Context, Poll, Wake},
    thread,
};

pub(super) type LocalFuture = Pin<Box<dyn Future<Output = ()>>>;

/// Identifies a task within its session, in submission order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct TaskId(pub(super) u64);

/// Where a panic in a task goes on a real thread. In a test it always unwinds
/// through the `TestDriver`, so that it fails the test even if nobody awaits
/// the task.
#[derive(Clone, Copy)]
pub(crate) enum PanicTarget {
    /// To whoever awaits the task. The session keeps running.
    Awaiter,
    /// Out of [`LocalSession::turn`].
    Session,
}

pub(super) enum QueueState {
    Queued,
    Idle,
}

/// The thread-safe side of a task, held by its wakers, its [`SessionTask`] and
/// its queued messages. The future itself stays with the session.
pub(super) struct TaskHeader {
    pub(super) id: TaskId,
    inbox: Arc<Inbox>,
    pub(super) metadata: RunnableMeta,
    dispatch: LocalDispatch,
    /// Whether a message that polls the task is queued.
    pub(super) queued: AtomicBool,
    pub(super) cancelled: AtomicBool,
    /// Whether the future is gone, so that wakes have no effect.
    finished: AtomicBool,
}

impl TaskHeader {
    #[track_caller]
    pub(super) fn new(inbox: &Arc<Inbox>, state: QueueState, dispatch: LocalDispatch) -> Arc<Self> {
        Arc::new(Self {
            id: inbox.next_task_id(),
            inbox: inbox.clone(),
            metadata: RunnableMeta::new_with_callers_location(),
            dispatch,
            queued: AtomicBool::new(match state {
                QueueState::Queued => true,
                QueueState::Idle => false,
            }),
            cancelled: AtomicBool::new(false),
            finished: AtomicBool::new(false),
        })
    }

    pub(super) fn schedule(self: Arc<Self>) {
        if !self.finished.load(SeqCst) && !self.queued.swap(true, SeqCst) {
            let inbox = self.inbox.clone();
            let dispatch = self.dispatch;
            inbox.push(Message::Poll(self), dispatch);
        }
    }

    fn cancel(self: Arc<Self>) {
        self.cancelled.store(true, SeqCst);
        self.schedule();
    }
}

impl Wake for TaskHeader {
    fn wake(self: Arc<Self>) {
        self.schedule();
    }
}

impl Drop for TaskHeader {
    fn drop(&mut self) {
        if !*self.finished.get_mut() {
            let abandoned = Message::Abandoned {
                id: self.id,
                metadata: self.metadata.clone(),
            };
            self.inbox.push(abandoned, self.dispatch);
        }
    }
}

/// Resolves a [`SessionTask`]. Dropping it resolves the task as cancelled.
pub(super) struct Completer<T> {
    sender: Option<oneshot::Sender<thread::Result<T>>>,
    // Weak, so that a future doesn't keep itself from being abandoned.
    header: Weak<TaskHeader>,
}

impl<T> Completer<T> {
    pub(super) fn new(header: &Arc<TaskHeader>) -> (Self, SessionTask<T>) {
        let (sender, output) = oneshot::channel();
        let completer = Self {
            sender: Some(sender),
            header: Arc::downgrade(header),
        };
        let task = SessionTask {
            output,
            header: DropGuard::new(header.clone(), TaskHeader::cancel),
        };
        (completer, task)
    }

    fn finish(mut self, output: thread::Result<T>) {
        let accepts_output = self
            .header
            .upgrade()
            .is_some_and(|header| header.inbox.accepts_output());
        if accepts_output && let Some(sender) = self.sender.take() {
            // The awaiter may be gone.
            sender.send(output).ok();
        }
    }
}

impl<T> Drop for Completer<T> {
    fn drop(&mut self) {
        drop(self.sender.take());
        if let Some(header) = self.header.upgrade() {
            header.finished.store(true, SeqCst);
        }
    }
}

/// Boxes a future so that it resolves its task. Takes a pair because the
/// future must be dropped before the completer reports that it is gone.
pub(super) fn complete<F: Future + 'static>(
    work: (F, Completer<F::Output>),
    panic_target: PanicTarget,
) -> LocalFuture {
    Box::pin(async move {
        let (future, completer) = work;
        let output = match panic_target {
            PanicTarget::Awaiter => AssertUnwindSafe(future).catch_unwind().await,
            PanicTarget::Session => Ok(future.await),
        };
        completer.finish(output);
    })
}

/// Awaits a task that runs on a session. Dropping it cancels the task.
pub(crate) struct SessionTask<T> {
    output: oneshot::Receiver<thread::Result<T>>,
    header: DropGuard<Arc<TaskHeader>, fn(Arc<TaskHeader>)>,
}

impl<T> SessionTask<T> {
    pub(crate) fn is_finished(&self) -> bool {
        self.header.finished.load(SeqCst)
    }

    pub(crate) fn detach(self) {
        drop(DropGuard::dismiss(self.header));
    }

    /// Resolves to `None` if the task was cancelled. Resumes the task's panic, if any.
    pub(crate) fn poll_output(&mut self, cx: &mut Context<'_>) -> Poll<Option<T>> {
        Pin::new(&mut self.output)
            .poll(cx)
            .map(|output| match output {
                Ok(Ok(output)) => Some(output),
                Ok(Err(payload)) => panic::resume_unwind(payload),
                Err(oneshot::Canceled) => None,
            })
    }
}
