use std::{cell::Cell, rc::Rc};

use crate::test;
use futures::channel::oneshot;
use gpui::{
    AnyWindowHandle, AppContext, AsyncApp, Bounds, Context, Empty, EmptyView, IntoElement, Pixels,
    Render, Size, Window, WindowBounds, WindowHandle, WindowOptions, point, px, size,
};

pub(crate) fn window_options() -> WindowOptions {
    WindowOptions {
        app_id: Some("gpui-native-test".into()),
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(40.), px(40.)),
            size(px(360.), px(240.)),
        ))),
        show: cfg!(any(target_os = "linux", target_os = "freebsd")),
        focus: false,
        ..Default::default()
    }
}

pub(crate) async fn open_window(cx: &mut AsyncApp) -> WindowHandle<EmptyView> {
    open_with_options(window_options(), cx).await
}

pub(crate) async fn open_with_options(
    options: WindowOptions,
    cx: &mut AsyncApp,
) -> WindowHandle<EmptyView> {
    let handle = cx
        .open_window(options, |_, cx| cx.new(|_| EmptyView))
        .await
        .unwrap();
    // Wayland's first configure can overwrite an early resize. The first
    // callback precedes presentation; the next one follows the initial map.
    if cx.update(|cx| cx.compositor_name() == "Wayland") {
        let (send, mapped) = oneshot::channel();
        handle
            .update(cx, |_, window, _| {
                window.on_next_frame(move |window, _| {
                    window.on_next_frame(move |_, _| {
                        let _ = send.send(());
                    });
                });
            })
            .unwrap();
        mapped.await.unwrap();
    }
    handle
}

#[test]
async fn explicit_size_applies_to_the_initial_frame(cx: &mut AsyncApp) {
    let options = window_options();
    let requested = options.window_bounds.unwrap().get_bounds().size;
    let (send, initial) = oneshot::channel();
    cx.open_window(options, move |window, cx| {
        // Inspect the frame before a window manager can reconfigure it. A native
        // title bar can make the viewport smaller than the requested frame.
        let scale = window.scale_factor();
        send.send((window.bounds().size, scale)).unwrap();
        cx.new(|_| EmptyView)
    })
    .await
    .unwrap();
    let (actual, scale) = initial.await.unwrap();
    assert_eq!(
        actual.to_device_pixels(scale),
        requested.to_device_pixels(scale)
    );
}

#[test]
async fn windowed_bounds_describe_the_open_frame(cx: &mut AsyncApp) {
    let handle = open_window(cx).await;
    let (frame, restore, viewport) = handle
        .update(cx, |_, window, _| {
            (
                window.bounds(),
                window.window_bounds(),
                window.viewport_size(),
            )
        })
        .unwrap();
    // The compositor controls placement, and the frame may include native decorations.
    assert_eq!(restore, WindowBounds::Windowed(frame));
    assert!(viewport.width > px(0.) && viewport.height > px(0.));
    assert!(frame.size.width >= viewport.width && frame.size.height >= viewport.height);
}

#[test]
async fn closing_one_window_keeps_the_other_usable(cx: &mut AsyncApp) {
    let first = AnyWindowHandle::from(open_window(cx).await);
    let second = AnyWindowHandle::from(open_window(cx).await);
    assert_ne!(first, second);
    let (send, closed) = oneshot::channel();
    let mut send = Some(send);
    let _subscription = cx.update(|cx| {
        cx.on_window_closed(move |_, id| {
            if let Some(send) = send.take() {
                let _ = send.send(id);
            }
        })
    });
    first
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    assert_eq!(cx.update(|cx| cx.windows()), vec![second]);
    assert_eq!(closed.await.unwrap(), first.window_id());
    assert!(first.update(cx, |_, _, _| ()).is_err());
    let viewport = second
        .update(cx, |_, window, _| window.viewport_size())
        .unwrap();
    assert!(viewport.width > px(0.) && viewport.height > px(0.));
}

async fn resize_and_wait(
    handle: WindowHandle<EmptyView>,
    sizes: &[Size<Pixels>],
    cx: &mut AsyncApp,
) {
    let (send, resized) = oneshot::channel();
    let requested = *sizes.last().unwrap();
    let _subscription = handle
        .update(cx, |_, window, cx| {
            let mut send = Some(send);
            let subscription = cx.observe_window_bounds(window, move |_, window, _| {
                // A compositor can deliver an initial configure or move before our resize.
                let scale = window.scale_factor();
                if window.viewport_size().to_device_pixels(scale)
                    == requested.to_device_pixels(scale)
                    && let Some(send) = send.take()
                {
                    let _ = send.send((window.bounds(), window.window_bounds()));
                }
            });
            for &size in sizes {
                window.resize(size);
            }
            subscription
        })
        .unwrap();
    let (frame, restore) = resized.await.unwrap();
    assert_eq!(restore, WindowBounds::Windowed(frame));
    // A later notification in the same dispatch must not restore a stale size.
    let (actual, scale) = handle
        .update(cx, |_, window, _| {
            (window.viewport_size(), window.scale_factor())
        })
        .unwrap();
    assert_eq!(
        actual.to_device_pixels(scale),
        requested.to_device_pixels(scale)
    );
}

#[test]
async fn resize_updates_viewport(cx: &mut AsyncApp) {
    let handle = open_window(cx).await;
    resize_and_wait(handle, &[size(px(480.), px(320.))], cx).await;
}

#[test]
async fn successive_resize_bursts_apply_the_last_request(cx: &mut AsyncApp) {
    let handle = open_window(cx).await;
    // Backends can coalesce intermediate sizes. Wait for each burst to finish
    // before reversing direction on the same window.
    let mut sizes = [
        size(px(400.), px(280.)),
        size(px(480.), px(320.)),
        size(px(560.), px(400.)),
    ];
    resize_and_wait(handle, &sizes, cx).await;
    sizes.reverse();
    resize_and_wait(handle, &sizes, cx).await;
}

#[test]
async fn closing_discards_pending_frame_callbacks(cx: &mut AsyncApp) {
    let handle = open_window(cx).await;
    let (send, callback) = oneshot::channel();
    handle
        .update(cx, |_, window, _| {
            window.on_next_frame(move |_, _| {
                let _ = send.send(());
            });
            window.remove_window();
        })
        .unwrap();
    // Cancellation proves the callback was dropped, not just delayed.
    assert!(callback.await.is_err());
}

#[test]
async fn closing_releases_the_root_and_window_text_system(cx: &mut AsyncApp) {
    let handle = open_window(cx).await;
    let (root, text_system) = handle
        .update(cx, |_, window, cx| {
            (cx.weak_entity(), Rc::downgrade(window.text_system()))
        })
        .unwrap();
    assert!(root.upgrade().is_some());
    assert!(text_system.upgrade().is_some());
    handle
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    assert!(root.upgrade().is_none());
    assert!(text_system.upgrade().is_none());
}

struct CountRenders(Rc<Cell<usize>>);

impl Render for CountRenders {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.0.set(self.0.get() + 1);
        Empty
    }
}

#[test]
async fn refresh_in_a_frame_redraws_before_the_follow_up(cx: &mut AsyncApp) {
    let (send, redrawn) = oneshot::channel();
    // Use a non-focusing popup so other windows don't occlude the frame source.
    let options = WindowOptions {
        show: true,
        kind: gpui::WindowKind::PopUp,
        ..window_options()
    };
    let handle = cx
        .open_window(options, |_, cx| cx.new(|_| CountRenders(Rc::default())))
        .await
        .unwrap();
    handle
        .update(cx, |view, window, _| {
            let renders = view.0.clone();
            window.on_next_frame(move |window, _| {
                let before = renders.get();
                window.refresh();
                window.on_next_frame(move |_, _| {
                    let _ = send.send((before, renders.get()));
                });
            });
        })
        .unwrap();
    let (before, after) = redrawn.await.unwrap();
    assert!(after > before, "refresh did not redraw the root view");
}
