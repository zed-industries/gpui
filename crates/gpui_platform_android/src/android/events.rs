//! Convert NativeActivity input without allocating a batch for each motion event.

use android_activity::{
    AndroidApp,
    input::{InputEvent, KeyAction, KeyMapChar, Keycode, MetaState, MotionAction},
};
use gpui::{
    KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, PlatformInput, TouchEvent, TouchId, TouchPhase,
    point, px,
};
use std::time::{Duration, Instant};

fn motion_time(sample_ns: i64) -> Instant {
    // AMotionEvent_getEventTime uses System.nanoTime's CLOCK_MONOTONIC time base.
    let mut clock = std::mem::MaybeUninit::uninit();
    // SAFETY: clock is writable and clock_gettime initializes it on success.
    let uptime = unsafe {
        if libc::clock_gettime(libc::CLOCK_MONOTONIC, clock.as_mut_ptr()) != 0 {
            return Instant::now();
        }
        clock.assume_init()
    };
    crate::input::sample_time(
        Instant::now(),
        Duration::new(uptime.tv_sec as u64, uptime.tv_nsec as u32),
        sample_ns,
    )
}

pub(super) fn dispatch_event(
    app: &AndroidApp,
    event: &InputEvent<'_>,
    scale: f32,
    mut send: impl FnMut(PlatformInput) -> bool,
) -> bool {
    match event {
        InputEvent::MotionEvent(motion) => {
            let (phase, index) = match motion.action() {
                MotionAction::Down => (TouchPhase::Started, Some(0)),
                MotionAction::PointerDown => (TouchPhase::Started, Some(motion.pointer_index())),
                MotionAction::Move => (TouchPhase::Moved, None),
                MotionAction::Up => (TouchPhase::Ended, Some(0)),
                MotionAction::PointerUp => (TouchPhase::Ended, Some(motion.pointer_index())),
                MotionAction::Cancel => (TouchPhase::Cancelled, None),
                _ => return false,
            };
            let timestamp = Some(motion_time(motion.event_time()));
            let mut handled = false;
            for (i, pointer) in motion.pointers().enumerate() {
                if index.is_some_and(|index| index != i) {
                    continue;
                }
                let pressure = pointer.pressure();
                handled |= send(PlatformInput::Touch(TouchEvent {
                    id: TouchId(pointer.pointer_id() as u64),
                    phase,
                    position: point(px(pointer.x() / scale), px(pointer.y() / scale)),
                    predicted_position: None,
                    force: pressure.is_finite().then(|| pressure.clamp(0.0, 1.0)),
                    timestamp,
                }));
            }
            handled
        }
        InputEvent::KeyEvent(event) => {
            let Some(key) = keycode_to_gpui_key(event.key_code()) else {
                return false;
            };
            let modifiers = convert_modifiers(event.meta_state());
            let key_char = match app
                .device_key_character_map(event.device_id())
                .ok()
                .and_then(|map| map.get(event.key_code(), event.meta_state()).ok())
            {
                Some(KeyMapChar::Unicode(c)) if !c.is_control() => Some(c.to_string()),
                Some(_) => None,
                None => crate::input::fallback_character(key, modifiers.shift),
            };
            let keystroke = Keystroke {
                modifiers,
                key: key.into(),
                key_char,
            };
            match event.action() {
                KeyAction::Down => send(PlatformInput::KeyDown(KeyDownEvent {
                    keystroke,
                    is_held: event.repeat_count() > 0,
                    prefer_character_input: false,
                })),
                KeyAction::Up => send(PlatformInput::KeyUp(KeyUpEvent { keystroke })),
                _ => false,
            }
        }
        _ => false,
    }
}

fn convert_modifiers(meta: MetaState) -> Modifiers {
    Modifiers {
        control: meta.ctrl_on(),
        alt: meta.alt_on(),
        shift: meta.shift_on(),
        platform: meta.meta_on(),
        function: meta.function_on(),
    }
}

fn keycode_to_gpui_key(keycode: Keycode) -> Option<&'static str> {
    Some(match keycode {
        Keycode::A => "a",
        Keycode::B => "b",
        Keycode::C => "c",
        Keycode::D => "d",
        Keycode::E => "e",
        Keycode::F => "f",
        Keycode::G => "g",
        Keycode::H => "h",
        Keycode::I => "i",
        Keycode::J => "j",
        Keycode::K => "k",
        Keycode::L => "l",
        Keycode::M => "m",
        Keycode::N => "n",
        Keycode::O => "o",
        Keycode::P => "p",
        Keycode::Q => "q",
        Keycode::R => "r",
        Keycode::S => "s",
        Keycode::T => "t",
        Keycode::U => "u",
        Keycode::V => "v",
        Keycode::W => "w",
        Keycode::X => "x",
        Keycode::Y => "y",
        Keycode::Z => "z",
        Keycode::Keycode0 => "0",
        Keycode::Keycode1 => "1",
        Keycode::Keycode2 => "2",
        Keycode::Keycode3 => "3",
        Keycode::Keycode4 => "4",
        Keycode::Keycode5 => "5",
        Keycode::Keycode6 => "6",
        Keycode::Keycode7 => "7",
        Keycode::Keycode8 => "8",
        Keycode::Keycode9 => "9",
        Keycode::Enter | Keycode::NumpadEnter => "enter",
        Keycode::Tab => "tab",
        Keycode::Space => "space",
        Keycode::Del => "backspace",
        Keycode::ForwardDel => "delete",
        Keycode::Escape | Keycode::Back => "escape",
        Keycode::DpadUp => "up",
        Keycode::DpadDown => "down",
        Keycode::DpadLeft => "left",
        Keycode::DpadRight => "right",
        Keycode::MoveHome => "home",
        Keycode::MoveEnd => "end",
        Keycode::PageUp => "pageup",
        Keycode::PageDown => "pagedown",
        Keycode::Minus => "-",
        Keycode::Equals => "=",
        Keycode::LeftBracket => "[",
        Keycode::RightBracket => "]",
        Keycode::Backslash => "\\",
        Keycode::Semicolon => ";",
        Keycode::Apostrophe => "'",
        Keycode::Comma => ",",
        Keycode::Period => ".",
        Keycode::Slash => "/",
        Keycode::Grave => "`",
        _ => return None,
    })
}
