use crate::{
    desktop::window_options,
    macos::{native_view, open_window},
    test,
};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    AnyWindowHandle, AppContext, AsyncApp, Bounds, Decorations, EmptyView, Pixels, Point,
    Subscription, WindowBounds, WindowHandle, WindowId, WindowKind, WindowOptions, point,
    popup::{PopupAnchor, PopupConstraintAdjustment, PopupGravity, PopupOptions},
    px, size,
};
use objc2::{MainThreadMarker, class, msg_send, rc::Retained, runtime::AnyObject};
use objc2_app_kit::{NSApplication, NSEvent, NSEventModifierFlags, NSEventType};
use objc2_foundation::{NSNotificationCenter, NSPoint, NSString};

const OFFSET: Point<Pixels> = point(px(40.), px(60.));

async fn open_popup(
    parent: impl Into<AnyWindowHandle>,
    grab: bool,
    show: bool,
    cx: &mut AsyncApp,
) -> WindowHandle<EmptyView> {
    let options = WindowOptions {
        kind: WindowKind::AnchoredPopup(PopupOptions {
            parent: parent.into(),
            anchor_rect: Bounds::new(point(px(40.), px(40.)), size(px(80.), px(20.))),
            anchor: PopupAnchor::BottomLeft,
            gravity: PopupGravity::BottomRight,
            constraint_adjustment: PopupConstraintAdjustment::empty(),
            offset: Point::default(),
            grab,
        }),
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            Point::default(),
            size(px(120.), px(80.)),
        ))),
        titlebar: None,
        show,
        ..window_options()
    };
    cx.open_window(options, |_, cx| cx.new(|_| EmptyView))
        .await
        .unwrap()
}

fn closed_windows(cx: &mut AsyncApp) -> (mpsc::UnboundedReceiver<WindowId>, Subscription) {
    let (send, closed) = mpsc::unbounded();
    let subscription = cx.update(|cx| {
        cx.on_window_closed(move |_, id| {
            let _ = send.unbounded_send(id);
        })
    });
    (closed, subscription)
}

fn bounds_changes(
    handle: WindowHandle<EmptyView>,
    cx: &mut AsyncApp,
) -> (mpsc::UnboundedReceiver<()>, Subscription) {
    let (send, changed) = mpsc::unbounded();
    let subscription = handle
        .update(cx, |_, window, cx| {
            cx.observe_window_bounds(window, move |_, _, _| {
                let _ = send.unbounded_send(());
            })
        })
        .unwrap();
    (changed, subscription)
}

/// Returns the popup's origin relative to its parent's content.
fn offset(
    parent: WindowHandle<EmptyView>,
    popup: WindowHandle<EmptyView>,
    cx: &mut AsyncApp,
) -> Point<Pixels> {
    let content_origin = parent
        .update(cx, |_, window, _| {
            let frame = window.bounds();
            point(
                frame.origin.x,
                frame.origin.y + frame.size.height - window.viewport_size().height,
            )
        })
        .unwrap();
    popup
        .update(cx, |_, window, _| window.bounds().origin)
        .unwrap()
        - content_origin
}

/// A local event monitor only sees events the application takes from its queue.
fn post_press(handle: WindowHandle<EmptyView>, from_top_left: Point<f64>, cx: &mut AsyncApp) {
    let view = handle
        .update(cx, |_, window, _| native_view(window))
        .unwrap();
    let window = view.window().unwrap();
    let location = NSPoint::new(
        from_top_left.x,
        window.frame().size.height - from_top_left.y,
    );
    let application = NSApplication::sharedApplication(MainThreadMarker::new().unwrap());
    for kind in [NSEventType::LeftMouseDown, NSEventType::LeftMouseUp] {
        let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            kind, location, NSEventModifierFlags::empty(), 0., window.windowNumber(), None, 1, 1, 0.,
        ).unwrap();
        application.postEvent_atStart(&event, false);
    }
}

/// Posts the notification the workspace sends when `application` becomes active.
fn post_activation(application: &AnyObject) {
    let name = NSString::from_str("NSWorkspaceDidActivateApplicationNotification");
    let key = NSString::from_str("NSWorkspaceApplicationKey");
    // SAFETY: The receivers are live AppKit objects on the main thread, and the dictionary
    // retains the application.
    unsafe {
        let user_info: Retained<AnyObject> =
            msg_send![class!(NSDictionary), dictionaryWithObject: application, forKey: &*key];
        let workspace: Retained<AnyObject> = msg_send![class!(NSWorkspace), sharedWorkspace];
        let center: Retained<AnyObject> = msg_send![&*workspace, notificationCenter];
        let _: () = msg_send![
            &*center,
            postNotificationName: &*name,
            object: &*workspace,
            userInfo: &*user_info
        ];
    }
}

#[test(window_manager)]
async fn press_on_a_title_bar_closes_a_grabbing_popup(cx: &mut AsyncApp) {
    let parent = open_window(true, cx).await;
    let popup = open_popup(parent, true, true, cx).await;
    let (mut closed, _subscription) = closed_windows(cx);

    post_press(parent, point(180., 8.), cx);
    assert_eq!(
        closed.next().await.unwrap(),
        AnyWindowHandle::from(popup).window_id()
    );
    assert!(parent.update(cx, |_, _, _| ()).is_ok());
}

#[test(window_manager)]
async fn application_switches_close_a_grabbing_popup(cx: &mut AsyncApp) {
    let parent = open_window(true, cx).await;
    let popup = open_popup(parent, true, true, cx).await;
    let (mut closed, _subscription) = closed_windows(cx);
    // SAFETY: This class method takes no arguments.
    let current: Retained<AnyObject> =
        unsafe { msg_send![class!(NSRunningApplication), currentApplication] };

    post_activation(&current);
    cx.foreground_executor().spawn(async {}).await;
    assert!(popup.update(cx, |_, _, _| ()).is_ok());

    post_activation(&NSString::from_str("another application"));
    assert_eq!(
        closed.next().await.unwrap(),
        AnyWindowHandle::from(popup).window_id()
    );

    let popup = open_popup(parent, true, true, cx).await;
    let name = NSString::from_str("NSApplicationDidResignActiveNotification");
    // SAFETY: Observers of this notification don't read its object or user info.
    unsafe { NSNotificationCenter::defaultCenter().postNotificationName_object(&name, None) };
    assert_eq!(
        closed.next().await.unwrap(),
        AnyWindowHandle::from(popup).window_id()
    );
}

#[test(window_manager)]
async fn shown_popup_keeps_its_place_in_a_moved_and_resized_parent(cx: &mut AsyncApp) {
    let parent = open_window(true, cx).await;
    let popup = open_popup(parent, false, true, cx).await;
    let decorations = popup
        .update(cx, |_, window, _| window.window_decorations())
        .unwrap();
    assert!(matches!(decorations, Decorations::Client { .. }));
    assert_eq!(offset(parent, popup, cx), OFFSET);

    let (mut changed, _subscription) = bounds_changes(parent, cx);
    let requested = Bounds::new(point(px(90.), px(110.)), size(px(520.), px(360.)));
    parent
        .update(cx, |_, window, _| window.set_bounds(requested, None))
        .unwrap();
    while parent.update(cx, |_, window, _| window.bounds()).unwrap() != requested {
        changed.next().await.unwrap();
    }
    cx.foreground_executor().spawn(async {}).await;
    assert_eq!(offset(parent, popup, cx), OFFSET);
}

#[test(window_manager)]
async fn popup_shown_later_is_placed_in_its_moved_parent(cx: &mut AsyncApp) {
    let parent = open_window(true, cx).await;
    let popup = open_popup(parent, false, false, cx).await;

    let (mut changed, _subscription) = bounds_changes(parent, cx);
    let frame = parent.update(cx, |_, window, _| window.bounds()).unwrap();
    let moved = Bounds::new(frame.origin + point(px(70.), px(50.)), frame.size);
    parent
        .update(cx, |_, window, _| window.set_bounds(moved, None))
        .unwrap();
    while parent.update(cx, |_, window, _| window.bounds()).unwrap() != moved {
        changed.next().await.unwrap();
    }
    assert_ne!(offset(parent, popup, cx), OFFSET);

    let (mut changed, _subscription) = bounds_changes(popup, cx);
    popup
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    while offset(parent, popup, cx) != OFFSET {
        changed.next().await.unwrap();
    }
}
