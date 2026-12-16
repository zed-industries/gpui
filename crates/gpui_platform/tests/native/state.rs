use crate::{
    test,
    transition::{change_bounds, open_managed_window},
};
use gpui::{AsyncApp, WindowBounds};
use libtest_mimic::Completion;

#[test(window_manager)]
async fn fullscreen_restores_windowed_bounds(cx: &mut AsyncApp) {
    let handle = open_managed_window(cx).await;
    let initial = handle.update(cx, |_, window, _| window.bounds()).unwrap();
    for entering in [true, false] {
        cfg_select! {
            target_os = "macos" => {
                // SAFETY: Both notification names are available on every supported macOS.
                let name = unsafe {
                    if entering {
                        objc2_app_kit::NSWindowDidEnterFullScreenNotification
                    } else {
                        objc2_app_kit::NSWindowDidExitFullScreenNotification
                    }
                };
                crate::macos::change_and_wait(handle, name, |window| window.toggle_fullscreen(), cx).await;
            }
            _ => {
                change_bounds(
                    handle,
                    |window| window.toggle_fullscreen(),
                    move |window| {
                        let resized = window.bounds().size != initial.size;
                        (window.is_fullscreen() == entering && resized == entering).then_some(())
                    },
                    cx,
                ).await;
            }
        }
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
            // X11 reports current geometry, not the WM's private restore frame.
            if cx.update(|cx| cx.compositor_name() != "X11") {
                let WindowBounds::Fullscreen(restore) = saved else {
                    panic!("expected fullscreen restore bounds, got {saved:?}");
                };
                assert_eq!(restore.size, initial.size);
                #[cfg(any(target_os = "macos", target_os = "windows"))]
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
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            assert_eq!(frame.origin, initial.origin);
            assert_eq!(saved, WindowBounds::Windowed(frame));
        }
    }
}

#[test(window_manager)]
async fn zoom_twice_restores_the_windowed_frame(cx: &mut AsyncApp) -> Completion {
    if std::env::var("GPUI_SMOKE_COMPOSITOR").as_deref() == Ok("Wayland") {
        return Completion::ignored_with("Sway does not implement xdg_toplevel maximization");
    }

    let handle = open_managed_window(cx).await;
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
