//! How the views apps attach with `NativeView` follow the frames GPUI presents.
use crate::test;
use futures::{StreamExt, channel::mpsc};
use gpui::{AsyncApp, NativeView, Window, WindowKind, WindowOptions, div, prelude::*};
use objc2::{
    DefinedClass as _, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained,
};
use objc2_app_kit::NSView;
use std::ptr::NonNull;

define_class!(
    /// Reports when AppKit hides and shows it.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = mpsc::UnboundedSender<Event>]
    struct ReportingView;

    impl ReportingView {
        #[unsafe(method(viewDidHide))]
        fn view_did_hide(&self) {
            self.ivars().unbounded_send(Event::Hidden).ok();
        }

        #[unsafe(method(viewDidUnhide))]
        fn view_did_unhide(&self) {
            self.ivars().unbounded_send(Event::Shown).ok();
        }
    }
);

#[derive(Debug, PartialEq)]
enum Event {
    Shown,
    Hidden,
    /// GPUI has drawn a frame without the view.
    DrawnWithout,
}

struct Example {
    native_view: NativeView,
    shown: bool,
    events: mpsc::UnboundedSender<Event>,
}

impl Render for Example {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.shown {
            // Runs once the draw that this render is part of has returned.
            let events = self.events.clone();
            cx.spawn(async move |_, _| events.unbounded_send(Event::DrawnWithout).ok())
                .detach();
        }
        div()
            .size_full()
            .when(self.shown, |this| this.child(self.native_view.clone()))
    }
}

/// Hidden while the frame without it is drawn, the view would go first, and the
/// frame before would show the window through its opening.
#[test(window_manager)]
async fn a_view_stays_until_the_frame_without_it_is_presented(cx: &mut AsyncApp) {
    let (events, mut received) = mpsc::unbounded();
    let options = WindowOptions {
        show: true,
        // Above other apps' windows, because a covered window draws no frames.
        kind: WindowKind::PopUp,
        ..crate::desktop::window_options()
    };
    let handle = cx
        .open_window(options, move |window, cx| {
            let main = MainThreadMarker::new().expect("windows open on the main thread");
            let view = ReportingView::alloc(main).set_ivars(events.clone());
            // SAFETY: `init` is `NSView`'s initializer.
            let view: Retained<ReportingView> = unsafe { msg_send![super(view), init] };
            // SAFETY: The view is a live `NSView` in no other view hierarchy.
            let native_view =
                unsafe { NativeView::new(NonNull::from(&*view).cast(), window, cx) }.unwrap();
            cx.new(|_| Example {
                native_view,
                shown: true,
                events,
            })
        })
        .await
        .unwrap();
    while received.next().await.unwrap() != Event::Shown {}

    handle
        .update(cx, |example, _, cx| {
            example.shown = false;
            cx.notify();
        })
        .unwrap();
    assert_eq!(received.next().await, Some(Event::DrawnWithout));
    assert_eq!(received.next().await, Some(Event::Hidden));
}
