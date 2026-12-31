use crate::{
    desktop::window_options,
    test,
    transition::{change_bounds, open_window},
};
use futures::{
    StreamExt as _,
    channel::{mpsc, oneshot},
};
use gpui::{
    AnyWindowHandle, AppContext, AsyncApp, Bounds, EmptyView, Pixels, Point, Size, WindowBounds,
    WindowHandle, WindowKind, WindowOptions, point,
    popup::{PopupAnchor, PopupConstraintAdjustment, PopupGravity, PopupOptions},
    px, size,
};

const ANCHOR_RECT: Bounds<Pixels> = Bounds {
    origin: point(px(120.), px(100.)),
    size: size(px(80.), px(20.)),
};

fn popup_options(popup: PopupOptions, size: Size<Pixels>) -> WindowOptions {
    WindowOptions {
        kind: WindowKind::AnchoredPopup(popup),
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(Point::default(), size))),
        titlebar: None,
        ..window_options()
    }
}

fn dropdown(parent: impl Into<AnyWindowHandle>, grab: bool) -> PopupOptions {
    PopupOptions {
        parent: parent.into(),
        anchor_rect: ANCHOR_RECT,
        anchor: PopupAnchor::BottomLeft,
        gravity: PopupGravity::BottomRight,
        constraint_adjustment: PopupConstraintAdjustment::empty(),
        offset: point(px(0.), px(4.)),
        grab,
    }
}

async fn open_popup(
    popup: PopupOptions,
    size: Size<Pixels>,
    cx: &mut AsyncApp,
) -> anyhow::Result<WindowHandle<EmptyView>> {
    cx.open_window(popup_options(popup, size), |_, cx| cx.new(|_| EmptyView))
        .await
}

/// Origin of the window's content in `Window::bounds` coordinates. The frame's left, right, and
/// bottom borders have the same width.
fn content_origin(handle: WindowHandle<EmptyView>, cx: &mut AsyncApp) -> Point<Pixels> {
    handle
        .update(cx, |_, window, _| {
            let frame = window.bounds();
            let viewport = window.viewport_size();
            let border = (frame.size.width - viewport.width) / 2.;
            point(
                frame.origin.x + border,
                frame.origin.y + frame.size.height - border - viewport.height,
            )
        })
        .unwrap()
}

fn bounds(handle: WindowHandle<EmptyView>, cx: &mut AsyncApp) -> Bounds<Pixels> {
    handle.update(cx, |_, window, _| window.bounds()).unwrap()
}

#[test]
async fn popup_opens_at_its_anchor(cx: &mut AsyncApp) {
    let parent = open_window(cx).await;
    let popup = open_popup(dropdown(parent, false), size(px(160.), px(90.)), cx)
        .await
        .unwrap();
    assert_eq!(
        bounds(popup, cx),
        Bounds::new(
            content_origin(parent, cx) + point(px(120.), px(124.)),
            size(px(160.), px(90.))
        )
    );
}

#[test]
async fn resizing_a_popup_places_it_again(cx: &mut AsyncApp) {
    let parent = open_window(cx).await;
    let options = PopupOptions {
        anchor: PopupAnchor::TopLeft,
        gravity: PopupGravity::TopLeft,
        offset: Point::default(),
        ..dropdown(parent, false)
    };
    let popup = open_popup(options, size(px(60.), px(40.)), cx)
        .await
        .unwrap();
    let content_origin = content_origin(parent, cx);
    assert_eq!(
        bounds(popup, cx).origin,
        content_origin + point(px(60.), px(60.))
    );

    let resized = size(px(100.), px(70.));
    let placed = change_bounds(
        popup,
        |window| window.resize(resized),
        move |window| (window.bounds().size == resized).then(|| window.bounds()),
        cx,
    )
    .await;
    assert_eq!(placed.origin, content_origin + point(px(20.), px(30.)));
}

#[test]
async fn popup_follows_its_parent_when_the_parent_is_resized(cx: &mut AsyncApp) {
    let parent = open_window(cx).await;
    let popup = open_popup(dropdown(parent, false), size(px(160.), px(90.)), cx)
        .await
        .unwrap();
    let offset = bounds(popup, cx).origin - content_origin(parent, cx);

    let (send, moved) = oneshot::channel();
    let _subscription = popup
        .update(cx, |_, window, cx| {
            let mut send = Some(send);
            cx.observe_window_bounds(window, move |_, _, _| {
                if let Some(send) = send.take() {
                    let _ = send.send(());
                }
            })
        })
        .unwrap();
    let requested = Bounds::new(point(px(80.), px(90.)), size(px(520.), px(360.)));
    change_bounds(
        parent,
        |window| window.set_bounds(requested, None),
        move |window| (window.bounds() == requested).then_some(()),
        cx,
    )
    .await;
    moved.await.unwrap();
    assert_eq!(
        bounds(popup, cx).origin - content_origin(parent, cx),
        offset
    );
}

#[test]
async fn popup_ignores_window_states(cx: &mut AsyncApp) {
    let parent = open_window(cx).await;
    let requested = size(px(160.), px(90.));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Maximized(Bounds::new(
            Point::default(),
            requested,
        ))),
        ..popup_options(dropdown(parent, false), requested)
    };
    let popup = cx
        .open_window(options, |_, cx| cx.new(|_| EmptyView))
        .await
        .unwrap();
    let placed = bounds(popup, cx);
    assert_eq!(placed.size, requested);

    let resized = size(px(200.), px(120.));
    let (frame, maximized, fullscreen) = change_bounds(
        popup,
        |window| {
            window.toggle_fullscreen();
            window.set_bounds(Bounds::new(point(px(10.), px(10.)), resized), None);
        },
        move |window| {
            (window.bounds().size == resized).then(|| {
                (
                    window.bounds(),
                    window.is_maximized(),
                    window.is_fullscreen(),
                )
            })
        },
        cx,
    )
    .await;
    assert_eq!(frame.origin, placed.origin);
    assert!(!maximized && !fullscreen);
}

#[test]
async fn grabbing_popup_needs_a_grabbing_parent_popup(cx: &mut AsyncApp) {
    let parent = open_window(cx).await;
    let passive = open_popup(dropdown(parent, false), size(px(160.), px(90.)), cx)
        .await
        .unwrap();
    assert!(
        open_popup(dropdown(passive, true), size(px(160.), px(90.)), cx)
            .await
            .is_err()
    );

    let grabbing = open_popup(dropdown(parent, true), size(px(160.), px(90.)), cx)
        .await
        .unwrap();
    open_popup(dropdown(grabbing, true), size(px(160.), px(90.)), cx)
        .await
        .unwrap();
}

#[test]
async fn closing_a_window_closes_its_popups(cx: &mut AsyncApp) {
    let parent = open_window(cx).await;
    let popup = open_popup(dropdown(parent, true), size(px(160.), px(90.)), cx)
        .await
        .unwrap();
    let nested = open_popup(dropdown(popup, true), size(px(160.), px(90.)), cx)
        .await
        .unwrap();
    let sibling = open_popup(dropdown(parent, false), size(px(160.), px(90.)), cx)
        .await
        .unwrap();
    let (send, mut closed) = mpsc::unbounded();
    let _subscription = cx.update(|cx| {
        cx.on_window_closed(move |_, id| {
            let _ = send.unbounded_send(id);
        })
    });
    let id = |handle: WindowHandle<EmptyView>| AnyWindowHandle::from(handle).window_id();

    sibling
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    assert_eq!(closed.next().await.unwrap(), id(sibling));
    assert!(parent.update(cx, |_, _, _| ()).is_ok());
    assert!(popup.update(cx, |_, _, _| ()).is_ok());

    parent
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    let closed = closed.take(3).collect::<Vec<_>>().await;
    assert!(closed.contains(&id(popup)) && closed.contains(&id(nested)));
}
