use super::{inspect_window_on, open_on_private_desktop, private_desktop, window_hwnd};
use crate::{WindowsPlatform, util::get_window_long, util::windows_build_number};
use futures::{StreamExt, channel::mpsc};
use gpui::{
    AnyWindowHandle, AppContext, AsyncWindowContext, Bounds, Decorations, Empty, Point,
    TitlebarOptions, WindowBounds, WindowId, WindowKind, WindowOptions, point,
    popup::{PopupAnchor, PopupConstraintAdjustment, PopupGravity, PopupOptions},
    px, size,
};
use std::rc::Rc;
use windows::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
    Graphics::Gdi::ClientToScreen,
    UI::{Input::KeyboardAndMouse::SetActiveWindow, WindowsAndMessaging::*},
};

async fn open_popup(
    cx: &mut AsyncWindowContext,
    parent: AnyWindowHandle,
    grab: bool,
) -> anyhow::Result<(AnyWindowHandle, HWND)> {
    let options = WindowOptions {
        kind: WindowKind::AnchoredPopup(PopupOptions {
            parent,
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
        show: false,
        ..Default::default()
    };
    let handle = cx.open_window(options, |_, cx| cx.new(|_| Empty)).await?;
    let hwnd = handle.update(cx, |_, window, _| window_hwnd(window))?;
    Ok((handle.into(), hwnd))
}

fn window_rect(hwnd: HWND) -> RECT {
    let mut rect = RECT::default();
    // SAFETY: The test's HWND is live on this thread and rect is writable.
    unsafe { GetWindowRect(hwnd, &mut rect) }.unwrap();
    rect
}

fn offset(hwnd: HWND, parent: HWND) -> (i32, i32) {
    let mut origin = POINT::default();
    // SAFETY: The test's HWND is live on this thread and origin is writable.
    unsafe { ClientToScreen(parent, &mut origin) }.unwrap();
    let rect = window_rect(hwnd);
    (rect.left - origin.x, rect.top - origin.y)
}

fn pack(position: POINT) -> LPARAM {
    LPARAM((position.x as u16 as u32 | (position.y as u32) << 16) as isize)
}

fn has_active_frame(hwnd: HWND) -> bool {
    let mut info = WINDOWINFO {
        cbSize: std::mem::size_of::<WINDOWINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: The test's HWND is live on this thread and info is writable.
    unsafe { GetWindowInfo(hwnd, &mut info) }.unwrap();
    info.dwWindowStatus == WS_ACTIVECAPTION.0
}

fn observe_closed(
    cx: &mut AsyncWindowContext,
) -> (gpui::Subscription, mpsc::UnboundedReceiver<WindowId>) {
    let (send, closed) = mpsc::unbounded();
    let subscription = cx
        .update(|_, cx| {
            cx.on_window_closed(move |_, id| {
                let _ = send.unbounded_send(id);
            })
        })
        .unwrap();
    (subscription, closed)
}

#[test]
fn popups_are_owned_tool_windows_that_activate_only_to_grab() -> anyhow::Result<()> {
    let _desktop = private_desktop()?;
    let platform = Rc::new(WindowsPlatform::for_window_tests()?);
    inspect_window_on(
        platform,
        WindowBounds::Windowed,
        None,
        async move |cx, parent, _| {
            let parent_handle = cx.window_handle();
            let (passive, passive_hwnd) = open_popup(cx, parent_handle, false).await?;
            let (grabbing, grabbing_hwnd) = open_popup(cx, parent_handle, true).await?;
            let (_, nested) = open_popup(cx, grabbing, true).await?;

            let expected = [
                (passive_hwnd, parent, MA_NOACTIVATE),
                (grabbing_hwnd, parent, MA_ACTIVATE),
                (nested, grabbing_hwnd, MA_ACTIVATE),
            ];
            for (hwnd, owner, mouse_activation) in expected {
                let ex_style = WINDOW_EX_STYLE(get_window_long(hwnd, GWL_EXSTYLE) as u32);
                anyhow::ensure!(
                    ex_style.contains(WS_EX_TOOLWINDOW) && !ex_style.contains(WS_EX_TOPMOST)
                );
                // SAFETY: The test's HWNDs are live on this thread, and the message carries only
                // values.
                unsafe {
                    anyhow::ensure!(GetWindow(hwnd, GW_OWNER).ok() == Some(owner));
                    let activation = SendMessageW(
                        hwnd,
                        WM_MOUSEACTIVATE,
                        Some(WPARAM(parent.0 as usize)),
                        Some(LPARAM((HTCLIENT | WM_LBUTTONDOWN << 16) as isize)),
                    );
                    anyhow::ensure!(activation.0 == mouse_activation as isize);
                    let rect = window_rect(hwnd);
                    for (x, y) in [
                        (rect.left, rect.top),
                        ((rect.left + rect.right) / 2, rect.top),
                    ] {
                        let hit =
                            SendMessageW(hwnd, WM_NCHITTEST, None, Some(pack(POINT { x, y })));
                        anyhow::ensure!(hit.0 == HTCLIENT as isize);
                    }
                }
            }

            let decorations = passive.update(cx, |_, window, _| window.window_decorations())?;
            anyhow::ensure!(if windows_build_number() >= 22000 {
                decorations == Decorations::Server
            } else {
                matches!(decorations, Decorations::Client { .. })
            });
            Ok(())
        },
    )?
}

/// The private desktop never draws a frame active, so this sends the activation messages
/// Windows sends when a popup takes activation from its parent and loses it.
#[test]
fn a_window_looks_active_while_its_grabbing_popup_is_active() -> anyhow::Result<()> {
    let _desktop = private_desktop()?;
    let platform = Rc::new(WindowsPlatform::for_window_tests()?);
    inspect_window_on(
        platform.clone(),
        WindowBounds::Windowed,
        None,
        async move |cx, parent, _| {
            let (_, popup) = open_popup(cx, cx.window_handle(), true).await?;
            let sibling = open_on_private_desktop(cx, WindowKind::Normal).await?;
            let popup_window = platform.window_for_test(popup).unwrap();
            let send = |hwnd: HWND, message: u32, wparam: usize, lparam: HWND| {
                // SAFETY: The test's HWNDs are live on this thread, and the message carries only
                // values.
                unsafe {
                    SendMessageW(
                        hwnd,
                        message,
                        Some(WPARAM(wparam)),
                        Some(LPARAM(lparam.0 as isize)),
                    )
                };
            };
            send(parent, WM_NCACTIVATE, 1, HWND::default());
            anyhow::ensure!(has_active_frame(parent));
            {
                let _activating = popup_window.popup.as_ref().unwrap().activating();
                send(parent, WM_NCACTIVATE, 0, HWND::default());
            }
            anyhow::ensure!(has_active_frame(parent));
            send(popup, WM_ACTIVATE, WA_INACTIVE as usize, sibling);
            anyhow::ensure!(!has_active_frame(parent));

            send(parent, WM_NCACTIVATE, 0, HWND::default());
            send(popup, WM_ACTIVATE, WA_CLICKACTIVE as usize, parent);
            anyhow::ensure!(has_active_frame(parent));
            send(popup, WM_ACTIVATE, WA_INACTIVE as usize, parent);
            anyhow::ensure!(has_active_frame(parent));
            Ok(())
        },
    )?
}

#[test]
fn windows_opened_from_a_grabbing_popup_belong_to_its_parent() -> anyhow::Result<()> {
    let _desktop = private_desktop()?;
    let platform = Rc::new(WindowsPlatform::for_window_tests()?);
    inspect_window_on(
        platform,
        WindowBounds::Windowed,
        None,
        async move |cx, parent, _| {
            let (grabbing, grabbing_hwnd) = open_popup(cx, cx.window_handle(), true).await?;
            let (_, nested) = open_popup(cx, grabbing, true).await?;
            // SAFETY: The test's HWNDs are live on this thread on a private desktop.
            unsafe {
                for hwnd in [parent, grabbing_hwnd, nested] {
                    let _ = ShowWindow(hwnd, SW_SHOWNA);
                }
                let _ = SetActiveWindow(nested);
            }
            let floating = open_on_private_desktop(cx, WindowKind::Floating).await?;
            // SAFETY: As above.
            unsafe {
                let _ = SetActiveWindow(nested);
            }
            let dialog = open_on_private_desktop(cx, WindowKind::Dialog).await?;
            // SAFETY: As above.
            unsafe {
                anyhow::ensure!(GetWindow(floating, GW_OWNER).ok() == Some(parent));
                anyhow::ensure!(GetWindow(dialog, GW_OWNER).ok() == Some(parent));
            }
            Ok(())
        },
    )?
}

#[test]
fn popups_ignore_minimize_and_zoom() -> anyhow::Result<()> {
    let _desktop = private_desktop()?;
    let platform = Rc::new(WindowsPlatform::for_window_tests()?);
    inspect_window_on(
        platform,
        WindowBounds::Windowed,
        None,
        async move |cx, _, _| {
            let (popup, hwnd) = open_popup(cx, cx.window_handle(), false).await?;
            popup.update(cx, |_, window, _| {
                window.minimize_window();
                window.zoom_window();
                window.activate_window();
            })?;
            cx.foreground_executor().spawn(async {}).await;
            // SAFETY: The test's HWND is live on this thread on a private desktop.
            unsafe {
                anyhow::ensure!(IsWindowVisible(hwnd).as_bool());
                anyhow::ensure!(!IsIconic(hwnd).as_bool() && !IsZoomed(hwnd).as_bool());
            }
            Ok(())
        },
    )?
}

#[test]
fn popups_follow_their_parent_except_while_it_is_minimized() -> anyhow::Result<()> {
    let _desktop = private_desktop()?;
    let platform = Rc::new(WindowsPlatform::for_window_tests()?);
    inspect_window_on(
        platform,
        WindowBounds::Windowed,
        None,
        async move |cx, parent, _| {
            let (popup, popup_hwnd) = open_popup(cx, cx.window_handle(), true).await?;
            let (_, nested) = open_popup(cx, popup, true).await?;
            let placed = (offset(popup_hwnd, parent), offset(nested, popup_hwnd));

            // SAFETY: The test's HWNDs are live on this thread on a private desktop.
            unsafe {
                let rect = window_rect(parent);
                let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
                SetWindowPos(parent, None, rect.left + 50, rect.top + 30, 0, 0, flags)?;
                for hwnd in [parent, popup_hwnd, nested] {
                    let _ = ShowWindow(hwnd, SW_SHOWNA);
                }
            }
            anyhow::ensure!((offset(popup_hwnd, parent), offset(nested, popup_hwnd)) == placed);

            let before = (window_rect(popup_hwnd), window_rect(nested));
            // SAFETY: The parent is live on this thread on a private desktop.
            unsafe {
                let _ = ShowWindow(parent, SW_SHOWMINNOACTIVE);
                anyhow::ensure!(IsIconic(parent).as_bool());
            }
            anyhow::ensure!((window_rect(popup_hwnd), window_rect(nested)) == before);
            // SAFETY: As above.
            unsafe {
                let _ = ShowWindow(parent, SW_SHOWNOACTIVATE);
            }
            anyhow::ensure!((offset(popup_hwnd, parent), offset(nested, popup_hwnd)) == placed);
            Ok(())
        },
    )?
}

#[test]
fn popups_use_the_scale_factor_of_their_parent() -> anyhow::Result<()> {
    let _desktop = private_desktop()?;
    let platform = Rc::new(WindowsPlatform::for_window_tests()?);
    inspect_window_on(
        platform.clone(),
        WindowBounds::Windowed,
        None,
        async move |cx, parent, _| {
            let parent_window = platform.window_for_test(parent).unwrap();
            let scale = parent_window.state.scale_factor.get() * 2.;
            parent_window.state.scale_factor.set(scale);
            let (popup, hwnd) = open_popup(cx, cx.window_handle(), false).await?;
            let mut expect_scale = |scale: f32| -> anyhow::Result<()> {
                let device = |length: f32| (length * scale).round() as i32;
                let rect = window_rect(hwnd);
                anyhow::ensure!(popup.update(cx, |_, window, _| window.scale_factor())? == scale);
                anyhow::ensure!(
                    (rect.right - rect.left, rect.bottom - rect.top) == (device(120.), device(80.))
                );
                anyhow::ensure!(offset(hwnd, parent) == (device(40.), device(60.)));
                Ok(())
            };
            expect_scale(scale)?;

            let dpi_changed = |hwnd: HWND, scale: f32| {
                let dpi = (scale * USER_DEFAULT_SCREEN_DPI as f32) as usize;
                let rect = window_rect(hwnd);
                // SAFETY: The HWND is live on this thread, and the RECT outlives the sent message.
                unsafe {
                    SendMessageW(
                        hwnd,
                        WM_DPICHANGED,
                        Some(WPARAM(dpi | dpi << 16)),
                        Some(LPARAM(&raw const rect as isize)),
                    );
                }
            };
            let rescaled = scale * 1.5;
            dpi_changed(parent, rescaled);
            expect_scale(rescaled)?;
            dpi_changed(hwnd, scale);
            expect_scale(rescaled)
        },
    )?
}

#[test]
fn grabbing_popups_close_when_another_application_activates() -> anyhow::Result<()> {
    let _desktop = private_desktop()?;
    let platform = Rc::new(WindowsPlatform::for_window_tests()?);
    inspect_window_on(
        platform.clone(),
        WindowBounds::Windowed,
        None,
        async move |cx, _, _| {
            let (_subscription, closed) = observe_closed(cx);
            let (_, passive) = open_popup(cx, cx.window_handle(), false).await?;
            let (grabbing, grabbing_hwnd) = open_popup(cx, cx.window_handle(), true).await?;
            let (nested, nested_hwnd) = open_popup(cx, grabbing, true).await?;
            // SAFETY: The test's HWNDs are live on this thread, and the message carries only
            // values.
            unsafe {
                for hwnd in [passive, nested_hwnd, grabbing_hwnd] {
                    SendMessageW(hwnd, WM_ACTIVATEAPP, Some(WPARAM(0)), Some(LPARAM(0)));
                }
            }
            let closed = closed.take(2).collect::<Vec<_>>().await;
            anyhow::ensure!(closed == [nested.window_id(), grabbing.window_id()]);
            anyhow::ensure!(platform.window_for_test(passive).is_some());
            Ok(())
        },
    )?
}

#[test]
fn presses_on_a_native_frame_close_grabbing_popups() -> anyhow::Result<()> {
    let _desktop = private_desktop()?;
    let platform = Rc::new(WindowsPlatform::for_window_tests()?);
    inspect_window_on(
        platform.clone(),
        WindowBounds::Windowed,
        Some(TitlebarOptions::default()),
        async move |cx, parent, _| {
            let (_subscription, mut closed) = observe_closed(cx);
            let (_, passive) = open_popup(cx, cx.window_handle(), false).await?;
            let (grabbing, grabbing_hwnd) = open_popup(cx, cx.window_handle(), true).await?;
            let press = |position: POINT| {
                // SAFETY: The parent is live on this thread, and the message carries only values.
                unsafe {
                    SendMessageW(
                        parent,
                        WM_NCLBUTTONDOWN,
                        Some(WPARAM(HTBORDER as usize)),
                        Some(pack(position)),
                    );
                }
            };

            let mut client = POINT { x: 10, y: 10 };
            // SAFETY: The parent is live on this thread and client is writable.
            unsafe { ClientToScreen(parent, &mut client) }.ok()?;
            press(client);
            cx.foreground_executor().spawn(async {}).await;
            anyhow::ensure!(platform.window_for_test(grabbing_hwnd).is_some());

            let frame = window_rect(parent);
            press(POINT {
                x: frame.left + 10,
                y: frame.top + 10,
            });
            anyhow::ensure!(closed.next().await == Some(grabbing.window_id()));
            anyhow::ensure!(platform.window_for_test(passive).is_some());
            Ok(())
        },
    )?
}

#[test]
fn closing_a_window_closes_its_popups_last_opened_first() -> anyhow::Result<()> {
    let _desktop = private_desktop()?;
    let platform = Rc::new(WindowsPlatform::for_window_tests()?);
    inspect_window_on(
        platform,
        WindowBounds::Windowed,
        None,
        async move |cx, parent, _| {
            let (_subscription, closed) = observe_closed(cx);
            let parent_handle = cx.window_handle();
            let (grabbing, _) = open_popup(cx, parent_handle, true).await?;
            let (nested, _) = open_popup(cx, grabbing, true).await?;
            let (passive, _) = open_popup(cx, parent_handle, false).await?;
            // SAFETY: The parent is live on this thread, and the message carries no pointers.
            unsafe {
                SendMessageW(parent, WM_CLOSE, None, None);
            }
            let closed = closed.take(4).collect::<Vec<_>>().await;
            anyhow::ensure!(
                closed
                    == [passive, nested, grabbing, parent_handle].map(|handle| handle.window_id())
            );
            Ok(())
        },
    )?
}
