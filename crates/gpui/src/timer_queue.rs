//! Timers for dispatchers whose platform has none that run on a background thread.

use crate::RunnableVariant;
use gpui_scheduler::TimerGuard;
use parking_lot::{Condvar, Mutex};
use std::{
    collections::BTreeMap,
    mem,
    sync::{Arc, Weak},
    thread,
    time::{Duration, Instant},
};

/// Runs each runnable on a thread of its own once its delay has passed, unless
/// the [`TimerGuard`] for it is dropped before that.
///
/// Dropping the queue ends the thread and drops the runnables still waiting.
pub struct TimerQueue {
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<State>,
    /// Notified when the thread has to look at the state before the earliest
    /// timer it knows of is due.
    changed: Condvar,
}

#[derive(Default)]
struct State {
    timers: BTreeMap<TimerKey, RunnableVariant>,
    next_order: u64,
    closed: bool,
}

/// Orders timers by when they are due, and those due at once by when they were added.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct TimerKey {
    due: Instant,
    order: u64,
}

impl TimerQueue {
    /// Starts a thread called `thread_name`.
    ///
    /// `take` receives each runnable that is due and returns the closure that
    /// runs it. [`Self::has_due_timer`] reports the timer until `take` returns,
    /// so `take` can hand it over to other bookkeeping without a gap. It is
    /// called with the queue locked and must not use the queue.
    pub fn new<F: FnOnce()>(
        thread_name: &str,
        mut take: impl FnMut(RunnableVariant) -> F + Send + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
        });
        thread::Builder::new()
            .name(thread_name.to_owned())
            .spawn({
                let shared = shared.clone();
                move || {
                    while let Some(run) = shared.wait_for_due(&mut take) {
                        run();
                    }
                }
            })
            .expect("failed to spawn the timer thread");
        Self { shared }
    }

    /// Runs `runnable` after `delay`. Dropping the guard before that drops it instead.
    pub fn schedule(&self, delay: Duration, runnable: RunnableVariant) -> TimerGuard {
        let due = Instant::now() + delay;
        let mut state = self.shared.state.lock();
        let key = TimerKey {
            due,
            order: state.next_order,
        };
        state.next_order += 1;
        let is_earliest = state
            .timers
            .first_key_value()
            .is_none_or(|(&earliest, _)| key < earliest);
        state.timers.insert(key, runnable);
        drop(state);
        if is_earliest {
            self.shared.changed.notify_one();
        }
        TimerGuard::new(QueuedTimer {
            queue: Arc::downgrade(&self.shared),
            key,
        })
    }

    /// Whether a timer is due that `take` hasn't returned for yet.
    pub fn has_due_timer(&self) -> bool {
        let state = self.shared.state.lock();
        state
            .timers
            .first_key_value()
            .is_some_and(|(key, _)| key.due <= Instant::now())
    }

    /// Returns the number of timers waiting to run.
    pub fn len(&self) -> usize {
        self.shared.state.lock().timers.len()
    }

    /// Whether no timers are waiting.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Drops every runnable that is waiting, and returns how many there were.
    pub fn clear(&self) -> usize {
        // Dropped outside of the lock, as that can wake tasks.
        let timers = mem::take(&mut self.shared.state.lock().timers);
        timers.len()
    }
}

impl Drop for TimerQueue {
    fn drop(&mut self) {
        let timers = {
            let mut state = self.shared.state.lock();
            state.closed = true;
            mem::take(&mut state.timers)
        };
        self.shared.changed.notify_one();
        drop(timers);
    }
}

impl Shared {
    /// Waits until a timer is due and takes it, or returns `None` once the queue is closed.
    fn wait_for_due<F>(&self, take: &mut impl FnMut(RunnableVariant) -> F) -> Option<F> {
        let mut state = self.state.lock();
        loop {
            if state.closed {
                return None;
            }
            let Some(earliest) = state.timers.first_entry() else {
                self.changed.wait(&mut state);
                continue;
            };
            let due = earliest.key().due;
            if due <= Instant::now() {
                return Some(take(earliest.remove()));
            }
            self.changed.wait_until(&mut state, due);
        }
    }
}

struct QueuedTimer {
    queue: Weak<Shared>,
    key: TimerKey,
}

impl Drop for QueuedTimer {
    fn drop(&mut self) {
        // The thread isn't notified. If this was the earliest timer, it wakes
        // once when that would have been due and goes back to waiting.
        if let Some(queue) = self.queue.upgrade() {
            let runnable = queue.state.lock().timers.remove(&self.key);
            drop(runnable);
        }
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use futures::FutureExt as _;
    use gpui_scheduler::Timer;
    use std::sync::mpsc;

    const NEVER: Duration = Duration::from_secs(60 * 60);

    fn queue() -> TimerQueue {
        TimerQueue::new("test timers", |runnable| {
            move || {
                runnable.run();
            }
        })
    }

    #[test]
    fn dropping_the_guard_drops_only_its_runnable() {
        let queue = queue();
        let (cancelled, runnable) = Timer::runnable();
        let guard = queue.schedule(NEVER, runnable);
        let (mut waiting, runnable) = Timer::runnable();
        let _waiting_guard = queue.schedule(NEVER, runnable);
        assert_eq!(queue.len(), 2);

        drop(guard);
        assert_eq!(queue.len(), 1);
        // A timer completes when its runnable is dropped.
        assert_eq!(cancelled.now_or_never(), Some(()));
        assert!((&mut waiting).now_or_never().is_none());
    }

    #[test]
    fn a_timer_due_before_the_earliest_wakes_the_thread() {
        let queue = queue();
        let (_never, runnable) = Timer::runnable();
        let _never_guard = queue.schedule(NEVER, runnable);
        let (soon, runnable) = Timer::runnable();
        let _soon_guard = queue.schedule(Duration::from_millis(1), runnable);
        futures::executor::block_on(soon);
        assert_eq!(queue.len(), 1);
    }

    #[test]
    fn timers_run_in_the_order_they_are_due() {
        let (ran, order) = mpsc::channel();
        let queue = TimerQueue::new("test timers", move |runnable| {
            let ran = ran.clone();
            move || ran.send(runnable.metadata().location().line()).unwrap()
        });
        let (_late, late) = Timer::runnable();
        let (_early, early) = Timer::runnable();
        let expected = [&early, &late].map(|runnable| runnable.metadata().location().line());
        let _late_guard = queue.schedule(Duration::from_millis(40), late);
        let _early_guard = queue.schedule(Duration::from_millis(1), early);
        assert_eq!([order.recv().unwrap(), order.recv().unwrap()], expected);
    }

    #[test]
    fn dropping_the_queue_ends_its_thread_and_drops_waiting_runnables() {
        let (_alive, ended) = mpsc::channel::<()>();
        let queue = TimerQueue::new("test timers", move |_: RunnableVariant| {
            let _ = &_alive;
            || {}
        });
        let (timer, runnable) = Timer::runnable();
        let guard = queue.schedule(NEVER, runnable);
        drop(queue);
        assert_eq!(timer.now_or_never(), Some(()));
        assert_eq!(ended.recv(), Err(mpsc::RecvError));
        drop(guard);
    }
}
