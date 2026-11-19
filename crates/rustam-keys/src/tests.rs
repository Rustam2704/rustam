use super::*;

type HistoricalCase<'a> = (u32, u32, u32, &'a str, Mods, &'a [u8]);
type LegacyCase<'a> = (u32, u32, Option<&'a str>, Mods, bool, Modes, &'a [u8]);
type MouseCase<'a> = (
    MouseKind,
    u8,
    u32,
    u32,
    u32,
    u32,
    Mods,
    MouseMode,
    MouseEncoding,
    &'a [u8],
);
type LatinCase<'a> = (u32, u32, u32, &'a str, Mods, u8, &'a [u8]);
type KittyDetailCase<'a> =(u32, u32, u32, Option<&'a str>, Mods, KeyKind, u8, &'a [u8]);

fn key(name: &str) -> KeyEvent {
    let (keysym, unshifted, base, text, mods, keypad) = match name {
        "enter" => (0xff0d, 0xff0d, 0xff0d, Some("\r"), Mods::default(), false),
        "tab" => (0xff09, 0xff09, 0xff09, Some("\t"), Mods::default(), false),
        "esc" => (0xff1b, 0xff1b, 0xff1b, None, Mods::default(), false),
        "backspace" => (0xff08, 0xff08, 0xff08, Some("\x7f"), Mods::default(), false),
        "up" => (0xff52, 0xff52, 0xff52, None, Mods::default(), false),
        "f5" => (0xffc2, 0xffc2, 0xffc2, None, Mods::default(), false),
        "a" => (97, 97, 97, Some("a"), Mods::default(), false),
        "A" => (
            65,
            97,
            97,
            Some("A"),
            Mods {
                shift: true,
                ..Mods::default()
            },
            false,
        ),
        "ef" => (0x06c6, 0x06c6, 97, Some("ф"), Mods::default(), false),
        "ctrl_c" => (
            99,
            99,
            99,
            Some("\x03"),
            Mods {
                ctrl: true,
                ..Mods::default()
            },
            false,
        ),
        "ctrl_es" => (
            0x06d3,
            0x06d3,
            99,
            Some("\x03"),
            Mods {
                ctrl: true,
                ..Mods::default()
            },
            false,
        ),
        "alt_x" => (
            120,
            120,
            120,
            Some("x"),
            Mods {
                alt: true,
                ..Mods::default()
            },
            false,
        ),
        "shift_enter" => (
            0xff0d,
            0xff0d,
            0xff0d,
            Some("\r"),
            Mods {
                shift: true,
                ..Mods::default()
            },
            false,
        ),
        "ctrl_shift_p" => (
            80,
            112,
            112,
            Some("\x10"),
            Mods {
                ctrl: true,
                shift: true,
                ..Mods::default()
            },
            false,
        ),
        "kp1" => (0xffb1, 0xffb1, 0xffb1, Some("1"), Mods::default(), true),
        "shift_left" => (
            0xffe1,
            0xffe1,
            0xffe1,
            None,
            Mods {
                shift: true,
                ..Mods::default()
            },
            false,
        ),
        _ => panic!("unknown key: {name}"),
    };
    KeyEvent {
        keysym,
        unshifted,
        base,
        text: text.map(str::to_owned),
        mods,
        kind: KeyKind::Press,
        keypad,
    }
}
fn kitty(mask: u8) -> Modes {
    Modes {
        alt_sends_esc: true,
        kitty: KittyFlags {
            disambiguate: mask & 1 != 0,
            report_events: mask & 2 != 0,
            report_alternates: mask & 4 != 0,
            report_all_as_esc: mask & 8 != 0,
            report_text: mask & 16 != 0,
        },
        ..Modes::default()
    }
}
#[test]
fn kitty_flag_matrix() {
    // Every row is a literal event + mode -> byte sequence golden value.
    let cases: &[(&str, u8, &[u8])] = &[
        ("enter", 0, b"\x0d"),                   // Alacritty keyboard.rs:528-625
        ("tab", 0, b"\x09"),                     // Alacritty keyboard.rs:528-625
        ("esc", 0, b"\x1b"),                     // Alacritty keyboard.rs:528-625
        ("backspace", 0, b"\x7f"),               // Alacritty keyboard.rs:528-625
        ("up", 0, b"\x1b[A"),                    // Alacritty keyboard.rs:528-625
        ("f5", 0, b"\x1b[15~"),                  // Alacritty keyboard.rs:528-625
        ("a", 0, b"a"),                          // Alacritty keyboard.rs:528-625
        ("A", 0, b"A"),                          // Alacritty keyboard.rs:528-625
        ("ef", 0, b"\xd1\x84"),                  // Alacritty keyboard.rs:528-625
        ("ctrl_c", 0, b"\x03"),                  // Alacritty keyboard.rs:528-625
        ("ctrl_es", 0, b"\x03"),                 // Alacritty keyboard.rs:528-625
        ("alt_x", 0, b"\x1bx"),                  // Alacritty keyboard.rs:528-625
        ("shift_enter", 0, b"\x0d"),             // Alacritty keyboard.rs:528-625
        ("ctrl_shift_p", 0, b"\x10"),            // Alacritty keyboard.rs:528-625
        ("kp1", 0, b"1"),                        // Alacritty keyboard.rs:528-625
        ("shift_left", 0, b""),                  // Alacritty keyboard.rs:528-625
        ("enter", 1, b"\x0d"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 1, b"\x09"),   // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 1, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 1, b"\x7f"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 1, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 1, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 1, b"a"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 1, b"A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 1, b"\xd1\x84"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 1, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 1, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 1, b"\x1b[120;3u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 1, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 1, b"\x1b[112;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 1, b"\x1b[57400u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 1, b""), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 2, b"\x0d"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 2, b"\x09"),   // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 2, b"\x1b"),   // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 2, b"\x7f"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 2, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 2, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 2, b"a"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 2, b"A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 2, b"\xd1\x84"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 2, b"\x03"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 2, b"\x03"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 2, b"\x1bx"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 2, b"\x0d"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 2, b"\x10"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 2, b"\x1b[57400u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 2, b""), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 3, b"\x0d"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 3, b"\x09"),   // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 3, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 3, b"\x7f"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 3, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 3, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 3, b"a"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 3, b"A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 3, b"\xd1\x84"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 3, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 3, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 3, b"\x1b[120;3u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 3, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 3, b"\x1b[112;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 3, b"\x1b[57400u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 3, b""), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 4, b"\x0d"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 4, b"\x09"),   // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 4, b"\x1b"),   // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 4, b"\x7f"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 4, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 4, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 4, b"a"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 4, b"A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 4, b"\xd1\x84"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 4, b"\x03"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 4, b"\x03"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 4, b"\x1bx"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 4, b"\x0d"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 4, b"\x10"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 4, b"\x1b[57400u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 4, b""), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 5, b"\x0d"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 5, b"\x09"),   // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 5, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 5, b"\x7f"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 5, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 5, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 5, b"a"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 5, b"A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 5, b"\xd1\x84"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 5, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 5, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 5, b"\x1b[120;3u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 5, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 5, b"\x1b[112:80;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 5, b"\x1b[57400u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 5, b""), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 6, b"\x0d"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 6, b"\x09"),   // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 6, b"\x1b"),   // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 6, b"\x7f"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 6, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 6, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 6, b"a"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 6, b"A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 6, b"\xd1\x84"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 6, b"\x03"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 6, b"\x03"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 6, b"\x1bx"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 6, b"\x0d"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 6, b"\x10"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 6, b"\x1b[57400u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 6, b""), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 7, b"\x0d"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 7, b"\x09"),   // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 7, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 7, b"\x7f"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 7, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 7, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 7, b"a"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 7, b"A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 7, b"\xd1\x84"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 7, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 7, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 7, b"\x1b[120;3u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 7, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 7, b"\x1b[112:80;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 7, b"\x1b[57400u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 7, b""), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 8, b"\x1b[13u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 8, b"\x1b[9u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 8, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 8, b"\x1b[127u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 8, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 8, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 8, b"\x1b[97u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 8, b"\x1b[97;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 8, b"\x1b[1092u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 8, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 8, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 8, b"\x1b[120;3u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 8, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 8, b"\x1b[112;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 8, b"\x1b[57400u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 8, b"\x1b[57441;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 9, b"\x1b[13u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 9, b"\x1b[9u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 9, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 9, b"\x1b[127u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 9, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 9, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 9, b"\x1b[97u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 9, b"\x1b[97;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 9, b"\x1b[1092u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 9, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 9, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 9, b"\x1b[120;3u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 9, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 9, b"\x1b[112;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 9, b"\x1b[57400u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 9, b"\x1b[57441;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 10, b"\x1b[13u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 10, b"\x1b[9u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 10, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 10, b"\x1b[127u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 10, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 10, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 10, b"\x1b[97u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 10, b"\x1b[97;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 10, b"\x1b[1092u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 10, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 10, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 10, b"\x1b[120;3u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 10, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 10, b"\x1b[112;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 10, b"\x1b[57400u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 10, b"\x1b[57441;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 11, b"\x1b[13u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 11, b"\x1b[9u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 11, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 11, b"\x1b[127u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 11, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 11, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 11, b"\x1b[97u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 11, b"\x1b[97;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 11, b"\x1b[1092u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 11, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 11, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 11, b"\x1b[120;3u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 11, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 11, b"\x1b[112;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 11, b"\x1b[57400u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 11, b"\x1b[57441;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 12, b"\x1b[13u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 12, b"\x1b[9u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 12, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 12, b"\x1b[127u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 12, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 12, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 12, b"\x1b[97u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 12, b"\x1b[97:65;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 12, b"\x1b[1092::97u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 12, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 12, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 12, b"\x1b[120;3u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 12, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 12, b"\x1b[112:80;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 12, b"\x1b[57400u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 12, b"\x1b[57441;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 13, b"\x1b[13u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 13, b"\x1b[9u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 13, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 13, b"\x1b[127u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 13, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 13, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 13, b"\x1b[97u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 13, b"\x1b[97:65;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 13, b"\x1b[1092::97u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 13, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 13, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 13, b"\x1b[120;3u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 13, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 13, b"\x1b[112:80;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 13, b"\x1b[57400u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 13, b"\x1b[57441;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 14, b"\x1b[13u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 14, b"\x1b[9u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 14, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 14, b"\x1b[127u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 14, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 14, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 14, b"\x1b[97u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 14, b"\x1b[97:65;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 14, b"\x1b[1092::97u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 14, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 14, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 14, b"\x1b[120;3u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 14, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 14, b"\x1b[112:80;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 14, b"\x1b[57400u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 14, b"\x1b[57441;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 15, b"\x1b[13u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 15, b"\x1b[9u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 15, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 15, b"\x1b[127u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 15, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 15, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 15, b"\x1b[97u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 15, b"\x1b[97:65;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 15, b"\x1b[1092::97u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 15, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 15, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 15, b"\x1b[120;3u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 15, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 15, b"\x1b[112:80;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 15, b"\x1b[57400u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 15, b"\x1b[57441;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 16, b"\x0d"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 16, b"\x09"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 16, b"\x1b"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 16, b"\x7f"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 16, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 16, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 16, b"a"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 16, b"A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 16, b"\xd1\x84"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 16, b"\x03"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 16, b"\x03"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 16, b"\x1bx"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 16, b"\x0d"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 16, b"\x10"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 16, b"\x1b[57400;1;49u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 16, b""), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 17, b"\x0d"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 17, b"\x09"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 17, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 17, b"\x7f"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 17, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 17, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 17, b"a"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 17, b"A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 17, b"\xd1\x84"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 17, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 17, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 17, b"\x1b[120;3;120u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 17, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 17, b"\x1b[112;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 17, b"\x1b[57400;1;49u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 17, b""), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 18, b"\x0d"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 18, b"\x09"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 18, b"\x1b"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 18, b"\x7f"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 18, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 18, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 18, b"a"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 18, b"A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 18, b"\xd1\x84"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 18, b"\x03"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 18, b"\x03"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 18, b"\x1bx"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 18, b"\x0d"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 18, b"\x10"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 18, b"\x1b[57400;1;49u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 18, b""), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 19, b"\x0d"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 19, b"\x09"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 19, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 19, b"\x7f"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 19, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 19, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 19, b"a"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 19, b"A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 19, b"\xd1\x84"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 19, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 19, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 19, b"\x1b[120;3;120u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 19, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 19, b"\x1b[112;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 19, b"\x1b[57400;1;49u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 19, b""), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 20, b"\x0d"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 20, b"\x09"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 20, b"\x1b"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 20, b"\x7f"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 20, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 20, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 20, b"a"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 20, b"A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 20, b"\xd1\x84"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 20, b"\x03"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 20, b"\x03"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 20, b"\x1bx"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 20, b"\x0d"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 20, b"\x10"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 20, b"\x1b[57400;1;49u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 20, b""), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 21, b"\x0d"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 21, b"\x09"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 21, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 21, b"\x7f"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 21, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 21, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 21, b"a"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 21, b"A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 21, b"\xd1\x84"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 21, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 21, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 21, b"\x1b[120;3;120u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 21, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 21, b"\x1b[112:80;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 21, b"\x1b[57400;1;49u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 21, b""), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 22, b"\x0d"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 22, b"\x09"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 22, b"\x1b"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 22, b"\x7f"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 22, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 22, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 22, b"a"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 22, b"A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 22, b"\xd1\x84"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 22, b"\x03"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 22, b"\x03"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 22, b"\x1bx"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 22, b"\x0d"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 22, b"\x10"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 22, b"\x1b[57400;1;49u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 22, b""), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 23, b"\x0d"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 23, b"\x09"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 23, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 23, b"\x7f"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 23, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 23, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 23, b"a"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 23, b"A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 23, b"\xd1\x84"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 23, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 23, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 23, b"\x1b[120;3;120u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 23, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 23, b"\x1b[112:80;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 23, b"\x1b[57400;1;49u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 23, b""), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 24, b"\x1b[13u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 24, b"\x1b[9u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 24, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 24, b"\x1b[127u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 24, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 24, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 24, b"\x1b[97;1;97u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 24, b"\x1b[97;2;65u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 24, b"\x1b[1092;1;1092u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 24, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 24, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 24, b"\x1b[120;3;120u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 24, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 24, b"\x1b[112;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 24, b"\x1b[57400;1;49u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 24, b"\x1b[57441;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 25, b"\x1b[13u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 25, b"\x1b[9u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 25, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 25, b"\x1b[127u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 25, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 25, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 25, b"\x1b[97;1;97u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 25, b"\x1b[97;2;65u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 25, b"\x1b[1092;1;1092u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 25, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 25, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 25, b"\x1b[120;3;120u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 25, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 25, b"\x1b[112;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 25, b"\x1b[57400;1;49u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 25, b"\x1b[57441;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 26, b"\x1b[13u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 26, b"\x1b[9u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 26, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 26, b"\x1b[127u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 26, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 26, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 26, b"\x1b[97;1;97u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 26, b"\x1b[97;2;65u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 26, b"\x1b[1092;1;1092u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 26, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 26, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 26, b"\x1b[120;3;120u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 26, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 26, b"\x1b[112;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 26, b"\x1b[57400;1;49u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 26, b"\x1b[57441;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 27, b"\x1b[13u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 27, b"\x1b[9u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 27, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 27, b"\x1b[127u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 27, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 27, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 27, b"\x1b[97;1;97u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 27, b"\x1b[97;2;65u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 27, b"\x1b[1092;1;1092u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 27, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 27, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 27, b"\x1b[120;3;120u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 27, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 27, b"\x1b[112;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 27, b"\x1b[57400;1;49u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 27, b"\x1b[57441;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 28, b"\x1b[13u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 28, b"\x1b[9u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 28, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 28, b"\x1b[127u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 28, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 28, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 28, b"\x1b[97;1;97u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 28, b"\x1b[97:65;2;65u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 28, b"\x1b[1092::97;1;1092u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 28, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 28, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 28, b"\x1b[120;3;120u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 28, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 28, b"\x1b[112:80;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 28, b"\x1b[57400;1;49u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 28, b"\x1b[57441;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 29, b"\x1b[13u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 29, b"\x1b[9u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 29, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 29, b"\x1b[127u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 29, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 29, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 29, b"\x1b[97;1;97u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 29, b"\x1b[97:65;2;65u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 29, b"\x1b[1092::97;1;1092u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 29, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 29, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 29, b"\x1b[120;3;120u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 29, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 29, b"\x1b[112:80;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 29, b"\x1b[57400;1;49u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 29, b"\x1b[57441;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 30, b"\x1b[13u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 30, b"\x1b[9u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 30, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 30, b"\x1b[127u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 30, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 30, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 30, b"\x1b[97;1;97u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 30, b"\x1b[97:65;2;65u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 30, b"\x1b[1092::97;1;1092u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 30, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 30, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 30, b"\x1b[120;3;120u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 30, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 30, b"\x1b[112:80;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 30, b"\x1b[57400;1;49u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 30, b"\x1b[57441;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("enter", 31, b"\x1b[13u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("tab", 31, b"\x1b[9u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("esc", 31, b"\x1b[27u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("backspace", 31, b"\x1b[127u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("up", 31, b"\x1b[A"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("f5", 31, b"\x1b[15~"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("a", 31, b"\x1b[97;1;97u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("A", 31, b"\x1b[97:65;2;65u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ef", 31, b"\x1b[1092::97;1;1092u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_c", 31, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_es", 31, b"\x1b[99;5u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("alt_x", 31, b"\x1b[120;3;120u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_enter", 31, b"\x1b[13;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("ctrl_shift_p", 31, b"\x1b[112:80;6u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("kp1", 31, b"\x1b[57400;1;49u"), // kitty keyboard protocol § Progressive enhancement and key encoding
        ("shift_left", 31, b"\x1b[57441;2u"), // kitty keyboard protocol § Progressive enhancement and key encoding
    ];
    for &(name, mask, expected) in cases {
        assert_eq!(
            encode_key(&key(name), &kitty(mask)),
            expected,
            "{name} mask={mask}"
        );
    }
}

#[test]
fn keyboard_events_and_legacy_modes() {
    let event_cases: &[(&str, u8, KeyKind, &[u8])] = &[
        ("a", 1, KeyKind::Repeat, b"a"), // kitty protocol § Report event types
        ("a", 3, KeyKind::Repeat, b"\x1b[97;1:2u"), // Alacritty keyboard.rs:305-342
        ("a", 3, KeyKind::Release, b"\x1b[97;1:3u"), // Alacritty keyboard.rs:252-274
        ("A", 3, KeyKind::Repeat, b"\x1b[97;2:2u"), // kitty protocol § Report event types
        ("A", 3, KeyKind::Release, b"\x1b[97;2:3u"), // kitty protocol § Report event types
        ("enter", 3, KeyKind::Repeat, b"\x1b[13;1:2u"), // kitty protocol § Report event types
        ("enter", 3, KeyKind::Release, b"\x1b[13;1:3u"), // kitty protocol § Report event types
        ("tab", 3, KeyKind::Release, b"\x1b[9;1:3u"), // kitty protocol § Report event types
        ("esc", 3, KeyKind::Release, b"\x1b[27;1:3u"), // kitty protocol § Report event types
        ("backspace", 3, KeyKind::Release, b"\x1b[127;1:3u"), // kitty protocol § Report event types
        ("up", 3, KeyKind::Repeat, b"\x1b[1;1:2A"), // Alacritty keyboard.rs:528-581
        ("up", 3, KeyKind::Release, b"\x1b[1;1:3A"), // kitty protocol § Functional keys
        ("f5", 3, KeyKind::Repeat, b"\x1b[15;1:2~"), // kitty protocol § Functional keys
        ("f5", 3, KeyKind::Release, b"\x1b[15;1:3~"), // kitty protocol § Functional keys
        ("ctrl_es", 7, KeyKind::Release, b"\x1b[99;5:3u"), // Konsole: Latin key under Ctrl
        ("ctrl_shift_p", 7, KeyKind::Repeat, b"\x1b[112:80;6:2u"), // kitty protocol § Report alternate keys
        ("shift_left", 10, KeyKind::Release, b"\x1b[57441;1:3u"),  // Alacritty keyboard.rs:624-642
        ("a", 8, KeyKind::Release, b""), // kitty protocol § Report event types
        ("a", 0, KeyKind::Release, b""), // Alacritty keyboard.rs:252-274
        ("f5", 0, KeyKind::Release, b""), // Alacritty keyboard.rs:252-274
    ];
    for &(name, mask, kind, expected) in event_cases {
        let mut e = key(name);
        e.kind = kind;
        assert_eq!(
            encode_key(&e, &kitty(mask)),
            expected,
            "{name} mask={mask} {kind:?}"
        );
    }
    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    let shift = Mods {
        shift: true,
        ..Mods::default()
    };
    let alt = Mods {
        alt: true,
        ..Mods::default()
    };
    let cases: &[LegacyCase<'_>] = &[
        (
            0xffbe,
            0xffbe,
            None,
            Mods::default(),
            false,
            Modes::default(),
            b"\x1bOP",
        ), // Alacritty keyboard.rs:528-581
        (
            0xffbf,
            0xffbf,
            None,
            Mods::default(),
            false,
            Modes::default(),
            b"\x1bOQ",
        ), // Alacritty keyboard.rs:528-581
        (
            0xffc0,
            0xffc0,
            None,
            Mods::default(),
            false,
            Modes::default(),
            b"\x1bOR",
        ), // Alacritty keyboard.rs:528-581
        (
            0xffc1,
            0xffc1,
            None,
            Mods::default(),
            false,
            Modes::default(),
            b"\x1bOS",
        ), // Alacritty keyboard.rs:528-581
        (
            0xffc2,
            0xffc2,
            None,
            Mods::default(),
            false,
            Modes::default(),
            b"\x1b[15~",
        ), // Alacritty keyboard.rs:528-581
        (
            0xffc3,
            0xffc3,
            None,
            Mods::default(),
            false,
            Modes::default(),
            b"\x1b[17~",
        ), // Alacritty keyboard.rs:528-581
        (
            0xffc4,
            0xffc4,
            None,
            Mods::default(),
            false,
            Modes::default(),
            b"\x1b[18~",
        ), // Alacritty keyboard.rs:528-581
        (
            0xffc5,
            0xffc5,
            None,
            Mods::default(),
            false,
            Modes::default(),
            b"\x1b[19~",
        ), // Alacritty keyboard.rs:528-581
        (
            0xffc6,
            0xffc6,
            None,
            Mods::default(),
            false,
            Modes::default(),
            b"\x1b[20~",
        ), // Alacritty keyboard.rs:528-581
        (
            0xffc7,
            0xffc7,
            None,
            Mods::default(),
            false,
            Modes::default(),
            b"\x1b[21~",
        ), // Alacritty keyboard.rs:528-581
        (
            0xffc8,
            0xffc8,
            None,
            Mods::default(),
            false,
            Modes::default(),
            b"\x1b[23~",
        ), // Alacritty keyboard.rs:528-581
        (
            0xffc9,
            0xffc9,
            None,
            Mods::default(),
            false,
            Modes::default(),
            b"\x1b[24~",
        ), // Alacritty keyboard.rs:528-581
        (
            0xffc2,
            0xffc2,
            None,
            ctrl,
            false,
            Modes::default(),
            b"\x1b[15;5~",
        ), // Alacritty keyboard.rs:528-581
        (
            0xffbe,
            0xffbe,
            None,
            ctrl,
            false,
            Modes::default(),
            b"\x1b[1;5P",
        ), // Alacritty keyboard.rs:528-581
        (
            0xff52,
            0xff52,
            None,
            shift,
            false,
            Modes::default(),
            b"\x1b[1;2A",
        ), // Alacritty keyboard.rs:528-581
        (
            0xff52,
            0xff52,
            None,
            alt,
            false,
            Modes::default(),
            b"\x1b[1;3A",
        ), // Alacritty keyboard.rs:528-581
        (
            0xff52,
            0xff52,
            None,
            Mods::default(),
            false,
            Modes {
                app_cursor: true,
                ..Modes::default()
            },
            b"\x1bOA",
        ), // Alacritty keyboard.rs:528-581
        (
            0xff50,
            0xff50,
            None,
            Mods::default(),
            false,
            Modes {
                app_cursor: true,
                ..Modes::default()
            },
            b"\x1bOH",
        ), // Alacritty keyboard.rs:528-581
        (
            0xff57,
            0xff57,
            None,
            Mods::default(),
            false,
            Modes {
                app_cursor: true,
                ..Modes::default()
            },
            b"\x1bOF",
        ), // Alacritty keyboard.rs:528-581
        (
            0xffb1,
            0xffb1,
            Some("1"),
            Mods::default(),
            true,
            Modes {
                app_keypad: true,
                ..Modes::default()
            },
            b"\x1bOq",
        ), // foot kitty-keymap.h:31-66; xterm application keypad
        (
            0xffb0,
            0xffb0,
            Some("0"),
            Mods::default(),
            true,
            Modes {
                app_keypad: true,
                ..Modes::default()
            },
            b"\x1bOp",
        ), // xterm application keypad
        (
            0xff8d,
            0xff8d,
            Some("\r"),
            Mods::default(),
            true,
            Modes {
                app_keypad: true,
                ..Modes::default()
            },
            b"\x1bOM",
        ), // xterm application keypad
        (
            0xffae,
            0xffae,
            Some("."),
            Mods::default(),
            true,
            Modes {
                app_keypad: true,
                ..Modes::default()
            },
            b"\x1bOn",
        ), // xterm application keypad
        (
            0xff09,
            0xff09,
            Some("\t"),
            shift,
            false,
            Modes::default(),
            b"\x1b[Z",
        ), // kitty protocol § Legacy key encoding
        (
            0xfe20,
            0xfe20,
            None,
            shift,
            false,
            Modes::default(),
            b"\x1b[Z",
        ), // foot kitty-keymap.h:18
        (
            0x63,
            0x63,
            Some("\x03"),
            ctrl,
            false,
            Modes::default(),
            b"\x03",
        ), // xterm Ctrl+letter encoding
        (
            0x06d3,
            0x63,
            Some("\x03"),
            ctrl,
            false,
            Modes::default(),
            b"\x03",
        ), // foot input.c:1388-1440, base layout
        (
            0x78,
            0x78,
            Some("x"),
            alt,
            false,
            Modes {
                alt_sends_esc: true,
                ..Modes::default()
            },
            b"\x1bx",
        ), // Alacritty keyboard.rs:108-129
        (0x78, 0x78, Some("x"), alt, false, Modes::default(), b"x"), // Alacritty keyboard.rs:108-129
        (
            0x06c6,
            0x61,
            Some("ф"),
            Mods::default(),
            false,
            Modes::default(),
            "ф".as_bytes(),
        ), // foot input.c:1388-1440
    ];
    for &(keysym, base, text, mods, keypad, modes, expected) in cases {
        let e = KeyEvent {
            keysym,
            unshifted: keysym,
            base,
            text: text.map(str::to_owned),
            mods,
            kind: KeyKind::Press,
            keypad,
        };
        assert_eq!(encode_key(&e, &modes), expected, "keysym={keysym:x}");
    }
}

#[test]
fn mouse_encoding_table() {
    let s = Mods {
        shift: true,
        ..Mods::default()
    };
    let a = Mods {
        alt: true,
        ..Mods::default()
    };
    let c = Mods {
        ctrl: true,
        ..Mods::default()
    };
    // x/y values are zero based; mouse button 3 on Move means no held button.
    let cases: &[MouseCase<'_>] = &[
        (
            MouseKind::Press,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::X10,
            b"\x1b[M %#",
        ), // foot input.c:3273-3287; X10 reporting
        (
            MouseKind::Press,
            1,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::X10,
            b"\x1b[M!%#",
        ), // foot input.c:3273-3287; X10 reporting
        (
            MouseKind::Press,
            2,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::X10,
            b"\x1b[M\"%#",
        ), // foot input.c:3273-3287; X10 reporting
        (
            MouseKind::Release,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::PressRelease,
            MouseEncoding::X10,
            b"\x1b[M#%#",
        ), // foot input.c:3285-3287; X10 release
        (
            MouseKind::Press,
            0,
            4,
            2,
            40,
            20,
            s,
            MouseMode::Press,
            MouseEncoding::X10,
            b"\x1b[M$%#",
        ), // foot input.c:3273-3287; X10 modifiers
        (
            MouseKind::Press,
            0,
            4,
            2,
            40,
            20,
            a,
            MouseMode::Press,
            MouseEncoding::X10,
            b"\x1b[M(%#",
        ), // foot input.c:3273-3287; X10 modifiers
        (
            MouseKind::Press,
            0,
            4,
            2,
            40,
            20,
            c,
            MouseMode::Press,
            MouseEncoding::X10,
            b"\x1b[M0%#",
        ), // foot input.c:3273-3287; X10 modifiers
        (
            MouseKind::Move,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Drag,
            MouseEncoding::X10,
            b"\x1b[M@%#",
        ), // foot input.c:2826-2835; X10 drag
        (
            MouseKind::Move,
            3,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Motion,
            MouseEncoding::X10,
            b"\x1b[MC%#",
        ), // foot input.c:2826-2835; X10 motion
        (
            MouseKind::WheelUp,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::X10,
            b"\x1b[M`%#",
        ), // foot input.c:3352-3359; X10 wheel
        (
            MouseKind::WheelDown,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::X10,
            b"\x1b[Ma%#",
        ), // foot input.c:3352-3359; X10 wheel
        (
            MouseKind::WheelLeft,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::X10,
            b"\x1b[Mb%#",
        ), // foot input.c:3352-3359; X10 wheel
        (
            MouseKind::WheelRight,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::X10,
            b"\x1b[Mc%#",
        ), // foot input.c:3352-3359; X10 wheel
        (
            MouseKind::Press,
            0,
            300,
            250,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::X10,
            b"",
        ), // foot input.c:3273-3287; X10 coordinate limit
        (
            MouseKind::Press,
            0,
            222,
            222,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::X10,
            b"\x1b[M \xff\xff",
        ), // foot input.c:3273-3287; X10 coordinate limit
        (
            MouseKind::Press,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::Utf8,
            b"\x1b[M %#",
        ), // foot input.c:3273-3287; UTF8 reporting
        (
            MouseKind::Release,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::PressRelease,
            MouseEncoding::Utf8,
            b"\x1b[M#%#",
        ), // foot input.c:3285-3287; UTF8 release
        (
            MouseKind::Move,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Drag,
            MouseEncoding::Utf8,
            b"\x1b[M@%#",
        ), // foot input.c:2826-2835; UTF8 drag
        (
            MouseKind::WheelUp,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::Utf8,
            b"\x1b[M`%#",
        ), // foot input.c:3352-3359; UTF8 wheel
        (
            MouseKind::Press,
            0,
            300,
            250,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::Utf8,
            b"\x1b[M \xc5\x8d\xc4\x9b",
        ), // foot input.c:3273-3287; UTF8 coordinates
        (
            MouseKind::Press,
            0,
            223,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::Utf8,
            b"\x1b[M \xc4\x80#",
        ), // foot input.c:3273-3287; UTF8 coordinates
        (
            MouseKind::Press,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::Sgr,
            b"\x1b[<0;5;3M",
        ), // foot input.c:3273-3287; SGR reporting
        (
            MouseKind::Press,
            1,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::Sgr,
            b"\x1b[<1;5;3M",
        ), // foot input.c:3273-3287; SGR reporting
        (
            MouseKind::Press,
            2,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::Sgr,
            b"\x1b[<2;5;3M",
        ), // foot input.c:3273-3287; SGR reporting
        (
            MouseKind::Release,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::PressRelease,
            MouseEncoding::Sgr,
            b"\x1b[<0;5;3m",
        ), // foot input.c:3285-3287; SGR release
        (
            MouseKind::Release,
            2,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::PressRelease,
            MouseEncoding::Sgr,
            b"\x1b[<2;5;3m",
        ), // foot input.c:3285-3287; SGR release
        (
            MouseKind::Press,
            0,
            4,
            2,
            40,
            20,
            s,
            MouseMode::Press,
            MouseEncoding::Sgr,
            b"\x1b[<4;5;3M",
        ), // foot input.c:3273-3287; SGR modifiers
        (
            MouseKind::Press,
            0,
            4,
            2,
            40,
            20,
            a,
            MouseMode::Press,
            MouseEncoding::Sgr,
            b"\x1b[<8;5;3M",
        ), // foot input.c:3273-3287; SGR modifiers
        (
            MouseKind::Press,
            0,
            4,
            2,
            40,
            20,
            c,
            MouseMode::Press,
            MouseEncoding::Sgr,
            b"\x1b[<16;5;3M",
        ), // foot input.c:3273-3287; SGR modifiers
        (
            MouseKind::Move,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Drag,
            MouseEncoding::Sgr,
            b"\x1b[<32;5;3M",
        ), // foot input.c:2826-2835; SGR drag
        (
            MouseKind::Move,
            3,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Motion,
            MouseEncoding::Sgr,
            b"\x1b[<35;5;3M",
        ), // foot input.c:2826-2835; SGR motion
        (
            MouseKind::WheelUp,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::Sgr,
            b"\x1b[<64;5;3M",
        ), // foot input.c:3352-3359; SGR wheel
        (
            MouseKind::WheelDown,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::Sgr,
            b"\x1b[<65;5;3M",
        ), // foot input.c:3352-3359; SGR wheel
        (
            MouseKind::WheelLeft,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::Sgr,
            b"\x1b[<66;5;3M",
        ), // foot input.c:3352-3359; SGR wheel
        (
            MouseKind::WheelRight,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::Sgr,
            b"\x1b[<67;5;3M",
        ), // foot input.c:3352-3359; SGR wheel
        (
            MouseKind::Press,
            0,
            300,
            250,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::Sgr,
            b"\x1b[<0;301;251M",
        ), // foot input.c:3273-3287; SGR coordinates
        (
            MouseKind::Press,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::SgrPixels,
            b"\x1b[<0;41;21M",
        ), // foot input.c:2826-2835; SGR pixel coordinates
        (
            MouseKind::Release,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::PressRelease,
            MouseEncoding::SgrPixels,
            b"\x1b[<0;41;21m",
        ), // foot input.c:3285-3287; SGR pixel release
        (
            MouseKind::Move,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Drag,
            MouseEncoding::SgrPixels,
            b"\x1b[<32;41;21M",
        ), // foot input.c:2826-2835; SGR pixel drag
        (
            MouseKind::Move,
            3,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Motion,
            MouseEncoding::SgrPixels,
            b"\x1b[<35;41;21M",
        ), // foot input.c:2826-2835; SGR pixel motion
        (
            MouseKind::WheelUp,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::SgrPixels,
            b"\x1b[<64;41;21M",
        ), // foot input.c:3352-3359; SGR pixel wheel
        (
            MouseKind::Press,
            0,
            4,
            2,
            1000,
            2000,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::SgrPixels,
            b"\x1b[<0;1001;2001M",
        ), // foot input.c:2826-2835; SGR pixel coordinates
        (
            MouseKind::Release,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Press,
            MouseEncoding::Sgr,
            b"",
        ), // foot input.c:3273-3287; press tracking
        (
            MouseKind::Move,
            0,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::PressRelease,
            MouseEncoding::Sgr,
            b"",
        ), // foot input.c:2826-2835; button tracking
        (
            MouseKind::Move,
            3,
            4,
            2,
            40,
            20,
            Mods::default(),
            MouseMode::Drag,
            MouseEncoding::Sgr,
            b"",
        ), // foot input.c:2826-2835; drag tracking
    ];
    for &(kind, button, col, row, px_x, px_y, mods, mouse, mouse_enc, expected) in cases {
        let e = MouseEvent {
            kind,
            button,
            col,
            row,
            px_x,
            px_y,
            mods,
        };
        let modes = Modes {
            mouse,
            mouse_enc,
            ..Modes::default()
        };
        assert_eq!(
            encode_mouse(e, &modes),
            expected,
            "{kind:?} {mouse:?} {mouse_enc:?}"
        );
    }
}

#[test]
fn paste_focus_and_alternate_scroll() {
    let p: &[(&str, bool, &[u8])] = &[
        ("one\ntwo", false, b"one\rtwo"), // Alacritty term/mod.rs:60-66; task brief encode_paste
        ("one\r\ntwo", false, b"one\rtwo"), // Alacritty term/mod.rs:60-66; task brief encode_paste
        ("one\rtwo", false, b"one\rtwo"), // Alacritty term/mod.rs:60-66; task brief encode_paste
        ("a\x1b[201~b", true, b"\x1b[200~ab\x1b[201~"), // Alacritty term/mod.rs:60-66; task brief bracketed paste
        ("a\x1b[201~b\x1b[201~c", true, b"\x1b[200~abc\x1b[201~"), // Alacritty term/mod.rs:60-66; task brief bracketed paste
        ("one\ntwo", true, b"\x1b[200~one\ntwo\x1b[201~"), // Alacritty term/mod.rs:60-66; task brief bracketed paste
        ("", true, b"\x1b[200~\x1b[201~"), // Alacritty term/mod.rs:60-66; task brief bracketed paste
    ];
    for &(text, bracketed_paste, expected) in p {
        assert_eq!(
            encode_paste(
                text,
                &Modes {
                    bracketed_paste,
                    ..Modes::default()
                }
            ),
            expected
        );
    }
    let f: &[(bool, bool, &[u8])] = &[
        (true, true, b"\x1b[I"),  // Alacritty term/mod.rs:60-66; task brief focus in
        (false, true, b"\x1b[O"), // Alacritty term/mod.rs:60-66; task brief focus out
        (true, false, b""),       // Alacritty term/mod.rs:60-66; task brief focus disabled
        (false, false, b""),      // Alacritty term/mod.rs:60-66; task brief focus disabled
    ];
    for &(focused, focus_events, expected) in f {
        assert_eq!(
            encode_focus(
                focused,
                &Modes {
                    focus_events,
                    ..Modes::default()
                }
            ),
            expected
        );
    }
    let e = MouseEvent {
        kind: MouseKind::WheelUp,
        button: 0,
        col: 4,
        row: 2,
        px_x: 40,
        px_y: 20,
        mods: Mods::default(),
    };
    let scroll: &[(MouseKind, bool, bool, bool, &[u8])] = &[
        (MouseKind::WheelUp, true, true, false, b"\x1b[A"), // foot input.c:3304-3324; alternate scroll
        (MouseKind::WheelDown, true, true, false, b"\x1b[B"), // foot input.c:3304-3324; alternate scroll
        (MouseKind::WheelUp, true, true, true, b"\x1bOA"), // foot input.c:3304-3324; application cursor
        (MouseKind::WheelDown, true, true, true, b"\x1bOB"), // foot input.c:3304-3324; application cursor
        (MouseKind::WheelLeft, true, true, false, b""), // foot input.c:3304-3324; alternate scroll
        (MouseKind::WheelUp, false, true, false, b""), // foot input.c:3304-3324; alternate scroll disabled
        (MouseKind::WheelUp, true, false, false, b""), // foot input.c:3304-3324; main screen
    ];
    for &(kind, alternate_scroll, alt_screen, app_cursor, expected) in scroll {
        assert_eq!(
            encode_mouse(
                MouseEvent { kind, ..e },
                &Modes {
                    alternate_scroll,
                    alt_screen,
                    app_cursor,
                    ..Modes::default()
                }
            ),
            expected
        );
    }
}

#[test]
fn kitty_unicode_and_modifier_details() {
    let cases: &[KittyDetailCase<'_>] = &[
        (
            33,
            49,
            49,
            Some("!"),
            Mods {
                shift: true,
                ..Mods::default()
            },
            KeyKind::Press,
            12,
            b"\x1b[49:33;2u",
        ), // foot input.c:1388-1510; shifted alternate
        (
            0x06e6,
            0x06c6,
            97,
            Some("Ф"),
            Mods {
                shift: true,
                ..Mods::default()
            },
            KeyKind::Press,
            12,
            b"\x1b[1092:1060:97;2u",
        ), // foot input.c:1388-1510; base layout alternate
        (
            97,
            97,
            97,
            Some("ab"),
            Mods::default(),
            KeyKind::Press,
            24,
            b"\x1b[97;1;97:98u",
        ), // Alacritty keyboard.rs:295-365; associated text codepoints
        (
            120,
            120,
            120,
            Some("x"),
            Mods {
                ctrl: true,
                ..Mods::default()
            },
            KeyKind::Press,
            17,
            b"\x1b[120;5;120u",
        ), // kitty protocol § Report associated text
        (
            97,
            97,
            97,
            Some("a"),
            Mods {
                caps_lock: true,
                ..Mods::default()
            },
            KeyKind::Press,
            1,
            b"a",
        ), // kitty protocol § Disambiguate: locks are not reported for text keys
        (
            97,
            97,
            97,
            Some("a"),
            Mods {
                num_lock: true,
                ..Mods::default()
            },
            KeyKind::Press,
            1,
            b"a",
        ), // kitty protocol § Disambiguate: locks are not reported for text keys
        (
            97,
            97,
            97,
            Some("a"),
            Mods {
                num_lock: true,
                ..Mods::default()
            },
            KeyKind::Press,
            8,
            b"\x1b[97;129u",
        ), // kitty protocol § Report all keys as escape codes: lock bits reported
        (
            97,
            97,
            97,
            Some("a"),
            Mods {
                caps_lock: true,
                ctrl: true,
                ..Mods::default()
            },
            KeyKind::Press,
            1,
            b"\x1b[97;69u",
        ), // kitty key_encoding.c convert_glfw_mods: Ctrl+a is not text, locks reported
        (
            0xff1b,
            0xff1b,
            0xff1b,
            None,
            Mods {
                caps_lock: true,
                ..Mods::default()
            },
            KeyKind::Press,
            1,
            b"\x1b[27;65u",
        ), // kitty key_encoding.c convert_glfw_mods: Esc produces no text, locks reported
        (
            97,
            97,
            97,
            Some("a"),
            Mods {
                logo: true,
                ..Mods::default()
            },
            KeyKind::Press,
            1,
            b"\x1b[97;9u",
        ), // Alacritty keyboard.rs:683-708; super modifier bit
        (
            0xffe3,
            0xffe3,
            0xffe3,
            None,
            Mods::default(),
            KeyKind::Press,
            8,
            b"\x1b[57442;5u",
        ), // Alacritty keyboard.rs:624-642; modifier press state
        (
            0xffe3,
            0xffe3,
            0xffe3,
            None,
            Mods {
                ctrl: true,
                ..Mods::default()
            },
            KeyKind::Release,
            10,
            b"\x1b[57442;1:3u",
        ), // Alacritty keyboard.rs:624-642; modifier release state
        (
            0xffe9,
            0xffe9,
            0xffe9,
            None,
            Mods::default(),
            KeyKind::Press,
            8,
            b"\x1b[57443;3u",
        ), // foot kitty-keymap.h:105-119; Alt modifier
        (
            0xffeb,
            0xffeb,
            0xffeb,
            None,
            Mods::default(),
            KeyKind::Press,
            8,
            b"\x1b[57444;9u",
        ), // foot kitty-keymap.h:105-119; Super modifier
        (
            0xffc0,
            0xffc0,
            0xffc0,
            None,
            Mods::default(),
            KeyKind::Press,
            1,
            b"\x1b[13~",
        ), // Alacritty keyboard.rs:470-526; kitty F3
        (
            0xffc0,
            0xffc0,
            0xffc0,
            None,
            Mods {
                ctrl: true,
                ..Mods::default()
            },
            KeyKind::Press,
            1,
            b"\x1b[13;5~",
        ), // foot kitty-keymap.h:81; kitty F3
        (
            0xffca,
            0xffca,
            0xffca,
            None,
            Mods::default(),
            KeyKind::Press,
            8,
            b"\x1b[57376u",
        ), // foot kitty-keymap.h:91; F13
        (
            0xffca,
            0xffca,
            0xffca,
            None,
            Mods::default(),
            KeyKind::Press,
            1,
            b"\x1b[57376u",
        ), // foot kitty-keymap.h:91; F13
        (
            0xffe0,
            0xffe0,
            0xffe0,
            None,
            Mods::default(),
            KeyKind::Press,
            8,
            b"\x1b[57398u",
        ), // foot kitty-keymap.h:113; F35
        (
            0xff20,
            0xff20,
            0xff20,
            Some("é"),
            Mods::default(),
            KeyKind::Press,
            24,
            b"\x1b[0;1;233u",
        ), // Alacritty keyboard.rs:421-427; composed text fallback
        (
            0xff20,
            0xff20,
            0xff20,
            Some("ab"),
            Mods::default(),
            KeyKind::Press,
            24,
            b"\x1b[0;1;97:98u",
        ), // Alacritty keyboard.rs:421-427; composed text fallback
    ];
    for &(keysym, unshifted, base, text, mods, kind, mask, expected) in cases {
        let e = KeyEvent {
            keysym,
            unshifted,
            base,
            text: text.map(str::to_owned),
            mods,
            kind,
            keypad: false,
        };
        assert_eq!(
            encode_key(&e, &kitty(mask)),
            expected,
            "keysym={keysym:x} mask={mask}"
        );
    }
}

#[test]
fn historical_cyrillic_keysyms() {
    let cases: &[HistoricalCase<'_>] = &[
        (0x06a3, 0x06a3, 101, "ё", Mods::default(), b"\x1b[1105u"), // foot input.c:1405-1440; XKB Unicode scalar
        (0x06a4, 0x06a4, 101, "є", Mods::default(), b"\x1b[1108u"), // foot input.c:1405-1440; XKB Unicode scalar
        (0x06a6, 0x06a6, 105, "і", Mods::default(), b"\x1b[1110u"), // foot input.c:1405-1440; XKB Unicode scalar
        (0x06a7, 0x06a7, 105, "ї", Mods::default(), b"\x1b[1111u"), // foot input.c:1405-1440; XKB Unicode scalar
        (0x06ad, 0x06ad, 103, "ґ", Mods::default(), b"\x1b[1169u"), // foot input.c:1405-1440; XKB Unicode scalar
        (
            0x06bd,
            0x06ad,
            103,
            "Ґ",
            Mods {
                shift: true,
                ..Mods::default()
            },
            b"\x1b[1169;2u",
        ), // foot input.c:1405-1440; XKB Unicode scalar
    ];
    for &(keysym, unshifted, base, text, mods, expected) in cases {
        let e = KeyEvent {
            keysym,
            unshifted,
            base,
            text: Some(text.to_owned()),
            mods,
            kind: KeyKind::Press,
            keypad: false,
        };
        assert_eq!(encode_key(&e, &kitty(8)), expected);
    }
}

/// Ctrl/Alt on a non-Latin layout report the Latin base key, as Konsole does, so that
/// Codex (crossterm ignores the base layout field) sees Ctrl+C for Ctrl+С.
#[test]
fn ctrl_and_alt_on_a_cyrillic_layout_report_the_latin_key() {
    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    let ctrl_alt = Mods {
        ctrl: true,
        alt: true,
        ..Mods::default()
    };
    let ctrl_shift = Mods {
        ctrl: true,
        shift: true,
        ..Mods::default()
    };
    let alt = Mods {
        alt: true,
        ..Mods::default()
    };
    // (keysym, unshifted, base, text, mods, flags, bytes)
    let cases: &[LatinCase<'_>] = &[
        (0x06d3, 0x06d3, 99, "\x03", ctrl, 0, b"\x03"),
        (0x06d3, 0x06d3, 99, "\x03", ctrl, 1, b"\x1b[99;5u"),
        (0x06d3, 0x06d3, 99, "\x03", ctrl, 5, b"\x1b[99;5u"),
        (0x06d3, 0x06d3, 99, "\x03", ctrl, 7, b"\x1b[99;5u"),
        (0x06d4, 0x06d4, 116, "\x14", ctrl_alt, 0, b"\x1b\x14"),
        (0x06d4, 0x06d4, 116, "\x14", ctrl_alt, 1, b"\x1b[116;7u"),
        (0x06d4, 0x06d4, 116, "\x14", ctrl_alt, 5, b"\x1b[116;7u"),
        (0x06d4, 0x06d4, 116, "\x14", ctrl_alt, 7, b"\x1b[116;7u"),
        (0x06f3, 0x06d3, 99, "\x03", ctrl_shift, 0, b"\x03"),
        (0x06f3, 0x06d3, 99, "\x03", ctrl_shift, 1, b"\x1b[99;6u"),
        (0x06f3, 0x06d3, 99, "\x03", ctrl_shift, 5, b"\x1b[99:67;6u"),
        (0x06f3, 0x06d3, 99, "\x03", ctrl_shift, 7, b"\x1b[99:67;6u"),
        (0x06d3, 0x06d3, 99, "с", alt, 1, b"\x1b[99;3u"),
        // Without Ctrl/Alt the key stays as the spec says.
        (0x06d3, 0x06d3, 99, "с", Mods::default(), 1, "с".as_bytes()),
        (0x06d3, 0x06d3, 99, "с", Mods::default(), 8, b"\x1b[1089u"),
        (0x06d3, 0x06d3, 99, "с", Mods::default(), 12, b"\x1b[1089::99u"),
        // Only an ASCII letter replaces the key: Ctrl+Ю (base '.') keeps the spec form.
        (0x06c0, 0x06c0, 46, "ю", ctrl, 5, b"\x1b[1102::46;5u"),
    ];
    for &(keysym, unshifted, base, text, mods, mask, expected) in cases {
        let e = KeyEvent {
            keysym,
            unshifted,
            base,
            text: Some(text.to_owned()),
            mods,
            kind: KeyKind::Press,
            keypad: false,
        };
        assert_eq!(
            encode_key(&e, &kitty(mask)),
            expected,
            "keysym={keysym:x} mask={mask}"
        );
    }
}
