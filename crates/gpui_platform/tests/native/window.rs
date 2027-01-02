use std::{cell::Cell, rc::Rc};

use crate::{
    desktop::window_options,
    test,
    transition::{open_window, open_with_options, wait_for_wayland_presentation},
};
use futures::channel::oneshot;
use gpui::{
    AnyWindowHandle, AppContext, AsyncApp, Bounds, Context, Empty, EmptyView, IntoElement, Render,
    TitlebarOptions, Window, WindowBounds, WindowKind, WindowOptions, point,
    popup::{PopupNotSupportedError, PopupOptions},
    px, size,
};
use libtest_mimic::Completion;

#[test]
async fn window_title_round_trip(cx: &mut AsyncApp) {
    let options = WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some("Initial – title".into()),
            ..Default::default()
        }),
        ..window_options()
    };
    let handle = open_with_options(options, cx).await;
    handle
        .update(cx, |_, window, _| {
            assert_eq!(window.window_title(), "Initial – title");
            for title in ["Updated 🦀", ""] {
                window.set_window_title(title);
                assert_eq!(window.window_title(), title);
            }
        })
        .unwrap();
}

#[test]
async fn closing_during_resize_does_not_target_a_replacement(cx: &mut AsyncApp) {
    let old = open_window(cx).await;
    let (send, resized) = oneshot::channel();
    old.update(cx, |_, window, cx| {
        let mut send = Some(send);
        cx.observe_window_bounds(window, move |_, _, _| {
            if let Some(send) = send.take() {
                let _ = send.send(());
            }
        })
        .detach();
        window.resize(size(px(520.), px(360.)));
        window.remove_window();
    })
    .unwrap();
    let replacement = open_window(cx).await;
    assert!(resized.await.is_err(), "closed window received a resize");
    assert!(
        old.update(cx, |_, window, _| window.remove_window())
            .is_err()
    );
    let id = replacement
        .update(cx, |_, window, _| window.window_handle())
        .unwrap();
    assert_eq!(id, replacement.into());
    assert_ne!(id, old.into());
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

fn popup_options(parent: AnyWindowHandle) -> WindowOptions {
    WindowOptions {
        kind: WindowKind::AnchoredPopup(PopupOptions {
            parent,
            anchor_rect: Bounds::new(point(px(10.), px(10.)), size(px(20.), px(20.))),
            anchor: Default::default(),
            gravity: Default::default(),
            constraint_adjustment: Default::default(),
            offset: Default::default(),
            grab: false,
        }),
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.), px(0.)),
            size(px(120.), px(80.)),
        ))),
        ..window_options()
    }
}

#[test]
async fn closing_a_popup_closes_its_child_popup(cx: &mut AsyncApp) -> Completion {
    let parent = open_window(cx).await;
    let popup = match cx
        .open_window(popup_options(parent.into()), |_, cx| cx.new(|_| EmptyView))
        .await
    {
        Ok(popup) => popup,
        Err(error) if error.is::<PopupNotSupportedError>() => {
            return Completion::ignored_with("requires native anchored popups");
        }
        Err(error) => panic!("opening popup: {error:#}"),
    };
    wait_for_wayland_presentation(popup, cx).await;
    let child = open_with_options(popup_options(popup.into()), cx).await;
    let (send, closed) = oneshot::channel();
    let mut send = Some(send);
    let _subscription = cx.update(|cx| {
        cx.on_window_closed(move |_, id| {
            if id == child.window_id()
                && let Some(send) = send.take()
            {
                let _ = send.send(());
            }
        })
    });
    popup
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    closed.await.unwrap();
    // A connection the compositor dropped for a protocol error can't open a window.
    open_window(cx).await;
    Completion::Completed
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
