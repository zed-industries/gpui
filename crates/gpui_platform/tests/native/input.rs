//! Deliver events through the native backend, not GPUI's simulated input path.
use crate::{desktop::window_options, test, window::wait_for_wayland_presentation};
use futures::{StreamExt, channel::mpsc};
use gpui::{
    App, AsyncApp, FocusHandle, MouseButton, Pixels, Point, ScrollDelta, ScrollSource, Window,
    WindowHandle, WindowOptions, div, point, prelude::*, px,
};
use libtest_mimic::Completion;

mod capture;
mod ime;

#[derive(Debug, PartialEq)]
enum Event {
    KeyDown(String, bool),
    KeyUp(String),
    MouseDown(Point<Pixels>),
    MouseUp(Point<Pixels>),
    Wheel(Point<Pixels>, ScrollSource, Point<f32>),
    PreciseScroll,
}

struct Probe {
    focus: FocusHandle,
    events: mpsc::UnboundedSender<Event>,
    on_press: Option<Box<dyn FnOnce(&mut App)>>,
}

impl Render for Probe {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .track_focus(&self.focus)
            .on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, _, _| {
                let event = match event.delta {
                    ScrollDelta::Lines(delta) => Event::Wheel(event.position, event.source, delta),
                    ScrollDelta::Pixels(_) => Event::PreciseScroll,
                };
                let _ = this.events.unbounded_send(event);
            }))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                if let Some(on_press) = this.on_press.take() {
                    on_press(cx);
                }
                let _ = this
                    .events
                    .unbounded_send(Event::KeyDown(event.keystroke.key.clone(), event.is_held));
                cx.stop_propagation();
            }))
            .on_key_up(cx.listener(|this, event: &gpui::KeyUpEvent, _, _| {
                let _ = this
                    .events
                    .unbounded_send(Event::KeyUp(event.keystroke.key.clone()));
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, _, _| {
                    let _ = this.events.unbounded_send(Event::MouseDown(event.position));
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseUpEvent, _, _| {
                    let _ = this.events.unbounded_send(Event::MouseUp(event.position));
                }),
            )
    }
}

async fn input_window<V: Render + 'static>(
    cx: &mut AsyncApp,
    build: impl FnOnce(FocusHandle) -> V + 'static,
) -> WindowHandle<V> {
    let options = WindowOptions {
        focus: cfg!(any(target_os = "linux", target_os = "freebsd")),
        ..window_options()
    };
    let handle = cx
        .open_window(options, move |window, cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            cx.new(|_| build(focus))
        })
        .await
        .unwrap();
    wait_for_wayland_presentation(handle, cx).await;
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    crate::transition::wait_for_visibility(handle, gpui::WindowVisibility::Visible, cx).await;
    handle
}

async fn probe(cx: &mut AsyncApp) -> (WindowHandle<Probe>, mpsc::UnboundedReceiver<Event>) {
    let (events, receiver) = mpsc::unbounded();
    let handle = input_window(cx, move |focus| Probe {
        focus,
        events,
        on_press: None,
    })
    .await;
    (handle, receiver)
}

pub(super) async fn on_native_press(cx: &mut AsyncApp, callback: impl FnOnce(&mut App) + 'static) {
    let (handle, mut events) = probe(cx).await;
    handle
        .update(cx, |view, _, _| view.on_press = Some(Box::new(callback)))
        .unwrap();
    driver::press_f8(handle, cx).await;
    assert_eq!(
        events.next().await,
        Some(Event::KeyDown("f8".into(), false))
    );
    assert_eq!(events.next().await, Some(Event::KeyUp("f8".into())));
}

#[test]
async fn native_key_press_reaches_the_focused_view(cx: &mut AsyncApp) -> Completion {
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    if !crate::runner::isolated_display(cx) {
        return Completion::ignored_with("requires the isolated Xvfb or Sway session");
    }
    on_native_press(cx, |_| {}).await;
    Completion::Completed
}

#[test]
async fn native_click_preserves_window_coordinates(cx: &mut AsyncApp) -> Completion {
    if !pointer_available(cx) {
        return Completion::ignored_with("requires the isolated Xvfb pointer");
    }
    let (handle, mut events) = probe(cx).await;
    let position = point(px(64.), px(80.));
    driver::drag(handle, position, position, cx).await;
    for pressed in [true, false] {
        let position_received = match events.next().await {
            Some(Event::MouseDown(p)) if pressed => p,
            Some(Event::MouseUp(p)) if !pressed => p,
            other => panic!("unexpected input: {other:?}"),
        };
        // XInput uses fixed-point coordinates; compare at device pixel precision.
        let scale = handle
            .update(cx, |_, window, _| window.scale_factor())
            .unwrap();
        assert_eq!(
            device_point(position_received, scale),
            device_point(position, scale)
        );
    }
    Completion::Completed
}

fn pointer_available(cx: &AsyncApp) -> bool {
    cfg_select! {
        any(target_os = "linux", target_os = "freebsd") => {
            crate::runner::isolated_display(cx) && cx.update(|cx| cx.compositor_name()) == "X11"
        }
        _ => { let _ = cx; true }
    }
}

#[derive(Clone, Copy, Debug)]
enum Wheel {
    Up,
    Down,
    Left,
    Right,
}

#[test]
async fn wheel_preserves_axis_direction_and_position(cx: &mut AsyncApp) -> Completion {
    if !pointer_available(cx) {
        return Completion::ignored_with("requires the isolated Xvfb pointer");
    }
    let (handle, mut events) = probe(cx).await;
    let position = point(px(64.), px(80.));
    let scale = handle
        .update(cx, |_, window, _| window.scale_factor())
        .unwrap();
    for direction in [Wheel::Up, Wheel::Down, Wheel::Left, Wheel::Right] {
        driver::scroll(handle, position, direction, cx).await;
        let event = events.next().await.unwrap();
        let Event::Wheel(at, ScrollSource::Pointer, delta) = event else {
            panic!("expected a discrete pointer wheel event, got {event:?}");
        };
        assert_eq!(device_point(at, scale), device_point(position, scale));
        // The number of lines per notch comes from the user's system settings.
        let expected = match direction {
            Wheel::Up => point(0., 1.),
            Wheel::Down => point(0., -1.),
            Wheel::Left => point(1., 0.),
            Wheel::Right => point(-1., 0.),
        };
        assert_eq!(
            delta.map(|v| if v == 0. { 0. } else { v.signum() }),
            expected,
            "{direction:?}: {delta:?}"
        );
    }
    Completion::Completed
}

fn device_point(position: Point<Pixels>, scale: f32) -> Point<i32> {
    position.map(|value| (value.as_f32() * scale).round() as i32)
}

cfg_select! {
    target_os = "macos" => { #[path = "input/macos.rs"] mod driver; }
    target_os = "windows" => { #[path = "input/windows.rs"] mod driver; }
    _ => { #[path = "input/linux.rs"] mod driver; }
}
