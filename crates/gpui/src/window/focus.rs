use crate::{
    Action, App, Entity, FocusHandle, FocusId, Subscription, WeakFocusHandle, Window,
    window::AnyObserver,
};
use smallvec::SmallVec;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FocusGeneration(u64);

impl FocusGeneration {
    pub(super) const INITIAL: Self = Self(0);

    fn advance(&mut self) {
        self.0 = self.0.wrapping_add(1);
    }
}

pub(super) type AnyWindowFocusListener =
    Box<dyn FnMut(&WindowFocusEvent, &mut Window, &mut App) -> bool + 'static>;

pub(crate) struct WindowFocusEvent {
    previous_focus_path: SmallVec<[FocusId; 8]>,
    current_focus_path: SmallVec<[FocusId; 8]>,
}

impl WindowFocusEvent {
    pub(crate) fn gained_focus(&self, id: FocusId) -> bool {
        self.previous_focus_path.last() != Some(&id) && self.current_focus_path.last() == Some(&id)
    }

    pub(crate) fn lost_focus(&self, id: FocusId) -> bool {
        self.previous_focus_path.last() == Some(&id) && self.current_focus_path.last() != Some(&id)
    }

    pub(crate) fn is_focus_in(&self, focus_id: FocusId) -> bool {
        !self.previous_focus_path.contains(&focus_id) && self.current_focus_path.contains(&focus_id)
    }

    pub(crate) fn focus_out(&self, id: FocusId, cx: &App) -> Option<FocusOutEvent> {
        if !self.previous_focus_path.contains(&id) || self.current_focus_path.contains(&id) {
            return None;
        }
        Some(FocusOutEvent {
            blurred: cx.weak_focus_handle(*self.previous_focus_path.last()?),
        })
    }
}

/// This is provided when subscribing for `Context::on_focus_out` events.
pub struct FocusOutEvent {
    /// A weak focus handle representing what was blurred.
    pub blurred: WeakFocusHandle,
}

// Keep the observed result, since prepaint can move focus between two reads.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FocusRead {
    IsFocused(FocusId, bool),
    ContainsFocused(FocusId, bool),
    WithinFocused(FocusId, bool),
    /// The focused handle itself, or its key context and actions.
    Current,
}

impl FocusId {
    /// Obtains whether the element associated with this handle is currently focused.
    pub fn is_focused(&self, window: &Window) -> bool {
        let focused = window.focus == Some(*self);
        window.record_focus_read(FocusRead::IsFocused(*self, focused));
        focused
    }

    /// Obtains whether the element associated with this handle contains the focused
    /// element or is itself focused.
    pub fn contains_focused(&self, window: &Window, cx: &App) -> bool {
        let contains = window
            .focused_untracked(cx)
            .is_some_and(|focused| self.contains(focused.id, window));
        window.record_focus_read(FocusRead::ContainsFocused(*self, contains));
        contains
    }

    /// Obtains whether the element associated with this handle is contained within the
    /// focused element or is itself focused.
    pub fn within_focused(&self, window: &Window, cx: &App) -> bool {
        let within = window
            .focused_untracked(cx)
            .is_some_and(|focused| focused.id.contains(*self, window));
        window.record_focus_read(FocusRead::WithinFocused(*self, within));
        within
    }

    /// Obtains whether this handle contains the given handle in the most recently rendered frame.
    pub(crate) fn contains(&self, other: Self, window: &Window) -> bool {
        window
            .rendered_frame
            .dispatch_tree
            .focus_contains(*self, other)
    }
}

impl FocusHandle {
    /// Moves the focus to the element associated with this handle.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(self, cx)
    }

    /// Obtains whether the element associated with this handle is currently focused.
    pub fn is_focused(&self, window: &Window) -> bool {
        self.id.is_focused(window)
    }

    /// Obtains whether the element associated with this handle contains the focused
    /// element or is itself focused.
    pub fn contains_focused(&self, window: &Window, cx: &App) -> bool {
        self.id.contains_focused(window, cx)
    }

    /// Obtains whether the element associated with this handle is contained within the
    /// focused element or is itself focused.
    pub fn within_focused(&self, window: &Window, cx: &mut App) -> bool {
        self.id.within_focused(window, cx)
    }

    /// Obtains whether this handle contains the given handle in the most recently rendered frame.
    pub fn contains(&self, other: &Self, window: &Window) -> bool {
        self.id.contains(other.id, window)
    }

    /// Obtains whether the element associated with this handle is part of the most recently rendered frame.
    pub fn is_rendered(&self, window: &Window) -> bool {
        window
            .rendered_frame
            .dispatch_tree
            .focusable_node_id(self.id)
            .is_some()
    }

    /// Dispatch an action on the element that rendered this focus handle
    pub fn dispatch_action(&self, action: &dyn Action, window: &mut Window, cx: &mut App) {
        if let Some(node_id) = window
            .rendered_frame
            .dispatch_tree
            .focusable_node_id(self.id)
        {
            window.dispatch_action_on_node(Some(node_id), action, cx)
        }
    }
}

/// Focusable allows users of your view to easily
/// focus it (using window.focus_view(cx, view))
pub trait Focusable: 'static {
    /// Returns the focus handle associated with this view.
    fn focus_handle(&self, cx: &App) -> FocusHandle;
}

impl<V: Focusable> Focusable for Entity<V> {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.read(cx).focus_handle(cx)
    }
}

impl Window {
    pub(crate) fn has_focus_in(&self, ids: &[FocusId]) -> bool {
        self.focus.is_some_and(|id| ids.contains(&id))
    }

    pub(crate) fn focus_generation(&self) -> FocusGeneration {
        self.focus_generation
    }

    pub(crate) fn new_focus_lost_listener(
        &self,
        listener: AnyObserver,
    ) -> (Subscription, impl FnOnce() + use<>) {
        self.focus_lost_listeners.insert_pending(listener)
    }

    pub(crate) fn new_focus_listener(
        &self,
        value: AnyWindowFocusListener,
    ) -> (Subscription, impl FnOnce() + use<>) {
        self.focus_listeners.insert_pending(value)
    }

    /// Obtain the currently focused [`FocusHandle`]. If no elements are focused, returns `None`.
    pub fn focused(&self, cx: &App) -> Option<FocusHandle> {
        self.record_focus_read(FocusRead::Current);
        self.focused_untracked(cx)
    }

    fn focused_untracked(&self, cx: &App) -> Option<FocusHandle> {
        self.focus.and_then(|id| cx.focus_handle_for_id(id))
    }

    /// While focus-lost listeners are being dispatched, returns the closest ancestor of the
    /// previously focused element that can still receive focus, making it a suitable target
    /// for focus restoration. Returns `None` at all other times, or when no such ancestor exists.
    pub fn focus_lost_restore_target(&self, cx: &App) -> Option<FocusHandle> {
        let (_leaf, ancestors) = self.focus_lost_path.split_last()?;
        ancestors.iter().rev().find_map(|id| {
            self.rendered_frame.dispatch_tree.focusable_node_id(*id)?;
            cx.focus_handle_for_id(*id)
        })
    }

    /// Move focus to the element associated with the given [`FocusHandle`].
    pub fn focus(&mut self, handle: &FocusHandle, cx: &mut App) {
        if !self.focus_enabled || self.focus == Some(handle.id) {
            return;
        }

        self.end_composition_before_focusing_native_view(handle.id, cx);
        self.focus = Some(handle.id);
        self.sync_native_view_focus();
        self.focus_generation.advance();
        self.clear_pending_keystrokes(cx);

        self.invalidate_focus_change();
    }

    /// Remove focus from all elements within this context's window.
    pub fn blur(&mut self, cx: &mut App) {
        self.clear_pending_keystrokes(cx);

        if !self.focus_enabled {
            return;
        }

        let had_focus = self.focus.take().is_some();
        self.sync_native_view_focus();
        if had_focus {
            self.focus_generation.advance();
            self.invalidate_focus_change();
        }
    }

    pub(super) fn record_focus_read(&self, read: FocusRead) {
        self.rendered_frame.records.record_focus_read(read);
    }

    pub(super) fn invalidate_focus_change(&mut self) {
        if !self.invalidator.not_drawing() {
            return;
        }

        // set_focus_handle reads is_focused for each mount. Walk from the record
        // that used the result, even if the reader was only measured or the output
        // was deferred. Its dispatch ancestors include all enclosing cached views.
        let tree = &self.rendered_frame.dispatch_tree;
        self.rendered_frame.records.for_each_focus_reader(
            |&read| match read {
                FocusRead::IsFocused(handle, was) => (self.focus == Some(handle)) != was,
                FocusRead::ContainsFocused(handle, was) => {
                    self.focus.is_some_and(|id| tree.focus_contains(handle, id)) != was
                }
                FocusRead::WithinFocused(handle, was) => {
                    self.focus.is_some_and(|id| tree.focus_contains(id, handle)) != was
                }
                FocusRead::Current => true,
            },
            |node| self.dirty_views.extend(tree.view_path_from_node(node)),
        );
        self.request_redraw();
    }

    /// Blur the window and don't allow anything in it to be focused again.
    pub fn disable_focus(&mut self, cx: &mut App) {
        self.blur(cx);
        self.focus_enabled = false;
    }

    /// Move focus to next tab stop.
    pub fn focus_next(&mut self, cx: &mut App) {
        if !self.focus_enabled {
            return;
        }

        if let Some(handle) = self.rendered_frame.tab_stops.next(self.focus.as_ref()) {
            self.focus(&handle, cx)
        }
    }

    /// Move focus to previous tab stop.
    pub fn focus_prev(&mut self, cx: &mut App) {
        if !self.focus_enabled {
            return;
        }

        if let Some(handle) = self.rendered_frame.tab_stops.prev(self.focus.as_ref()) {
            self.focus(&handle, cx)
        }
    }

    /// Register a listener to be called when the given focus handle or one of its descendants receives focus.
    /// This does not fire if the given focus handle - or one of its descendants - was previously focused.
    /// Returns a subscription and persists until the subscription is dropped.
    pub fn on_focus_in(
        &mut self,
        handle: &FocusHandle,
        cx: &mut App,
        mut listener: impl FnMut(&mut Window, &mut App) + 'static,
    ) -> Subscription {
        let focus_id = handle.id;
        let (subscription, activate) =
            self.new_focus_listener(Box::new(move |event, window, cx| {
                if event.is_focus_in(focus_id) {
                    listener(window, cx);
                }
                true
            }));
        cx.defer(move |_| activate());
        subscription
    }

    /// Register a listener to be called when the given focus handle or one of its descendants loses focus.
    /// Returns a subscription and persists until the subscription is dropped.
    pub fn on_focus_out(
        &mut self,
        handle: &FocusHandle,
        cx: &mut App,
        mut listener: impl FnMut(FocusOutEvent, &mut Window, &mut App) + 'static,
    ) -> Subscription {
        let focus_id = handle.id;
        let (subscription, activate) =
            self.new_focus_listener(Box::new(move |event, window, cx| {
                if let Some(event) = event.focus_out(focus_id, cx) {
                    listener(event, window, cx)
                }
                true
            }));
        cx.defer(move |_| activate());
        subscription
    }

    pub(super) fn dispatch_focus_events(
        &mut self,
        previous_focus_path: SmallVec<[FocusId; 8]>,
        previous_window_active: bool,
        cx: &mut App,
    ) -> Option<FocusId> {
        let current_focus_path = self.rendered_frame.focus_path();
        let current_window_active = self.rendered_frame.window_active;
        let mut focus_before_listeners = self.focus;

        if previous_focus_path != current_focus_path
            || previous_window_active != current_window_active
        {
            if !previous_focus_path.is_empty() && current_focus_path.is_empty() {
                self.focus_lost_path = previous_focus_path.clone();
                self.focus_lost_listeners
                    .clone()
                    .retain(|listener| listener(self, cx));
                self.focus_lost_path = SmallVec::new();
                // The focus-lost fallback (e.g. a workspace refocusing itself) may target
                // an element that isn't part of the element tree, in which case scheduling
                // a redraw below would dispatch focus-lost again, looping forever. Only
                // track focus movement caused by the focus listeners.
                focus_before_listeners = self.focus;
            }

            let event = WindowFocusEvent {
                previous_focus_path: if previous_window_active {
                    previous_focus_path
                } else {
                    Default::default()
                },
                current_focus_path: if current_window_active {
                    current_focus_path
                } else {
                    Default::default()
                },
            };
            self.focus_listeners
                .clone()
                .retain(|listener| listener(&event, self, cx));
        }
        focus_before_listeners
    }
}
