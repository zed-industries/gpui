use super::Window;
use crate::{Bounds, Overflow, Pixels, Point, geometry::PrecisePixels};
use std::{cell::RefCell, rc::Rc};

/// A single Tab traversal. Keep the adjustments separate from widget autoscroll
/// requests and commit them only after all nested prepaint transactions succeed.
#[derive(Clone, Default)]
pub(crate) struct TabReveal {
    bounds: Option<Bounds<Pixels>>,
    generation: usize,
    offsets: Vec<(Rc<RefCell<Point<PrecisePixels>>>, Point<PrecisePixels>)>,
}

impl TabReveal {
    /// Changes whenever the focused element is prepainted.
    pub(crate) fn generation(&self) -> usize {
        self.generation
    }

    pub(crate) fn record_match(&mut self, bounds: Option<Bounds<Pixels>>) {
        self.generation += 1;
        self.bounds = bounds;
        self.offsets.clear();
    }

    pub(crate) fn clear_match(&mut self) {
        self.bounds = None;
        self.offsets.clear();
    }

    /// Scroll a container just far enough to show the focused element in `viewport`.
    pub(crate) fn scroll_into_view(
        &mut self,
        viewport: Bounds<Pixels>,
        overflow: Point<Overflow>,
        offset: &Rc<RefCell<Point<PrecisePixels>>>,
        max: Point<PrecisePixels>,
    ) {
        let Some(target) = &mut self.bounds else {
            return;
        };
        let old = *offset.borrow();
        let delta = scroll_to_reveal(*target, viewport, overflow).map(PrecisePixels::from);
        let new = Point {
            x: (old.x + delta.x).clamp(-max.x, PrecisePixels::ZERO),
            y: (old.y + delta.y).clamp(-max.y, PrecisePixels::ZERO),
        };
        if old != new {
            // Outer containers need the position after the inner one scrolls.
            target.origin += (new - old).map(Pixels::from);
            self.offsets.push((offset.clone(), new));
        }
    }

    /// Commit the new offsets. Returns whether any container has to scroll.
    pub(super) fn apply(self) -> bool {
        let changed = !self.offsets.is_empty();
        for (offset, value) in self.offsets {
            *offset.borrow_mut() = value;
        }
        changed
    }
}

/// Smallest movement that fits the target, preferring its leading edge
/// when it cannot fit. Both bounds are in window coordinates.
fn scroll_to_reveal(
    target: Bounds<Pixels>,
    viewport: Bounds<Pixels>,
    overflow: Point<Overflow>,
) -> Point<Pixels> {
    let min = viewport.origin;
    let max = (viewport.bottom_right() - Point::from(target.size)).max(&min);
    let mut delta = target.origin.clamp(&min, &max) - target.origin;
    if overflow.x != Overflow::Scroll {
        delta.x = Pixels::ZERO;
    }
    if overflow.y != Overflow::Scroll {
        delta.y = Pixels::ZERO;
    }
    delta
}

impl Window {
    /// The Tab traversal to reveal in this prepaint, if there is one.
    pub(crate) fn tab_reveal_mut(&mut self) -> Option<&mut TabReveal> {
        self.tab_reveal.as_deref_mut()
    }
}
