//! Ask AppKit the questions assistive technology asks, rather than reading
//! the tree GPUI builds.
use crate::{desktop::window_options, macos::native_view, test};
use futures::channel::oneshot;
use gpui::{
    AsyncApp, Entity, FocusHandle, NativeView, Role, Window, WindowHandle, WindowOptions, div,
    prelude::*,
};
use objc2::{
    class, msg_send,
    rc::{Allocated, Retained},
    runtime::{AnyObject, Sel},
    sel,
};
use objc2_app_kit::NSView;
use objc2_foundation::{NSArray, NSPoint, NSString};
use std::ptr::NonNull;

const TEXT_FIELD: &str = "AXTextField";

struct Field {
    focus: FocusHandle,
}

impl Render for Field {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("field")
            .role(Role::TextInput)
            .aria_label("Name")
            .track_focus(&self.focus)
            .size_full()
    }
}

async fn field_window(options: WindowOptions, cx: &mut AsyncApp) -> WindowHandle<Field> {
    cx.open_window(options, |window, cx| {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        cx.new(|_| Field { focus })
    })
    .await
    .unwrap()
}

/// AppKit's proxies for a window's own controls answer few questions.
fn answers(element: &AnyObject, question: Sel) -> bool {
    // SAFETY: Accessibility elements are `NSObject`s.
    unsafe { msg_send![element, respondsToSelector: question] }
}

fn role(element: &AnyObject) -> Option<String> {
    if !answers(element, sel!(accessibilityRole)) {
        return None;
    }
    // SAFETY: The element implements the method, which returns a string.
    let role: Option<Retained<NSString>> = unsafe { msg_send![element, accessibilityRole] };
    role.map(|role| role.to_string())
}

fn children(element: &AnyObject) -> Vec<Retained<AnyObject>> {
    if !answers(element, sel!(accessibilityChildren)) {
        return Vec::new();
    }
    // SAFETY: The element implements the method, which returns an array.
    let children: Option<Retained<NSArray>> = unsafe { msg_send![element, accessibilityChildren] };
    children.map_or_else(Vec::new, |children| children.to_vec())
}

fn contains_role(element: &AnyObject, wanted: &str) -> bool {
    role(element).as_deref() == Some(wanted)
        || children(element)
            .iter()
            .any(|child| contains_role(child, wanted))
}

/// Activates accessibility as a screen reader does, by asking for the window's
/// children, and draws the frame that then describes them.
fn activate_accessibility<V: Render>(
    handle: WindowHandle<V>,
    cx: &mut AsyncApp,
) -> Retained<NSView> {
    // AppKit calls back into GPUI synchronously. Release the app borrow first.
    let view = handle
        .update(cx, |_, window, _| native_view(window))
        .unwrap();
    children(&view.window().unwrap());
    draw(handle, cx);
    view
}

fn draw<V: Render>(handle: WindowHandle<V>, cx: &mut AsyncApp) {
    // Drawing updates the root view, which `WindowHandle::update` already borrows.
    cx.update_window(handle.into(), |_, window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    })
    .unwrap();
}

#[test]
async fn window_exposes_the_accessibility_tree(cx: &mut AsyncApp) {
    let handle = field_window(window_options(), cx).await;
    let view = activate_accessibility(handle, cx);
    assert!(contains_role(&view.window().unwrap(), TEXT_FIELD));
}

struct FieldAboveSlider {
    field: Entity<Field>,
    slider: NativeView,
}

impl Render for FieldAboveSlider {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .child(div().h_1_2().child(self.field.clone()))
            .child(div().h_1_2().child(self.slider.clone()))
    }
}

async fn next_frame<V: Render>(handle: WindowHandle<V>, cx: &mut AsyncApp) {
    let (send, frame) = oneshot::channel();
    handle
        .update(cx, |_, window, _| {
            window.on_next_frame(move |_, _| {
                let _ = send.send(());
            });
        })
        .unwrap();
    frame.await.unwrap();
}

#[test]
async fn window_exposes_embedded_native_views(cx: &mut AsyncApp) {
    // A window has no slider of its own, unlike a button.
    // SAFETY: `NSSlider` is an `NSView`, and native tests run on the main thread.
    let slider: Retained<NSView> = unsafe {
        let slider: Allocated<NSView> = msg_send![class!(NSSlider), alloc];
        msg_send![slider, init]
    };
    let embedded = slider.clone();
    let handle = cx
        .open_window(window_options(), move |window, cx| {
            // SAFETY: The slider is a live `NSView` in no view hierarchy.
            let slider =
                unsafe { NativeView::new(NonNull::from(&*embedded).cast(), window, cx) }.unwrap();
            let focus = cx.focus_handle();
            let field = cx.new(|_| Field { focus });
            cx.new(|_| FieldAboveSlider { field, slider })
        })
        .await
        .unwrap();
    let view = activate_accessibility(handle, cx);
    // GPUI shows an embedded view when it presents a frame that contains it.
    while slider.isHiddenOrHasHiddenAncestor() {
        next_frame(handle, cx).await;
    }
    let native = view.window().unwrap();
    assert!(contains_role(&native, "AXSlider"));
    assert!(contains_role(&native, TEXT_FIELD));
}

#[test]
async fn hit_testing_the_window_finds_the_control_at_a_point(cx: &mut AsyncApp) {
    let handle = field_window(window_options(), cx).await;
    let view = activate_accessibility(handle, cx);
    let native = view.window().unwrap();
    let size = view.bounds().size;
    let center = view.convertPoint_toView(NSPoint::new(size.width / 2., size.height / 2.), None);
    let center = native.convertPointToScreen(center);
    // SAFETY: `NSWindow` implements `accessibilityHitTest:`, which takes a screen point.
    let hit: Option<Retained<AnyObject>> =
        unsafe { msg_send![&*native, accessibilityHitTest: center] };
    assert_eq!(hit.as_deref().and_then(role).as_deref(), Some(TEXT_FIELD));
}

/// Waits until `handle` is the key window, which it must be for AppKit to look
/// for the application's focused element in it.
async fn wait_until_active(handle: WindowHandle<Field>, cx: &mut AsyncApp) {
    let (send, active) = oneshot::channel();
    let subscription = handle
        .update(cx, |_, window, cx| {
            if window.is_window_active() {
                return None;
            }
            let mut send = Some(send);
            Some(cx.observe_window_activation(window, move |_, window, _| {
                if window.is_window_active()
                    && let Some(send) = send.take()
                {
                    let _ = send.send(());
                }
            }))
        })
        .unwrap();
    if let Some(_subscription) = subscription {
        active.await.unwrap();
    }
}

fn application_focus() -> Option<String> {
    // SAFETY: Native tests run on the main thread, where the application lives.
    let focused: Option<Retained<AnyObject>> = unsafe {
        let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
        msg_send![&*app, accessibilityFocusedUIElement]
    };
    focused.as_deref().and_then(role)
}

#[test(window_manager)]
async fn application_reports_the_focused_control(cx: &mut AsyncApp) {
    cx.update(|cx| cx.activate(true));
    let options = || WindowOptions {
        show: true,
        focus: true,
        ..window_options()
    };
    // The second window opens in an active application, so AppKit makes it key
    // before GPUI sets up its accessibility.
    for _ in 0..2 {
        let handle = field_window(options(), cx).await;
        wait_until_active(handle, cx).await;
        activate_accessibility(handle, cx);
        assert_eq!(application_focus().as_deref(), Some(TEXT_FIELD));

        handle.update(cx, |_, window, cx| window.blur(cx)).unwrap();
        draw(handle, cx);
        assert_eq!(application_focus().as_deref(), Some("AXWindow"));
    }
}
