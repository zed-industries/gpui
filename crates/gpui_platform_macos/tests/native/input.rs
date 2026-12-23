//! Deliver events through the native backend, not GPUI's simulated input path.
use crate::{desktop::window_options, driver, macos::native_view, test};
use futures::{StreamExt, channel::mpsc};
use gpui::{
    App, AsyncApp, ClickEvent, FocusHandle, MouseButton, Pixels, Point, ScrollDelta, ScrollSource,
    Window, WindowHandle, div, point, prelude::*, px,
};
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType};
use objc2_foundation::NSPoint;
use std::{cell::RefCell, rc::Rc};

mod capture;
pub(crate) mod ime;

#[derive(Debug, PartialEq)]
enum Event {
    KeyDown(String, bool),
    KeyUp(String),
    MouseDown(Point<Pixels>),
    MouseUp(Point<Pixels>),
    Wheel(Point<Pixels>, ScrollSource, Point<f32>),
    PreciseScroll,
}

pub(crate) struct Probe {
    focus: FocusHandle,
    events: mpsc::UnboundedSender<Event>,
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
    let options = window_options();
    let handle = cx
        .open_window(options, move |window, cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            cx.new(|_| build(focus))
        })
        .await
        .unwrap();
    handle
}

async fn probe(cx: &mut AsyncApp) -> (WindowHandle<Probe>, mpsc::UnboundedReceiver<Event>) {
    let (events, receiver) = mpsc::unbounded();
    let handle = input_window(cx, move |focus| Probe { focus, events }).await;
    (handle, receiver)
}

#[test]
async fn native_key_press_reaches_the_focused_view(cx: &mut AsyncApp) {
    let (handle, mut events) = probe(cx).await;
    driver::press_f8(handle, cx).await;
    assert_eq!(
        events.next().await,
        Some(Event::KeyDown("f8".into(), false))
    );
    assert_eq!(events.next().await, Some(Event::KeyUp("f8".into())));
}

#[test]
async fn native_click_preserves_window_coordinates(cx: &mut AsyncApp) {
    let (handle, mut events) = probe(cx).await;
    let position = point(px(64.), px(80.));
    driver::drag(handle, position, position, cx).await;
    for pressed in [true, false] {
        let position_received = match events.next().await {
            Some(Event::MouseDown(p)) if pressed => p,
            Some(Event::MouseUp(p)) if !pressed => p,
            other => panic!("unexpected input: {other:?}"),
        };
        let scale = handle
            .update(cx, |_, window, _| window.scale_factor())
            .unwrap();
        assert_eq!(
            device_point(position_received, scale),
            device_point(position, scale)
        );
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Wheel {
    Up,
    Down,
    Left,
    Right,
}

#[test]
async fn wheel_preserves_axis_direction_and_position(cx: &mut AsyncApp) {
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
}

pub(crate) fn device_point(position: Point<Pixels>, scale: f32) -> Point<i32> {
    position.map(|value| (value.as_f32() * scale).round() as i32)
}

struct ClickRecorder {
    clicks: Rc<RefCell<Vec<(MouseButton, MouseButton)>>>,
}

impl Render for ClickRecorder {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let clicks = self.clicks.clone();
        let record = move |event: &ClickEvent, _: &mut Window, _: &mut App| {
            if let ClickEvent::Mouse(event) = event {
                clicks
                    .borrow_mut()
                    .push((event.down.button, event.up.button));
            }
        };
        div()
            .id("target")
            .size_full()
            .on_click(record.clone())
            .on_aux_click(record)
    }
}

#[test]
async fn control_changes_during_press_keep_its_button(cx: &mut AsyncApp) {
    let clicks = Rc::new(RefCell::new(Vec::new()));
    let handle = input_window(cx, {
        let clicks = clicks.clone();
        move |_| ClickRecorder { clicks }
    })
    .await;
    let view = handle
        .update(cx, |_, window, _| native_view(window))
        .unwrap();
    let window_number = view.window().unwrap().windowNumber();
    let location = NSPoint::new(20., view.bounds().size.height - 20.);
    let mouse_event = |event_type: NSEventType, modifiers: NSEventModifierFlags| {
        NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            event_type,
            location,
            modifiers,
            0.,
            window_number,
            None,
            0,
            1,
            1.,
        )
        .unwrap()
    };

    let control = NSEventModifierFlags::Control;
    let none = NSEventModifierFlags::empty();
    for (press, release, expected) in [
        (control, none, MouseButton::Right),
        (control, control, MouseButton::Right),
        (none, none, MouseButton::Left),
        (none, control, MouseButton::Left),
    ] {
        view.mouseDown(&mouse_event(NSEventType::LeftMouseDown, press));
        view.mouseUp(&mouse_event(NSEventType::LeftMouseUp, release));
        assert_eq!(
            clicks.take(),
            [(expected, expected)],
            "press {press:?}, release {release:?}"
        );
    }
}
