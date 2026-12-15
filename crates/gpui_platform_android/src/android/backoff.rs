//! Spacing out GPU recovery attempts. Each failed attempt can block the main thread
//! (wgpu waits before rebuilding a lost context), so retrying every frame would
//! starve input and lifecycle callbacks until Android reports the app not responding.

use std::time::{Duration, Instant};

const FIRST_DELAY: Duration = Duration::from_millis(500);
const MAX_DELAY: Duration = Duration::from_secs(8);

#[derive(Debug)]
pub(crate) struct Backoff {
    next_attempt: Option<Instant>,
    delay: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self {
            next_attempt: None,
            delay: FIRST_DELAY,
        }
    }
}

impl Backoff {
    /// Whether to try again now.
    pub(crate) fn ready(&self, now: Instant) -> bool {
        self.next_attempt.is_none_or(|next| now >= next)
    }

    /// An attempt failed: wait before the next one, twice as long each time.
    pub(crate) fn failed(&mut self, now: Instant) {
        self.next_attempt = Some(now + self.delay);
        self.delay = (self.delay * 2).min(MAX_DELAY);
    }

    /// An attempt succeeded: a later failure starts over with a short delay.
    pub(crate) fn succeeded(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_attempt_is_immediate() {
        assert!(Backoff::default().ready(Instant::now()));
    }

    #[test]
    fn failures_are_not_retried_every_frame() {
        let start = Instant::now();
        let frame = Duration::from_millis(16);
        let mut backoff = Backoff::default();
        let mut attempts = 0;
        // Ten seconds of frames with recovery failing every time.
        for i in 0..625 {
            let now = start + frame * i;
            if backoff.ready(now) {
                attempts += 1;
                backoff.failed(now);
            }
        }
        // 0, 0.5, 1.5, 3.5, 7.5 s: five attempts, not 625.
        assert_eq!(attempts, 5);
    }

    #[test]
    fn the_delay_doubles_up_to_a_cap() {
        let mut now = Instant::now();
        let mut backoff = Backoff::default();
        let mut delays = Vec::new();
        for _ in 0..7 {
            backoff.failed(now);
            let next = backoff.next_attempt.unwrap();
            delays.push(next - now);
            now = next;
        }
        let ms: Vec<u128> = delays.iter().map(Duration::as_millis).collect();
        assert_eq!(ms, [500, 1000, 2000, 4000, 8000, 8000, 8000]);
    }

    #[test]
    fn success_resets_the_delay() {
        let now = Instant::now();
        let mut backoff = Backoff::default();
        backoff.failed(now);
        backoff.failed(now);
        backoff.succeeded();
        assert!(backoff.ready(now));
        backoff.failed(now);
        assert!(!backoff.ready(now + Duration::from_millis(499)));
        assert!(backoff.ready(now + Duration::from_millis(500)));
    }
}
