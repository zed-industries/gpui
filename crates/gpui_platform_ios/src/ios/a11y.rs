//! Accessibility on iOS: GPUI's AccessKit tree, exposed through
//! `accesskit_ios`'s [`SubclassingAdapter`].
//!
//! GPUI draws into one Metal view, so UIKit sees no accessibility elements, and
//! the `PlatformWindow::a11y_init` and `a11y_tree_update` defaults do nothing.
//! This module puts an empty, transparent *host* view under the Metal view's
//! other subviews and hands it to the adapter, which swizzles the host's
//! `isAccessibilityElement`, `accessibilityElements` and `accessibilityHitTest:withEvent:`
//! to answer from the `TreeUpdate`s GPUI pushes through
//! [`PlatformWindow::a11y_tree_update`]. VoiceOver, Switch Control and
//! XCUITest then read the tree like any native view's.
//!
//! The host sits at index 0 and ignores touches, so the keyboard's text view,
//! platform views and web views stay in front of it, and touches still reach
//! the Metal view.
//!
//! `accesskit_ios` makes a node with an action or a value a leaf and hides its
//! descendants, but GPUI nests controls (a search bar button holds a camera
//! button), so every tree goes through [`lift_nested_controls`] first: the inner
//! controls become the outer one's following siblings, with their own frames.
//!
//! Activation is lazy: the adapter asks GPUI for its tree (the `activation`
//! callback) on the first accessibility query of the process, or when
//! VoiceOver is already running as the host view joins its window. A plain
//! launch builds no tree.
//!
//! Everything here runs on the main thread, which is GPUI's thread on iOS.
//!
//! [`PlatformWindow::a11y_tree_update`]: gpui::PlatformWindow::a11y_tree_update

use crate::a11y_lift::lift_nested_controls;
use accesskit_ios::SubclassingAdapter;
use gpui::A11yCallbacks;
use gpui::accesskit::{
    ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler, Rect, TreeUpdate,
};
use objc2::rc::{Retained, Weak};
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_ui_kit::{UIView, UIViewAutoresizing};
use std::ffi::c_void;

/// The installed adapter and the host view it subclasses.
pub(super) struct IosA11y {
    adapter: SubclassingAdapter,
    /// Declared after the adapter: the adapter's drop restores the host's class
    /// first, then this reference lets the host go.
    host: Retained<UIView>,
}

impl IosA11y {
    pub(super) fn update(&self, update: TreeUpdate) {
        if let Some(events) = self
            .adapter
            .update_if_active(|| prepare(&self.host, update))
        {
            events.raise();
        }
    }
}

impl Drop for IosA11y {
    fn drop(&mut self) {
        self.host.removeFromSuperview();
    }
}

/// Gives the tree's root node the window's bounds when it has none. The
/// initial tree, which an activation returns before the first frame, has a
/// root (`Role::Window`) without bounds, and a hit test needs them. Node
/// bounds are physical pixels from the window's origin; the host view fills
/// the window.
fn with_root_bounds(host: &UIView, mut update: TreeUpdate) -> TreeUpdate {
    let Some(root) = update.tree.as_ref().map(|tree| tree.root) else {
        return update;
    };
    let bounds = host.bounds();
    let scale = host.contentScaleFactor();
    let (width, height) = (bounds.size.width * scale, bounds.size.height * scale);
    for (id, node) in &mut update.nodes {
        if *id == root && node.bounds().is_none() {
            node.set_bounds(Rect {
                x0: 0.0,
                y0: 0.0,
                x1: width,
                y1: height,
            });
        }
    }
    update
}

/// What every tree goes through before the adapter sees it, the initial one
/// and each update: nested controls lifted, root bounds filled in.
fn prepare(host: &UIView, mut update: TreeUpdate) -> TreeUpdate {
    lift_nested_controls(&mut update);
    with_root_bounds(host, update)
}

struct Activation {
    callback: Box<dyn Fn() -> Option<TreeUpdate> + Send + 'static>,
    /// Weak, because the adapter is held by the host's associated object: a strong
    /// reference here would keep the host alive forever.
    host: Weak<UIView>,
}

impl ActivationHandler for Activation {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        let update = (self.callback)()?;
        let host = self.host.load()?;
        Some(prepare(&host, update))
    }
}

struct Action(Box<dyn Fn(ActionRequest) + Send + 'static>);

impl ActionHandler for Action {
    fn do_action(&mut self, request: ActionRequest) {
        (self.0)(request)
    }
}

struct Deactivation(Box<dyn Fn() + Send + 'static>);

impl DeactivationHandler for Deactivation {
    fn deactivate_accessibility(&mut self) {
        (self.0)()
    }
}

/// Adds the host view under `metal_view`'s subviews and attaches AccessKit's
/// adapter to it. `scale` is GPUI's scale factor: tree bounds are physical
/// pixels and the adapter divides them by the host's `contentScaleFactor`.
pub(super) fn install(
    metal_view: &UIView,
    scale: f64,
    callbacks: A11yCallbacks,
    main_thread: MainThreadMarker,
) -> IosA11y {
    let host = UIView::initWithFrame(UIView::alloc(main_thread), metal_view.bounds());
    host.setUserInteractionEnabled(false);
    host.setAutoresizingMask(
        UIViewAutoresizing::FlexibleWidth | UIViewAutoresizing::FlexibleHeight,
    );
    host.setContentScaleFactor(scale);
    // At the back: the keyboard's text view, platform views and web views
    // added later (or earlier) stay above it and visible to XCUITest.
    metal_view.insertSubview_atIndex(&host, 0);

    let A11yCallbacks {
        activation,
        action,
        deactivation,
    } = callbacks;
    // SAFETY: `host` is a live `UIView` and this runs on the main thread (it is
    // called from `PlatformWindow::a11y_init`).
    let adapter = unsafe {
        SubclassingAdapter::new(
            Retained::as_ptr(&host) as *mut c_void,
            Activation {
                callback: activation,
                host: Weak::from_retained(&host),
            },
            Action(action),
            Deactivation(deactivation),
        )
    };
    IosA11y { adapter, host }
}
