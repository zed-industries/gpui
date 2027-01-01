use super::{inspect_window_on, with_custom_title_bar};
use crate::{WindowsPlatform, system_settings::WheelScrollAmount};
use futures::{FutureExt, StreamExt, channel::mpsc};
use gpui::{
    App, Bounds, DispatchEventResult, InputHandler, MouseButton, Pixels, PlatformInput,
    PlatformInputHandler, Point, ScrollDelta, ScrollSource, UTF16Selection, Window, WindowBounds,
    point, px,
};
use std::{
    cell::{Cell, RefCell},
    ops::Range,
    rc::Rc,
};
use windows::Win32::{
    Foundation::{LPARAM, POINT, WPARAM},
    Graphics::Gdi::ClientToScreen,
    UI::{
        Input::KeyboardAndMouse::{GetCapture, VK_F8},
        WindowsAndMessaging::*,
    },
};

#[test]
fn function_key_messages_reach_the_window_in_order() -> anyhow::Result<()> {
    let platform = Rc::new(WindowsPlatform::for_window_tests()?);
    let (down, up) = inspect_window_on(
        platform.clone(),
        WindowBounds::Windowed,
        None,
        async move |_, hwnd, _| {
            let (send, mut received) = mpsc::unbounded();
            let inner = platform.window_for_test(hwnd).unwrap();
            inner.state.callbacks.input.set(Some(Box::new(move |event| {
                if matches!(event, PlatformInput::KeyDown(_) | PlatformInput::KeyUp(_)) {
                    let _ = send.unbounded_send(event);
                }
                DispatchEventResult {
                    propagate: false,
                    default_prevented: false,
                }
            })));
            // Key down goes through the message loop's accelerator translation.
            let key = WPARAM(VK_F8.0.into());
            let down = 1 | (0x42 << 16);
            // SAFETY: Both messages target a live test HWND and carry only values.
            unsafe {
                PostMessageW(Some(hwnd), WM_KEYDOWN, key, LPARAM(down)).unwrap();
                PostMessageW(Some(hwnd), WM_KEYUP, key, LPARAM(down | (3 << 30))).unwrap();
            }
            (received.next().await, received.next().await)
        },
    )?;
    assert!(
        matches!(down, Some(PlatformInput::KeyDown(event)) if event.keystroke.key == "f8" && !event.is_held)
    );
    assert!(matches!(up, Some(PlatformInput::KeyUp(event)) if event.keystroke.key == "f8"));
    Ok(())
}

#[test]
fn client_drag_captures_until_release_and_wheels_use_screen_coordinates() -> anyhow::Result<()> {
    let (captured, released, events, scale) =
        with_custom_title_bar(|window, hwnd, _, platform| {
            let inner = platform.window_for_test(hwnd).unwrap();
            let wheel_settings = &inner.system_settings.mouse_wheel_settings;
            wheel_settings
                .wheel_scroll_lines
                .set(WheelScrollAmount::Units(3));
            wheel_settings
                .wheel_scroll_chars
                .set(WheelScrollAmount::Units(3));
            let events = Rc::new(RefCell::new(Vec::new()));
            inner.state.callbacks.input.set(Some(Box::new({
                let events = events.clone();
                move |event| {
                    events.borrow_mut().push(event);
                    DispatchEventResult {
                        propagate: false,
                        default_prevented: false,
                    }
                }
            })));
            let coords = |x: i32, y: i32| LPARAM(((x & 0xffff) | (y << 16)) as isize);
            let mut screen = POINT { x: 64, y: 80 };
            // SAFETY: The HWND belongs to this UI thread. The messages contain only
            // packed integer coordinates, button flags and signed wheel deltas.
            unsafe {
                SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(coords(64, 80)));
                SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(1)), Some(coords(160, 120)));
                let captured = GetCapture() == hwnd;
                SendMessageW(hwnd, WM_LBUTTONUP, None, Some(coords(160, 120)));
                let released = GetCapture().is_invalid();
                ClientToScreen(hwnd, &mut screen).ok().unwrap();
                for message in [WM_MOUSEWHEEL, WM_MOUSEHWHEEL] {
                    for delta in [120i16, -120] {
                        SendMessageW(
                            hwnd,
                            message,
                            Some(WPARAM((delta as u16 as usize) << 16)),
                            Some(coords(screen.x, screen.y)),
                        );
                    }
                }
                (captured, released, events, window.scale_factor())
            }
        })?;
    assert!(captured && released);
    let mut events = events.take().into_iter();
    let start = point(px(64. / scale), px(80. / scale));
    let end = point(px(160. / scale), px(120. / scale));
    assert!(
        matches!(events.next(), Some(PlatformInput::MouseDown(e)) if e.button == MouseButton::Left && e.position == start)
    );
    assert!(
        matches!(events.next(), Some(PlatformInput::MouseMove(e)) if e.pressed_button == Some(MouseButton::Left) && e.position == end)
    );
    assert!(
        matches!(events.next(), Some(PlatformInput::MouseUp(e)) if e.button == MouseButton::Left && e.position == end)
    );
    for (horizontal, sign) in [(false, 1.), (false, -1.), (true, -1.), (true, 1.)] {
        let Some(PlatformInput::Scroll(event)) = events.next() else {
            panic!("missing wheel event")
        };
        assert_eq!(event.position, start);
        assert_eq!(event.source, ScrollSource::Pointer);
        let ScrollDelta::Lines(delta) = event.delta else {
            panic!("expected discrete wheel")
        };
        let (axis, other) = if horizontal || event.modifiers.shift {
            (delta.x, delta.y)
        } else {
            (delta.y, delta.x)
        };
        assert_eq!(other, 0.);
        assert_eq!(axis.signum(), sign);
    }
    Ok(())
}

#[test]
fn page_scroll_wheel_setting_scrolls_one_page() -> anyhow::Result<()> {
    let (up, down) = with_custom_title_bar(|_, hwnd, _, platform| {
        let inner = platform.window_for_test(hwnd).unwrap();
        let delta = Rc::new(Cell::new(None));
        inner.state.callbacks.input.set(Some(Box::new({
            let delta = delta.clone();
            move |event| {
                if let PlatformInput::Scroll(event) = event {
                    delta.set(Some(event.delta));
                }
                DispatchEventResult {
                    propagate: false,
                    default_prevented: false,
                }
            }
        })));
        inner
            .system_settings
            .mouse_wheel_settings
            .wheel_scroll_lines
            .set(WheelScrollAmount::Page);
        let notch = |steps: i16| WPARAM((steps as u16 as usize) << 16);
        // SAFETY: The messages carry no pointers and target this live HWND.
        unsafe {
            SendMessageW(hwnd, WM_MOUSEWHEEL, Some(notch(120)), Some(LPARAM(0)));
        }
        let up = delta.take();
        // SAFETY: Same as above.
        unsafe {
            SendMessageW(hwnd, WM_MOUSEWHEEL, Some(notch(-120)), Some(LPARAM(0)));
        }
        let down = delta.take();
        (up, down)
    })?;
    assert!(
        matches!(up, Some(ScrollDelta::Pages(delta)) if delta == point(0.0, 1.0)),
        "expected one page up, got {up:?}"
    );
    assert!(
        matches!(down, Some(ScrollDelta::Pages(delta)) if delta == point(0.0, -1.0)),
        "expected one page down, got {down:?}"
    );
    Ok(())
}

#[test]
fn wheel_scroll_delta_keeps_lines_and_uses_pages_for_pagescroll() {
    use crate::window::events::wheel_scroll_delta;

    assert!(matches!(
        wheel_scroll_delta(true, 1.0, WheelScrollAmount::Page),
        ScrollDelta::Pages(delta) if delta == point(1.0, 0.0)
    ));
    assert!(matches!(
        wheel_scroll_delta(true, -1.0, WheelScrollAmount::Page),
        ScrollDelta::Pages(delta) if delta == point(-1.0, 0.0)
    ));
    assert!(matches!(
        wheel_scroll_delta(false, 2.0, WheelScrollAmount::Page),
        ScrollDelta::Pages(delta) if delta == point(0.0, 2.0)
    ));
    assert!(matches!(
        wheel_scroll_delta(true, 2.0, WheelScrollAmount::Units(3)),
        ScrollDelta::Lines(delta) if delta == point(6.0, 0.0)
    ));
    assert!(matches!(
        wheel_scroll_delta(false, 2.0, WheelScrollAmount::Units(3)),
        ScrollDelta::Lines(delta) if delta == point(0.0, 6.0)
    ));
}

#[test]
fn ime_character_commits_to_the_window_input_handler() -> anyhow::Result<()> {
    let platform = Rc::new(WindowsPlatform::for_window_tests()?);
    let text = inspect_window_on(
        platform.clone(),
        WindowBounds::Windowed,
        None,
        async move |cx, hwnd, _| {
            let inner = platform.window_for_test(hwnd).unwrap();
            let (send, mut commits) = mpsc::unbounded();
            inner
                .state
                .input_handler
                .set(Some(PlatformInputHandler::new(
                    cx.clone(),
                    Box::new(Commit(send)),
                )));
            // SAFETY: DefWindowProcW turns this UTF-16 unit into WM_CHAR on the live Unicode HWND.
            unsafe {
                SendMessageW(
                    hwnd,
                    WM_IME_CHAR,
                    Some(WPARAM('é' as usize)),
                    Some(LPARAM(1)),
                );
            }
            // DefWindowProcW can post WM_CHAR rather than dispatching it inline.
            let timeout = cx
                .background_executor()
                .timer(std::time::Duration::from_secs(10));
            futures::select! {
                text = commits.next().fuse() => text,
                _ = timeout.fuse() => None,
            }
        },
    )?;
    assert_eq!(text.as_deref(), Some("é"));
    Ok(())
}

struct Commit(mpsc::UnboundedSender<String>);

impl InputHandler for Commit {
    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        _: &mut App,
    ) {
        let _ = self.0.unbounded_send(text.into());
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut App,
    ) -> Option<UTF16Selection> {
        None
    }
    fn marked_text_range(&mut self, _: &mut Window, _: &mut App) -> Option<Range<usize>> {
        None
    }
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<String> {
        None
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        _: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        _: &mut App,
    ) {
    }
    fn unmark_text(&mut self, _: &mut Window, _: &mut App) {}
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<Bounds<Pixels>> {
        None
    }
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<usize> {
        None
    }
}

#[test]
fn returning_from_the_title_bar_to_the_last_client_position_reports_a_move() -> anyhow::Result<()> {
    let (positions, expected) = with_custom_title_bar(|window, hwnd, _, platform| {
        let inner = platform.window_for_test(hwnd).unwrap();
        let positions = Rc::new(RefCell::new(Vec::new()));
        inner.state.callbacks.input.set(Some(Box::new({
            let positions = positions.clone();
            move |event| {
                if let PlatformInput::MouseMove(event) = event {
                    positions.borrow_mut().push(event.position);
                }
                DispatchEventResult::default()
            }
        })));
        let coords = |x: i32, y: i32| LPARAM(((x & 0xffff) | (y << 16)) as isize);
        let mut title_bar = POINT { x: 200, y: 12 };
        // SAFETY: The HWND belongs to this UI thread, title_bar is writable and
        // the messages carry only coordinates.
        unsafe {
            ClientToScreen(hwnd, &mut title_bar).ok().unwrap();
            let content = coords(60, 90);
            SendMessageW(hwnd, WM_MOUSEMOVE, None, Some(content));
            SendMessageW(
                hwnd,
                WM_NCMOUSEMOVE,
                Some(WPARAM(HTCAPTION as usize)),
                Some(coords(title_bar.x, title_bar.y)),
            );
            SendMessageW(hwnd, WM_MOUSEMOVE, None, Some(content));
            // Windows repeats the last move when the window repaints.
            SendMessageW(hwnd, WM_MOUSEMOVE, None, Some(content));
        }
        let logical = |x, y| crate::util::logical_point(x, y, window.scale_factor());
        (
            positions.take(),
            [logical(60., 90.), logical(200., 12.), logical(60., 90.)],
        )
    })?;
    assert_eq!(positions, expected);
    Ok(())
}

#[test]
fn crossing_the_title_bar_keeps_tracking_the_pointer() -> anyhow::Result<()> {
    use windows::Win32::UI::Controls::WM_MOUSELEAVE;

    let exits = with_custom_title_bar(|_, hwnd, _, platform| {
        let inner = platform.window_for_test(hwnd).unwrap();
        let exits = Rc::new(Cell::new(0));
        inner.state.callbacks.input.set(Some(Box::new({
            let exits = exits.clone();
            move |event| {
                if matches!(event, PlatformInput::MouseExited(_)) {
                    exits.update(|count| count + 1);
                }
                DispatchEventResult::default()
            }
        })));
        let title_bar = (WM_NCMOUSEMOVE, HTCAPTION, WM_NCMOUSELEAVE);
        let content = (WM_MOUSEMOVE, 0, WM_MOUSELEAVE);
        [(content, title_bar), (title_bar, content)].map(|(from, to)| {
            let send = |message, hit: u32| {
                // SAFETY: The HWND belongs to this UI thread and the messages
                // carry only scalar values.
                unsafe { SendMessageW(hwnd, message, Some(WPARAM(hit as usize)), None) };
                exits.take()
            };
            let (from_move, from_hit, from_leave) = from;
            let (to_move, to_hit, to_leave) = to;
            // Windows reports leaving the old area after the first move in the new one.
            [
                send(from_move, from_hit),
                send(to_move, to_hit),
                send(from_leave, 0),
                send(to_leave, 0),
            ]
        })
    })?;
    assert_eq!(exits, [[0, 0, 0, 1]; 2]);
    Ok(())
}

#[test]
fn system_caret_tracks_bounds_events_and_clears_on_blur() -> anyhow::Result<()> {
    use std::{cell::RefCell, ffi::c_void};
    use windows::{
        Win32::{
            Foundation::{E_NOINTERFACE, HWND},
            System::{
                Threading::{GetCurrentProcessId, GetCurrentThreadId},
                Variant::VARIANT,
            },
            UI::{
                Accessibility::{
                    AccessibleObjectFromWindow, HWINEVENTHOOK, IAccessible, ROLE_SYSTEM_CARET,
                    SetWinEventHook, UnhookWinEvent,
                },
                Input::KeyboardAndMouse::SetFocus,
            },
        },
        core::Interface,
    };

    thread_local! {
        static RECORDED_EVENTS: RefCell<(isize, Vec<u32>)> = const { RefCell::new((0, Vec::new())) };
    }

    unsafe extern "system" fn record_caret_events(
        _: HWINEVENTHOOK,
        event: u32,
        hwnd: HWND,
        id_object: i32,
        id_child: i32,
        _: u32,
        _: u32,
    ) {
        if id_object == OBJID_CARET.0 && id_child == CHILDID_SELF as i32 {
            RECORDED_EVENTS.with(|slot| {
                let mut guard = slot.borrow_mut();
                if guard.0 == hwnd.0 as isize {
                    guard.1.push(event);
                }
            });
        }
    }

    fn drain_caret_events() -> Vec<u32> {
        let mut msg = MSG::default();
        // SAFETY: Pumps queued WinEvent messages for this test's UI thread.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        RECORDED_EVENTS.with(|slot| std::mem::take(&mut slot.borrow_mut().1))
    }

    fn query_gui_caret() -> GUITHREADINFO {
        let mut gti = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: Queries this UI thread's Win32 caret state into a stack struct.
        unsafe { GetGUIThreadInfo(GetCurrentThreadId(), &mut gti) }.unwrap();
        gti
    }

    with_custom_title_bar(|window, hwnd, _, platform| {
        let inner = platform.window_for_test(hwnd).unwrap();
        let scale = window.scale_factor();
        let child_self = VARIANT::from(CHILDID_SELF as i32);

        RECORDED_EVENTS.with(|slot| *slot.borrow_mut() = (hwnd.0 as isize, Vec::new()));
        // SAFETY: Installs a scoped out-of-context WinEvent hook for this test thread only.
        let hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_CREATE,
                EVENT_OBJECT_LOCATIONCHANGE,
                None,
                Some(record_caret_events),
                GetCurrentProcessId(),
                GetCurrentThreadId(),
                WINEVENT_OUTOFCONTEXT,
            )
        };
        let _unhook = gpui_util::defer(move || {
            if !hook.is_invalid() {
                // SAFETY: Releases the hook installed above on the same thread.
                let _ = unsafe { UnhookWinEvent(hook) };
            }
            RECORDED_EVENTS.with(|slot| *slot.borrow_mut() = (0, Vec::new()));
        });

        // SAFETY: `hwnd` is a live window owned by this UI thread.
        unsafe {
            let _ = SetFocus(Some(hwnd));
        }
        let _ = drain_caret_events();
        inner.state.ime_enabled.set(true);

        let initial = Bounds::new(point(px(32.0), px(48.0)), gpui::size(px(0.0), px(20.0)));
        inner.update_system_caret_bounds(hwnd, initial);
        assert_eq!(
            drain_caret_events(),
            vec![
                EVENT_OBJECT_CREATE,
                EVENT_OBJECT_LOCATIONCHANGE,
                EVENT_OBJECT_SHOW,
            ]
        );

        let expected_x = (32.0 * scale).round() as i32;
        let expected_y = (48.0 * scale).round() as i32;
        let expected_h = ((20.0 * scale).round() as i32).max(2);

        // 1. Verify GetGUIThreadInfo caret coordinates and active ShowCaret state.
        let gti = query_gui_caret();
        assert_eq!(gti.hwndCaret, hwnd);
        assert_ne!(gti.flags.0 & GUI_CARETBLINKING.0, 0);
        assert_eq!(gti.rcCaret.left, expected_x);
        assert_eq!(gti.rcCaret.top, expected_y);
        assert_eq!(gti.rcCaret.right - gti.rcCaret.left, 1);
        assert_eq!(gti.rcCaret.bottom - gti.rcCaret.top, expected_h);

        // 2. Verify WM_GETOBJECT(OBJID_CARET) resolves to Windows' native oleacc.dll caret proxy.
        let mut raw: *mut c_void = std::ptr::null_mut();
        // SAFETY: Queries our own live HWND for OBJID_CARET and takes ownership of the COM ref.
        let acc = unsafe {
            AccessibleObjectFromWindow(hwnd, OBJID_CARET.0 as u32, &IAccessible::IID, &mut raw)
                .unwrap();
            assert!(!raw.is_null());
            IAccessible::from_raw(raw)
        };
        // SAFETY: Reads the role from the live native `IAccessible` caret proxy.
        unsafe {
            assert_eq!(
                i32::try_from(&acc.get_accRole(&child_self).unwrap()).unwrap(),
                ROLE_SYSTEM_CARET as i32
            );
        }

        // 3. Re-applying identical bounds is a zero-event no-op; moving updates position in place.
        inner.update_system_caret_bounds(hwnd, initial);
        assert!(drain_caret_events().is_empty());

        let moved = Bounds::new(point(px(80.0), px(48.0)), gpui::size(px(0.0), px(20.0)));
        inner.update_system_caret_bounds(hwnd, moved);
        assert_eq!(drain_caret_events(), vec![EVENT_OBJECT_LOCATIONCHANGE]);

        let moved_x = (80.0 * scale).round() as i32;
        let gti_moved = query_gui_caret();
        assert_eq!(gti_moved.hwndCaret, hwnd);
        assert_eq!(gti_moved.rcCaret.left, moved_x);
        assert_eq!(gti_moved.rcCaret.top, expected_y);
        assert_eq!(gti_moved.rcCaret.bottom - gti_moved.rcCaret.top, expected_h);

        // 4. Changing caret height recreates the invisible bitmap with the new dimensions.
        let taller = Bounds::new(point(px(80.0), px(48.0)), gpui::size(px(0.0), px(32.0)));
        let expected_tall_h = ((32.0 * scale).round() as i32).max(2);
        inner.update_system_caret_bounds(hwnd, taller);
        assert_eq!(
            drain_caret_events(),
            vec![
                EVENT_OBJECT_HIDE,
                EVENT_OBJECT_DESTROY,
                EVENT_OBJECT_CREATE,
                EVENT_OBJECT_SHOW,
            ]
        );
        let gti_tall = query_gui_caret();
        assert_eq!(gti_tall.hwndCaret, hwnd);
        assert_ne!(gti_tall.flags.0 & GUI_CARETBLINKING.0, 0);
        assert_eq!(gti_tall.rcCaret.left, moved_x);
        assert_eq!(gti_tall.rcCaret.top, expected_y);
        assert_eq!(
            gti_tall.rcCaret.bottom - gti_tall.rcCaret.top,
            expected_tall_h
        );

        // 5. Window movement notifies caret location change while active.
        // SAFETY: Synchronous window-move notification carrying only scalar values.
        unsafe {
            SendMessageW(hwnd, WM_MOVE, Some(WPARAM(0)), Some(LPARAM(0)));
        }
        assert_eq!(drain_caret_events(), vec![EVENT_OBJECT_LOCATIONCHANGE]);

        // 6. If another window or dialog on the same thread destroys the caret, re-applying
        // identical bounds restores ownership cleanly.
        // SAFETY: Simulates another same-thread control destroying the shared Win32 caret.
        unsafe { DestroyCaret() }.unwrap();
        let _ = drain_caret_events();
        inner.update_system_caret_bounds(hwnd, taller);
        assert_eq!(
            drain_caret_events(),
            vec![EVENT_OBJECT_CREATE, EVENT_OBJECT_SHOW]
        );
        let gti_recovered = query_gui_caret();
        assert_eq!(gti_recovered.hwndCaret, hwnd);
        assert_ne!(gti_recovered.flags.0 & GUI_CARETBLINKING.0, 0);
        assert_eq!(
            (gti_recovered.rcCaret.left, gti_recovered.rcCaret.top),
            (moved_x, expected_y)
        );

        // 7. Verify OBJID_TITLEBAR handling remains untouched alongside native OBJID_CARET.
        // SAFETY: Synchronous scalar message to this UI thread's live HWND.
        unsafe {
            let titlebar_res = SendMessageW(
                hwnd,
                WM_GETOBJECT,
                Some(WPARAM(0)),
                Some(LPARAM(OBJID_TITLEBAR.0 as isize)),
            );
            assert_eq!(titlebar_res.0, E_NOINTERFACE.0 as isize);
        }

        // 8. Verify WM_KILLFOCUS emits HIDE + DESTROY, clears Win32 caret, and suppresses WM_MOVE.
        // SAFETY: Synchronous focus-loss message to this UI thread's live HWND.
        unsafe {
            SendMessageW(hwnd, WM_KILLFOCUS, Some(WPARAM(0)), Some(LPARAM(0)));
        }
        assert_eq!(
            drain_caret_events(),
            vec![EVENT_OBJECT_HIDE, EVENT_OBJECT_DESTROY]
        );
        assert_ne!(query_gui_caret().hwndCaret, hwnd);

        // SAFETY: Synchronous window-move notification after blur must not emit caret events.
        unsafe {
            SendMessageW(hwnd, WM_MOVE, Some(WPARAM(0)), Some(LPARAM(0)));
        }
        assert!(drain_caret_events().is_empty());
    })?;
    Ok(())
}

struct CaretBoundsHandler(Rc<Cell<Bounds<Pixels>>>);

impl InputHandler for CaretBoundsHandler {
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut App,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 2..2,
            reversed: false,
        })
    }
    fn marked_text_range(&mut self, _: &mut Window, _: &mut App) -> Option<Range<usize>> {
        None
    }
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<String> {
        None
    }
    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        _: &str,
        _: &mut Window,
        _: &mut App,
    ) {
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        _: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        _: &mut App,
    ) {
    }
    fn unmark_text(&mut self, _: &mut Window, _: &mut App) {}
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<Bounds<Pixels>> {
        Some(self.0.get())
    }
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<usize> {
        None
    }
}

#[test]
fn system_caret_syncs_asynchronously_and_clears_on_drop() -> anyhow::Result<()> {
    use windows::Win32::{
        System::Threading::GetCurrentThreadId, UI::Input::KeyboardAndMouse::SetFocus,
    };

    let gui_caret = || {
        let mut gti = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: Queries this UI thread's Win32 caret state into a stack struct.
        unsafe { GetGUIThreadInfo(GetCurrentThreadId(), &mut gti) }.unwrap();
        (gti.hwndCaret, gti.rcCaret)
    };

    let platform = Rc::new(WindowsPlatform::for_window_tests()?);
    inspect_window_on(
        platform.clone(),
        WindowBounds::Windowed,
        None,
        async move |cx, hwnd, _| {
            let inner = platform.window_for_test(hwnd).unwrap();
            let scale = cx.update(|window, _| window.scale_factor()).unwrap();
            let bounds = Rc::new(Cell::new(Bounds::new(
                point(px(40.0), px(60.0)),
                gpui::size(px(0.0), px(18.0)),
            )));
            inner
                .state
                .input_handler
                .set(Some(PlatformInputHandler::new(
                    cx.clone(),
                    Box::new(CaretBoundsHandler(bounds.clone())),
                )));

            // Focus schedules an asynchronous caret sync rather than borrowing `App` inside Win32 callbacks.
            // SAFETY: `hwnd` is a live window owned by this UI thread.
            unsafe {
                let _ = SetFocus(Some(hwnd));
            }
            assert!(inner.state.system_caret.is_sync_scheduled());
            cx.foreground_executor().spawn(async {}).await;

            let expected_initial_x = (40.0 * scale).round() as i32;
            let expected_initial_y = (60.0 * scale).round() as i32;
            let (caret_hwnd, caret_rect) = gui_caret();
            assert_eq!(caret_hwnd, hwnd);
            assert_eq!(
                (caret_rect.left, caret_rect.top),
                (expected_initial_x, expected_initial_y)
            );

            // Scheduling a caret sync during an active draw only marks the caret dirty
            // without spawning a redundant executor task.
            {
                let _draw_guard = inner.state.system_caret.enter_draw();
                inner.schedule_system_caret_sync();
                assert!(!inner.state.system_caret.is_sync_scheduled());
            }

            // WM_IME_STARTCOMPOSITION defers the system caret update to the foreground executor.
            bounds.set(Bounds::new(
                point(px(110.0), px(90.0)),
                gpui::size(px(0.0), px(18.0)),
            ));
            // SAFETY: `hwnd` is live and WM_IME_STARTCOMPOSITION takes no pointer arguments.
            unsafe {
                SendMessageW(hwnd, WM_IME_STARTCOMPOSITION, None, None);
            }
            assert!(inner.state.system_caret.is_sync_scheduled());
            assert_eq!(gui_caret().1.left, expected_initial_x);

            cx.foreground_executor().spawn(async {}).await;
            let expected_moved_x = (110.0 * scale).round() as i32;
            let expected_moved_y = (90.0 * scale).round() as i32;
            let (caret_hwnd, caret_rect) = gui_caret();
            assert_eq!(caret_hwnd, hwnd);
            assert_eq!(
                (caret_rect.left, caret_rect.top),
                (expected_moved_x, expected_moved_y)
            );

            // Dropping the GPUI window clears the caret immediately before deferred DestroyWindow,
            // and an already-queued sync task must not resurrect it.
            inner.schedule_system_caret_sync();
            cx.update(|window, _| window.remove_window()).unwrap();
            assert_ne!(gui_caret().0, hwnd);

            cx.foreground_executor().spawn(async {}).await;
            assert_ne!(gui_caret().0, hwnd);
        },
    )?;
    Ok(())
}
