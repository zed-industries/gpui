use crate::{
    test,
    transition::{change_bounds, open_managed_window},
};

use gpui::{AsyncApp, Bounds, EmptyView, Pixels, WindowBounds, WindowHandle};
use libtest_mimic::Completion;

// AppKit requires completion notifications before reversing a transition.
#[cfg(not(target_os = "macos"))]
#[test(window_manager)]
async fn fullscreen_restores_windowed_bounds(cx: &mut AsyncApp) {
    let handle = open_managed_window(cx).await;
    let initial = handle.update(cx, |_, window, _| window.bounds()).unwrap();
    for entering in [true, false] {
        let before = handle.update(cx, |_, window, _| window.bounds()).unwrap();
        change_bounds(
            handle,
            |window| window.toggle_fullscreen(),
            move |window| {
                let frame = window.bounds();
                (window.is_fullscreen() == entering && frame.size != before.size).then_some(())
            },
            cx,
        )
        .await;
        let (fullscreen, frame, saved) = handle
            .update(cx, |_, window, _| {
                (
                    window.is_fullscreen(),
                    window.bounds(),
                    window.window_bounds(),
                )
            })
            .unwrap();
        assert_eq!(fullscreen, entering);
        if entering {
            assert_ne!(frame.size, initial.size);
            // A Wayland configure precedes presentation. Let the compositor
            // receive the fullscreen buffer before reversing the transition.
            crate::transition::wait_for_wayland_presentation(handle, cx).await;
            // X11 reports current geometry, not the WM's private restore frame.
            if cx.update(|cx| cx.compositor_name() != "X11") {
                let WindowBounds::Fullscreen(restore) = saved else {
                    panic!("expected fullscreen restore bounds, got {saved:?}");
                };
                assert_eq!(restore.size, initial.size);
                #[cfg(target_os = "windows")]
                assert_eq!(restore.origin, initial.origin);
            }
            handle
                .update(cx, |_, window, _| window.set_bounds(initial, None))
                .unwrap();
            cx.foreground_executor().spawn(async {}).await;
            assert_eq!(
                handle.update(cx, |_, window, _| window.bounds()).unwrap(),
                frame
            );
        } else {
            assert_eq!(frame.size, initial.size);
            #[cfg(target_os = "windows")]
            assert_eq!(frame.origin, initial.origin);
            assert_eq!(saved, WindowBounds::Windowed(frame));
        }
    }
}

/// `WindowOptions::display_id` on Wayland, where only a fullscreen request can name an output.
/// The cases use every display as the requested one, so at least one isn't Sway's own choice.
mod requested_display {
    use super::{
        AsyncApp, Bounds, Completion, EmptyView, Pixels, WindowBounds, WindowHandle, change_bounds,
        test,
    };
    use crate::{
        desktop::window_options,
        transition::{open_with_options, wait_for_wayland_presentation},
    };
    use futures::channel::oneshot;
    use gpui::{App, DisplayId, Window, WindowOptions};

    const SKIPPED: &str = "Only the Wayland test desktop have several displays";

    fn displays(cx: &mut AsyncApp) -> Vec<DisplayId> {
        let displays: Vec<_> =
            cx.update(|cx| cx.displays().iter().map(|display| display.id()).collect());
        assert!(displays.len() > 1, "expected several displays");
        displays
    }

    fn current_display(window: &Window, cx: &App) -> Option<DisplayId> {
        window.display(cx).map(|display| display.id())
    }

    async fn open_on(
        display_id: DisplayId,
        bounds: fn(Bounds<Pixels>) -> WindowBounds,
        cx: &mut AsyncApp,
    ) -> WindowHandle<EmptyView> {
        let options = window_options();
        open_with_options(
            WindowOptions {
                window_bounds: options
                    .window_bounds
                    .map(|window_bounds| bounds(window_bounds.get_bounds())),
                display_id: Some(display_id),
                ..options
            },
            cx,
        )
        .await
    }

    async fn toggle_fullscreen(
        handle: WindowHandle<EmptyView>,
        cx: &mut AsyncApp,
    ) -> Option<DisplayId> {
        let entering = !handle
            .update(cx, |_, window, _| window.is_fullscreen())
            .unwrap();
        change_bounds(
            handle,
            |window| window.toggle_fullscreen(),
            move |window| (window.is_fullscreen() == entering).then_some(()),
            cx,
        )
        .await;
        wait_for_wayland_presentation(handle, cx).await;
        handle
            .update(cx, |_, window, cx| current_display(window, cx))
            .unwrap()
    }

    /// Asks Sway to move the window, as a user would.
    async fn move_to_next_display(
        handle: WindowHandle<EmptyView>,
        cx: &mut AsyncApp,
    ) -> Option<DisplayId> {
        let (send, moved) = oneshot::channel();
        let _subscription = handle
            .update(cx, |_, window, cx| {
                let before = current_display(window, cx);
                let mut send = Some(send);
                cx.observe_window_display(window, move |_, window, cx| {
                    let display = current_display(window, cx);
                    if display != before
                        && let Some(send) = send.take()
                    {
                        let _ = send.send(display);
                    }
                })
            })
            .unwrap();
        let output = async_process::Command::new("swaymsg")
            .arg(r#"[app_id="^gpui-native-test$"] move container to output right"#)
            .output()
            .await
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        moved.await.unwrap()
    }

    #[test(window_manager)]
    async fn applies_to_a_window_opened_fullscreen(cx: &mut AsyncApp) -> Completion {
        if cx.update(|cx| cx.compositor_name() != "Wayland") {
            return Completion::ignored_with(SKIPPED);
        }
        for requested in displays(cx) {
            let handle = open_on(requested, WindowBounds::Fullscreen, cx).await;
            let sample = |cx: &mut AsyncApp| {
                handle
                    .update(cx, |_, window, cx| {
                        (window.is_fullscreen(), current_display(window, cx))
                    })
                    .unwrap()
            };
            // Mutter shows the window on its own choice of display for a few frames.
            for _ in 0..10 {
                if sample(cx).1 == Some(requested) {
                    break;
                }
                wait_for_wayland_presentation(handle, cx).await;
            }
            assert_eq!(sample(cx), (true, Some(requested)));
            handle
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        }
        Completion::Completed
    }

    #[test(window_manager)]
    async fn applies_when_an_open_window_enters_fullscreen(cx: &mut AsyncApp) -> Completion {
        if cx.update(|cx| cx.compositor_name() != "Wayland") {
            return Completion::ignored_with(SKIPPED);
        }
        for requested in displays(cx) {
            let handle = open_on(requested, WindowBounds::Windowed, cx).await;
            assert_eq!(toggle_fullscreen(handle, cx).await, Some(requested));
            // The compositor picks where the window goes when it leaves fullscreen.
            // KWin moves it back to its first display.
            let windowed = toggle_fullscreen(handle, cx).await;
            assert_eq!(toggle_fullscreen(handle, cx).await, windowed);
            handle
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        }
        Completion::Completed
    }

    #[test(window_manager)]
    async fn does_not_pull_back_a_moved_window(cx: &mut AsyncApp) -> Completion {
        if cx.update(|cx| cx.compositor_name() != "Wayland") {
            return Completion::ignored_with(SKIPPED);
        }
        for requested in displays(cx) {
            let handle = open_on(requested, WindowBounds::Windowed, cx).await;
            // With three displays, one case stops at a display that isn't the first one
            // or the requested one.
            for _ in 0..2 {
                let moved_to = move_to_next_display(handle, cx).await;
                assert_eq!(toggle_fullscreen(handle, cx).await, moved_to);
                assert_eq!(toggle_fullscreen(handle, cx).await, moved_to);
            }
            handle
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        }
        Completion::Completed
    }
}

async fn maximize(handle: WindowHandle<EmptyView>, cx: &mut AsyncApp) -> Bounds<Pixels> {
    let initial = handle.update(cx, |_, window, _| window.bounds()).unwrap();
    let (frame, saved) = change_bounds(
        handle,
        |window| window.zoom_window(),
        move |window| {
            // X11 may report the WM state before the new geometry.
            (window.is_maximized() && window.bounds().size != initial.size)
                .then(|| (window.bounds(), window.window_bounds()))
        },
        cx,
    )
    .await;
    assert!(frame.size.width > initial.size.width || frame.size.height > initial.size.height);
    cfg_select! {
        target_os = "macos" => assert_eq!(saved, WindowBounds::Windowed(frame)),
        target_os = "windows" => assert_eq!(saved, WindowBounds::Maximized(initial)),
        _ => assert!(matches!(saved, WindowBounds::Maximized(_))),
    }

    initial
}

#[test(window_manager)]
async fn zoom_twice_restores_the_windowed_frame(cx: &mut AsyncApp) -> Completion {
    if std::env::var("GPUI_TEST_COMPOSITOR").as_deref() == Ok("Wayland") {
        return Completion::ignored_with("Sway does not implement xdg_toplevel maximization");
    }

    let handle = open_managed_window(cx).await;
    let initial = maximize(handle, cx).await;
    let restored = change_bounds(
        handle,
        |window| window.zoom_window(),
        move |window| {
            (!window.is_maximized() && window.bounds() == initial).then(|| window.window_bounds())
        },
        cx,
    )
    .await;
    assert_eq!(restored, WindowBounds::Windowed(initial));
    Completion::Completed
}

#[cfg(not(target_os = "macos"))]
mod minimization {
    use super::{
        AsyncApp, Completion, EmptyView, WindowHandle, maximize, open_managed_window, test,
    };
    use crate::transition::wait_for_visibility;
    use futures::channel::oneshot;
    use gpui::WindowVisibility;
    async fn minimize(handle: WindowHandle<EmptyView>, cx: &mut AsyncApp) {
        handle
            .update(cx, |_, window, _| window.minimize_window())
            .unwrap();
        wait_for_visibility(handle, WindowVisibility::Hidden, cx).await;
    }

    async fn minimize_and_reactivate(handle: WindowHandle<EmptyView>, cx: &mut AsyncApp) {
        let (initial, was_maximized) = handle
            .update(cx, |_, window, _| (window.bounds(), window.is_maximized()))
            .unwrap();
        minimize(handle, cx).await;
        handle
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        // The OS may deny foreground focus. Check presentation, not focus stealing.
        wait_for_visibility(handle, WindowVisibility::Visible, cx).await;
        let (send, frame) = oneshot::channel();
        handle
            .update(cx, |_, window, _| {
                window.on_next_frame(move |window, _| {
                    let _ = send.send((window.bounds(), window.is_maximized()));
                });
            })
            .unwrap();
        let (restored, maximized) = frame.await.unwrap();
        assert_eq!(restored, initial);
        assert_eq!(maximized, was_maximized);
    }

    #[test(window_manager)]
    async fn activation_restores_a_minimized_window_and_resumes_frames(
        cx: &mut AsyncApp,
    ) -> Completion {
        if cx.update(|cx| cx.compositor_name() == "Wayland") {
            return Completion::ignored_with(
                "Wayland has no minimized-state acknowledgement or unminimize request",
            );
        }
        let handle = open_managed_window(cx).await;
        minimize_and_reactivate(handle, cx).await;
        maximize(handle, cx).await;
        minimize_and_reactivate(handle, cx).await;
        Completion::Completed
    }

    #[test(window_manager)]
    async fn closing_a_minimized_window_releases_its_root(cx: &mut AsyncApp) -> Completion {
        if cx.update(|cx| cx.compositor_name() == "Wayland") {
            return Completion::ignored_with("Wayland has no minimized-state acknowledgement");
        }
        let handle = open_managed_window(cx).await;
        minimize(handle, cx).await;
        let root = handle
            .update(cx, |_, window, cx| {
                window.remove_window();
                cx.weak_entity()
            })
            .unwrap();
        assert!(root.upgrade().is_none());
        Completion::Completed
    }
}
