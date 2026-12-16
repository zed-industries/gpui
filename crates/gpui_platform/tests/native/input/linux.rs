use super::Probe;
use async_process::Command;
use gpui::{AsyncApp, Pixels, Point, WindowHandle};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

fn x11_window<V: gpui::Render + 'static>(handle: WindowHandle<V>, cx: &mut AsyncApp) -> String {
    handle
        .update(cx, |_, window, _| {
            let RawWindowHandle::Xcb(raw) =
                HasWindowHandle::window_handle(window).unwrap().as_raw()
            else {
                panic!("expected an XCB window");
            };
            raw.window.to_string()
        })
        .unwrap()
}

pub(super) async fn press_f8(handle: WindowHandle<Probe>, cx: &mut AsyncApp) {
    press_keys(handle, &["F8"], cx).await;
}

pub(super) async fn compose_acute_e<V: gpui::Render + 'static>(
    handle: WindowHandle<V>,
    cx: &mut AsyncApp,
) {
    press_keys(handle, &["dead_acute", "e"], cx).await;
}

async fn press_keys<V: gpui::Render + 'static>(
    handle: WindowHandle<V>,
    keys: &[&str],
    cx: &mut AsyncApp,
) {
    assert!(crate::runner::isolated_display(cx));
    let status = if cx.update(|cx| cx.compositor_name() == "Wayland") {
        // A headless seat can have no keyboard until wtype creates one. Its
        // stdin command blocks after uploading the keymap. Close the pipe to
        // send keys only once the compositor has focused our window.
        let mut keyboard = Command::new("wtype")
            .arg("-")
            .args(keys.iter().flat_map(|key| ["-k", *key]))
            .stdin(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (send, focused) = futures::channel::oneshot::channel();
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
            focused.await.unwrap();
        }
        drop(keyboard.stdin.take());
        keyboard.status().await
    } else {
        Command::new("xdotool")
            .args(["windowfocus", &x11_window(handle, cx), "key"])
            .args(keys)
            .status()
            .await
    };
    assert!(status.unwrap().success());
}

pub(super) async fn drag<V: gpui::Render + 'static>(
    handle: WindowHandle<V>,
    start: Point<Pixels>,
    end: Point<Pixels>,
    cx: &mut AsyncApp,
) {
    assert!(crate::runner::isolated_display(cx));
    let id = x11_window(handle, cx);
    let scale = handle
        .update(cx, |_, window, _| window.scale_factor())
        .unwrap();
    let mut command = Command::new("xdotool");
    for (position, action) in [(start, "mousedown"), (end, "mouseup")] {
        let p = super::device_point(position, scale);
        command.args([
            "mousemove",
            "--window",
            &id,
            &p.x.to_string(),
            &p.y.to_string(),
            action,
            "1",
        ]);
    }
    assert!(command.status().await.unwrap().success());
}

pub(super) async fn scroll(
    handle: WindowHandle<Probe>,
    position: Point<Pixels>,
    direction: super::Wheel,
    cx: &mut AsyncApp,
) {
    let button = match direction {
        super::Wheel::Up => "4",
        super::Wheel::Down => "5",
        super::Wheel::Left => "6",
        super::Wheel::Right => "7",
    };
    click_button(handle, position, button, cx).await;
}

async fn click_button(
    handle: WindowHandle<Probe>,
    position: Point<Pixels>,
    button: &str,
    cx: &mut AsyncApp,
) {
    assert!(crate::runner::isolated_display(cx));
    let p = handle
        .update(cx, |_, window, _| {
            super::device_point(position, window.scale_factor())
        })
        .unwrap();
    let status = Command::new("xdotool")
        .args([
            "mousemove",
            "--window",
            &x11_window(handle, cx),
            &p.x.to_string(),
            &p.y.to_string(),
            "click",
            button,
        ])
        .status()
        .await
        .unwrap();
    assert!(status.success());
}
