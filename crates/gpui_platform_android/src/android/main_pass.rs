//! One pass of the main-thread queue, bounded so the Android looper keeps
//! running its own work (frames, input, lifecycle) between passes.

/// Runs at most `budget` items from `next`. Items queued while the pass runs,
/// including ones a running item queues for itself, wait for a later pass.
/// Returns how many items ran.
pub(crate) fn run_pass<T>(
    budget: usize,
    mut next: impl FnMut() -> Option<T>,
    mut run: impl FnMut(T),
) -> usize {
    let mut ran = 0;
    while ran < budget {
        let Some(item) = next() else { break };
        run(item);
        ran += 1;
    }
    ran
}

/// Whether a pass must wake the looper again itself: tasks remain but no wake byte
/// is waiting for them, because a full pipe dropped one. Tasks queued during the pass
/// wrote their own bytes; adding another would grow the next pass's budget by one
/// each time, until a task that requeues itself starves the looper after all.
pub(crate) fn needs_wake(tasks_remain: bool, bytes_waiting: usize) -> bool {
    tasks_remain && bytes_waiting == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, collections::VecDeque};

    /// Drives the looper callback's logic: each queued task writes one wake byte,
    /// a pass's budget is the bytes waiting, and `needs_wake` may add one more.
    /// Returns each pass's budget.
    fn simulate_requeuing_task(passes: usize) -> Vec<usize> {
        let queue = RefCell::new(VecDeque::from([()]));
        let bytes = RefCell::new(1usize);
        (0..passes)
            .map(|_| {
                let budget = bytes.replace(0);
                run_pass(
                    budget,
                    || queue.borrow_mut().pop_front(),
                    |task| {
                        queue.borrow_mut().push_back(task);
                        *bytes.borrow_mut() += 1;
                    },
                );
                if needs_wake(!queue.borrow().is_empty(), *bytes.borrow()) {
                    *bytes.borrow_mut() += 1;
                }
                budget
            })
            .collect()
    }

    #[test]
    fn a_requeuing_task_runs_once_per_pass_for_ever() {
        assert_eq!(simulate_requeuing_task(100), vec![1; 100]);
    }

    #[test]
    fn a_pass_wakes_the_looper_only_when_a_wake_byte_was_lost() {
        assert!(
            needs_wake(true, 0),
            "tasks remain and nothing will wake the looper"
        );
        assert!(
            !needs_wake(true, 1),
            "a byte from a task queued during the pass is waiting"
        );
        assert!(!needs_wake(false, 0), "nothing left to run");
    }

    #[test]
    fn a_task_that_requeues_itself_does_not_hold_the_pass_forever() {
        // A yield loop: every run queues the task again. Without a budget the
        // pass would never return and the looper would starve.
        let queue = RefCell::new(VecDeque::from([0u32]));
        let ran = run_pass(
            1,
            || queue.borrow_mut().pop_front(),
            |n| queue.borrow_mut().push_back(n + 1),
        );
        assert_eq!(ran, 1);
        assert_eq!(
            *queue.borrow(),
            [1],
            "the requeued task waits for the next pass"
        );
    }

    #[test]
    fn work_queued_during_a_pass_waits_for_the_next_pass() {
        let queue = RefCell::new(VecDeque::from(["a", "b"]));
        let mut order = Vec::new();
        let ran = run_pass(
            2,
            || queue.borrow_mut().pop_front(),
            |item| {
                order.push(item);
                queue.borrow_mut().push_back("late");
            },
        );
        assert_eq!(ran, 2);
        assert_eq!(order, ["a", "b"]);
        assert_eq!(queue.borrow().len(), 2);
    }

    #[test]
    fn a_pass_stops_early_when_the_queue_runs_dry() {
        let mut queue = VecDeque::from([1, 2]);
        let mut seen = Vec::new();
        let ran = run_pass(10, || queue.pop_front(), |item| seen.push(item));
        assert_eq!(ran, 2);
        assert_eq!(seen, [1, 2]);
    }

    #[test]
    fn a_zero_budget_runs_nothing() {
        let mut queue = VecDeque::from([1]);
        assert_eq!(run_pass(0, || queue.pop_front(), |_| unreachable!()), 0);
        assert_eq!(queue.len(), 1);
    }
}
