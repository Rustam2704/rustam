use xkbcommon::xkb;

use super::input::InputEvent;

/// A read-only copy of the keymap supplied by the compositor.
#[derive(Default)]
pub struct Layouts {
    keymap: Option<xkb::Keymap>,
    layout: u32,
    /// The layout that stands for the kitty protocol's base layout key.
    base: u32,
}

/// The kitty protocol defines the base layout key by the standard PC-101 (US) layout.
/// The compositor's set has no such fixed member, so the first layout whose A key
/// gives a Latin letter stands for it; without one, the first layout.
fn latin_layout(keymap: &xkb::Keymap) -> u32 {
    let key_a = xkb::Keycode::new(30 + 8);
    (0..keymap.num_layouts())
        .find(|&layout| {
            keymap
                .key_get_syms_by_level(key_a, layout, 0)
                .first()
                .is_some_and(|sym| (u32::from(b'a')..=u32::from(b'z')).contains(&sym.raw()))
        })
        .unwrap_or(0)
}

impl Layouts {
    pub fn set_keymap(&mut self, text: &str) {
        self.layout = 0;
        self.base = 0;
        self.keymap = if text.contains('\0') {
            None
        } else {
            xkb::Keymap::new_from_string(
                &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
                text.to_owned(),
                xkb::KEYMAP_FORMAT_TEXT_V1,
                xkb::KEYMAP_COMPILE_NO_FLAGS,
            )
        };
        if let Some(keymap) = &self.keymap {
            self.base = latin_layout(keymap);
        }
    }

    pub fn set_layout(&mut self, layout: u32) {
        self.layout = layout;
    }

    /// `raw_code` is the evdev code; XKB keycodes have an offset of eight.
    pub fn levels(&self, raw_code: u32) -> (u32, u32) {
        let Some(keymap) = &self.keymap else {
            return (0, 0);
        };
        let Some(code) = raw_code.checked_add(8) else {
            return (0, 0);
        };
        let code = xkb::Keycode::new(code);
        let symbol = |layout| {
            keymap
                .key_get_syms_by_level(code, layout, 0)
                .first()
                .map_or(0, |sym| sym.raw())
        };
        (symbol(self.layout), symbol(self.base))
    }
}

/// The keys the keyboard's compose state took (RU-127(3)). smithay's keyboard feeds every press to the compose state of
/// the locale's table and gives the press its text only when the state says so: `None` for a dead key, the Compose key
/// and every key of a sequence not ended yet (`Composing`), for a key that breaks a sequence (`Cancelled`, which
/// xkbcommon says to drop) and for a modifier (`Ignored`); the key that ends a sequence carries the composed character.
/// Such a press is the compose state's, not a key for anything in the window: given on, it dismissed the highlighted
/// input box before the composed character came, and the terminal's encoder typed the keysym of a key inside a sequence
/// (`o` of Compose, o, e). A press without text that is not a modifier is dropped here, with its repeats and its release.
#[derive(Default)]
pub struct Composing {
    /// The raw codes whose press the compose state took and whose release has not come.
    taken: Vec<u32>,
    /// The keys that went on to the window and are held, each with the text of its press.
    held: Vec<(u32, Option<String>)>,
}

impl Composing {
    /// Whether the key event goes on to the window: `false` for a press, a repeat or a release of a key the compose state
    /// took. `text` is smithay's `KeyEvent::utf8` (a release has none). A repeat the compositor sends (`wl_keyboard`'s
    /// `repeated` key state, KWin's) comes without text, as smithay gives text to presses only: such a repeat of a held
    /// key that went on takes the text of its press, so the held key is no compose key and repeats whole (Ctrl+Backspace,
    /// Backspace, a letter). Smithay's own timer repeat (a compositor that sends none) works the text out again with the
    /// modifiers of the moment; the two differ only when a modifier is changed in the middle of a hold.
    pub fn passes(&mut self, raw: u32, keysym: u32, text: &mut Option<String>, pressed: bool, repeat: bool) -> bool {
        if !pressed {
            self.held.retain(|(r, _)| *r != raw);
            let Some(at) = self.taken.iter().position(|r| *r == raw) else { return true };
            self.taken.remove(at);
            return false;
        }
        if repeat
            && text.is_none()
            && let Some((_, own)) = self.held.iter().find(|(r, _)| *r == raw)
        {
            text.clone_from(own);
            return true;
        }
        if text.is_some() || xkb_modifier(keysym) {
            if !repeat {
                self.held.retain(|(r, _)| *r != raw);
                self.held.push((raw, text.clone()));
            }
            return true;
        }
        if !self.taken.contains(&raw) {
            self.taken.push(raw);
        }
        false
    }
    /// The keyboard left: no release comes for what is held.
    pub fn clear(&mut self) {
        self.taken.clear();
        self.held.clear();
    }
}

/// xkbcommon's modifier keysyms (`xkb_keysym_is_modifier`): Shift … Hyper, ISO_Lock … ISO_Level5_Lock, Mode_switch and
/// Num_Lock. The compose state ignores them, so their press has no text and is still the window's.
fn xkb_modifier(keysym: u32) -> bool {
    (0xffe1..=0xffee).contains(&keysym) || (0xfe01..=0xfe13).contains(&keysym) || matches!(keysym, 0xff7e | 0xff7f)
}

pub fn keypad_keysym(keysym: u32) -> bool {
    (0xff80..=0xffbd).contains(&keysym)
}

/// The plain key a keypad navigation keysym moves like in the window's own widgets (GTK's widgets do the same: `GDK_KEY_KP_Home`
/// moves like Home): with Num Lock off the keypad sends KP_Home, KP_End, KP_Prior, KP_Next, the arrows, KP_Insert and KP_Delete, and
/// KP_Enter always. Any other keysym (the keypad's digits and operators, which are text with Num Lock on) is returned as it is.
/// Only the window's widgets read the twin; the terminal gets the keysym as the compositor gave it (`Ui::event_inner`).
pub fn plain_twin(keysym: u32) -> u32 {
    match keysym {
        0xff8d => 0xff0d, // KP_Enter: Return
        0xff95 => 0xff50, // KP_Home: Home
        0xff96 => 0xff51, // KP_Left: Left
        0xff97 => 0xff52, // KP_Up: Up
        0xff98 => 0xff53, // KP_Right: Right
        0xff99 => 0xff54, // KP_Down: Down
        0xff9a => 0xff55, // KP_Prior: Page_Up
        0xff9b => 0xff56, // KP_Next: Page_Down
        0xff9c => 0xff57, // KP_End: End
        0xff9d => 0xff58, // KP_Begin: Begin
        0xff9e => 0xff63, // KP_Insert: Insert
        0xff9f => 0xffff, // KP_Delete: Delete
        other => other,
    }
}

pub fn key_event(ev: &InputEvent) -> Option<rustam_keys::KeyEvent> {
    let InputEvent::Key {
        keysym,
        unshifted,
        base,
        text,
        mods,
        pressed,
        repeat,
        keypad,
        ..
    } = ev
    else {
        return None;
    };
    Some(rustam_keys::KeyEvent {
        keysym: *keysym,
        unshifted: *unshifted,
        base: *base,
        text: text.clone(),
        mods: rustam_keys::Mods {
            shift: mods.shift,
            ctrl: mods.ctrl,
            alt: mods.alt,
            logo: mods.logo,
            caps_lock: mods.caps_lock,
            num_lock: mods.num_lock,
        },
        kind: if !pressed {
            rustam_keys::KeyKind::Release
        } else if *repeat {
            rustam_keys::KeyKind::Repeat
        } else {
            rustam_keys::KeyKind::Press
        },
        keypad: *keypad,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wl::input::Modifiers;

    fn layouts_of(names: &str) -> Layouts {
        let keymap = xkb::Keymap::new_from_names(
            &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            "",
            "",
            names,
            "",
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .expect("keymap");
        let mut layouts = Layouts::default();
        layouts.set_keymap(&keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1));
        layouts
    }

    fn test_layouts() -> Layouts {
        layouts_of("us,ru")
    }

    #[test]
    fn the_base_layout_is_the_first_latin_one_not_layout_zero() {
        let es = |sym: u32| xkb::keysym_to_utf32(xkb::Keysym::new(sym));
        let mut layouts = layouts_of("ru,us");
        let (unshifted, base) = layouts.levels(46);
        assert_eq!(es(unshifted), 'с' as u32);
        assert_eq!(base, b'c' as u32);
        layouts.set_layout(1);
        assert_eq!(layouts.levels(46), (b'c' as u32, b'c' as u32));
        // No Latin layout at all: the first layout stays the base.
        let (unshifted, base) = layouts_of("ru,ua").levels(46);
        assert_eq!((es(unshifted), es(base)), ('с' as u32, 'с' as u32));
    }

    #[test]
    fn active_and_first_layout_levels() {
        let mut layouts = test_layouts();
        assert_eq!(layouts.levels(46), (b'c' as u32, b'c' as u32));
        layouts.set_layout(1);
        let (unshifted, base) = layouts.levels(46);
        assert_eq!(
            xkb::keysym_to_utf32(xkb::Keysym::new(unshifted)),
            'с' as u32
        );
        assert_eq!(base, b'c' as u32);
    }

    /// RU-127(3): a dead key and the keys of a Compose sequence reached the window as keys without text: the terminal
    /// took the highlighted input box away at the dead key (the composed character then went after the draft) and typed
    /// the keysym of a key inside a sequence. The presses here get their text as smithay gives it (its
    /// `wl_keyboard::Event::Key`: the compose state of a table, the key's own text when the state has nothing to do).
    #[test]
    fn the_keys_a_compose_sequence_takes_stay_out_of_the_window() {
        let table = xkb::compose::Table::new_from_buffer(
            &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            "<dead_acute> <e> : \"é\"\n<Multi_key> <o> <e> : \"œ\"\n",
            "C",
            xkb::compose::FORMAT_TEXT_V1,
            xkb::compose::COMPILE_NO_FLAGS,
        )
        .expect("the compose table");
        let mut compose = xkb::compose::State::new(&table, xkb::compose::STATE_NO_FLAGS);
        let mut composing = Composing::default();
        let (shift, dead_acute, multi, left) = (0xffe1, 0xfe51, 0xff20, 0xff51);
        let (e, o, q) = (u32::from('e'), u32::from('o'), u32::from('q'));
        // (raw code, keysym, the key's own text, pressed): what goes on to the window, with which text
        /// What goes on to the window: `None` nothing, else the text it carries.
        type Goes<'t> = Option<Option<&'t str>>;
        let steps: [(u32, u32, &str, bool, Goes); 17] = [
            (50, shift, "", true, Some(None)),
            (50, shift, "", false, Some(None)),
            (48, dead_acute, "", true, None),
            (48, dead_acute, "", false, None),
            (18, e, "e", true, Some(Some("é"))),
            (18, e, "e", false, Some(None)),
            (37, multi, "", true, None),
            (37, multi, "", false, None),
            (32, o, "o", true, None),
            (32, o, "o", false, None),
            (18, e, "e", true, Some(Some("œ"))),
            (18, e, "e", false, Some(None)),
            (113, left, "", true, Some(Some(""))),
            (48, dead_acute, "", true, None),
            (24, q, "q", true, None), // breaks the sequence: xkbcommon says to drop it
            (24, q, "q", false, None),
            (24, q, "q", true, Some(Some("q"))),
        ];
        for (k, (raw, keysym, own, pressed, wanted)) in steps.into_iter().enumerate() {
            let text = pressed.then(|| match compose.feed(xkb::Keysym::new(keysym)) {
                xkb::FeedResult::Ignored => None,
                xkb::FeedResult::Accepted => match compose.status() {
                    xkb::Status::Composed => compose.utf8(),
                    xkb::Status::Nothing => Some(own.to_owned()),
                    _ => None,
                },
            }).flatten();
            let mut text = text;
            let passed = composing.passes(raw, keysym, &mut text, pressed, false).then_some(text.as_deref());
            assert_eq!(passed, wanted, "step {k}");
        }
        // a held dead key: smithay repeats its press as it came (no text), and the repeats and the release are dropped
        assert!(!composing.passes(48, dead_acute, &mut None, true, true));
        assert!(!composing.passes(48, dead_acute, &mut None, true, true));
        assert!(!composing.passes(48, dead_acute, &mut None, false, false));
        // the keyboard left with a key of a sequence held: its release, if one came, is a key of its own again
        assert!(!composing.passes(32, o, &mut None, true, false));
        composing.clear();
        assert!(composing.passes(32, o, &mut None, false, false));
    }

    /// A held Ctrl+Backspace repeated at 3.12 only once: KWin sends the repeats itself (the `repeated` key state), smithay
    /// gives such an event no text, and the filter took a press without text for a key of the compose state. The repeat
    /// of a held key that went on carries the press's text; a dead key's repeats stay dropped.
    #[test]
    fn a_compositors_repeat_of_a_held_key_carries_the_text_of_its_press() {
        let mut composing = Composing::default();
        let backspace = 0xff08;
        let mut press = Some("\u{8}".to_string());
        assert!(composing.passes(14, backspace, &mut press, true, false));
        for _ in 0..3 {
            let mut repeat = None;
            assert!(composing.passes(14, backspace, &mut repeat, true, true));
            assert_eq!(repeat.as_deref(), Some("\u{8}"));
        }
        assert!(composing.passes(14, backspace, &mut None, false, false));
        // after the release a text-less repeat of it is nothing the window holds (the key was let go)
        assert!(!composing.passes(14, backspace, &mut None, true, true));
        // a modifier held repeats nothing, and its own repeat would stay as it is
        let mut ctrl = None;
        assert!(composing.passes(29, 0xffe3, &mut ctrl, true, false));
        assert!(composing.passes(29, 0xffe3, &mut ctrl, true, true));
        assert_eq!(ctrl, None);
        // the keyboard left: nothing is held any more
        let mut press = Some("a".to_string());
        assert!(composing.passes(30, u32::from('a'), &mut press, true, false));
        composing.clear();
        assert!(!composing.passes(30, u32::from('a'), &mut None, true, true));
    }

    #[test]
    fn keypad_and_missing_keymap() {
        assert!(keypad_keysym(0xff95)); // KP_Home, even with Num Lock off.
        assert!(keypad_keysym(0xffb1)); // KP_1.
        assert!(!keypad_keysym(b'1' as u32));
        let mut layouts = Layouts::default();
        assert_eq!(layouts.levels(46), (0, 0));
        layouts.set_layout(1);
        assert_eq!(layouts.levels(46), (0, 0));
    }

    #[test]
    fn keypad_navigation_keys_have_their_plain_twins_and_the_rest_stays() {
        let table = [(0xff8d, 0xff0d), (0xff95, 0xff50), (0xff96, 0xff51), (0xff97, 0xff52), (0xff98, 0xff53), (0xff99, 0xff54),
            (0xff9a, 0xff55), (0xff9b, 0xff56), (0xff9c, 0xff57), (0xff9d, 0xff58), (0xff9e, 0xff63), (0xff9f, 0xffff)];
        for (pad, plain) in table { assert_eq!(plain_twin(pad), plain, "{pad:#x}"); }
        // Digits and operators of the keypad (text with Num Lock on) and every plain key stay as they are.
        for same in [0xffb1, 0xffab, 0xffae, 0xff50, 0xff0d, 0x61] { assert_eq!(plain_twin(same), same); }
        // Why the terminal must not get the twin: in application keypad mode its encoder tells them apart.
        let modes = rustam_keys::Modes { app_keypad: true, ..rustam_keys::Modes::default() };
        let enter = |keysym: u32, keypad: bool| rustam_keys::encode_key(&rustam_keys::KeyEvent { keysym, unshifted: keysym, base: keysym, text: None, mods: rustam_keys::Mods::default(), kind: rustam_keys::KeyKind::Press, keypad }, &modes);
        assert_ne!(enter(0xff8d, true), enter(plain_twin(0xff8d), false));
    }

    #[test]
    fn ctrl_c_on_russian_layout() {
        let mut layouts = test_layouts();
        layouts.set_layout(1);
        let (unshifted, base) = layouts.levels(46);
        let event = InputEvent::Key {
            raw: 46,
            keysym: unshifted,
            unshifted,
            base,
            text: None,
            mods: Modifiers {
                ctrl: true,
                ..Modifiers::default()
            },
            pressed: true,
            repeat: false,
            keypad: false,
        };
        let encoded =
            rustam_keys::encode_key(&key_event(&event).unwrap(), &rustam_keys::Modes::default());
        assert_eq!(encoded, vec![0x03]);
    }

    #[test]
    fn event_adapter_preserves_modifiers_and_key_kinds() {
        use rustam_keys::KeyKind;

        let mut event = InputEvent::Key {
            raw: 79,
            keysym: 0xffb1,
            unshifted: 0xffb1,
            base: 0xffb1,
            keypad: keypad_keysym(0xffb1),
            text: Some("1".into()),
            mods: Modifiers {
                caps_lock: true,
                num_lock: true,
                ..Modifiers::default()
            },
            pressed: true,
            repeat: false,
        };
        let translated = key_event(&event).unwrap();
        assert_eq!(translated.kind, KeyKind::Press);
        assert!(translated.keypad);
        assert!(translated.mods.caps_lock && translated.mods.num_lock);
        if let InputEvent::Key { repeat, .. } = &mut event {
            *repeat = true;
        }
        assert_eq!(key_event(&event).unwrap().kind, KeyKind::Repeat);
        if let InputEvent::Key { pressed, .. } = &mut event {
            *pressed = false;
        }
        assert_eq!(key_event(&event).unwrap().kind, KeyKind::Release);
        assert!(key_event(&InputEvent::KeyboardFocus(true)).is_none());
    }
}
