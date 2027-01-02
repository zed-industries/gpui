//! Client-side touchpad scroll momentum for Wayland.
//!
//! Wayland compositors report finger motion and `wl_pointer.axis_stop` when
//! fingers lift, leaving post-release inertia to the client. Release velocity
//! is estimated via ordinary least-squares regression over recent samples,
//! decelerated along a velocity-matched cubic Bézier curve, and boosted across
//! rapid same-direction flicks.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use calloop::{LoopHandle, RegistrationToken};
use gpui::{Modifiers, Pixels, Point, point, px};

use super::window::WaylandWindowStatePtr;

pub(super) struct FlingTick {
    pub(super) window: WaylandWindowStatePtr,
    pub(super) delta: Point<Pixels>,
    pub(super) modifiers: Modifiers,
}

pub(super) struct ScrollMomentum {
    loop_handle: LoopHandle<'static, ()>,
    velocity: VelocityTracker,
    active: Option<ActiveFling>,
    boost: Option<FlingBoost>,
    fallback_timer: Option<RegistrationToken>,
}

impl ScrollMomentum {
    const MAX_FLING_VIEWPORTS: f64 = 3.0;

    pub(super) fn new(loop_handle: LoopHandle<'static, ()>) -> Self {
        Self {
            loop_handle,
            velocity: VelocityTracker::default(),
            active: None,
            boost: None,
            fallback_timer: None,
        }
    }

    pub(super) fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub(super) fn is_active_on(&self, window: &WaylandWindowStatePtr) -> bool {
        self.active
            .as_ref()
            .is_some_and(|fling| fling.window.ptr_eq(window))
    }

    pub(super) fn last_tick(&self) -> Option<Instant> {
        self.active.as_ref().map(|fling| fling.last_tick)
    }

    pub(super) fn set_fallback_timer(&mut self, token: Option<RegistrationToken>) {
        self.fallback_timer = token;
    }

    pub(super) fn clear_fallback_timer(&mut self) {
        self.fallback_timer = None;
    }

    pub(super) fn record_scroll(&mut self, time_ms: u32, delta: Point<Pixels>) {
        self.catch(time_ms);
        self.velocity.push(time_ms, delta);
        self.boost = self
            .boost
            .take()
            .and_then(|mut boost| boost.continues_with(time_ms, delta).then_some(boost));
    }

    pub(super) fn catch(&mut self, time_ms: u32) {
        if let Some(fling) = self.active.take() {
            self.remove_timer();
            self.boost = fling.into_boost(time_ms);
        }
    }

    pub(super) fn cancel(&mut self) {
        self.active = None;
        self.boost = None;
        self.remove_timer();
    }

    pub(super) fn reset(&mut self) {
        self.cancel();
        self.velocity.clear();
    }

    pub(super) fn cancel_if_window(&mut self, window: &WaylandWindowStatePtr) {
        if self.is_active_on(window) {
            self.cancel();
        }
    }

    pub(super) fn cancel_if_pointer_moved(&mut self, position: Point<Pixels>) {
        if self
            .active
            .as_ref()
            .is_some_and(|fling| fling.exceeds_pointer_slop(position))
        {
            self.cancel();
        }
    }

    pub(super) fn start(
        &mut self,
        window: WaylandWindowStatePtr,
        time_ms: u32,
        position: Point<Pixels>,
        modifiers: Modifiers,
    ) -> bool {
        let velocity = self.velocity.take_velocity(time_ms);
        let boost = self.boost.take();
        self.cancel();

        let (velocity, boost_scale) = apply_boost(velocity, boost, time_ms, modifiers);
        let viewport = window.content_size();
        let max_distance = point(
            viewport.width.to_f64() * Self::MAX_FLING_VIEWPORTS * boost_scale,
            viewport.height.to_f64() * Self::MAX_FLING_VIEWPORTS * boost_scale,
        );
        let Some(curve) = FlingCurve::new(velocity, max_distance) else {
            return false;
        };

        let now = Instant::now();
        self.active = Some(ActiveFling {
            window,
            modifiers,
            start_position: position,
            start_velocity: velocity,
            started_at: now,
            last_tick: now,
            curve,
        });
        true
    }

    pub(super) fn advance(&mut self, now: Instant) -> Option<FlingTick> {
        let fling = self.active.as_mut()?;
        fling.last_tick = now;
        let (delta, progress) = fling
            .curve
            .advance(now.saturating_duration_since(fling.started_at));
        let tick = FlingTick {
            window: fling.window.clone(),
            delta,
            modifiers: fling.modifiers,
        };
        if progress == FlingProgress::Finished {
            // Leave the fallback timer to drop itself; advance() may run inside its callback.
            self.active = None;
        }
        Some(tick)
    }

    fn remove_timer(&mut self) {
        if let Some(timer) = self.fallback_timer.take() {
            self.loop_handle.remove(timer);
        }
    }
}

struct ActiveFling {
    window: WaylandWindowStatePtr,
    /// Captured at release so pressing Ctrl mid-fling does not zoom.
    modifiers: Modifiers,
    start_position: Point<Pixels>,
    start_velocity: Point<f64>,
    started_at: Instant,
    last_tick: Instant,
    curve: FlingCurve,
}

impl ActiveFling {
    const POINTER_CANCEL_SLOP_PX: f64 = 8.0;

    fn exceeds_pointer_slop(&self, position: Point<Pixels>) -> bool {
        (position - self.start_position).magnitude() > Self::POINTER_CANCEL_SLOP_PX
    }

    fn into_boost(self, time_ms: u32) -> Option<FlingBoost> {
        (magnitude(self.curve.last_velocity) >= FlingBoost::MIN_FLING_SPEED_PX_PER_SEC).then_some(
            FlingBoost {
                velocity: self.start_velocity,
                modifiers: self.modifiers,
                last_time_ms: time_ms,
                received_scroll: false,
            },
        )
    }
}

struct ScrollSample {
    interval_ms: u32,
    delta: Point<Pixels>,
}

#[derive(Default)]
struct VelocityTracker {
    /// Newest first.
    samples: VecDeque<ScrollSample>,
    last_time_ms: Option<u32>,
}

impl VelocityTracker {
    const MAX_SAMPLES: usize = 3;
    const SAMPLE_WINDOW_MS: u32 = 200;

    fn clear(&mut self) {
        self.samples.clear();
        self.last_time_ms = None;
    }

    fn push(&mut self, time_ms: u32, delta: Point<Pixels>) {
        // The first event only establishes the baseline timestamp.
        if let Some(prev_time_ms) = self.last_time_ms.replace(time_ms) {
            if self.samples.len() >= Self::MAX_SAMPLES {
                self.samples.pop_back();
            }
            self.samples.push_front(ScrollSample {
                interval_ms: time_ms.wrapping_sub(prev_time_ms),
                delta,
            });
        }
    }

    fn take_velocity(&mut self, release_time_ms: u32) -> Point<f64> {
        let mut age_ms = self
            .last_time_ms
            .map_or(0, |last| release_time_ms.wrapping_sub(last));

        // Walk backward from (t = 0, pos = 0) at the newest event; negating both
        // axes together preserves the ordinary least-squares slope.
        let mut count = 1.0_f64;
        let mut t = 0.0_f64;
        let mut pos = Point::<f64>::default();
        let mut sum_t = 0.0_f64;
        let mut sum_tt = 0.0_f64;
        let mut sum_pos = Point::<f64>::default();
        let mut sum_t_pos = Point::<f64>::default();

        for sample in &self.samples {
            age_ms = age_ms.saturating_add(sample.interval_ms);
            if age_ms > Self::SAMPLE_WINDOW_MS {
                break;
            }
            t += f64::from(sample.interval_ms) / 1000.0;
            pos += sample.delta.map(Pixels::to_f64);
            count += 1.0;
            sum_t += t;
            sum_tt += t * t;
            sum_pos += pos;
            sum_t_pos += pos * t;
        }
        self.clear();

        let denom = count * sum_tt - sum_t * sum_t;
        if denom <= f64::EPSILON {
            return Point::default();
        }
        (sum_t_pos * count - sum_pos * sum_t) / denom
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FlingProgress {
    Active,
    Finished,
}

struct FlingCurve {
    distance: Point<f64>,
    duration_secs: f64,
    control_1: Point<f64>,
    elapsed_secs: f64,
    emitted: Point<f64>,
    last_velocity: Point<f64>,
}

impl FlingCurve {
    const DISTANCE_DECELERATION_PX_PER_SEC2: f64 = 2645.664;
    const DURATION_DECELERATION_PX_PER_SEC2: f64 = 2300.0;
    const MAX_DURATION_SECS: f64 = 2.0;
    const CONTROL_1_X: f64 = 0.2;
    const CONTROL_2: Point<f64> = Point { x: 0.55, y: 1.0 };

    fn new(velocity: Point<f64>, max_distance: Point<f64>) -> Option<Self> {
        let axis_distance = |v: f64, limit: f64| {
            (v * v / (2.0 * Self::DISTANCE_DECELERATION_PX_PER_SEC2))
                .min(limit)
                .copysign(v)
        };
        let distance = point(
            axis_distance(velocity.x, max_distance.x),
            axis_distance(velocity.y, max_distance.y),
        );

        let (dominant_speed, dominant_distance) = if velocity.y.abs() >= velocity.x.abs() {
            (velocity.y.abs(), distance.y.abs())
        } else {
            (velocity.x.abs(), distance.x.abs())
        };
        if !dominant_speed.is_finite() || dominant_distance < 1.0 {
            return None;
        }

        let duration_secs =
            (dominant_speed / Self::DURATION_DECELERATION_PX_PER_SEC2).min(Self::MAX_DURATION_SECS);
        let initial_slope = dominant_speed * duration_secs / dominant_distance;
        let control_1 = if initial_slope * Self::CONTROL_1_X < 1.0 {
            point(Self::CONTROL_1_X, initial_slope * Self::CONTROL_1_X)
        } else {
            point(1.0 / initial_slope, 1.0)
        };

        Some(Self {
            distance,
            duration_secs,
            control_1,
            elapsed_secs: 0.0,
            emitted: Point::default(),
            last_velocity: velocity,
        })
    }

    fn progress(&self, normalized_time: f64) -> f64 {
        let cubic = |t: f64, p1: f64, p2: f64| {
            let inv = 1.0 - t;
            3.0 * inv * inv * t * p1 + 3.0 * inv * t * t * p2 + t * t * t
        };

        // x(t) is strictly increasing on [0, 1]; 32 bisection steps invert it.
        let (mut low, mut high) = (0.0, 1.0);
        for _ in 0..32 {
            let mid = 0.5 * (low + high);
            if cubic(mid, self.control_1.x, Self::CONTROL_2.x) < normalized_time {
                low = mid;
            } else {
                high = mid;
            }
        }
        cubic(low, self.control_1.y, Self::CONTROL_2.y)
    }

    fn advance(&mut self, elapsed: Duration) -> (Point<Pixels>, FlingProgress) {
        let elapsed_secs = elapsed.as_secs_f64();
        let state = if elapsed_secs < self.duration_secs {
            FlingProgress::Active
        } else {
            FlingProgress::Finished
        };
        let progress = match state {
            FlingProgress::Active => self.progress(elapsed_secs / self.duration_secs),
            FlingProgress::Finished => 1.0,
        };

        let total = self.distance * progress;
        let delta = total - self.emitted;
        let dt = elapsed_secs - self.elapsed_secs;
        if dt > 0.0 {
            self.last_velocity = delta / dt;
        }
        self.elapsed_secs = elapsed_secs;
        self.emitted = total;

        (delta.map(|v| px(v as f32)), state)
    }
}

struct FlingBoost {
    velocity: Point<f64>,
    modifiers: Modifiers,
    last_time_ms: u32,
    received_scroll: bool,
}

impl FlingBoost {
    const MIN_FLING_SPEED_PX_PER_SEC: f64 = 350.0;
    const MIN_SCROLL_SPEED_PX_PER_SEC: f64 = 150.0;
    const TIMEOUT_MS: u32 = 50;

    fn continues_with(&mut self, time_ms: u32, delta: Point<Pixels>) -> bool {
        let interval_ms = time_ms.wrapping_sub(self.last_time_ms);
        let delta = delta.map(Pixels::to_f64);
        if interval_ms > Self::TIMEOUT_MS || dot(self.velocity, delta) <= 0.0 {
            return false;
        }
        if self.received_scroll
            && interval_ms > 0
            && magnitude(delta) * 1000.0 / f64::from(interval_ms)
                < Self::MIN_SCROLL_SPEED_PX_PER_SEC
        {
            return false;
        }
        self.last_time_ms = time_ms;
        self.received_scroll = true;
        true
    }

    fn applies_to(&self, time_ms: u32, velocity: Point<f64>, modifiers: Modifiers) -> bool {
        self.received_scroll
            && time_ms.wrapping_sub(self.last_time_ms) <= Self::TIMEOUT_MS
            && self.modifiers == modifiers
            && dot(self.velocity, velocity) > 0.0
            && magnitude(velocity) >= Self::MIN_FLING_SPEED_PX_PER_SEC
    }
}

fn apply_boost(
    velocity: Point<f64>,
    boost: Option<FlingBoost>,
    time_ms: u32,
    modifiers: Modifiers,
) -> (Point<f64>, f64) {
    let Some(boost) = boost.filter(|b| b.applies_to(time_ms, velocity, modifiers)) else {
        return (velocity, 1.0);
    };
    let max_axis = |v: Point<f64>| v.x.abs().max(v.y.abs());
    let combined = velocity + boost.velocity;
    (combined, max_axis(combined) / max_axis(velocity))
}

fn dot(a: Point<f64>, b: Point<f64>) -> f64 {
    a.x * b.x + a.y * b.y
}

fn magnitude(v: Point<f64>) -> f64 {
    dot(v, v).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNLIMITED: Point<f64> = Point {
        x: f64::MAX,
        y: f64::MAX,
    };

    fn velocity_of(events: &[(u32, f32)], release_time_ms: u32) -> Point<f64> {
        let mut tracker = VelocityTracker::default();
        for &(time_ms, y) in events {
            tracker.push(time_ms, point(px(0.0), px(y)));
        }
        tracker.take_velocity(release_time_ms)
    }

    #[test]
    fn steady_scroll_releases_at_its_own_speed() {
        let events = [
            (0, -10.0),
            (10, -10.0),
            (20, -10.0),
            (30, -10.0),
            (40, -10.0),
        ];
        let velocity = velocity_of(&events, 50);
        assert_eq!(velocity.x, 0.0);
        assert!((velocity.y + 1000.0).abs() < 0.01, "{velocity:?}");
    }

    #[test]
    fn timestamps_may_wrap() {
        let velocity = velocity_of(&[(u32::MAX - 9, 10.0), (0, 10.0), (10, 10.0)], 20);
        assert!((velocity.y - 1000.0).abs() < 0.01, "{velocity:?}");
    }

    #[test]
    fn resting_before_release_does_not_fling() {
        let velocity = velocity_of(&[(0, 10.0), (10, 10.0), (20, 10.0)], 300);
        assert_eq!(velocity, Point::default());
        assert!(FlingCurve::new(velocity, UNLIMITED).is_none());
    }

    #[test]
    fn lone_event_and_simultaneous_events_do_not_fling() {
        assert_eq!(velocity_of(&[(0, 10.0)], 5), Point::default());
        assert_eq!(velocity_of(&[(5, 10.0), (5, 10.0)], 5), Point::default());
    }

    #[test]
    fn release_clears_recorded_samples() {
        let mut tracker = VelocityTracker::default();
        tracker.push(0, point(px(0.0), px(10.0)));
        tracker.push(10, point(px(0.0), px(10.0)));
        assert!(tracker.take_velocity(20).y > 0.0);
        assert_eq!(tracker.take_velocity(20), Point::default());
    }

    fn total_distance(mut curve: FlingCurve, step_ms: u64) -> Point<Pixels> {
        let mut total = Point::default();
        for step in 1.. {
            let (delta, progress) = curve.advance(Duration::from_millis(step * step_ms));
            total += delta;
            if progress == FlingProgress::Finished {
                break;
            }
        }
        total
    }

    #[test]
    fn fling_starts_at_release_velocity() {
        for speed in [500.0, 2000.0, 5000.0, 20_000.0] {
            let mut curve = FlingCurve::new(point(0.0, -speed), point(3000.0, 2000.0)).unwrap();
            let (delta, progress) = curve.advance(Duration::from_millis(1));
            assert_eq!(progress, FlingProgress::Active);
            let expected = speed / 1000.0;
            assert!(
                (delta.y.to_f64() + expected).abs() < expected * 0.05,
                "{speed}: {delta:?}"
            );
        }
    }

    #[test]
    fn fling_distance_is_frame_rate_independent() {
        let distance = |step_ms| {
            let curve = FlingCurve::new(point(1000.0, -2000.0), UNLIMITED).unwrap();
            total_distance(curve, step_ms)
        };
        let (fast, slow) = (distance(4), distance(33));
        assert!((fast.y - slow.y).abs() < px(0.1), "{fast:?} {slow:?}");

        let decel = FlingCurve::DISTANCE_DECELERATION_PX_PER_SEC2;
        let expected_y = -(2000.0_f64.powi(2) / (2.0 * decel)) as f32;
        let expected_x = (1000.0_f64.powi(2) / (2.0 * decel)) as f32;
        assert!((fast.y - px(expected_y)).abs() < px(0.1), "{fast:?}");
        assert!((fast.x - px(expected_x)).abs() < px(0.1), "{fast:?}");
    }

    #[test]
    fn fling_distance_is_clamped_to_limit() {
        let curve = FlingCurve::new(point(0.0, 50_000.0), point(3000.0, 2000.0)).unwrap();
        assert!((total_distance(curve, 8).y - px(2000.0)).abs() < px(0.1));
    }

    fn sample_boost() -> FlingBoost {
        FlingBoost {
            velocity: point(0.0, 2000.0),
            modifiers: Modifiers::default(),
            last_time_ms: 100,
            received_scroll: false,
        }
    }

    fn boosted_speed(
        events: &[(u32, f32)],
        release_time_ms: u32,
        release_velocity: f64,
        modifiers: Modifiers,
    ) -> f64 {
        let mut boost = Some(sample_boost());
        for &(time_ms, y) in events {
            boost = boost.and_then(|mut boost| {
                boost
                    .continues_with(time_ms, point(px(0.0), px(y)))
                    .then_some(boost)
            });
        }
        apply_boost(
            point(0.0, release_velocity),
            boost,
            release_time_ms,
            modifiers,
        )
        .0
        .y
    }

    #[test]
    fn repeated_flicks_accumulate_velocity() {
        assert_eq!(
            boosted_speed(&[(100, 5.0), (108, 5.0)], 116, 1000.0, Modifiers::default()),
            3000.0
        );
    }

    #[test]
    fn boost_requires_fast_same_direction_follow_up() {
        let none = Modifiers::default();
        assert_eq!(
            boosted_speed(&[(100, -5.0), (108, 5.0)], 116, 1000.0, none),
            1000.0
        );
        assert_eq!(
            boosted_speed(&[(160, 5.0), (168, 5.0)], 176, 1000.0, none),
            1000.0
        );
        assert_eq!(
            boosted_speed(&[(100, 5.0), (108, 0.5)], 116, 1000.0, none),
            1000.0
        );
        assert_eq!(
            boosted_speed(&[(100, 5.0), (108, 5.0)], 170, 1000.0, none),
            1000.0
        );
        assert_eq!(boosted_speed(&[], 110, 1000.0, none), 1000.0);
        assert_eq!(
            boosted_speed(&[(100, 5.0), (108, 5.0)], 116, 200.0, none),
            200.0
        );
        assert_eq!(
            boosted_speed(&[(100, 5.0), (108, 5.0)], 116, 1000.0, Modifiers::control()),
            1000.0
        );
    }
}
