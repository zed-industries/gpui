use super::Probe;
use gpui::{AsyncApp, Pixels, Point, Window, WindowHandle};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::{Input::KeyboardAndMouse::VK_F8, WindowsAndMessaging::*},
};

fn hwnd(window: &Window) -> HWND {
    let RawWindowHandle::Win32(raw) = HasWindowHandle::window_handle(window).unwrap().as_raw()
    else {
        panic!("expected an HWND");
    };
    HWND(raw.hwnd.get() as _)
}

pub(super) async fn compose_acute_e<V: gpui::Render + 'static>(
    handle: WindowHandle<V>,
    cx: &mut AsyncApp,
) {
    handle
        .update(cx, |_, window, _| {
            // DefWindowProcW translates WM_IME_CHAR to WM_CHAR on the Unicode HWND.
            // SAFETY: The live test window receives a single UTF-16 unit by value.
            unsafe {
                PostMessageW(
                    Some(hwnd(window)),
                    WM_IME_CHAR,
                    WPARAM('é' as usize),
                    LPARAM(1),
                )
                .unwrap();
            }
        })
        .unwrap();
}

pub(super) async fn press_f8(handle: WindowHandle<Probe>, cx: &mut AsyncApp) {
    handle
        .update(cx, |_, window, _| {
            let hwnd = hwnd(window);
            let key = WPARAM(VK_F8.0.into());
            // Repeat count 1, F8 scan code, previous-state and transition bits for release.
            let down = 1 | (0x42 << 16);
            // SAFETY: These queued messages target the live test HWND and carry no pointers.
            unsafe {
                PostMessageW(Some(hwnd), WM_KEYDOWN, key, LPARAM(down)).unwrap();
                PostMessageW(Some(hwnd), WM_KEYUP, key, LPARAM(down | (3 << 30))).unwrap();
            }
        })
        .unwrap();
}

pub(super) async fn drag<V: gpui::Render + 'static>(
    handle: WindowHandle<V>,
    start: Point<Pixels>,
    end: Point<Pixels>,
    cx: &mut AsyncApp,
) {
    handle
        .update(cx, |_, window, _| {
            let hwnd = hwnd(window);
            let coords = |position| {
                let p = super::device_point(position, window.scale_factor());
                LPARAM((p.x | (p.y << 16)) as isize)
            };
            // SAFETY: The messages use client coordinates and target only this live test HWND.
            unsafe {
                PostMessageW(Some(hwnd), WM_LBUTTONDOWN, WPARAM(1), coords(start)).unwrap();
                if start != end {
                    PostMessageW(Some(hwnd), WM_MOUSEMOVE, WPARAM(1), coords(end)).unwrap();
                }
                PostMessageW(Some(hwnd), WM_LBUTTONUP, WPARAM(0), coords(end)).unwrap();
            }
        })
        .unwrap();
}

pub(super) async fn scroll(
    handle: WindowHandle<Probe>,
    position: Point<Pixels>,
    direction: super::Wheel,
    cx: &mut AsyncApp,
) {
    use windows::Win32::{Foundation::POINT, Graphics::Gdi::ClientToScreen};
    let (message, delta) = match direction {
        super::Wheel::Up => (WM_MOUSEWHEEL, 120i16),
        super::Wheel::Down => (WM_MOUSEWHEEL, -120),
        super::Wheel::Left => (WM_MOUSEHWHEEL, -120),
        super::Wheel::Right => (WM_MOUSEHWHEEL, 120),
    };
    handle
        .update(cx, |_, window, _| {
            let hwnd = hwnd(window);
            let p = super::device_point(position, window.scale_factor());
            let mut screen = POINT { x: p.x, y: p.y };
            // SAFETY: The test HWND is live, the point is writable, and the wheel
            // message carries signed screen coordinates by value.
            unsafe {
                ClientToScreen(hwnd, &mut screen).ok().unwrap();
                let coords = LPARAM(((screen.x & 0xffff) | (screen.y << 16)) as isize);
                PostMessageW(
                    Some(hwnd),
                    message,
                    WPARAM((delta as u16 as usize) << 16),
                    coords,
                )
                .unwrap();
            }
        })
        .unwrap();
}
