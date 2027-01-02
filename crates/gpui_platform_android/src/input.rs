use std::time::{Duration, Instant};

pub(crate) fn sample_time(now: Instant, uptime: Duration, sample_ns: i64) -> Instant {
    let Ok(ns) = u64::try_from(sample_ns) else {
        return now;
    };
    now.checked_sub(uptime.saturating_sub(Duration::from_nanos(ns)))
        .unwrap_or(now)
}

// Only used when the device key map is unavailable, not for dead keys.
pub(crate) fn fallback_character(key: &str, shift: bool) -> Option<String> {
    if key == "space" {
        return Some(" ".into());
    }
    let [byte] = *key.as_bytes() else { return None };
    if !shift {
        return Some(key.into());
    }
    let shifted = match byte {
        b'0'..=b'9' => b")!@#$%^&*("[(byte - b'0') as usize],
        b'a'..=b'z' => byte.to_ascii_uppercase(),
        _ => return None,
    };
    Some(char::from(shifted).to_string())
}

pub(crate) fn dispatch(
    input: gpui::PlatformInput,
    send: impl FnOnce(gpui::PlatformInput) -> gpui::DispatchEventResult,
    insert: impl FnOnce(&str) -> bool,
) -> bool {
    let text = match &input {
        gpui::PlatformInput::KeyDown(event)
            if event
                .keystroke
                .modifiers
                .is_subset_of(&gpui::Modifiers::shift()) =>
        {
            event.keystroke.key_char.clone()
        }
        _ => None,
    };
    let result = send(input);
    !result.propagate || result.default_prevented || text.as_deref().is_some_and(insert)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_map_fallback_distinguishes_characters_from_named_keys() {
        for (key, shifted) in [
            ("0", ")"),
            ("1", "!"),
            ("9", "("),
            ("z", "Z"),
            ("space", " "),
        ] {
            assert_eq!(fallback_character(key, true).as_deref(), Some(shifted));
        }
        assert_eq!(fallback_character("a", false).as_deref(), Some("a"));
        assert_eq!(fallback_character("escape", false), None);
    }

    #[test]
    fn only_unconsumed_printable_keys_insert_text() {
        use gpui::{DispatchEventResult, KeyDownEvent, Keystroke, Modifiers, PlatformInput};
        let mut text = String::new();
        for (modifiers, propagate, default_prevented, handled) in [
            (Modifiers::shift(), true, false, true),
            (Modifiers::control(), true, false, false),
            (Modifiers::default(), false, false, true),
            (Modifiers::default(), true, true, true),
        ] {
            let event = PlatformInput::KeyDown(KeyDownEvent {
                keystroke: Keystroke {
                    key: "a".into(),
                    key_char: Some("Ä".into()),
                    modifiers,
                },
                is_held: false,
                prefer_character_input: false,
            });
            assert_eq!(
                dispatch(
                    event,
                    |_| DispatchEventResult {
                        propagate,
                        default_prevented
                    },
                    |s| {
                        text.push_str(s);
                        true
                    }
                ),
                handled
            );
        }
        assert_eq!(text, "Ä");
    }

    #[test]
    fn queued_motion_retains_hardware_sample_spacing() {
        let now = Instant::now();
        let uptime = Duration::from_secs(2);
        let down = sample_time(now, uptime, 1_950_000_000);
        let moved = sample_time(now, uptime, 1_970_000_000);
        assert_eq!(moved - down, Duration::from_millis(20));
        assert_eq!(now - moved, Duration::from_millis(30));
        assert_eq!(sample_time(now, uptime, 2_000_000_001), now);
        assert_eq!(sample_time(now, uptime, -1), now);
    }
}
