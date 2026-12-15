//! Deadline-ordered queue for `dispatch_after`.

use std::{
    cmp::Ordering,
    collections::BinaryHeap,
    time::{Duration, Instant},
};

/// About a century: far enough that a timer this long never fires, near enough
/// that adding it to any real `Instant` cannot overflow.
const NEVER: Duration = Duration::from_secs(100 * 365 * 24 * 60 * 60);

/// The deadline `duration` after `now`. A duration too long to represent, such as
/// `Duration::MAX`, gives a deadline that never arrives instead of panicking.
pub(crate) fn deadline_after(now: Instant, duration: Duration) -> Instant {
    now.checked_add(duration.min(NEVER))
        .unwrap_or_else(|| now + Duration::from_secs(24 * 60 * 60))
}

#[derive(Debug)]
pub(crate) struct TimerQueue<T> {
    heap: BinaryHeap<Entry<T>>,
    sequence: u64,
}

impl<T> Default for TimerQueue<T> {
    fn default() -> Self {
        Self {
            heap: BinaryHeap::new(),
            sequence: 0,
        }
    }
}

#[derive(Debug)]
struct Entry<T> {
    deadline: Instant,
    sequence: u64,
    item: T,
}

impl<T> PartialEq for Entry<T> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl<T> Eq for Entry<T> {}
impl<T> PartialOrd for Entry<T> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl<T> Ord for Entry<T> {
    /// Reversed, so the max-heap yields the earliest deadline first and, among
    /// equal deadlines, the earliest scheduled.
    fn cmp(&self, other: &Self) -> Ordering {
        (other.deadline, other.sequence).cmp(&(self.deadline, self.sequence))
    }
}

impl<T> TimerQueue<T> {
    pub(crate) fn push(&mut self, deadline: Instant, item: T) {
        self.sequence += 1;
        self.heap.push(Entry {
            deadline,
            sequence: self.sequence,
            item,
        });
    }

    /// The earliest deadline still queued.
    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        self.heap.peek().map(|entry| entry.deadline)
    }

    /// Removes and returns the next item whose deadline is at or before `now`.
    pub(crate) fn pop_due(&mut self, now: Instant) -> Option<T> {
        if self.next_deadline()? > now {
            return None;
        }
        self.heap.pop().map(|entry| entry.item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unrepresentable_duration_never_fires_instead_of_panicking() {
        let now = Instant::now();
        let deadline = deadline_after(now, Duration::MAX);
        assert!(deadline > now + Duration::from_secs(365 * 24 * 60 * 60));

        let mut queue = TimerQueue::default();
        queue.push(deadline, "never");
        assert!(queue.pop_due(now + Duration::from_secs(3600)).is_none());
    }

    #[test]
    fn an_ordinary_duration_is_exact() {
        let now = Instant::now();
        let duration = Duration::from_millis(1500);
        assert_eq!(deadline_after(now, duration), now + duration);
    }
    use std::time::Duration;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn items_come_out_in_deadline_order_not_insertion_order() {
        let start = Instant::now();
        let mut queue = TimerQueue::default();
        queue.push(start + ms(30), "c");
        queue.push(start + ms(10), "a");
        queue.push(start + ms(20), "b");
        let later = start + ms(100);
        let order: Vec<_> = std::iter::from_fn(|| queue.pop_due(later)).collect();
        assert_eq!(order, ["a", "b", "c"]);
    }

    #[test]
    fn equal_deadlines_keep_scheduling_order() {
        let deadline = Instant::now();
        let mut queue = TimerQueue::default();
        for item in 0..50 {
            queue.push(deadline, item);
        }
        let order: Vec<_> = std::iter::from_fn(|| queue.pop_due(deadline)).collect();
        assert_eq!(order, (0..50).collect::<Vec<_>>());
    }

    #[test]
    fn nothing_fires_before_its_deadline() {
        let start = Instant::now();
        let mut queue = TimerQueue::default();
        queue.push(start + ms(10), "late");
        assert_eq!(queue.pop_due(start), None);
        assert_eq!(queue.pop_due(start + ms(9)), None);
        assert_eq!(queue.next_deadline(), Some(start + ms(10)));
        assert_eq!(queue.pop_due(start + ms(10)), Some("late"));
    }

    #[test]
    fn only_due_items_fire_and_the_rest_stay_queued() {
        let start = Instant::now();
        let mut queue = TimerQueue::default();
        queue.push(start + ms(5), 1);
        queue.push(start + ms(50), 2);
        assert_eq!(queue.pop_due(start + ms(10)), Some(1));
        assert_eq!(queue.pop_due(start + ms(10)), None);
        assert_eq!(queue.next_deadline(), Some(start + ms(50)));
    }

    #[test]
    fn an_earlier_timer_added_later_moves_to_the_front() {
        let start = Instant::now();
        let mut queue = TimerQueue::default();
        queue.push(start + ms(1000), "slow");
        queue.push(start + ms(1), "fast");
        assert_eq!(queue.next_deadline(), Some(start + ms(1)));
        assert_eq!(queue.pop_due(start + ms(1)), Some("fast"));
    }

    #[test]
    fn an_empty_queue_has_nothing_due() {
        let mut queue = TimerQueue::<()>::default();
        assert_eq!(queue.next_deadline(), None);
        assert_eq!(queue.pop_due(Instant::now()), None);
    }
}
