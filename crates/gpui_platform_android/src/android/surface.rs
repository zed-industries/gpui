//! Decides whether a surface from the host view can just be resized or must be
//! attached to the renderer as a new surface.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Attach {
    /// The renderer's surface is live for this window: reconfigure its size.
    Resize,
    /// Create a new renderer surface for this window.
    Replace,
}

/// Tracks whether the renderer's surface is live.
#[derive(Debug, Default)]
pub(crate) struct SurfaceState(Renderer);

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Renderer {
    /// Drawing into the host view's current surface.
    #[default]
    Live,
    /// Android destroyed the surface; there is nothing to attach until it sends a
    /// new one, even if that is the same `ANativeWindow`.
    Gone,
    /// Android's surface exists, but attaching it to the renderer failed.
    Failed,
}

impl SurfaceState {
    /// Android destroyed the surface; the renderer has unconfigured it.
    pub(crate) fn lost(&mut self) {
        self.0 = Renderer::Gone;
    }

    pub(crate) fn attach(&self, same_window: bool) -> Attach {
        if same_window && self.0 == Renderer::Live {
            Attach::Resize
        } else {
            Attach::Replace
        }
    }

    /// Whether the window has a live surface. Without one, its `ANativeWindow` may
    /// already be released, so no window handle may be handed out.
    pub(crate) fn is_live(&self) -> bool {
        self.0 == Renderer::Live
    }

    /// Whether to try attaching the current surface again without waiting for
    /// Android: it may not send another surface change until the app is rotated
    /// or backgrounded.
    pub(crate) fn needs_retry(&self) -> bool {
        self.0 == Renderer::Failed
    }

    /// Records the outcome of an [`Attach::Replace`].
    pub(crate) fn replaced(&mut self, succeeded: bool) {
        self.0 = if succeeded {
            Renderer::Live
        } else {
            Renderer::Failed
        };
    }
}

/// Which host view's surface the window draws into, among the views that have a
/// live surface. Several can (an older activity instance, the other side of split
/// screen); the one that most recently reported a surface owns the window. Android
/// can report a view's surface destroyed after another view's surface is already
/// live (a second activity starts before the first one stops); that late report
/// must not tear down the live surface. When the owner's surface goes, the window
/// moves to the most recent remaining view, which Android will not report again.
#[derive(Debug)]
pub(crate) struct SurfaceOwner<S> {
    /// Views with a live surface, oldest first; the last owns the window.
    live: Vec<(ViewId, S)>,
}

impl<S> Default for SurfaceOwner<S> {
    fn default() -> Self {
        Self { live: Vec::new() }
    }
}

/// What a view losing its surface means for the window.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Destroyed<S> {
    /// The view did not own the window, which is unaffected.
    NotOwner,
    /// The window lost its surface; `next` is the view to take it over, if any.
    Owner { next: Option<(ViewId, S)> },
}

/// Identifies a `GpuiView` instance; assigned by the Java host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ViewId(pub(crate) i32);

impl<S: Clone> SurfaceOwner<S> {
    /// `view` has a surface; it becomes the one the window draws into.
    pub(crate) fn changed(&mut self, view: ViewId, surface: S) {
        self.live.retain(|(live, _)| *live != view);
        self.live.push((view, surface));
    }

    /// Whether `view` owns the window: only its frames and touches reach it. Another
    /// live view is showing a surface the window no longer draws into.
    pub(crate) fn owns(&self, view: ViewId) -> bool {
        self.live.last().is_some_and(|(owner, _)| *owner == view)
    }

    /// The surface the window draws into, if any view has one.
    pub(crate) fn current(&self) -> Option<&S> {
        self.live.last().map(|(_, surface)| surface)
    }

    /// `view`'s surface is gone.
    pub(crate) fn destroyed(&mut self, view: ViewId) -> Destroyed<S> {
        let was_owner = self.owns(view);
        self.live.retain(|(live, _)| *live != view);
        if was_owner {
            Destroyed::Owner {
                next: self.live.last().cloned(),
            }
        } else {
            Destroyed::NotOwner
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_surface_of_the_same_window_is_resized() {
        let state = SurfaceState::default();
        assert_eq!(state.attach(true), Attach::Resize);
    }

    #[test]
    fn a_new_window_is_attached() {
        let state = SurfaceState::default();
        assert_eq!(state.attach(false), Attach::Replace);
    }

    #[test]
    fn the_same_window_after_a_loss_is_attached_again() {
        // Resizing would reconfigure nothing: the renderer dropped its surface.
        let mut state = SurfaceState::default();
        state.lost();
        assert_eq!(state.attach(true), Attach::Replace);
        state.replaced(true);
        assert_eq!(state.attach(true), Attach::Resize);
    }

    #[test]
    fn the_current_view_losing_its_surface_loses_the_live_surface() {
        let mut owner = SurfaceOwner::default();
        owner.changed(ViewId(1), "a");
        assert_eq!(owner.destroyed(ViewId(1)), Destroyed::Owner { next: None });
        assert_eq!(
            owner.destroyed(ViewId(1)),
            Destroyed::NotOwner,
            "a surface is lost only once"
        );
    }

    #[test]
    fn a_late_destroy_from_a_replaced_view_keeps_the_live_surface() {
        // A second activity's view gets its surface before the first activity
        // stops and reports its own surface destroyed.
        let mut owner = SurfaceOwner::default();
        owner.changed(ViewId(1), "a");
        owner.changed(ViewId(2), "b");
        assert_eq!(owner.destroyed(ViewId(1)), Destroyed::NotOwner);
        assert_eq!(owner.destroyed(ViewId(2)), Destroyed::Owner { next: None });
    }

    #[test]
    fn the_window_moves_to_a_view_still_showing_a_surface() {
        // Two activity instances are visible (split screen); the one owning the
        // window closes, and Android sends the other no new surface change.
        let mut owner = SurfaceOwner::default();
        owner.changed(ViewId(1), "a");
        owner.changed(ViewId(2), "b");
        assert_eq!(
            owner.destroyed(ViewId(2)),
            Destroyed::Owner {
                next: Some((ViewId(1), "a"))
            }
        );
        assert!(owner.owns(ViewId(1)));
        assert_eq!(
            owner.current(),
            Some(&"a"),
            "the window draws into view 1's surface"
        );
    }

    #[test]
    fn a_view_reporting_a_new_surface_takes_the_window_back() {
        let mut owner = SurfaceOwner::default();
        owner.changed(ViewId(1), "a");
        owner.changed(ViewId(2), "b");
        owner.changed(ViewId(1), "a2");
        assert!(owner.owns(ViewId(1)));
        assert_eq!(
            owner.destroyed(ViewId(1)),
            Destroyed::Owner {
                next: Some((ViewId(2), "b"))
            },
            "each view is listed once, with its latest surface"
        );
        assert_eq!(owner.destroyed(ViewId(2)), Destroyed::Owner { next: None });
    }

    #[test]
    fn a_destroy_before_any_surface_is_ignored() {
        let mut owner = SurfaceOwner::<&str>::default();
        assert_eq!(owner.destroyed(ViewId(1)), Destroyed::NotOwner);
    }

    #[test]
    fn a_failed_attach_is_retried_on_the_next_surface_change() {
        // A failed replace leaves the renderer without a surface; a later resize
        // of the same window must try again rather than draw nothing forever.
        let mut state = SurfaceState::default();
        assert_eq!(state.attach(false), Attach::Replace);
        state.replaced(false);
        assert_eq!(state.attach(true), Attach::Replace);
        state.replaced(true);
        assert_eq!(state.attach(true), Attach::Resize);
    }

    #[test]
    fn only_a_failed_attach_is_retried_between_surface_changes() {
        let mut state = SurfaceState::default();
        assert!(!state.needs_retry(), "a live surface needs nothing");
        state.replaced(false);
        assert!(
            state.needs_retry(),
            "the surface exists but is not attached"
        );
        state.lost();
        assert!(
            !state.needs_retry(),
            "Android destroyed it: nothing to attach"
        );
        state.replaced(false);
        state.replaced(true);
        assert!(!state.needs_retry());
        assert!(state.is_live());
    }

    #[test]
    fn only_the_view_with_the_live_surface_drives_the_window() {
        let (first, second) = (ViewId(1), ViewId(2));
        let mut owner = SurfaceOwner::default();
        assert!(!owner.owns(first), "no surface yet");
        assert_eq!(owner.current(), None);
        owner.changed(first, "a");
        assert!(owner.owns(first));
        // A second activity instance's view takes the window over; the first
        // view keeps running its Choreographer and taking touches.
        owner.changed(second, "b");
        assert!(owner.owns(second));
        assert!(!owner.owns(first));
        // The first view's late destroy changes nothing.
        assert_eq!(owner.destroyed(first), Destroyed::NotOwner);
        assert!(owner.owns(second));
        // Once the live surface is gone, no view drives the window.
        assert_eq!(owner.current(), Some(&"b"));
        assert_eq!(owner.destroyed(second), Destroyed::Owner { next: None });
        assert!(!owner.owns(second));
        assert_eq!(owner.current(), None);
    }

    #[test]
    fn the_window_handle_is_unavailable_while_the_surface_is_gone() {
        let mut state = SurfaceState::default();
        assert!(
            state.is_live(),
            "a new window starts with its first surface"
        );
        state.lost();
        assert!(!state.is_live(), "Android destroyed the surface");
        state.replaced(false);
        assert!(!state.is_live(), "attaching the new surface failed");
        state.replaced(true);
        assert!(state.is_live());
    }
}
