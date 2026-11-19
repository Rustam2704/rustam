//! Pure encoding of terminal input events. Coordinates and mouse buttons are zero based.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub logo: bool,
    pub caps_lock: bool,
    pub num_lock: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    Press,
    Repeat,
    Release,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyEvent {
    pub keysym: u32,
    pub unshifted: u32,
    pub base: u32,
    pub text: Option<String>,
    pub mods: Mods,
    pub kind: KeyKind,
    pub keypad: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KittyFlags {
    pub disambiguate: bool,
    pub report_events: bool,
    pub report_alternates: bool,
    pub report_all_as_esc: bool,
    pub report_text: bool,
}
impl KittyFlags {
    fn active(self) -> bool {
        self.disambiguate
            || self.report_events
            || self.report_alternates
            || self.report_all_as_esc
            || self.report_text
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MouseMode {
    #[default]
    Off,
    Press,
    PressRelease,
    Drag,
    Motion,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MouseEncoding {
    #[default]
    X10,
    Utf8,
    Sgr,
    SgrPixels,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modes {
    pub app_cursor: bool,
    pub app_keypad: bool,
    pub alt_sends_esc: bool,
    pub kitty: KittyFlags,
    pub bracketed_paste: bool,
    pub focus_events: bool,
    pub mouse: MouseMode,
    pub mouse_enc: MouseEncoding,
    pub alternate_scroll: bool,
    pub alt_screen: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseKind {
    Press,
    Release,
    Move,
    WheelUp,
    WheelDown,
    WheelLeft,
    WheelRight,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MouseEvent {
    pub kind: MouseKind,
    /// 0 = left, 1 = middle, 2 = right; for Move, 3 means no held button.
    pub button: u8,
    pub col: u32,
    pub row: u32,
    pub px_x: u32,
    pub px_y: u32,
    pub mods: Mods,
}

const ESC: u8 = 0x1b;

// XKB's historical Cyrillic keysyms do not equal Unicode scalar values.
const CYRILLIC_LOWER: [char; 32] = [
    'ю', 'а', 'б', 'ц', 'д', 'е', 'ф', 'г', 'х', 'и', 'й', 'к', 'л', 'м', 'н', 'о', 'п', 'я', 'р',
    'с', 'т', 'у', 'ж', 'в', 'ь', 'ы', 'з', 'ш', 'э', 'щ', 'ч', 'ъ',
];
fn keysym_char(sym: u32) -> Option<char> {
    let extra_cyrillic = match sym {
        0x06a3 => Some('ё'),
        0x06b3 => Some('Ё'),
        0x06a4 => Some('є'),
        0x06b4 => Some('Є'),
        0x06a6 => Some('і'),
        0x06b6 => Some('І'),
        0x06a7 => Some('ї'),
        0x06b7 => Some('Ї'),
        0x06ad => Some('ґ'),
        0x06bd => Some('Ґ'),
        _ => None,
    };
    if extra_cyrillic.is_some() {
        return extra_cyrillic;
    }
    if (0x06c0..=0x06df).contains(&sym) {
        return Some(CYRILLIC_LOWER[(sym - 0x06c0) as usize]);
    }
    if (0x06e0..=0x06ff).contains(&sym) {
        return CYRILLIC_LOWER[(sym - 0x06e0) as usize]
            .to_uppercase()
            .next();
    }
    let cp = if sym & 0xff00_0000 == 0x0100_0000 {
        sym & 0x00ff_ffff
    } else if (0x20..=0x7e).contains(&sym) || (0xa0..=0xff).contains(&sym) {
        sym
    } else {
        return None;
    };
    char::from_u32(cp)
}
fn cp(sym: u32) -> Option<u32> {
    keysym_char(sym).map(u32::from)
}
fn mod_bits(m: Mods) -> u16 {
    1 + u16::from(m.shift)
        + 2 * u16::from(m.alt)
        + 4 * u16::from(m.ctrl)
        + 8 * u16::from(m.logo)
        + 64 * u16::from(m.caps_lock)
        + 128 * u16::from(m.num_lock)
}
fn terminal_mod_bits(m: Mods) -> u16 {
    1 + u16::from(m.shift) + 2 * u16::from(m.alt) + 4 * u16::from(m.ctrl) + 8 * u16::from(m.logo)
}
fn modifier_key(sym: u32) -> bool {
    (0xffe1..=0xffee).contains(&sym) || matches!(sym, 0xfe03 | 0xfe11 | 0xff7f)
}
fn special(sym: u32, keypad: bool, kitty: bool) -> Option<(u32, char)> {
    if keypad && kitty {
        let n = match sym {
            0xffb0..=0xffb9 => 57399 + sym - 0xffb0,
            0xffae | 0xff9f => 57409,
            0xffaf => 57410,
            0xffaa => 57411,
            0xffad => 57412,
            0xffab => 57413,
            0xff8d => 57414,
            0xffbd => 57415,
            0xffac => 57416,
            0xff96 => 57417,
            0xff98 => 57418,
            0xff97 => 57419,
            0xff99 => 57420,
            0xff9a => 57421,
            0xff9b => 57422,
            0xff95 => 57423,
            0xff9c => 57424,
            0xff9e => 57425,
            0xff9d => 57426,
            _ => 0,
        };
        if n != 0 {
            return Some((n, 'u'));
        }
    }
    let pair = match sym {
        0xff08 => (127, 'u'),
        0xff09 | 0xfe20 => (9, 'u'),
        0xff0d | 0xff8d => (13, 'u'),
        0xff1b => (27, 'u'),
        0xff50 | 0xff95 => (1, 'H'),
        0xff51 | 0xff96 => (1, 'D'),
        0xff52 | 0xff97 => (1, 'A'),
        0xff53 | 0xff98 => (1, 'C'),
        0xff54 | 0xff99 => (1, 'B'),
        0xff55 | 0xff9a => (5, '~'),
        0xff56 | 0xff9b => (6, '~'),
        0xff57 | 0xff9c => (1, 'F'),
        0xff63 | 0xff9e => (2, '~'),
        0xffff | 0xff9f => (3, '~'),
        0xff58 | 0xff9d => (1, 'E'),
        0xffbe => (1, 'P'),
        0xffbf => (1, 'Q'),
        0xffc0 => {
            if kitty {
                (13, '~')
            } else {
                (1, 'R')
            }
        }
        0xffc1 => (1, 'S'),
        0xffc2..=0xffc9 => (
            [15, 17, 18, 19, 20, 21, 23, 24][(sym - 0xffc2) as usize],
            '~',
        ),
        0xffca..=0xffe0 if kitty => (57376 + sym - 0xffca, 'u'),
        0xff13 if kitty => (57362, 'u'),
        0xff14 if kitty => (57359, 'u'),
        0xff61 if kitty => (57361, 'u'),
        0xff67 if kitty => (57363, 'u'),
        0xffe1 if kitty => (57441, 'u'),
        0xffe2 if kitty => (57447, 'u'),
        0xffe3 if kitty => (57442, 'u'),
        0xffe4 if kitty => (57448, 'u'),
        0xffe5 if kitty => (57358, 'u'),
        0xffe7 if kitty => (57446, 'u'),
        0xffe8 if kitty => (57452, 'u'),
        0xffe9 if kitty => (57443, 'u'),
        0xffea if kitty => (57449, 'u'),
        0xffeb if kitty => (57444, 'u'),
        0xffec if kitty => (57450, 'u'),
        0xffed if kitty => (57445, 'u'),
        0xffee if kitty => (57451, 'u'),
        0xff7f if kitty => (57360, 'u'),
        0xfe03 if kitty => (57453, 'u'),
        0xfe11 if kitty => (57454, 'u'),
        _ => return None,
    };
    Some(pair)
}
fn legacy_key(e: &KeyEvent, m: &Modes) -> Vec<u8> {
    if e.kind == KeyKind::Release || modifier_key(e.keysym) {
        return Vec::new();
    }
    let sym = e.keysym;
    let alt = e.mods.alt && m.alt_sends_esc;
    let prefix = if alt { vec![ESC] } else { Vec::new() };
    if e.keypad && m.app_keypad {
        let final_byte = match sym {
            0xffb0..=0xffb9 => Some(b'p' + (sym - 0xffb0) as u8),
            0xffae | 0xff9f => Some(b'n'),
            0xffaf => Some(b'o'),
            0xffaa => Some(b'j'),
            0xffad => Some(b'm'),
            0xffab => Some(b'k'),
            0xff8d => Some(b'M'),
            0xffbd => Some(b'X'),
            0xff95 => Some(b'w'),
            0xff96 => Some(b't'),
            0xff97 => Some(b'x'),
            0xff98 => Some(b'v'),
            0xff99 => Some(b'r'),
            0xff9a => Some(b'y'),
            0xff9b => Some(b's'),
            0xff9c => Some(b'q'),
            0xff9d => Some(b'u'),
            0xff9e => Some(b'p'),
            _ => None,
        };
        if let Some(b) = final_byte {
            return vec![ESC, b'O', b];
        }
    }
    let simple = match sym {
        0xff0d | 0xff8d => Some(b'\r'),
        0xff09 => Some(b'\t'),
        0xfe20 => None,
        0xff08 => Some(0x7f),
        0xff1b => Some(ESC),
        _ => None,
    };
    if sym == 0xfe20 {
        return b"\x1b[Z".to_vec();
    }
    if let Some(b) = simple {
        if e.mods.shift && sym == 0xff09 {
            return b"\x1b[Z".to_vec();
        }
        let mut out = prefix;
        out.push(b);
        return out;
    }
    if let Some((n, final_byte)) = special(sym, e.keypad, false) {
        if final_byte == 'u' {
            return Vec::new();
        }
        let mm = terminal_mod_bits(e.mods);
        if mm == 1 && m.app_cursor && matches!(final_byte, 'A' | 'B' | 'C' | 'D' | 'H' | 'F') {
            return format!("\x1bO{final_byte}").into_bytes();
        }
        if mm == 1 && matches!(sym, 0xffbe..=0xffc1) {
            return format!("\x1bO{final_byte}").into_bytes();
        }
        if mm == 1 && final_byte != '~' {
            return format!("\x1b[{final_byte}").into_bytes();
        }
        if final_byte == '~' {
            if mm == 1 {
                return format!("\x1b[{n}~").into_bytes();
            }
            return format!("\x1b[{n};{mm}~").into_bytes();
        }
        return format!("\x1b[1;{mm}{final_byte}").into_bytes();
    }
    // XKB may provide a control character in text, but base layout remains authoritative
    // for Ctrl+letter across layouts.
    if e.mods.ctrl {
        let b = cp(e.base).or_else(|| cp(e.unshifted)).or_else(|| cp(sym));
        if let Some(ch) = b {
            let ascii = ch as u8;
            let control = match ascii.to_ascii_lowercase() {
                b'a'..=b'z' if ch <= 127 => Some(ascii.to_ascii_lowercase() - b'a' + 1),
                b' ' | b'@' if ch <= 127 => Some(0),
                b'[' if ch <= 127 => Some(27),
                b'\\' if ch <= 127 => Some(28),
                b']' if ch <= 127 => Some(29),
                b'^' if ch <= 127 => Some(30),
                b'_' if ch <= 127 => Some(31),
                b'?' if ch <= 127 => Some(127),
                _ => None,
            };
            if let Some(byte) = control {
                let mut out = prefix;
                out.push(byte);
                return out;
            }
        }
    }
    let text = e
        .text
        .as_deref()
        .filter(|t| !t.is_empty())
        .map(str::as_bytes);
    let mut out = prefix;
    if let Some(bytes) = text {
        out.extend_from_slice(bytes);
    } else if let Some(ch) = keysym_char(sym) {
        let mut b = [0; 4];
        out.extend_from_slice(ch.encode_utf8(&mut b).as_bytes());
    }
    out
}

pub fn encode_key(e: &KeyEvent, m: &Modes) -> Vec<u8> {
    let flags = m.kitty;
    if !flags.active() {
        return legacy_key(e, m);
    }
    if e.kind == KeyKind::Release && !flags.report_events {
        return Vec::new();
    }
    let is_mod = modifier_key(e.keysym);
    if is_mod && !flags.report_all_as_esc {
        return Vec::new();
    }
    // kitty `encode_glfw_key_event` (key_encoding.c): unless "report all keys as escape codes" (8) is on, a key that
    // gives text goes as that text on a press and on a repeat (SEND_TEXT_TO_CHILD), whatever flags 1, 2, 4 and 16 say:
    // a held letter repeats as the letter, a keypad digit with Num Lock is the digit. kitty's glfw gives a key text only
    // without Ctrl, Alt and Super (`xkb_glfw.c`), and a text that starts with an ASCII control character is no text.
    let text = e
        .text
        .as_deref()
        .filter(|t| !t.is_empty() && !t.starts_with(|c: char| c.is_ascii_control()));
    if let Some(text) = text {
        if !flags.report_all_as_esc && e.kind != KeyKind::Release && !(e.mods.ctrl || e.mods.alt || e.mods.logo) {
            return text.as_bytes().to_vec();
        }
    }
    // XKB clients can deliver the modifier state before updating it for the
    // modifier key itself. Kitty encodes the state after this event.
    let mut key_mods = e.mods;
    let down = e.kind != KeyKind::Release;
    match e.keysym {
        0xffe1 | 0xffe2 => key_mods.shift = down,
        0xffe3 | 0xffe4 => key_mods.ctrl = down,
        0xffe9 | 0xffea => key_mods.alt = down,
        0xffeb | 0xffec => key_mods.logo = down,
        _ => {}
    }
    let mapped = special(e.keysym, e.keypad, true);
    let control = matches!(
        e.keysym,
        0xff0d | 0xff8d | 0xff09 | 0xfe20 | 0xff08 | 0xff1b
    );
    // kitty protocol § Disambiguate: "Lock modifiers are not reported for text producing
    // keys"; kitty sends their text as is (`encode_glfw_key_event`, SEND_TEXT_TO_CHILD).
    let text_key = mapped.is_none()
        && e.text
            .as_deref()
            .is_some_and(|t| !t.is_empty() && !t.starts_with(|c: char| c.is_ascii_control()));
    let modified = key_mods.ctrl
        || key_mods.alt
        || key_mods.logo
        || ((key_mods.caps_lock || key_mods.num_lock) && !text_key)
        || (key_mods.shift && control);
    let kitty_only_function = matches!(mapped, Some((_, 'u'))) && !control;
    let escape = flags.report_all_as_esc
        || kitty_only_function
        || e.keysym == 0xffc0
        || (flags.disambiguate && (modified || e.keysym == 0xff1b || e.keypad))
        || (flags.report_events && e.kind != KeyKind::Press);
    if !escape && !is_mod {
        return legacy_key(e, m);
    }
    // Deliberate departure from the kitty spec, as Konsole does (Qt `lookupLatinKeysym`
    // swaps a non-Latin keysym for the Latin one while Ctrl/Alt is held): with Ctrl or Alt,
    // a key whose active layout symbol is not ASCII but whose base layout key is an ASCII
    // letter is reported as that Latin key, without the base layout field. Codex
    // (crossterm) never reads the base layout field, so Ctrl+С on a Russian layout must
    // arrive as Ctrl+C to interrupt it; Claude Code reads either form.
    let latin = (mapped.is_none()
        && (key_mods.ctrl || key_mods.alt)
        && cp(e.unshifted).is_none_or(|n| n > 127))
    .then(|| cp(e.base))
    .flatten()
    .filter(|n| (u32::from(b'a')..=u32::from(b'z')).contains(n));
    let (code, final_byte) = mapped
        .or_else(|| latin.map(|n| (n, 'u')))
        .or_else(|| cp(e.unshifted).or_else(|| cp(e.keysym)).map(|n| (n, 'u')))
        .unwrap_or((0, 'u'));
    if code == 0
        && !(flags.report_all_as_esc
            && flags.report_text
            && e.text
                .as_deref()
                .is_some_and(|t| !t.is_empty() && !t.chars().all(char::is_control)))
    {
        return Vec::new();
    }
    let mut code_text = code.to_string();
    if flags.report_alternates && final_byte == 'u' && !is_mod && !control {
        let (shifted, base) = if latin.is_some() {
            // The Latin key's own shifted form; its base layout key is the code itself.
            let upper = code - u32::from(b'a' - b'A');
            ((cp(e.keysym) != cp(e.unshifted)).then_some(upper), None)
        } else {
            let shifted = cp(e.keysym).filter(|n| *n != code);
            (
                shifted,
                cp(e.base).filter(|n| *n != code && Some(*n) != shifted),
            )
        };
        if let Some(n) = shifted {
            code_text.push_str(&format!(":{n}"));
        }
        if let Some(n) = base {
            if shifted.is_none() {
                code_text.push(':');
            }
            code_text.push_str(&format!(":{n}"));
        }
    }
    let mm = mod_bits(key_mods);
    let event_suffix = if flags.report_events {
        match e.kind {
            KeyKind::Press => "",
            KeyKind::Repeat => ":2",
            KeyKind::Release => ":3",
        }
    } else {
        ""
    };
    let associated = if flags.report_text && e.kind != KeyKind::Release {
        e.text
            .as_deref()
            .filter(|t| !t.is_empty() && !t.chars().all(char::is_control))
    } else {
        None
    };
    let mut seq = String::from("\x1b[");
    if final_byte != 'u' && final_byte != '~' {
        if mm == 1 && event_suffix.is_empty() && associated.is_none() {
            seq.push(final_byte);
            return seq.into_bytes();
        }
        seq.push_str(&format!("1;{mm}{event_suffix}{final_byte}"));
        return seq.into_bytes();
    }
    seq.push_str(&code_text);
    if mm > 1 || !event_suffix.is_empty() || associated.is_some() {
        seq.push_str(&format!(";{mm}{event_suffix}"));
    }
    if let Some(t) = associated {
        seq.push(';');
        for (i, ch) in t.chars().enumerate() {
            if i > 0 {
                seq.push(':');
            }
            seq.push_str(&(ch as u32).to_string());
        }
    }
    seq.push(final_byte);
    seq.into_bytes()
}

pub fn encode_mouse(e: MouseEvent, m: &Modes) -> Vec<u8> {
    if m.mouse == MouseMode::Off {
        if m.alternate_scroll && m.alt_screen {
            let dir = match e.kind {
                MouseKind::WheelUp => Some('A'),
                MouseKind::WheelDown => Some('B'),
                _ => None,
            };
            if let Some(c) = dir {
                return if m.app_cursor {
                    format!("\x1bO{c}").into_bytes()
                } else {
                    format!("\x1b[{c}").into_bytes()
                };
            }
        }
        return Vec::new();
    }
    let wheel = match e.kind {
        MouseKind::WheelUp => Some(64),
        MouseKind::WheelDown => Some(65),
        MouseKind::WheelLeft => Some(66),
        MouseKind::WheelRight => Some(67),
        _ => None,
    };
    if e.kind == MouseKind::Release && m.mouse == MouseMode::Press {
        return Vec::new();
    }
    if e.kind == MouseKind::Move && !matches!(m.mouse, MouseMode::Drag | MouseMode::Motion) {
        return Vec::new();
    }
    if e.kind == MouseKind::Move && m.mouse == MouseMode::Drag && e.button > 2 {
        return Vec::new();
    }
    let mut code = if let Some(w) = wheel {
        w
    } else {
        match e.kind {
            MouseKind::Press => {
                if e.button > 2 {
                    return Vec::new();
                }
                u32::from(e.button)
            }
            MouseKind::Release => {
                if matches!(m.mouse_enc, MouseEncoding::Sgr | MouseEncoding::SgrPixels) {
                    u32::from(e.button.min(2))
                } else {
                    3
                }
            }
            MouseKind::Move => u32::from(e.button.min(3)) + 32,
            _ => unreachable!(),
        }
    };
    code += 4 * u32::from(e.mods.shift) + 8 * u32::from(e.mods.alt) + 16 * u32::from(e.mods.ctrl);
    let release = e.kind == MouseKind::Release;
    match m.mouse_enc {
        MouseEncoding::Sgr | MouseEncoding::SgrPixels => {
            let (x, y) = if m.mouse_enc == MouseEncoding::SgrPixels {
                (e.px_x, e.px_y)
            } else {
                (e.col, e.row)
            };
            format!(
                "\x1b[<{code};{};{}{}",
                x.saturating_add(1),
                y.saturating_add(1),
                if release { 'm' } else { 'M' }
            )
            .into_bytes()
        }
        MouseEncoding::X10 | MouseEncoding::Utf8 => {
            let vals = [
                code + 32,
                e.col.saturating_add(33),
                e.row.saturating_add(33),
            ];
            if m.mouse_enc == MouseEncoding::X10 && vals.iter().any(|&v| v > 255) {
                return Vec::new();
            }
            if m.mouse_enc == MouseEncoding::Utf8 && vals.iter().any(|&v| v > 0x10ffff) {
                return Vec::new();
            }
            let mut out = b"\x1b[M".to_vec();
            for v in vals {
                if m.mouse_enc == MouseEncoding::X10 {
                    out.push(v as u8);
                } else if let Some(ch) = char::from_u32(v) {
                    let mut b = [0; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut b).as_bytes());
                } else {
                    return Vec::new();
                }
            }
            out
        }
    }
}

pub fn encode_paste(text: &str, m: &Modes) -> Vec<u8> {
    if m.bracketed_paste {
        let mut out = b"\x1b[200~".to_vec();
        out.extend_from_slice(text.replace("\x1b[201~", "").as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}
pub fn encode_focus(focused: bool, m: &Modes) -> Vec<u8> {
    if !m.focus_events {
        Vec::new()
    } else if focused {
        b"\x1b[I".to_vec()
    } else {
        b"\x1b[O".to_vec()
    }
}

#[cfg(test)]
mod tests;
