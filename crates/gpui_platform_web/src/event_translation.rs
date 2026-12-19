use gpui::{Modifiers, MouseButton, NavigationDirection, Pixels, Point, TouchId};
use gpui_util::collections::FxHashMap;

#[derive(Default)]
pub(crate) struct TouchIds {
    next: u64,
    active: FxHashMap<i32, TouchId>,
}

impl TouchIds {
    pub(crate) fn start(&mut self, pointer_id: i32) -> Option<TouchId> {
        let next = self.next.checked_add(1)?;
        let touch_id = TouchId(self.next);
        self.next = next;
        self.active.insert(pointer_id, touch_id);
        Some(touch_id)
    }

    pub(crate) fn active(&self, pointer_id: i32) -> Option<TouchId> {
        self.active.get(&pointer_id).copied()
    }

    pub(crate) fn end(&mut self, pointer_id: i32) -> Option<TouchId> {
        self.active.remove(&pointer_id)
    }
}

#[derive(Default)]
pub(crate) struct ClickState {
    last_button: Option<MouseButton>,
    last_position: Point<Pixels>,
    last_time: f64,
    pub(crate) current_count: usize,
}

impl ClickState {
    pub(crate) fn register_click(
        &mut self,
        button: MouseButton,
        position: Point<Pixels>,
        time: f64,
    ) -> usize {
        let distance = ((f32::from(position.x) - f32::from(self.last_position.x)).powi(2)
            + (f32::from(position.y) - f32::from(self.last_position.y)).powi(2))
        .sqrt();

        if self.last_button == Some(button) && (time - self.last_time) < 400.0 && distance < 5.0 {
            self.current_count += 1;
        } else {
            self.current_count = 1;
        }

        self.last_button = Some(button);
        self.last_position = position;
        self.last_time = time;
        self.current_count
    }
}

pub(crate) fn dom_mouse_button_to_gpui(button: i16) -> MouseButton {
    match button {
        0 => MouseButton::Left,
        1 => MouseButton::Middle,
        2 => MouseButton::Right,
        3 => MouseButton::Navigate(NavigationDirection::Back),
        4 => MouseButton::Navigate(NavigationDirection::Forward),
        _ => MouseButton::Left,
    }
}

/// Whether `MouseEvent.button` is set in `MouseEvent.buttons`, which swaps the
/// order of the middle and right buttons.
pub(crate) fn is_button_held(button: i16, buttons: u16) -> bool {
    let bit = match button {
        1 => 2,
        2 => 1,
        button => button,
    };
    buttons & (1 << bit) != 0
}

pub(crate) fn pressed_button(buttons: u16) -> Option<MouseButton> {
    [0, 2, 1, 3, 4, 5]
        .into_iter()
        .find(|button| is_button_held(*button, buttons))
        .map(dom_mouse_button_to_gpui)
}

/// Drops Shift from symbol keystrokes, as GPUI's Linux platform does.
pub(crate) fn keystroke_modifiers(key: &str, mut modifiers: Modifiers) -> Modifiers {
    // Browsers report the shifted character as the key (Shift+1 arrives as `!`),
    // so keeping Shift would produce `shift-!`, which never matches a `!`
    // binding. Shift stays on letters, where it distinguishes case, and on named
    // keys such as `tab` and `enter`.
    if modifiers.shift && key.chars().count() == 1 && key.to_lowercase() == key.to_uppercase() {
        modifiers.shift = false;
    }
    modifiers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_pointer_id_reuse_gets_a_new_touch_id() {
        let mut touch_ids = TouchIds::default();
        let first = touch_ids.start(7).expect("first touch id");
        let concurrent = touch_ids.start(8).expect("concurrent touch id");

        assert_ne!(first, concurrent);
        assert_eq!(touch_ids.active(7), Some(first));
        assert_eq!(touch_ids.end(7), Some(first));
        assert_eq!(touch_ids.active(7), None);

        let reused = touch_ids.start(7).expect("reused pointer touch id");
        assert_ne!(reused, first);
        assert_ne!(reused, concurrent);
    }

    #[test]
    fn pressing_another_button_restarts_the_click_count() {
        let mut clicks = ClickState::default();
        let counts = [
            MouseButton::Left,
            MouseButton::Left,
            MouseButton::Right,
            MouseButton::Left,
        ]
        .map(|button| clicks.register_click(button, Point::default(), 1000.));
        assert_eq!(counts, [1, 2, 1, 1]);
    }

    #[test]
    fn button_changes_follow_the_dom_button_mask() {
        use MouseButton::{Left, Middle, Navigate, Right};
        use NavigationDirection::{Back, Forward};

        let (right_bit, middle_bit, pen_eraser) = (0b10, 0b100, 5);
        for (button, buttons, expected) in [
            (0, 0b1, (Left, true, Some(Left))),
            (2, 0b1 | right_bit, (Right, true, Some(Left))),
            (0, right_bit, (Left, false, Some(Right))),
            (2, 0, (Right, false, None)),
            (1, middle_bit, (Middle, true, Some(Middle))),
            (1, right_bit, (Middle, false, Some(Right))),
            (3, 0b1000, (Navigate(Back), true, Some(Navigate(Back)))),
            (
                4,
                0b1_0000,
                (Navigate(Forward), true, Some(Navigate(Forward))),
            ),
            (pen_eraser, 0b10_0000, (Left, true, Some(Left))),
        ] {
            assert_eq!(
                (
                    dom_mouse_button_to_gpui(button),
                    is_button_held(button, buttons),
                    pressed_button(buttons),
                ),
                expected,
                "button {button}, buttons {buttons:#b}"
            );
        }
    }

    #[test]
    fn shift_is_dropped_only_from_symbol_keys() {
        let shift = Modifiers::shift();
        assert_eq!(keystroke_modifiers("!", shift), Modifiers::none());
        assert_eq!(keystroke_modifiers("?", shift), Modifiers::none());
        assert_eq!(keystroke_modifiers("a", shift), shift);
        assert_eq!(keystroke_modifiers("tab", shift), shift);
        let control_shift = Modifiers::control_shift();
        assert_eq!(
            keystroke_modifiers("!", control_shift),
            Modifiers::control()
        );
    }
}
