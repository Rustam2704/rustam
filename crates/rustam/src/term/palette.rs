//! The colours and the font of the terminal view, in one place (taken from the old hub).

use std::collections::BTreeMap;

use rustam_term::Palette;

/// The font when the config has none or has one that does not parse: "monospace 11".
pub const DEFAULT_FAMILY: &str = "monospace";
pub const DEFAULT_PT: f64 = 11.0;
/// The smallest size the config may ask for, pt.
pub const MIN_PT: f64 = 8.0;

/// The `font` of the config ("name size", the name may have spaces): the last word is the size in points, at least
/// `MIN_PT`. A value that does not parse (no size, no name, a size that is not a number) is the default font.
/// The value is a Pango font description, as the old hub's VTE reads it: family, then style words, then the size
/// ("Consolas Bold 10" is the family Consolas in bold, not a family called "Consolas Bold"). The first part of the
/// answer is a fontconfig pattern: the family and the style words as fontconfig properties ("Consolas:bold").
pub fn parse_font(spec: &str) -> (String, f64) {
    let own = || (DEFAULT_FAMILY.to_string(), DEFAULT_PT);
    let Some((name, size)) = spec.trim().rsplit_once(char::is_whitespace) else { return own() };
    let pt = match size.parse::<f64>() {
        Ok(pt) if pt.is_finite() => pt.max(MIN_PT),
        _ => return own(),
    };
    let mut words: Vec<&str> = name.split_whitespace().collect();
    let mut styles = Vec::new();
    while words.len() > 1 {
        let Some(style) = words.last().and_then(|word| style_word(word)) else { break };
        if !style.is_empty() { styles.push(style); }
        words.pop();
    }
    if words.is_empty() { return own(); }
    styles.reverse();
    let mut pattern = words.join(" ");
    for style in styles { pattern.push(':'); pattern.push_str(style); }
    (pattern, pt)
}

/// A Pango style word as a fontconfig property; an empty answer is a word that names the plain style.
fn style_word(word: &str) -> Option<&'static str> {
    Some(match word.to_ascii_lowercase().replace('-', "").as_str() {
        "regular" | "normal" | "roman" | "book" => "",
        "thin" => "thin",
        "extralight" | "ultralight" => "extralight",
        "light" => "light",
        "medium" => "medium",
        "semibold" | "demibold" => "demibold",
        "bold" => "bold",
        "extrabold" | "ultrabold" => "extrabold",
        "heavy" | "black" => "black",
        "italic" => "italic",
        "oblique" => "oblique",
        "condensed" => "condensed",
        "semicondensed" => "semicondensed",
        "expanded" => "expanded",
        "semiexpanded" => "semiexpanded",
        _ => return None,
    })
}

const fn rgb(v: u32) -> [u8; 3] {
    [(v >> 16) as u8, (v >> 8) as u8, v as u8]
}

pub const FG: [u8; 3] = rgb(0x348CD2);
pub const BG: [u8; 3] = rgb(0x000000);
pub const CURSOR: [u8; 3] = rgb(0xF3F3F3);
/// The letter under the block cursor: the old hub's `set_color_cursor_foreground`.
pub const CURSOR_FG: [u8; 3] = rgb(0x0C0C0C);
/// Selected text: the old hub's `set_color_highlight_foreground` / `set_color_highlight`.
pub const SELECTION_FG: [u8; 3] = rgb(0x0C0C0C);
pub const SELECTION_BG: [u8; 3] = rgb(0xF3F3F3);
/// The input box highlighted by Ctrl+Shift+A: #F3F3F3 at 28 % laid over the box's rows, the text under it keeping its
/// colours (old hub `terminal.rs:154`, `cr.set_source_rgba(0.953, 0.953, 0.953, 0.28)`; 0.28 × 255 = 71).
pub const BOX_HIGHLIGHT: [u8; 4] = [0xF3, 0xF3, 0xF3, 71];
pub const ANSI: [[u8; 3]; 16] = [
    rgb(0x000000),
    rgb(0xB21227),
    rgb(0x119618),
    rgb(0xAE910B),
    rgb(0x0036CF),
    rgb(0x7B1994),
    rgb(0x348CD2),
    rgb(0xB8BCC3),
    rgb(0x6A6F75),
    rgb(0xD04558),
    rgb(0x14B716),
    rgb(0xE0DEA0),
    rgb(0x3571F1),
    rgb(0xA20599),
    rgb(0x58C5CC),
    rgb(0xDADEE5),
];

pub fn palette() -> Palette {
    Palette { fg: FG, bg: BG, cursor: CURSOR, selection_fg: SELECTION_FG, selection_bg: SELECTION_BG, ansi: ANSI }
}

/// Device pixels of the font of `pt` points at 96 dpi, times the window scale.
pub fn font_px(pt: f64, scale120: u32) -> f64 {
    pt * 96.0 / 72.0 * f64::from(scale120) / 120.0
}

fn hex(c: [u8; 3]) -> String {
    format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2])
}

/// The colours as the session wants them in `Hello.colors` and `Colors`.
pub fn hello_colors() -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    map.insert("foreground".to_string(), hex(FG));
    map.insert("background".to_string(), hex(BG));
    map.insert("cursor".to_string(), hex(CURSOR));
    for (i, c) in ANSI.iter().enumerate() {
        map.insert(format!("color{i}"), hex(*c));
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_are_pinned_keys_and_hex() {
        let c = hello_colors();
        assert_eq!(c.len(), 19);
        assert_eq!(c["foreground"], "#348CD2");
        assert_eq!(c["background"], "#000000");
        assert_eq!(c["cursor"], "#F3F3F3");
        assert_eq!(c["color1"], "#B21227");
        assert_eq!(c["color15"], "#DADEE5");
    }

    /// The whole table is the old hub's (`claude-hub/app/src/ui/terminal.rs`, its VTE's `set_colors`,
    /// `set_color_cursor`, `set_color_highlight*`), copied here as it is written there. The default text is the
    /// palette's color 6 there too: text on background 6 does not show in the old hub either.
    #[test]
    fn the_palette_is_the_old_hubs() {
        let old = |hex: &str| {
            let v = u32::from_str_radix(hex.trim_start_matches('#'), 16).unwrap();
            [(v >> 16) as u8, (v >> 8) as u8, v as u8]
        };
        let ansi = [
            "#000000", "#B21227", "#119618", "#AE910B", "#0036CF", "#7B1994", "#348CD2", "#B8BCC3",
            "#6A6F75", "#D04558", "#14B716", "#E0DEA0", "#3571F1", "#A20599", "#58C5CC", "#DADEE5",
        ]
        .map(old);
        let p = palette();
        assert_eq!(p.fg, old("#348CD2"));
        assert_eq!(p.bg, old("#000000"));
        assert_eq!(p.cursor, old("#F3F3F3"));
        assert_eq!(CURSOR_FG, old("#0C0C0C"), "set_color_cursor_foreground");
        assert_eq!((p.selection_fg, p.selection_bg), (old("#0C0C0C"), old("#F3F3F3")));
        assert_eq!(p.ansi, ansi);
        assert_eq!(p.fg, p.ansi[6], "the old hub's own choice: default text is color 6");
    }

    /// The core draws selected cells with the window's table, not with colors of its own.
    #[test]
    fn selected_cells_take_the_tables_selection_colors() {
        let mut core = rustam_term::TermCore::new(10, 2, 0, palette());
        core.feed(b"ab");
        core.select_start(0, 0, false, rustam_term::SelectKind::Cell);
        core.select_update(0, 1, true);
        let cell = &core.row(0)[0];
        assert_eq!((cell.fg, cell.bg), (SELECTION_FG, SELECTION_BG));
        core.set_palette(Palette { selection_fg: [1; 3], selection_bg: [2; 3], ..palette() });
        let cell = &core.row(0)[0];
        assert_eq!((cell.fg, cell.bg), ([1; 3], [2; 3]));
    }

    #[test]
    fn font_px_follows_scale() {
        assert!((font_px(11.0, 120) - 14.666_666).abs() < 1e-3);
        assert!((font_px(11.0, 240) - 29.333_333).abs() < 1e-3);
    }

    #[test]
    fn the_font_of_the_config_is_a_name_and_a_size() {
        assert_eq!(parse_font("monospace 11"), ("monospace".to_string(), 11.0));
        // the owner's setting: a family and a weight, not a family called "Consolas Bold"
        assert_eq!(parse_font("Consolas Bold 10"), ("Consolas:bold".to_string(), 10.0));
        assert_eq!(parse_font("Fira Code Semi-Bold Italic 12"), ("Fira Code:demibold:italic".to_string(), 12.0));
        assert_eq!(parse_font("Hack Regular 11"), ("Hack".to_string(), 11.0));
        assert_eq!(parse_font("Bold 11"), ("Bold".to_string(), 11.0), "a lone word is the family");
        assert_eq!(parse_font("JetBrains Mono 13.5"), ("JetBrains Mono".to_string(), 13.5));
        assert_eq!(parse_font("  DejaVu Sans Mono   12 "), ("DejaVu Sans Mono".to_string(), 12.0));
        assert_eq!(parse_font("monospace"), ("monospace".to_string(), 11.0), "no size: the default font");
        assert_eq!(parse_font("Fira Code"), ("monospace".to_string(), 11.0), "no size: the default font, not half of the value");
        assert_eq!(parse_font("12"), ("monospace".to_string(), 11.0));
        assert_eq!(parse_font(""), ("monospace".to_string(), 11.0));
        assert_eq!(parse_font("Fira Code 6"), ("Fira Code".to_string(), 8.0), "below 8 pt: 8 pt");
        assert_eq!(parse_font("Fira Code NaN"), ("monospace".to_string(), 11.0));
    }
}
