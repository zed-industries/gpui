use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::Result;
use parking_lot::{Condvar, Mutex, WaitTimeoutResult};

// Keep checking for device loss and missed native notifications while idle.
const IDLE_CHECK_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Default)]
struct WorkerState {
    generation: u64,
    /// Generation of the most recent wake that asked for an immediate rescan.
    last_rescan: u64,
}

#[derive(Default)]
pub(crate) struct VsyncWorker {
    stopped: AtomicBool,
    state: Mutex<WorkerState>,
    changed: Condvar,
}

impl VsyncWorker {
    fn notify(&self, rescan: bool) {
        let mut state = self.state.lock();
        state.generation = state.generation.wrapping_add(1);
        if rescan {
            state.last_rescan = state.generation;
        }
        self.changed.notify_one();
    }

    /// Wake the worker to rescan immediately, without waiting for the next vsync.
    pub(crate) fn wake(&self) {
        self.notify(true);
    }

    /// Wake the worker for a requested frame. It waits for the next vsync
    /// before scanning so frame requests arriving close together share a frame.
    pub(crate) fn wake_for_frame(&self) {
        self.notify(false);
    }

    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.wake();
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    fn check_device(&self, check: impl FnOnce() -> Result<()>) -> Option<u64> {
        // Recovery can synchronously call the UI thread. Take the snapshot
        // first and hold no lock across recovery or the following window scan.
        let generation = self.state.lock().generation;
        if self.is_stopped() {
            return None;
        }
        let result = check();
        if self.is_stopped() {
            return None;
        }
        if let Err(err) = result {
            panic!("Device lost: {err}");
        }
        Some(generation)
    }

    fn wait_while_idle(&self, seen: u64, timeout: Duration) -> WaitTimeoutResult {
        self.changed.wait_while_for(
            &mut self.state.lock(),
            |state| state.generation == seen && !self.is_stopped(),
            timeout,
        )
    }

    fn rescan_since(&self, seen: u64) -> bool {
        let state = self.state.lock();
        // Compare with wrapping order so a counter wrap doesn't lose a wake.
        let elapsed = state.last_rescan.wrapping_sub(seen);
        elapsed != 0 && elapsed < (1 << 63)
    }

    #[cfg(test)]
    pub(crate) fn woken_by(&self, action: impl FnOnce()) -> bool {
        let seen = self.check_device(|| Ok(())).unwrap();
        action();
        !self.wait_while_idle(seen, Duration::ZERO).timed_out() && !self.is_stopped()
    }

    pub(crate) fn run(
        &self,
        mut wait_for_vsync: impl FnMut() -> gpui::FrameRequestSource,
        mut check_device: impl FnMut() -> Result<()>,
        mut request_frames: impl FnMut(
            Option<gpui_scheduler::Instant>,
            gpui::FrameRequestSource,
        ) -> Option<bool>,
    ) {
        let mut active = false;
        // Show, restore, display, power and idle-poll wakes rescan before the
        // next vsync. Frame request wakes pace themselves to the next vsync.
        let mut rescan_before_vsync = true;
        while !self.is_stopped() {
            let source = if active || !rescan_before_vsync {
                wait_for_vsync()
            } else {
                gpui::FrameRequestSource::LocalSchedule
            };
            rescan_before_vsync = false;
            let at = gpui::PlatformFrameSignal::capture(gpui_scheduler::Instant::now);
            let Some(generation) = self.check_device(&mut check_device) else {
                break;
            };
            let Some(needs_vsync) = request_frames(at, source) else {
                break;
            };
            active = needs_vsync;
            if !active {
                let wait = self.wait_while_idle(generation, IDLE_CHECK_INTERVAL);
                rescan_before_vsync = wait.timed_out() || self.rescan_since(generation);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restore_racing_with_idle_rescans_before_vsync() {
        use gpui::FrameRequestSource::{LocalSchedule, NativeCallback};

        let worker = VsyncWorker::default();
        let mut scans = [
            (LocalSchedule, Some(true)),
            (NativeCallback, Some(false)),
            (LocalSchedule, Some(true)),
            (NativeCallback, None),
        ]
        .into_iter();
        worker.run(
            || NativeCallback,
            || Ok(()),
            |_, source| {
                let (expected, needs_vsync) = scans.next().unwrap();
                assert_eq!(source, expected);
                if needs_vsync == Some(false) {
                    // A restore arrived after the scan found the last window minimized.
                    worker.wake();
                }
                needs_vsync
            },
        );
        assert!(scans.next().is_none());
    }

    #[test]
    fn a_frame_wake_during_the_scan_waits_for_vsync() {
        use gpui::FrameRequestSource::{LocalSchedule, NativeCallback};

        let worker = VsyncWorker::default();
        let mut scans = [
            (LocalSchedule, Some(true)),
            (NativeCallback, Some(false)),
            (NativeCallback, None),
        ]
        .into_iter();
        worker.run(
            || NativeCallback,
            || Ok(()),
            |_, source| {
                let (expected, needs_vsync) = scans.next().unwrap();
                assert_eq!(source, expected);
                if needs_vsync == Some(false) {
                    // A frame request arrived after the scan found the window idle.
                    worker.wake_for_frame();
                }
                needs_vsync
            },
        );
        assert!(scans.next().is_none());
    }

    #[test]
    fn a_frame_wake_after_an_idle_scan_waits_for_vsync() {
        use gpui::FrameRequestSource::{LocalSchedule, NativeCallback};

        let worker = VsyncWorker::default();
        let mut scans = [
            (LocalSchedule, Some(false)),
            (NativeCallback, Some(true)),
            (NativeCallback, None),
        ]
        .into_iter();
        let mut woke = false;
        worker.run(
            || NativeCallback,
            || Ok(()),
            |_, source| {
                let (expected, needs_vsync) = scans.next().unwrap();
                assert_eq!(source, expected);
                if needs_vsync == Some(false) && !woke {
                    woke = true;
                    worker.wake_for_frame();
                }
                needs_vsync
            },
        );
        assert!(scans.next().is_none());
    }

    #[test]
    fn a_rescan_wake_after_an_idle_scan_runs_before_vsync() {
        use gpui::FrameRequestSource::{LocalSchedule, NativeCallback};

        let worker = VsyncWorker::default();
        let mut scans = [
            (LocalSchedule, Some(false)),
            (LocalSchedule, Some(true)),
            (NativeCallback, None),
        ]
        .into_iter();
        let mut woke = false;
        worker.run(
            || NativeCallback,
            || Ok(()),
            |_, source| {
                let (expected, needs_vsync) = scans.next().unwrap();
                assert_eq!(source, expected);
                if needs_vsync == Some(false) && !woke {
                    woke = true;
                    // A restored window needs a scan without waiting for vsync.
                    worker.wake();
                }
                needs_vsync
            },
        );
        assert!(scans.next().is_none());
    }

    #[test]
    fn a_wake_during_device_check_prevents_parking() {
        let worker = VsyncWorker::default();
        let seen = worker
            .check_device(|| {
                worker.wake();
                Ok(())
            })
            .unwrap();
        // A zero deadline distinguishes a stale snapshot from a timed-out wait.
        assert!(!worker.wait_while_idle(seen, Duration::ZERO).timed_out());
    }

    #[test]
    fn a_wake_during_the_scan_only_invalidates_the_current_wait() {
        let worker = VsyncWorker::default();
        let seen = worker.check_device(|| Ok(())).unwrap();
        worker.wake();
        worker.wake();
        assert!(!worker.wait_while_idle(seen, Duration::ZERO).timed_out());
        let next = worker.check_device(|| Ok(())).unwrap();
        assert!(worker.wait_while_idle(next, Duration::ZERO).timed_out());
    }

    #[test]
    fn stopping_during_vsync_or_recovery_skips_the_next_scan() {
        let worker = VsyncWorker::default();
        let mut scans = 0;
        worker.run(
            || {
                worker.stop();
                gpui::FrameRequestSource::NativeCallback
            },
            || Ok(()),
            |_, _| {
                scans += 1;
                Some(true)
            },
        );
        assert_eq!(scans, 1);

        let replacement = VsyncWorker::default();
        replacement.run(
            || unreachable!(),
            || {
                replacement.stop();
                anyhow::bail!("the old device was removed")
            },
            |_, _| unreachable!(),
        );
        assert!(replacement.is_stopped());
    }
}
