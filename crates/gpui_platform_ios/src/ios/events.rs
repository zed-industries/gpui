//! Conversion from UIKit events to GPUI input events.

use std::time::Duration;

use gpui::{
    BackGestureEvent, BackGesturePhase, Instant, Modifiers, Pixels, Point, ScrollDelta,
    ScrollEvent, ScrollSource, TouchId, TouchPhase, px,
};
use objc2_core_foundation::CGPoint;
use objc2_foundation::NSProcessInfo;
use objc2_ui_kit::{
    UIGestureRecognizerState, UIKeyModifierFlags, UIPanGestureRecognizer, UIRectEdge,
    UIScreenEdgePanGestureRecognizer, UITouch, UITouchPhase, UIView,
};

/// A release faster than this, in points per second toward going back, commits
/// a back gesture regardless of how far it travelled.
const BACK_COMMIT_VELOCITY: f64 = 300.;

/// Converts a step of the screen-edge back gesture, whose `Started` phase was
/// already delivered when the recognizer asked to begin.
///
/// Like `UINavigationController`, a release commits when the gesture is past
/// halfway without flicking back, or when it flicks forward quickly. Returns
/// `None` for states that carry no step.
pub(super) fn back_event(
    recognizer: &UIScreenEdgePanGestureRecognizer,
    view: &UIView,
    start_position: Point<Pixels>,
) -> Option<BackGestureEvent> {
    // Gestures from the right edge move content leftward toward going back.
    let direction = if recognizer.edges() == UIRectEdge::Right {
        -1.
    } else {
        1.
    };
    let width = view.bounds().size.width.max(1.);
    let travel = recognizer.translationInView(Some(view)).x * direction;
    let progress = (travel / width).clamp(0., 1.);
    let phase = match recognizer.state() {
        UIGestureRecognizerState::Began | UIGestureRecognizerState::Changed => {
            BackGesturePhase::Progressed
        }
        UIGestureRecognizerState::Ended => {
            let velocity = recognizer.velocityInView(Some(view)).x * direction;
            if velocity > BACK_COMMIT_VELOCITY
                || (progress > 0.5 && velocity > -BACK_COMMIT_VELOCITY)
            {
                BackGesturePhase::Committed
            } else {
                BackGesturePhase::Cancelled
            }
        }
        UIGestureRecognizerState::Cancelled | UIGestureRecognizerState::Failed => {
            BackGesturePhase::Cancelled
        }
        _ => return None,
    };
    Some(BackGestureEvent {
        phase,
        start_position,
        progress: progress as f32,
    })
}

pub(super) fn touch_location_in_view(touch: &UITouch, view: &UIView) -> Point<Pixels> {
    let location = touch.locationInView(Some(view));
    Point::new(px(location.x as f32), px(location.y as f32))
}

pub(super) fn touch_phase(touch: &UITouch) -> TouchPhase {
    match touch.phase() {
        UITouchPhase::Began => TouchPhase::Started,
        UITouchPhase::Moved | UITouchPhase::Stationary => TouchPhase::Moved,
        UITouchPhase::Ended => TouchPhase::Ended,
        _ => TouchPhase::Cancelled,
    }
}

pub(super) fn touch_id(touch: &UITouch) -> TouchId {
    TouchId(touch as *const UITouch as usize as u64)
}

/// Converts one step of a trackpad or mouse-wheel scroll gesture.
///
/// The recognizer's translation is reset after each step, so every event carries
/// only the movement since the previous one. UIKit reports the translation in
/// the direction the content should move, which matches GPUI's pixel deltas.
/// Returns `None` for states that carry no scroll.
pub(super) fn scroll_event(
    recognizer: &UIPanGestureRecognizer,
    view: &UIView,
) -> Option<ScrollEvent> {
    let touch_phase = match recognizer.state() {
        UIGestureRecognizerState::Began => TouchPhase::Started,
        UIGestureRecognizerState::Changed => TouchPhase::Moved,
        UIGestureRecognizerState::Ended => TouchPhase::Ended,
        UIGestureRecognizerState::Cancelled | UIGestureRecognizerState::Failed => {
            TouchPhase::Cancelled
        }
        _ => return None,
    };
    let translation = recognizer.translationInView(Some(view));
    recognizer.setTranslation_inView(CGPoint::ZERO, Some(view));
    let location = recognizer.locationInView(Some(view));
    Some(ScrollEvent {
        position: Point::new(px(location.x as f32), px(location.y as f32)),
        delta: ScrollDelta::Pixels(Point::new(
            px(translation.x as f32),
            px(translation.y as f32),
        )),
        modifiers: modifiers(recognizer.modifierFlags()),
        touch_phase,
        source: ScrollSource::Pointer,
    })
}

fn modifiers(flags: UIKeyModifierFlags) -> Modifiers {
    Modifiers {
        control: flags.contains(UIKeyModifierFlags::Control),
        alt: flags.contains(UIKeyModifierFlags::Alternate),
        shift: flags.contains(UIKeyModifierFlags::Shift),
        platform: flags.contains(UIKeyModifierFlags::Command),
        function: false,
    }
}

/// UIKit's touch clock, read once per callback. The samples of one callback are
/// dated against the same reading, so their spacing is exact: a reading per
/// sample would move each one by a few microseconds.
pub(super) struct TouchClock {
    now: Instant,
    /// `NSProcessInfo.systemUptime`, the clock `UITouch.timestamp` counts on (from system boot).
    uptime: f64,
}

impl TouchClock {
    pub(super) fn now() -> Self {
        Self {
            now: Instant::now(),
            uptime: NSProcessInfo::processInfo().systemUptime(),
        }
    }

    /// When UIKit sampled `touch`, as an [`Instant`]: the sample's age (the uptime less its
    /// timestamp) is taken off the reading.
    pub(super) fn sampled_at(&self, touch: &UITouch) -> Option<Instant> {
        let age = self.uptime - touch.timestamp();
        let age = Duration::try_from_secs_f64(age.max(0.)).ok()?;
        self.now.checked_sub(age)
    }
}

/// Whether a sample stamped `at` is later than the last sample sent for its
/// touch, `last`. If it is, `at` becomes the new `last`. A touch's samples go out
/// oldest first. The touch itself ends its list of coalesced samples and repeats
/// the last of them, so that repeat is skipped. A sample without a time cannot be
/// compared and is kept.
pub(super) fn is_later(last: &mut Option<Instant>, at: Option<Instant>) -> bool {
    let Some(at) = at else {
        return true;
    };
    if last.is_some_and(|last| at <= last) {
        return false;
    }
    *last = Some(at);
    true
}

pub(super) fn touch_force(touch: &UITouch) -> Option<f32> {
    let maximum_force = touch.maximumPossibleForce();
    if maximum_force <= 0.0 {
        return None;
    }
    Some((touch.force() / maximum_force).clamp(0.0, 1.0) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_later_sends_each_sample_once_in_order() {
        let start = Instant::now();
        let at = |millis| start + Duration::from_millis(millis);
        let mut last = None;

        assert!(is_later(&mut last, Some(at(0))));
        assert!(is_later(&mut last, Some(at(4))));
        // A repeat of the last sample is skipped, and so is one stamped earlier.
        assert!(!is_later(&mut last, Some(at(4))));
        assert!(!is_later(&mut last, Some(at(2))));
        assert!(is_later(&mut last, Some(at(9))));
        assert_eq!(last, Some(at(9)));
    }

    #[test]
    fn is_later_keeps_a_sample_without_a_time() {
        let start = Instant::now();
        let mut last = Some(start);

        assert!(is_later(&mut last, None));
        assert_eq!(last, Some(start));
    }
}
