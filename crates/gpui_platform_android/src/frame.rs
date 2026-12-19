use gpui::RequestFrameOptions;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct FrameState {
    pending: bool,
    present: bool,
    force_render: bool,
    failures: u8,
    next: Option<Instant>,
}

impl FrameState {
    pub(crate) fn schedule(&mut self) {
        self.pending = true;
    }

    pub(crate) fn redraw(&mut self) {
        self.pending = true;
        self.present = true;
        self.next = None;
        self.failures = 0;
    }

    pub(crate) fn presented(&mut self, success: bool, atlas_cleared: bool) {
        self.force_render |= atlas_cleared;
        if success {
            self.failures = 0;
        } else {
            self.failures = self.failures.saturating_add(1);
        }
        // Reconfigured surfaces need another present even for static scenes.
        // Don't keep an occluded or permanently failed driver awake forever.
        if (1..=3).contains(&self.failures) || atlas_cleared {
            self.pending = true;
            self.present = true;
        }
    }

    pub(crate) fn timeout(&self, now: Instant, drawable: bool) -> Option<Duration> {
        if !drawable || !self.pending {
            return None;
        }
        let delay = self.next.unwrap_or(now).saturating_duration_since(now);
        // ALooper truncates its timeout to milliseconds. Round up to avoid spinning.
        Some(Duration::from_millis(
            delay.as_nanos().div_ceil(1_000_000) as u64
        ))
    }

    pub(crate) fn take(&mut self, now: Instant, drawable: bool) -> Option<RequestFrameOptions> {
        if self.timeout(now, drawable) != Some(Duration::ZERO) {
            return None;
        }
        self.pending = false;
        self.next = Some(now + Duration::from_secs_f64(1.0 / 60.0));
        Some(RequestFrameOptions {
            require_presentation: std::mem::take(&mut self.present),
            force_render: std::mem::take(&mut self.force_render),
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_and_paused_windows_wait_for_demand() {
        let mut frames = FrameState::default();
        let now = Instant::now();
        assert!(frames.take(now, true).is_none());
        frames.schedule();
        assert_eq!(frames.timeout(now, false), None);
        assert!(frames.take(now, false).is_none());
        assert_eq!(frames.timeout(now, true), Some(Duration::ZERO));
        assert!(!frames.take(now, true).unwrap().require_presentation);
        assert_eq!(frames.timeout(now, true), None);
    }

    #[test]
    fn failed_presentation_retries_without_spinning_or_reusing_a_cleared_atlas() {
        let mut frames = FrameState::default();
        let mut now = Instant::now();
        frames.redraw();
        frames.take(now, true).unwrap();
        for cleared in [false, true] {
            frames.presented(false, cleared);
            let delay = frames.timeout(now, true).unwrap();
            assert!(!delay.is_zero());
            now += delay;
            let options = frames.take(now, true).unwrap();
            assert!(options.require_presentation);
            assert_eq!(options.force_render, cleared);
        }
        frames.presented(true, false);
        assert_eq!(frames.timeout(now, true), None);
    }

    #[test]
    fn persistent_failure_stops_until_another_native_redraw() {
        let mut frames = FrameState::default();
        let mut now = Instant::now();
        frames.redraw();
        for _ in 0..4 {
            assert!(frames.take(now, true).unwrap().require_presentation);
            frames.presented(false, false);
            now += Duration::from_secs(1);
        }
        assert_eq!(frames.timeout(now, true), None);
        frames.redraw();
        assert!(frames.take(now, true).unwrap().require_presentation);
    }

    #[test]
    fn surface_recreation_presents_even_without_scene_changes() {
        let mut frames = FrameState::default();
        let now = Instant::now();
        frames.redraw();
        frames.schedule();
        assert!(frames.take(now, true).unwrap().require_presentation);
        frames.schedule();
        let delay = frames.timeout(now, true).unwrap();
        assert!(!delay.is_zero());
        assert!(frames.take(now, true).is_none());
        assert!(frames.take(now + delay, true).is_some());
        frames.redraw();
        assert!(frames.take(now + delay, true).unwrap().require_presentation);
        assert!(frames.take(now + delay, true).is_none());
    }
}
