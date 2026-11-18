use xkbcommon::xkb;

use super::input::InputEvent;

/// A read-only copy of the keymap supplied by the compositor.
#[derive(Default)]
pub struct Layouts {
    keymap: Option<xkb::Keymap>,
    layout: u32,
}

impl Layouts {
    pub fn set_keymap(&mut self, text: &str) {
        self.layout = 0;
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
        (symbol(self.layout), symbol(0))
    }
}

pub fn keypad_keysym(keysym: u32) -> bool {
    (0xff80..=0xffbd).contains(&keysym)
}

#[allow(dead_code)] // The window-to-encoder adapter is consumed in a later step.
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

    fn test_layouts() -> Layouts {
        let keymap = xkb::Keymap::new_from_names(
            &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            "",
            "",
            "us,ru",
            "",
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .expect("us,ru keymap");
        let mut layouts = Layouts::default();
        layouts.set_keymap(&keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1));
        layouts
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
