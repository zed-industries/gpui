use super::{inspect_window_on, with_custom_title_bar};
use crate::{WindowsPlatform, system_settings::WheelScrollAmount};
use futures::{FutureExt, StreamExt, channel::mpsc};
use gpui::{
    App, Bounds, DispatchEventResult, InputHandler, MouseButton, Pixels, PlatformInput,
    PlatformInputHandler, Point, ScrollDelta, ScrollSource, UTF16Selection, Window, WindowBounds,
    point, px, size,
};
use std::{
    cell::{Cell, RefCell},
    ops::Range,
    rc::Rc,
};
use windows::Win32::{
    Foundation::{LPARAM, POINT, RECT, WPARAM},
    Graphics::Gdi::ClientToScreen,
    UI::{
        Input::{
            Ime::{
                CANDIDATEFORM, CFS_EXCLUDE, CFS_POINT, COMPOSITIONFORM, ImmGetCandidateWindow,
                ImmGetCompositionWindow, ImmGetContext, ImmReleaseContext,
            },
            KeyboardAndMouse::{GetCapture, VK_F8},
        },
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
                    Box::new(TestInput {
                        commits: Some(send),
                        ..Default::default()
                    }),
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

#[test]
fn ime_windows_stay_clear_of_the_line_being_composed() -> anyhow::Result<()> {
    let platform = Rc::new(WindowsPlatform::for_window_tests()?);
    let placements = inspect_window_on(
        platform.clone(),
        WindowBounds::Windowed,
        None,
        async move |cx, hwnd, _| {
            let inner = platform.window_for_test(hwnd).unwrap();
            let window_scale = inner.state.scale_factor.get();
            // The last caret has no width, like the one of an empty text field.
            let placements = [(1.0, 2.), (1.5, 2.), (1.0, 0.)].map(|(scale_factor, width)| {
                inner.state.scale_factor.set(scale_factor);
                inner
                    .state
                    .input_handler
                    .set(Some(PlatformInputHandler::new(
                        cx.clone(),
                        Box::new(TestInput {
                            caret: Some(Bounds::new(
                                point(px(40.), px(60.)),
                                size(px(width), px(22.)),
                            )),
                            ..Default::default()
                        }),
                    )));
                let mut composition = COMPOSITIONFORM::default();
                let mut candidates = CANDIDATEFORM::default();
                // SAFETY: The HWND belongs to this UI thread, the message carries no
                // pointers, and both structs outlive the calls that fill them.
                unsafe {
                    SendMessageW(hwnd, WM_IME_STARTCOMPOSITION, None, None);
                    let himc = ImmGetContext(hwnd);
                    ImmGetCompositionWindow(himc, &mut composition)
                        .ok()
                        .unwrap();
                    ImmGetCandidateWindow(himc, 0, &mut candidates)
                        .ok()
                        .unwrap();
                    ImmReleaseContext(hwnd, himc).ok().unwrap();
                }
                (composition, candidates)
            });
            inner.state.scale_factor.set(window_scale);
            placements
        },
    )?;
    let lines = [(40, 60, 42, 82), (60, 90, 63, 123), (40, 60, 41, 82)];
    for ((composition, candidates), (left, top, right, bottom)) in placements.into_iter().zip(lines)
    {
        assert_eq!(composition.dwStyle, CFS_POINT);
        assert_eq!(composition.ptCurrentPos, POINT { x: left, y: top });
        assert_eq!(
            candidates,
            CANDIDATEFORM {
                dwIndex: 0,
                dwStyle: CFS_EXCLUDE,
                ptCurrentPos: POINT { x: left, y: bottom },
                rcArea: RECT {
                    left,
                    top,
                    right,
                    bottom,
                },
            }
        );
    }
    Ok(())
}

#[derive(Default)]
struct TestInput {
    commits: Option<mpsc::UnboundedSender<String>>,
    caret: Option<Bounds<Pixels>>,
}

impl InputHandler for TestInput {
    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        _: &mut App,
    ) {
        if let Some(commits) = &self.commits {
            let _ = commits.unbounded_send(text.into());
        }
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut App,
    ) -> Option<UTF16Selection> {
        self.caret.map(|_| UTF16Selection {
            range: 0..0,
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
        self.caret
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
