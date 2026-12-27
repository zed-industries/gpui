//! Asks AppKit how round it makes the corners of the window's content.
//!
//! From macOS 27, a view can have corners that follow its container's and read back
//! their radii. `objc2-app-kit` 0.3.2 has no bindings for this, so the calls are by name.

use super::{is_macos_version_at_least, window_state_if_set};
use dispatch2::{DispatchQueue, MainThreadBound};
use gpui::{Corners, Pixels, WindowInsets};
use objc2::{
    MainThreadMarker, MainThreadOnly, Message, class, msg_send,
    rc::Retained,
    runtime::{AnyObject, ClassBuilder, Sel},
    sel,
};
use objc2_app_kit::NSView;
use objc2_foundation::NSOperatingSystemVersion;

/// macOS 26 has some of these classes and methods privately, so looking them up isn't enough.
fn is_supported() -> bool {
    is_macos_version_at_least(NSOperatingSystemVersion {
        majorVersion: 27,
        minorVersion: 0,
        patchVersion: 0,
    })
}

pub(super) fn add_view_methods(decl: &mut ClassBuilder) {
    if !is_supported() {
        return;
    }
    // SAFETY: The function signatures match the selectors' Objective-C signatures.
    unsafe {
        decl.add_method(
            sel!(cornerConfiguration),
            corner_configuration as extern "C" fn(_, Sel) -> *mut AnyObject,
        );
        decl.add_method(
            sel!(viewDidChangeEffectiveCornerRadii),
            view_did_change_effective_corner_radii as extern "C" fn(_, Sel),
        );
    }
}

/// Call this without the window state locked, since AppKit can call back into the view.
pub(super) fn insets(view: &NSView) -> WindowInsets {
    WindowInsets {
        corner_radii: corner_radii(view),
        ..WindowInsets::default()
    }
}

fn corner_radii(view: &NSView) -> Corners<Pixels> {
    if !is_supported() {
        return Corners::default();
    }
    // SAFETY: AppKit declares these properties with these types from macOS 27.
    let radii: Corners<f64> = unsafe {
        let radii: Option<Retained<AnyObject>> = msg_send![view, effectiveCornerRadii];
        let Some(radii) = radii else {
            return Corners::default();
        };
        Corners {
            top_left: msg_send![&*radii, topLeft],
            top_right: msg_send![&*radii, topRight],
            bottom_right: msg_send![&*radii, bottomRight],
            bottom_left: msg_send![&*radii, bottomLeft],
        }
    };
    radii.map(|&radius| radius.into())
}

/// AppKit only resolves the radii from this. It doesn't clip the view's layer.
extern "C" fn corner_configuration(_: &NSView, _: Sel) -> *mut AnyObject {
    // SAFETY: AppKit declares both as class methods returning an object from macOS 27,
    // and `add_view_methods` adds this method on no earlier version.
    unsafe {
        let radius: *mut AnyObject =
            msg_send![class!(NSViewCornerRadius), containerConcentricRadius];
        msg_send![class!(NSViewCornerConfiguration), configurationWithRadius: radius]
    }
}

/// AppKit can send this while GPUI holds the state's lock, such as while it resizes the
/// view, so this can't lock the state to reach its executor.
extern "C" fn view_did_change_effective_corner_radii(view: &NSView, _: Sel) {
    // SAFETY: `view` is a GPUI view, whose ivar holds the window state while it is set.
    if unsafe { window_state_if_set(view) }.is_none() {
        return;
    }
    let view = MainThreadBound::new(view.retain(), view.mtm());
    DispatchQueue::main().exec_async(move || {
        let mtm = MainThreadMarker::new().expect("the main queue runs on the main thread");
        report_change(&view.into_inner(mtm));
    });
}

fn report_change(view: &NSView) {
    // SAFETY: As in `view_did_change_effective_corner_radii`, which queued this.
    let Some(state) = (unsafe { window_state_if_set(view) }) else {
        return;
    };
    let callback = state.lock().insets_changed_callback.take();
    if let Some(mut callback) = callback {
        callback(insets(view));
        state.lock().insets_changed_callback = Some(callback);
    }
}
