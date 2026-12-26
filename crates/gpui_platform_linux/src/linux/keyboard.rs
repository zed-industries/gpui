use std::rc::Rc;

use gpui::{
    KeybindingKeystroke, Keystroke, PlatformKeyboardLayout, PlatformKeyboardMapper, SharedString,
};
use gpui_util::collections::FxHashMap;
#[cfg(any(feature = "wayland", feature = "x11"))]
use xkbcommon::xkb;

#[cfg(any(feature = "wayland", feature = "x11"))]
pub(crate) enum ImeInput {
    InsertText(String),
    CommitOnPointerPress(String),
    SetMarkedText(String, Option<std::ops::Range<usize>>),
    UnmarkText,
    DeleteText,
    /// Empties the marked text, and leaves a field without any alone.
    #[cfg(feature = "x11")]
    ClearMarkedText,
}

#[cfg(any(feature = "wayland", feature = "x11"))]
impl ImeInput {
    /// An empty XIM preedit can arrive after a pointer press has ended the
    /// composition. The field may have a selection by then, which an empty
    /// `SetMarkedText` would delete.
    #[cfg(feature = "x11")]
    pub(crate) fn from_xim_preedit(text: String) -> Self {
        if text.is_empty() {
            Self::ClearMarkedText
        } else {
            Self::SetMarkedText(text, None)
        }
    }

    pub(crate) fn dispatch(self, handler: &mut gpui::PlatformInputHandler) {
        match self {
            Self::InsertText(text) => handler.replace_text_in_range(None, &text),
            Self::CommitOnPointerPress(text) => handler.commit_text_on_pointer_press(&text),
            Self::SetMarkedText(text, selection) => {
                handler.replace_and_mark_text_in_range(None, &text, selection);
            }
            Self::UnmarkText => handler.unmark_text(),
            Self::DeleteText => {
                if let Some(marked) = handler.marked_text_range() {
                    handler.replace_text_in_range(Some(marked), "");
                }
            }
            #[cfg(feature = "x11")]
            Self::ClearMarkedText => {
                if handler.marked_text_range().is_some() {
                    handler.replace_and_mark_text_in_range(None, "", None);
                }
            }
        }
    }
}

#[derive(Clone, PartialEq)]
pub(crate) struct LinuxKeyboardLayout {
    name: SharedString,
    mapper: Rc<LinuxKeyboardMapper>,
}

impl PlatformKeyboardLayout for LinuxKeyboardLayout {
    fn id(&self) -> &str {
        &self.name
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn mapper(&self) -> Rc<dyn PlatformKeyboardMapper> {
        self.mapper.clone()
    }
}

impl LinuxKeyboardLayout {
    /// A layout without a keymap. Its mapper leaves bindings as written.
    pub(crate) fn new(name: SharedString) -> Self {
        Self {
            name,
            mapper: Rc::default(),
        }
    }

    /// The active layout of `state`.
    #[cfg(any(feature = "wayland", feature = "x11"))]
    pub(crate) fn from_xkb(state: &xkb::State) -> Self {
        let keymap = state.get_keymap();
        let layout = state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE);
        Self {
            name: keymap.layout_get_name(layout).to_string().into(),
            mapper: Rc::new(LinuxKeyboardMapper::new(&keymap, layout)),
        }
    }
}

/// Whether keystrokes for `key` leave out the Shift that was held to type it.
pub(crate) fn shift_is_part_of_key(key: &str) -> bool {
    key.chars().count() == 1 && key.to_lowercase() == key.to_uppercase()
}

/// Rewrites bindings such as `alt-shift-1` to the `alt-!` that
/// `keystroke_from_xkb` reports for that key press.
#[derive(Default, PartialEq)]
struct LinuxKeyboardMapper {
    shifted_keys: ShiftedKeys,
    /// With several layouts, xkbcommon can take the character from another one
    /// while Ctrl is held.
    shifted_keys_with_control: ShiftedKeys,
}

/// The key reported while Shift is held, by the digit or symbol of that key.
type ShiftedKeys = FxHashMap<String, String>;

impl PlatformKeyboardMapper for LinuxKeyboardMapper {
    // Linux still ignores `use_key_equivalents`. Both ß and - on a German
    // layout report -, so we can't identify a physical key from that alone.
    fn map_key_equivalent(
        &self,
        mut keystroke: Keystroke,
        _use_key_equivalents: bool,
    ) -> KeybindingKeystroke {
        let shifted_keys = if keystroke.modifiers.control {
            &self.shifted_keys_with_control
        } else {
            &self.shifted_keys
        };
        if keystroke.modifiers.shift
            && let Some(shifted_key) = shifted_keys.get(&keystroke.key)
        {
            keystroke.key.clone_from(shifted_key);
            keystroke.modifiers.shift = !shift_is_part_of_key(shifted_key);
        }
        KeybindingKeystroke::from_keystroke(keystroke)
    }

    fn get_key_equivalents(&self) -> Option<&FxHashMap<char, char>> {
        None
    }
}

#[cfg(any(feature = "wayland", feature = "x11"))]
impl LinuxKeyboardMapper {
    fn new(keymap: &xkb::Keymap, layout: xkb::LayoutIndex) -> Self {
        let mask = |name: &str| 1u32.checked_shl(keymap.mod_get_index(name));
        let (Some(shift), Some(ctrl)) = (mask(xkb::MOD_NAME_SHIFT), mask(xkb::MOD_NAME_CTRL))
        else {
            return Self::default();
        };
        let press = |mask| {
            let mut state = xkb::State::new(keymap);
            state.update_mask(mask, 0, 0, 0, 0, layout);
            let modifiers = super::modifiers_from_xkb(&state);
            move |keycode| super::keystroke_from_xkb(&state, modifiers, keycode)
        };
        let plain = press(0);
        let shifted = press(shift);
        let control = press(ctrl);
        let control_shift = press(ctrl | shift);

        #[derive(Default)]
        struct Candidates {
            direct: ShiftedKeys,
            fallback: ShiftedKeys,
            symbols: Vec<String>,
        }
        // XKB includes the extra ISO key even on ANSI keyboards. Use its
        // unshifted symbol only if no other key types it on either level.
        let iso = keymap.key_by_name("LSGT");
        let mut iso_symbol = iso.map(|code| plain(code).key);
        let mut keys = Candidates::default();
        let mut with_control = Candidates::default();
        keymap.key_for_each(|_, code| {
            if keymap.num_layouts_for_key(code) == 0 {
                return;
            }
            let text = plain(code);
            let shifted_text = shifted(code);
            if Some(code) != iso && shifted_text.key_char == iso_symbol {
                iso_symbol = None;
            }
            let direct = text.key_char.as_ref() == Some(&text.key);
            let shifted_direct = shifted_text.key_char.as_ref() == Some(&shifted_text.key);
            let record = |keys: &mut Candidates, base: &str, shifted: &str| {
                if Some(code) != iso
                    && shift_is_part_of_key(&text.key)
                    && (direct || base != shifted)
                {
                    let map = if direct {
                        &mut keys.direct
                    } else {
                        &mut keys.fallback
                    };
                    map.entry(text.key.clone())
                        .or_insert_with(|| shifted.to_owned());
                }
                if shift_is_part_of_key(shifted) && (shifted_direct || base != shifted) {
                    keys.symbols.push(shifted.to_owned());
                }
            };
            record(&mut keys, &text.key, &shifted_text.key);
            record(
                &mut with_control,
                &control(code).key,
                &control_shift(code).key,
            );
        });

        if let (Some(code), Some(key)) = (iso, iso_symbol)
            && shift_is_part_of_key(&key)
        {
            keys.direct
                .entry(key.clone())
                .or_insert_with(|| shifted(code).key);
            with_control
                .direct
                .entry(key)
                .or_insert_with(|| control_shift(code).key);
        }

        // Prefer a key that types the symbol without Shift, then a US fallback
        // such as German ö for ;. French digits only occur with Shift.
        let finish = |mut keys: Candidates| {
            for (key, shifted) in keys.fallback {
                keys.direct.entry(key).or_insert(shifted);
            }
            for key in keys.symbols {
                keys.direct.entry(key.clone()).or_insert(key);
            }
            keys.direct
        };
        Self {
            shifted_keys: finish(keys),
            shifted_keys_with_control: finish(with_control),
        }
    }
}

#[cfg(all(test, any(feature = "wayland", feature = "x11")))]
mod layout_tests {
    use super::*;
    use crate::linux::keystroke_from_xkb;
    use gpui::{Modifiers, OperatingSystem};

    const LAYOUTS: [(&str, &str, xkb::LayoutIndex); 9] = [
        ("us", "", 0),
        ("us", "intl", 0),
        ("de", "", 0),
        ("de", "neo", 0),
        ("fr", "", 0),
        ("ru", "", 0),
        ("us,ru", "", 0),
        ("us,ru", "", 1),
        ("us,de", "", 1),
    ];

    struct Keyboard {
        keymap: xkb::Keymap,
        group: xkb::LayoutIndex,
    }

    impl Keyboard {
        fn new(layouts: &str, variants: &str, group: xkb::LayoutIndex) -> Self {
            let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
            let keymap = xkb::Keymap::new_from_names(
                &context,
                "",
                "pc105",
                layouts,
                variants,
                None,
                xkb::COMPILE_NO_FLAGS,
            )
            .expect("test keymap should compile");
            Self { keymap, group }
        }

        fn state(&self, modifiers: Modifiers, altgr: bool) -> xkb::State {
            let mut mask = 0;
            for (held, name) in [
                (modifiers.shift, xkb::MOD_NAME_SHIFT),
                (modifiers.control, xkb::MOD_NAME_CTRL),
                (modifiers.alt, xkb::MOD_NAME_ALT),
                (modifiers.platform, xkb::MOD_NAME_LOGO),
                (altgr, xkb::MOD_NAME_ISO_LEVEL3_SHIFT),
            ] {
                if held {
                    mask |= 1u32
                        .checked_shl(self.keymap.mod_get_index(name))
                        .expect(name);
                }
            }
            let mut state = xkb::State::new(&self.keymap);
            state.update_mask(mask, 0, 0, 0, 0, self.group);
            state
        }

        fn layout(&self) -> LinuxKeyboardLayout {
            LinuxKeyboardLayout::from_xkb(&self.state(Modifiers::none(), false))
        }

        fn press(&self, key_name: &str, modifiers: Modifiers, altgr: bool) -> Keystroke {
            let keycode = self.keymap.key_by_name(key_name).expect(key_name);
            keystroke_from_xkb(&self.state(modifiers, altgr), modifiers, keycode)
        }

        /// Maps a binding the way `KeyBinding::load` does.
        fn load(&self, binding: Keystroke) -> KeybindingKeystroke {
            KeybindingKeystroke::new_with_mapper(binding, false, &*self.layout().mapper())
        }
    }

    fn parse(binding: &str) -> Keystroke {
        Keystroke::parse_with_os(binding, OperatingSystem::Linux).expect(binding)
    }

    #[test]
    fn bindings_match_the_keys_they_name() {
        let us = Keyboard::new("us", "", 0);
        let intl = Keyboard::new("us", "intl", 0);
        let german = Keyboard::new("de", "", 0);
        let turkish = Keyboard::new("tr", "", 0);
        let french = Keyboard::new("fr", "", 0);
        let russian = Keyboard::new("ru", "", 0);
        let us_then_russian = Keyboard::new("us,ru", "", 1);

        for (keyboard, binding, loaded, key_name) in [
            (&us, "alt-shift-1", "alt-!", "AE01"),
            (&us, "alt-!", "alt-!", "AE01"),
            (&us, "ctrl-shift-/", "ctrl-?", "AB10"),
            (&us, "ctrl-?", "ctrl-?", "AB10"),
            (&us, "ctrl-shift-<", "ctrl-<", "AB08"),
            (&us, "ctrl-shift->", "ctrl->", "AB09"),
            (&us, "ctrl-shift-,", "ctrl-<", "AB08"),
            (&us, "ctrl-shift-=", "ctrl-+", "AE12"),
            (&us, "shift-1", "!", "AE01"),
            (&us, "alt-shift-a", "alt-shift-a", "AC01"),
            (&us, "ctrl-shift-enter", "ctrl-shift-enter", "RTRN"),
            (&us, "shift-tab", "shift-tab", "TAB"),
            (&us, "shift-f5", "shift-f5", "FK05"),
            (&intl, "alt-shift-'", "alt-\"", "AC11"),
            // Turkish Shift+Ç is reported as < but types Ç.
            (&turkish, "ctrl-shift-<", "ctrl->", "LSGT"),
            (&german, "ctrl-shift-<", "ctrl->", "LSGT"),
            (&german, "alt-shift-1", "alt-!", "AE01"),
            // `§` is reported by name, which keeps Shift.
            (&german, "alt-shift-3", "alt-shift-section", "AE03"),
            (&german, "alt-shift-7", "alt-/", "AE07"),
            // `ß` is reported as `-` too, but this layout has a real `-` key.
            (&german, "ctrl-shift--", "ctrl-_", "AB10"),
            // `ö` is reported as `;`.
            (&german, "ctrl-shift-;", "ctrl-:", "AC10"),
            (&french, "ctrl-shift-<", "ctrl->", "LSGT"),
            (&french, "alt-shift-1", "alt-1", "AE01"),
            (&french, "alt-shift-;", "alt-.", "AB08"),
            (&french, "ctrl-shift-a", "ctrl-shift-a", "AD01"),
            (&russian, "alt-shift-1", "alt-!", "AE01"),
            (&russian, "alt-shift-2", "alt-\"", "AE02"),
            (&russian, "alt-shift-[", "alt-{", "AD11"),
            (&russian, "ctrl-shift-s", "ctrl-shift-s", "AC02"),
            // `№` is reported by name, but as the US `#` while Ctrl is held.
            (
                &us_then_russian,
                "alt-shift-3",
                "alt-shift-numerosign",
                "AE03",
            ),
            (&us_then_russian, "ctrl-shift-3", "ctrl-#", "AE03"),
        ] {
            let name = keyboard.layout().name;
            let target = keyboard.load(parse(binding));
            assert_eq!(
                target.unparse(OperatingSystem::Linux),
                loaded,
                "{binding} on {name}"
            );
            let modifiers = Modifiers {
                shift: true,
                ..parse(binding).modifiers
            };
            let typed = keyboard.press(key_name, modifiers, false);
            assert!(
                typed.should_match(&target),
                "{binding} on {name}: {typed:?}"
            );
        }
    }

    #[test]
    fn shift_with_any_number_row_key_matches() {
        for (layouts, variants, group) in LAYOUTS {
            let keyboard = Keyboard::new(layouts, variants, group);
            let mapper = keyboard.layout().mapper();
            for number in 1..=12 {
                let key_name = format!("AE{number:02}");
                let plain = keyboard.press(&key_name, Modifiers::none(), false);
                if plain.key_char.as_ref() != Some(&plain.key) {
                    continue;
                }
                for prefix in ["shift", "ctrl-shift", "alt-shift", "super-shift"] {
                    let binding = format!("{prefix}-{}", plain.key);
                    let stroke = parse(&binding);
                    let typed = keyboard.press(&key_name, stroke.modifiers, false);
                    assert!(
                        typed.should_match(&mapper.map_key_equivalent(stroke, false)),
                        "{binding} on {layouts} {variants}: {typed:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn bindings_the_layout_cannot_type_with_shift_stay_as_written() {
        let german = Keyboard::new("de", "", 0);
        // `@` is AltGr+Q.
        let typed = german.press("AD01", Modifiers::control(), true);
        assert!(typed.should_match(&german.load(parse("ctrl-@"))));

        let unknown = LinuxKeyboardLayout::new("unknown".into());
        for (layout, binding) in [
            (german.layout(), "ctrl-shift-@"),
            (german.layout(), "ctrl-shift-nosuchkey"),
            (unknown, "alt-shift-1"),
        ] {
            let target =
                KeybindingKeystroke::new_with_mapper(parse(binding), false, &*layout.mapper());
            assert_eq!(target.inner(), &parse(binding));
        }
    }

    #[test]
    fn bindings_that_match_without_a_mapper_still_match() {
        for (layouts, variants, group) in LAYOUTS {
            let keyboard = Keyboard::new(layouts, variants, group);
            let mapper = keyboard.layout().mapper();
            let keymap = &keyboard.keymap;
            for held in 0..16 {
                let modifiers = Modifiers {
                    shift: held & 1 != 0,
                    control: held & 2 != 0,
                    alt: held & 4 != 0,
                    ..Modifiers::none()
                };
                let state = keyboard.state(modifiers, held & 8 != 0);
                for code in keymap.min_keycode().raw()..=keymap.max_keycode().raw() {
                    let typed = keystroke_from_xkb(&state, modifiers, code.into());
                    let binding = Keystroke {
                        key_char: None,
                        ..typed.clone()
                    };
                    for equivalents in [false, true] {
                        let target = mapper.map_key_equivalent(binding.clone(), equivalents);
                        assert!(
                            typed.should_match(&target),
                            "{layouts} {variants}: {typed:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn layout_changes_when_only_its_keys_do() {
        let mut keyboard = Keyboard::new("us,de", "", 0);
        let first = keyboard.layout();
        assert!(first == keyboard.layout());

        // Simulate two groups with the same name but different Shift+2.
        keyboard.group = 1;
        let mut second = keyboard.layout();
        second.name = first.name.clone();
        assert!(first != second);
    }
}

#[cfg(all(test, feature = "x11"))]
mod tests {
    use super::ImeInput;
    use gpui::{
        App, Bounds, Empty, InputHandler, Pixels, PlatformInputHandler, Point, TestAppContext,
        UTF16Selection, Window,
    };
    use std::{cell::RefCell, ops::Range, rc::Rc};

    /// An ASCII field, so that bytes and UTF-16 units agree.
    #[derive(Clone, Debug, PartialEq)]
    struct Field {
        text: String,
        selected: Range<usize>,
        marked: Option<Range<usize>>,
    }

    #[derive(Debug, PartialEq)]
    enum Edit {
        Replace,
        ReplaceAndMark,
    }

    #[derive(Clone)]
    struct Handler {
        field: Rc<RefCell<Field>>,
        edits: Rc<RefCell<Vec<Edit>>>,
    }

    impl Handler {
        fn replace(&self, range: Option<Range<usize>>, text: &str, mark: bool) {
            let mut field = self.field.borrow_mut();
            let range = range
                .or(field.marked.take())
                .unwrap_or(field.selected.clone());
            field.text.replace_range(range.clone(), text);
            let end = range.start + text.len();
            field.selected = end..end;
            field.marked = (mark && !text.is_empty()).then_some(range.start..end);
        }
    }

    impl InputHandler for Handler {
        fn selected_text_range(
            &mut self,
            _: bool,
            _: &mut Window,
            _: &mut App,
        ) -> Option<UTF16Selection> {
            Some(UTF16Selection {
                range: self.field.borrow().selected.clone(),
                reversed: false,
            })
        }

        fn marked_text_range(&mut self, _: &mut Window, _: &mut App) -> Option<Range<usize>> {
            self.field.borrow().marked.clone()
        }

        fn text_for_range(
            &mut self,
            range: Range<usize>,
            _: &mut Option<Range<usize>>,
            _: &mut Window,
            _: &mut App,
        ) -> Option<String> {
            self.field.borrow().text.get(range).map(Into::into)
        }

        fn replace_text_in_range(
            &mut self,
            range: Option<Range<usize>>,
            text: &str,
            _: &mut Window,
            _: &mut App,
        ) {
            self.edits.borrow_mut().push(Edit::Replace);
            self.replace(range, text, false);
        }

        fn replace_and_mark_text_in_range(
            &mut self,
            range: Option<Range<usize>>,
            text: &str,
            _: Option<Range<usize>>,
            _: &mut Window,
            _: &mut App,
        ) {
            self.edits.borrow_mut().push(Edit::ReplaceAndMark);
            self.replace(range, text, true);
        }

        fn unmark_text(&mut self, _: &mut Window, _: &mut App) {
            self.field.borrow_mut().marked = None;
        }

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

    fn handler(cx: &mut TestAppContext, field: Field) -> (PlatformInputHandler, Handler) {
        let handler = Handler {
            field: Rc::new(RefCell::new(field)),
            edits: Rc::default(),
        };
        let window = cx.add_window(|_, _| Empty);
        let cx = window
            .update(cx, |_, window, cx| window.to_async(cx))
            .unwrap();
        (
            PlatformInputHandler::new(cx, Box::new(handler.clone())),
            handler,
        )
    }

    fn composing() -> Field {
        Field {
            text: "kanaABCDE".into(),
            selected: 4..4,
            marked: Some(0..4),
        }
    }

    #[gpui::test]
    fn clearing_the_preedit_after_a_press_keeps_the_selection(cx: &mut TestAppContext) {
        let (mut platform, handler) = handler(cx, composing());
        // A shift-click while composing: the press unmarks, the click selects,
        // and then the input method's answer to the reset arrives.
        ImeInput::UnmarkText.dispatch(&mut platform);
        handler.field.borrow_mut().selected = 4..9;
        ImeInput::from_xim_preedit(String::new()).dispatch(&mut platform);
        let expected = Field {
            text: "kanaABCDE".into(),
            selected: 4..9,
            marked: None,
        };
        assert_eq!(*handler.field.borrow(), expected);
        assert_eq!(*handler.edits.borrow(), []);
    }

    /// Fields may report `replace_text_in_range` as an edit of the document,
    /// which cancelling a composition is not.
    #[gpui::test]
    fn clearing_the_preedit_removes_the_marked_text(cx: &mut TestAppContext) {
        let (mut platform, handler) = handler(cx, composing());
        ImeInput::from_xim_preedit("kan".into()).dispatch(&mut platform);
        assert_eq!(handler.field.borrow().marked, Some(0..3));
        ImeInput::from_xim_preedit(String::new()).dispatch(&mut platform);
        let expected = Field {
            text: "ABCDE".into(),
            selected: 0..0,
            marked: None,
        };
        assert_eq!(*handler.field.borrow(), expected);
        assert_eq!(
            *handler.edits.borrow(),
            [Edit::ReplaceAndMark, Edit::ReplaceAndMark]
        );
    }
}
