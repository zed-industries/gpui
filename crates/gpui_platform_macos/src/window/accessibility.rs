//! Answers assistive technology from GPUI's own view.
//!
//! AppKit asks a window's first responder which element has focus, and the view
//! under a point which element is there. For GPUI's content both are the GPUI
//! view, and `NSView` answers both with the window. The overrides here answer
//! from the window's AccessKit tree instead.
//!
//! GPUI registers the view's class itself, so it doesn't need
//! `accesskit_macos::SubclassingAdapter`. That adapter changes the class of a
//! live view, and panics if key-value observing already has. AppKit can observe
//! the first responder, which the GPUI view is before GPUI sets up accessibility.

use super::window_state_if_set;
use objc2::{
    class, msg_send,
    runtime::{AnyObject, ClassBuilder, Sel},
    sel,
};
use objc2_foundation::NSPoint;
use std::ptr::NonNull;

pub(super) struct Accessibility {
    adapter: accesskit_macos::Adapter,
    activation_handler: ActivationHandler,
}

impl Accessibility {
    /// # Safety
    ///
    /// `gpui_view` must point to a live `NSView`, and this must be called on the
    /// main thread.
    pub(super) unsafe fn new(
        gpui_view: NonNull<AnyObject>,
        is_view_focused: bool,
        callbacks: gpui::A11yCallbacks,
    ) -> Self {
        // SAFETY: The caller guarantees a live view and the main thread. The adapter
        // only keeps a weak reference to the view.
        let adapter = unsafe {
            accesskit_macos::Adapter::new(
                gpui_view.as_ptr().cast(),
                is_view_focused,
                ActionHandler(callbacks.action),
            )
        };
        Self {
            adapter,
            activation_handler: ActivationHandler(callbacks.activation),
        }
    }

    /// Raise the returned events once the window state is unlocked, because
    /// AppKit can respond to them by asking the view for elements.
    #[must_use]
    pub(super) fn update_tree(
        &mut self,
        update: accesskit::TreeUpdate,
    ) -> Option<accesskit_macos::QueuedEvents> {
        self.adapter.update_if_active(|| update)
    }

    /// Raise the returned events as for [`Self::update_tree`].
    #[must_use]
    pub(super) fn update_view_focus(
        &mut self,
        is_focused: bool,
    ) -> Option<accesskit_macos::QueuedEvents> {
        self.adapter.update_view_focus_state(is_focused)
    }
}

struct ActivationHandler(Box<dyn Fn() -> Option<accesskit::TreeUpdate> + Send + 'static>);

impl accesskit::ActivationHandler for ActivationHandler {
    fn request_initial_tree(&mut self) -> Option<accesskit::TreeUpdate> {
        (self.0)()
    }
}

struct ActionHandler(Box<dyn Fn(accesskit::ActionRequest) + Send + 'static>);

impl accesskit::ActionHandler for ActionHandler {
    fn do_action(&mut self, request: accesskit::ActionRequest) {
        (self.0)(request);
    }
}

pub(super) fn add_view_methods(decl: &mut ClassBuilder) {
    // SAFETY: The function signatures match the selectors' Objective-C signatures.
    unsafe {
        decl.add_method(
            sel!(accessibilityChildren),
            accessibility_children as extern "C" fn(_, Sel) -> *mut AnyObject,
        );
        decl.add_method(
            sel!(accessibilityFocusedUIElement),
            accessibility_focused_ui_element as extern "C" fn(_, Sel) -> *mut AnyObject,
        );
        decl.add_method(
            sel!(accessibilityHitTest:),
            accessibility_hit_test as extern "C" fn(_, Sel, NSPoint) -> *mut AnyObject,
        );
    }
}

/// Returns the adapter's answer, or `None` when `NSView`'s should stand: with
/// accessibility disabled, while the window opens or closes, or when nothing in
/// the tree matches.
fn ask<T>(
    gpui_view: &AnyObject,
    question: impl FnOnce(&mut accesskit_macos::Adapter, &mut ActivationHandler) -> *mut T,
) -> Option<NonNull<AnyObject>> {
    // SAFETY: Only the GPUI view's class has these methods, and it has the state ivar.
    let window_state = unsafe { window_state_if_set(gpui_view) }?;
    // AppKit can ask while the state is locked for another call into it.
    let mut lock = window_state.try_lock()?;
    let Accessibility {
        adapter,
        activation_handler,
    } = lock.accessibility.as_mut()?;
    NonNull::new(question(adapter, activation_handler)).map(NonNull::cast)
}

extern "C" fn accessibility_children(this: &AnyObject, _: Sel) -> *mut AnyObject {
    match ask(this, |adapter, handler| adapter.view_children(handler)) {
        Some(children) => children.as_ptr(),
        // SAFETY: `this` is a live `NSView`.
        None => unsafe { msg_send![super(this, class!(NSView)), accessibilityChildren] },
    }
}

extern "C" fn accessibility_focused_ui_element(this: &AnyObject, _: Sel) -> *mut AnyObject {
    match ask(this, |adapter, handler| adapter.focus(handler)) {
        Some(element) => element.as_ptr(),
        // SAFETY: `this` is a live `NSView`.
        None => unsafe { msg_send![super(this, class!(NSView)), accessibilityFocusedUIElement] },
    }
}

extern "C" fn accessibility_hit_test(this: &AnyObject, _: Sel, point: NSPoint) -> *mut AnyObject {
    // AccessKit uses its own version of the AppKit bindings.
    let accesskit_point = accesskit_macos::NSPoint::new(point.x, point.y);
    match ask(this, |adapter, handler| {
        adapter.hit_test(accesskit_point, handler)
    }) {
        Some(element) => element.as_ptr(),
        // SAFETY: `this` is a live `NSView`.
        None => unsafe { msg_send![super(this, class!(NSView)), accessibilityHitTest: point] },
    }
}
