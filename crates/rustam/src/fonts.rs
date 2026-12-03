//! The window's fonts: the interface font the desktop names and every other family a piece of text asks for (the reader's
//! monospace), found by name through fontconfig — the way the terminal finds its font — loaded into the one text engine
//! the first time a style names them, and kept. A character a font lacks is drawn from the font fontconfig falls back to
//! (the engine's fallback), so a sign missing in the interface font (❐ ☰ ⌂ ✎ ▾ ▸ in Inter) is never an empty box.
//!
//! The owner of the names is `Fonts`: a style says `UI` or a family name; `Fonts` gives the engine the family of the
//! file fontconfig chose for it. The interface font is read once at the start (`desktop_ui_family`): the window has no
//! event of changed desktop settings.
//!
//! The engine (the panel's, used as it is) is given its font files when it is made and picks a face by family name and
//! boldness by its own rule; it says which face it draws a style with (`TextEngine::face_for`). A new family therefore makes
//! a new engine with one file more (its glyph caches start empty; it happens once per family). A family the new engine would
//! draw with another face than fontconfig chose (an engine whose rule is "the first heavy face of the file" and a collection
//! of many weights such as Inter.ttc: Black, not Bold) is refused — the new engine is dropped, and the family's pieces are
//! drawn in the interface font, or the interface in `FALLBACK_UI`.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use crate::ui::text::{Fx, Ids, Recent};

use crate::panel_render::text::{Raster, Run, TextEngine, TextStyle, fc};
use tiny_skia::Pixmap;

/// The family a style names for the interface font.
pub const UI: &str = "";
/// The interface font when the desktop names none, or names one fontconfig cannot find: the font the window had before.
pub const FALLBACK_UI: &str = "DejaVu Sans";
/// The interface font of the window unless `--ui-font` names another: DejaVu Sans, the owner's decision of 19.11
/// (TASK.md item 25: "the interface font is DejaVu Sans for now"; Inter is switched on by `--ui-font desktop`).
pub const DEFAULT_UI: &str = "DejaVu Sans";

/// Which interface font the window asks for (`--ui-font`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum UiFont {
    /// No key: `DEFAULT_UI`.
    #[default]
    Default,
    /// `--ui-font desktop`: the font the desktop names (`desktop_ui_family`; the owner's Inter).
    Desktop,
    /// `--ui-font NAME`: the family NAME.
    Named(String),
}

impl UiFont {
    /// The value of `--ui-font`: `desktop` or a family name (not empty: fontconfig would give its default font for it).
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim() {
            "" => Err("--ui-font needs a family name or desktop".into()),
            "desktop" => Ok(Self::Desktop),
            name => Ok(Self::Named(name.to_string())),
        }
    }
    /// The family to ask fontconfig for; `None`: the desktop names none (the window then draws in `FALLBACK_UI`).
    pub fn family(&self, config_home: Option<&Path>) -> Option<String> {
        match self {
            Self::Default => Some(DEFAULT_UI.to_string()),
            Self::Desktop => config_home.and_then(desktop_ui_family),
            Self::Named(name) => Some(name.clone()),
        }
    }
}

pub struct Fonts {
    engine: TextEngine,
    /// The files the engine was made with, in its loading order.
    files: Vec<PathBuf>,
    /// The engine's name of the interface font.
    ui: String,
    /// What each family a style named became: the engine's family of the file fontconfig chose for it; `None`: no file, or
    /// one the engine would draw with another face (the piece is then drawn in the interface font).
    found: HashMap<String, Option<String>, FxBuild>,
    /// The runs shaped so far (`shape`), by text and the part of the style that shapes it. A layout measures every word of
    /// every text it wraps on every layout and every paint, and the paint shapes every piece it draws: a width the window
    /// changes (a divider dragged, the window resized) breaks the same words into other lines, and each word is shaped once,
    /// not once per frame. Emptied when the engine is made again (other files may give a glyph another face); kept by last
    /// use (`Recent`, two generations of `RUNS_GENERATION`): it was cleared whole when full, and the next frame shaped every
    /// word of the screen again. It is the one cache of sizes too (`extent`: the run's width and height).
    runs: Recent<RunKey, Rc<Run>, RUNS_GENERATION, FxBuild>,
    /// The pieces of text drawn lately, each on its picture (`drawn`), by `piece_key`, kept by their last use and weighed by
    /// their bytes (`Recent`: two generations of `PIECES_GENERATION` pieces and `PIECE_BYTES` bytes each). A frame of the
    /// reader draws a thousand words: shaped and drawn again on every frame they were most of its time (26.11). They left
    /// oldest first: the labels every frame draws, met first, went when new words came, and were drawn again.
    pictures: Recent<u64, Piece, PIECES_GENERATION, Ids>,
    /// The device pixel ratio the kept pictures were drawn at: a new scale draws every piece anew, so the old ones go.
    piece_dpr: Option<u64>,
    /// How each face that drew a text with a control character in it shows the controls (`Signs`), by its file and index:
    /// read from the face's own character map the first time.
    signs: HashMap<(PathBuf, i32), Rc<Signs>, FxBuild>,
    /// The runs shaped and the pieces drawn anew (not found kept) since `take_made`: the debug journal's and the tests' count.
    made: Made,
}

/// What the engine made anew since the last `Fonts::take_made`: runs shaped (`shape`) and pieces drawn on pictures (`drawn`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Made { pub shaped: u32, pub drawn: u32 }

/// The control characters: C0 (U+0000–U+001F), DEL and C1 (U+0080–U+009F), each a slot of `Signs`.
const CONTROLS: usize = 65;
fn control_slot(ch: char) -> Option<usize> {
    match ch as u32 { n @ 0..=0x1f => Some(n as usize), 0x7f => Some(32), n @ 0x80..=0x9f => Some(33 + (n - 0x80) as usize), _ => None }
}
fn control_of(slot: usize) -> char {
    match slot { 0..=31 => char::from(slot as u8), 32 => '\u{7f}', _ => char::from(0x80 + (slot - 33) as u8) }
}
/// What a face shows a control character as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sign {
    /// The character itself: the face has a glyph of it (a carriage return in most monospace faces), or it is a tab (the
    /// shaper's tab stop).
    Own,
    /// Nothing: a line feed the face has no glyph of (it draws nothing either way).
    Gone,
    /// A sign of the face: its Control Picture (U+2400 + n, ␡ for DEL), else its U+FFFD "�".
    Char(char),
    /// `^` and the character's caret letter (`^L`), when the face has neither: plain ASCII.
    Caret(char),
}
/// The signs of the control characters in one face. Text from a tool's output carries them (a form feed, an end of
/// transmission, an escape): handed to the engine, each one the face lacks is a fontconfig fallback sort on the window's
/// loop the first time (4–5 ms each; w10-json) and is drawn as a box or nothing. The old hub's Pango draws such a
/// character as a sign of its own (a hex box) without asking fontconfig for a font; here each is a sign the face has.
struct Signs([Sign; CONTROLS]);
impl Signs {
    fn of(has: impl Fn(char) -> bool) -> Self {
        Self(std::array::from_fn(|slot| {
            let ch = control_of(slot);
            if ch == '\t' || has(ch) { return Sign::Own; }
            if ch == '\n' { return Sign::Gone; }
            let picture = match slot { 0..=31 => char::from_u32(0x2400 + slot as u32), 32 => Some('\u{2421}'), _ => None };
            match picture.filter(|&p| has(p)).or_else(|| Some('\u{fffd}').filter(|&r| has(r))) {
                Some(sign) => Sign::Char(sign),
                None if slot <= 32 => Sign::Caret(if slot == 32 { '?' } else { char::from(0x40 + slot as u8) }),
                None => Sign::Char('?'),
            }
        }))
    }
    /// The signs of the face `path`, `index` from its character map (no map read: every control is left as it is).
    fn of_face(path: &Path, index: i32) -> Self {
        use cosmic_text::skrifa::{FontRef, MetadataProvider};
        let data = std::fs::read(path).unwrap_or_default();
        match FontRef::from_index(&data, u32::try_from(index).unwrap_or(0)) {
            Ok(font) => { let map = font.charmap(); Self::of(|c| map.map(c).is_some()) }
            Err(_) => Self([Sign::Own; CONTROLS]),
        }
    }
    /// `value` as the engine is given it: each control character replaced by its sign; `None`: no control changes.
    fn shown(&self, value: &str) -> Option<String> {
        let sign = |c: char| control_slot(c).map_or(Sign::Own, |s| self.0[s]);
        if value.chars().all(|c| sign(c) == Sign::Own) { return None; }
        let mut out = String::with_capacity(value.len() + 8);
        for c in value.chars() {
            match sign(c) {
                Sign::Own => out.push(c),
                Sign::Gone => {}
                Sign::Char(s) => out.push(s),
                Sign::Caret(s) => { out.push('^'); out.push(s); }
            }
        }
        Some(out)
    }
}
/// Whether `value` may carry a control character (a C1 one is a two-byte UTF-8 sequence led by 0xC2).
fn may_carry_controls(value: &str) -> bool { value.bytes().any(|b| b < 0x20 || b == 0x7f || b == 0xc2) }
/// How many drawn pieces one generation of `Fonts::pictures` holds (two are kept): more than the words of a screen.
const PIECES_GENERATION: usize = 2048;
/// The most bytes of drawn pieces one generation holds (two are kept; a screen of long lines at scale 2 is a few megabytes).
const PIECE_BYTES: usize = 24 << 20;

/// A piece of text drawn on a picture of its own (`Fonts::drawn`), kept in the canvas's byte order (premultiplied B, G,
/// R, A: `app::canvas_px`) so a frame lays it with plain row copies and blends; `ink` is, for each row, the span of
/// pixels with any coverage (`start..end`; empty for a row with none), the only part of the row a frame touches.
pub struct Piece { pub width: u32, pub height: u32, pub pixels: Vec<u8>, pub ink: Vec<(u32, u32)> }
impl Piece {
    /// The engine's picture (premultiplied R, G, B, A) in the canvas's order, with the ink of each row.
    fn of(pixmap: &Pixmap) -> Self {
        let (width, height) = (pixmap.width(), pixmap.height());
        let mut pixels = vec![0; pixmap.data().len()];
        let row_bytes = width as usize * 4;
        let mut ink = Vec::with_capacity(height as usize);
        for (src, dst) in pixmap.data().chunks_exact(row_bytes).zip(pixels.chunks_exact_mut(row_bytes)) {
            crate::app::rgba_row_to_canvas(dst, src);
            // premultiplied: a pixel of alpha 0 is all zero and laying it changes nothing
            let alpha = |p: &[u8; 4]| p[3] != 0;
            let px = src.as_chunks::<4>().0;
            ink.push(match (px.iter().position(alpha), px.iter().rposition(alpha)) {
                (Some(start), Some(last)) => (start as u32, last as u32 + 1),
                _ => (0, 0),
            });
        }
        Self { width, height, pixels, ink }
    }
    fn bytes(&self) -> usize { self.pixels.len() + self.ink.len() * 8 }
}
/// The key of a drawn piece of text in a style (its family as the style names it; the colour and opacity draw it too).
/// Made for every piece of every frame: with the text keys' hasher (`Fx`), not SipHash (p-perf, 26.11).
fn piece_key(value: &str, style: &TextStyle) -> u64 {
    let mut h = Fx::default();
    value.hash(&mut h);
    (&style.family, style.size_px.to_bits(), style.colour, style.tabular_figures, style.bold, style.italic, style.dpr.to_bits(), style.opacity.to_bits()).hash(&mut h);
    h.finish()
}

/// What shapes a run: the text, the resolved family, the size, bold, italic, the tabular digits and the device pixel ratio
/// (the colour and the opacity do not).
#[derive(PartialEq, Eq, Hash)]
struct RunKey { text: Box<str>, family: Box<str>, size_bits: u32, bold: bool, italic: bool, tabular: bool, dpr_bits: u64 }
impl RunKey {
    fn of(value: &str, style: &TextStyle) -> Self {
        Self { text: value.into(), family: style.family.as_str().into(), size_bits: style.size_px.to_bits(), bold: style.bold, italic: style.italic,
            tabular: style.tabular_figures, dpr_bits: style.dpr.to_bits() }
    }
}
/// How many runs one generation of `Fonts::runs` holds (at most twice as many are kept).
const RUNS_GENERATION: usize = 8192;
/// The runs' map hashes its key (a text and a family) with the text keys' hasher: it is asked for every piece of every frame.
type FxBuild = std::hash::BuildHasherDefault<Fx>;

/// A face of a font file: its index in the file, its first family name (the engine's name of it), whether it is bold
/// (weight 700 or more, the engine's rule) and whether it is italic or oblique.
struct Face { index: i32, family: String, bold: bool, italic: bool }

/// The faces of `path`, in the order the engine loads them.
fn faces_of(path: &Path) -> Vec<Face> {
    let mut db = cosmic_text::fontdb::Database::new();
    if db.load_font_file(path).is_err() { return Vec::new(); }
    db.faces().filter_map(|f| Some(Face { index: f.index as i32, family: f.families.first()?.0.clone(), bold: f.weight.0 >= 700, italic: f.style != cosmic_text::fontdb::Style::Normal })).collect()
}

/// The face `engine` draws `family` in boldness `bold` and slant `italic` with (file and index): the engine's own answer.
fn engine_choice(engine: &TextEngine, family: &str, bold: bool, italic: bool) -> Option<(PathBuf, i32)> {
    engine.face_for(&TextStyle { family: family.into(), size_px: 13.0, colour: [0; 4], tabular_figures: false, bold, italic, dpr: 1.0, opacity: 1.0 })
}

impl Fonts {
    /// The engine with the interface font `ui_family` (a family name; `None`: `FALLBACK_UI`) loaded.
    pub fn new(ui_family: Option<&str>) -> Result<Self, String> {
        let engine = TextEngine::new(&[]).map_err(|e| format!("text engine: {e}"))?;
        let mut fonts = Self { engine, files: Vec::new(), ui: String::new(), found: HashMap::default(), runs: Recent::default(), pictures: Recent::weighed(PIECE_BYTES), piece_dpr: None, signs: HashMap::default(), made: Made::default() };
        let ui = ui_family.and_then(|family| fonts.find(family)).or_else(|| fonts.find(FALLBACK_UI)).ok_or("fontconfig found no interface font")?;
        fonts.ui = ui;
        Ok(fonts)
    }
    /// The engine's name of the interface font (a worker's own engine is made with it: `reader::host`).
    pub fn ui(&self) -> &str { &self.ui }
    /// The engine's family for `family`, the first time it is asked: the file fontconfig matches for the name, and the one
    /// it matches for the name in bold when that is of the same family, are added to the engine's files — when the engine
    /// would then draw exactly those two faces.
    fn find(&mut self, family: &str) -> Option<String> {
        if let Some(known) = self.found.get(family) { return known.clone(); }
        let found = self.load(family);
        self.found.insert(family.to_string(), found.clone());
        found
    }
    fn load(&mut self, family: &str) -> Option<String> {
        let config = fc::FcConfig::current();
        let regular = fc::match_pattern(&config, family)?;
        let name = faces_of(&regular.file).into_iter().find(|f| f.index == regular.index)?.family;
        // The faces fontconfig gives the name in bold, in italic and in both, when they are of this family and are what was asked
        // for (else the engine thickens the regular one, and slants it for italic).
        let styled = |pattern: &str, bold: bool, italic: bool| fc::match_pattern(&config, &format!("{family}:{pattern}"))
            .filter(|m| faces_of(&m.file).iter().any(|f| f.index == m.index && f.family == name && f.bold == bold && f.italic == italic))
            .map(|m| (bold, italic, m));
        let upright: Vec<_> = styled("bold", true, false).into_iter().collect();
        let slanted: Vec<_> = [styled("italic", false, true), styled("bold:italic", true, true)].into_iter().flatten().collect();
        // The engine with the files added, asked which faces it would draw; kept only when they are fontconfig's. An engine
        // that would draw the italic faces otherwise is no reason to refuse the family: it goes without them (and slants).
        // The engine draws a style with a face of the family the style names, so a family none of its faces has is judged
        // on an engine of the family's own files, and the window's engine takes those files: it keeps the files it read, the
        // faces it made and the runs and pieces it drew. An engine made anew of all the files read every one again, and every
        // face of the interface was made again at its next use (1.5–2 ms each, in the frames after; 10 ms the family, 3.12).
        let alone = !self.engine.families().contains(&name);
        for with_slanted in [true, false] {
            if with_slanted && slanted.is_empty() { continue; }
            let found: Vec<_> = upright.iter().chain(slanted.iter().filter(|_| with_slanted)).collect();
            let mut files = self.files.clone();
            for file in std::iter::once(&regular.file).chain(found.iter().map(|(_, _, m)| &m.file)) {
                if !files.contains(file) { files.push(file.clone()); }
            }
            let added = &files[self.files.len()..];
            let candidate = if added.is_empty() { None } else {
                let paths: Vec<&Path> = if alone { added.iter() } else { files.iter() }.map(PathBuf::as_path).collect();
                Some(TextEngine::new(&paths).ok()?)
            };
            let engine = candidate.as_ref().unwrap_or(&self.engine);
            let regular_ok = engine_choice(engine, &name, false, false) == Some((regular.file.clone(), regular.index));
            let bold_ok = !upright.is_empty() || engine_choice(engine, &name, true, false) == engine_choice(engine, &name, false, false);
            if !(regular_ok && bold_ok && found.iter().all(|(bold, italic, m)| engine_choice(engine, &name, *bold, *italic) == Some((m.file.clone(), m.index)))) { continue; }
            match candidate {
                None => {}
                Some(_) if alone => {
                    // Files of a family no loaded face has: no other style draws with them, so what was drawn and measured stays.
                    for file in added {
                        if let Err(e) = self.engine.load_face(file, 0) {
                            eprintln!("rustam: the font \"{family}\" ({name}) is not used: {}: {e}", file.display());
                            return None;
                        }
                    }
                    self.files = files;
                }
                Some(engine) => {
                    // Another engine may draw a style with another face: what the old one drew and measured goes.
                    self.forget_pieces(); self.runs.clear();
                    self.engine = engine;
                    self.files = files;
                }
            }
            return Some(name);
        }
        eprintln!("rustam: the font \"{family}\" ({name}) is not used: the text engine would draw it with other faces than fontconfig chose");
        None
    }
    /// `style` with its family put as the engine names it.
    fn resolve(&mut self, style: &mut TextStyle) {
        let family = if style.family == UI { None } else { self.find(&style.family) };
        style.family = family.unwrap_or_else(|| self.ui.clone());
    }
    /// One line of `value` in `style` (its `dpr` set by the caller), shaped once per text and shaping style (`runs`).
    pub fn shape(&mut self, value: &str, style: &TextStyle) -> Rc<Run> {
        let mut style = style.clone();
        self.resolve(&mut style);
        let key = RunKey::of(value, &style);
        if let Some(run) = self.runs.get(&key) { return run.clone(); }
        // A control character is shaped as the face's sign of it (`Signs`), never looked up in another font.
        let shown = if may_carry_controls(value) { self.signs_of(&style).and_then(|signs| signs.shown(value)) } else { None };
        let run = Rc::new(self.engine.shape(shown.as_deref().unwrap_or(value), &style));
        self.made.shaped += 1;
        self.runs.put(key, run).clone()
    }
    /// What was made anew since the last call, which starts the count again.
    pub fn take_made(&mut self) -> Made { std::mem::take(&mut self.made) }
    /// The signs of the control characters in the face the engine draws `style` (resolved) with.
    fn signs_of(&mut self, style: &TextStyle) -> Option<Rc<Signs>> {
        let face = self.engine.face_for(style)?;
        if let Some(signs) = self.signs.get(&face) { return Some(signs.clone()); }
        let signs = Rc::new(Signs::of_face(&face.0, face.1));
        self.signs.insert(face, signs.clone());
        Some(signs)
    }
    /// Whether `value` in `style` (its `dpr` set by the caller) is shaped already (`runs`).
    #[cfg(test)]
    pub fn shaped(&mut self, value: &str, style: &TextStyle) -> bool {
        let mut style = style.clone();
        self.resolve(&mut style);
        self.runs.get(&RunKey::of(value, &style)).is_some()
    }
    /// The width and height of one line of `value` in `style` (its `dpr` set by the caller), in logical pixels.
    pub fn extent(&mut self, value: &str, style: &TextStyle) -> (f64, f64) {
        let run = self.shape(value, style);
        (run.width, run.height)
    }
    /// `value` in `style` (`dpr` set by the caller) drawn on a picture of its own, its run's size (device px, ceiled) and 2 px
    /// more each way, with the run's top-left at the picture's corner; kept for the next frames. `None`: no picture can be made.
    /// The colour stays in the key: the engine draws a colour glyph (an emoji) in its own colours and blends overlapping
    /// glyphs in the style's colour, so a coverage mask tinted at the canvas would not give the same bytes.
    pub fn drawn(&mut self, value: &str, style: &TextStyle) -> Option<&Piece> {
        let dpr = style.dpr.to_bits();
        if self.piece_dpr != Some(dpr) { self.forget_pieces(); self.piece_dpr = Some(dpr); }
        let key = piece_key(value, style);
        if !self.pictures.contains(&key) {
            let run = self.shape(value, style);
            let w = (run.width * style.dpr).ceil() as u32 + 2;
            let h = (run.height * style.dpr).ceil() as u32 + 2;
            let mut pixmap = tiny_skia::Pixmap::new(w.max(1), h.max(1))?;
            self.draw(&mut pixmap, &run, style);
            let piece = Piece::of(&pixmap);
            let bytes = piece.bytes();
            self.made.drawn += 1;
            return Some(self.pictures.put_weighed(key, piece, bytes));
        }
        self.pictures.get(&key)
    }
    /// Let every drawn piece go (another engine or another scale draws them otherwise).
    fn forget_pieces(&mut self) { self.pictures.clear(); }
    /// Draw a run shaped by `shape` with its top-left at the corner of `pixmap`.
    pub fn draw(&mut self, pixmap: &mut Pixmap, run: &Run, style: &TextStyle) {
        self.engine.draw(pixmap, run, style, 0.0, 0.0, Raster::Freetype);
    }
}

/// `$XDG_CONFIG_HOME`, else `~/.config`.
pub fn config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".config")))
}

/// The interface font of the desktop, as the old hub (GTK) gets it: GTK's `gtk-font-name` (the GTK 4 settings, then GTK 3),
/// else KDE's `font` of `kdeglobals` (what the desktop's settings portal gives GTK). `None`: none of them names one.
pub fn desktop_ui_family(config_home: &Path) -> Option<String> {
    let read = |name: &str| std::fs::read_to_string(config_home.join(name)).ok();
    ["gtk-4.0/settings.ini", "gtk-3.0/settings.ini"].into_iter().find_map(|name| read(name).and_then(|text| gtk_font_family(&text)))
        .or_else(|| read("kdeglobals").and_then(|text| kde_font_family(&text)))
}

/// The value of `key` in `[section]` of an ini text.
fn ini_value<'a>(text: &'a str, section: &str, key: &str) -> Option<&'a str> {
    let mut inside = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') { inside = line == format!("[{section}]"); continue; }
        if !inside { continue; }
        if let Some((k, v)) = line.split_once('=') && k.trim() == key { return Some(v.trim()); }
    }
    None
}

/// The family of `gtk-font-name`, a Pango font description ("Inter, 10", "Noto Sans Bold 11", "Inter, Noto Sans 10"): the
/// first family of the list, without the style words and the size.
pub fn gtk_font_family(settings_ini: &str) -> Option<String> {
    pango_family(ini_value(settings_ini, "Settings", "gtk-font-name")?)
}

/// The family of KDE's `font` in `[General]` (a `QFont::toString`: "Inter,10,-1,5,50,0,0,0,0,0").
pub fn kde_font_family(kdeglobals: &str) -> Option<String> {
    let family = ini_value(kdeglobals, "General", "font")?.split(',').next()?.trim();
    (!family.is_empty()).then(|| family.to_string())
}

fn pango_family(description: &str) -> Option<String> {
    let description = description.trim();
    // the size is the last word when it is a number (a size alone names no family)
    let rest = match description.rsplit_once(|c: char| c.is_whitespace() || c == ',') {
        Some((rest, size)) if size.parse::<f64>().is_ok() => rest,
        _ if description.parse::<f64>().is_ok() => "",
        _ => description,
    };
    let rest = rest.trim().trim_end_matches(',').trim();
    let family = match rest.split_once(',') {
        // a list: its first family, as written
        Some((first, _)) => first.trim().to_string(),
        // one family, maybe with style words after it ("Noto Sans Bold"): the terminal's reading of a description
        None if !rest.is_empty() => crate::term::palette::parse_font(&format!("{rest} 10")).0.split(':').next().unwrap_or_default().to_string(),
        None => String::new(),
    };
    (!family.is_empty()).then_some(family)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A width the window changes every frame (a divider dragged) wraps the same words again: each text and style is shaped
    /// once, the colour does not make another run, the size does, and the extent is the shaped run's.
    #[test]
    fn a_run_is_shaped_once_per_text_and_style() {
        let mut fonts = Fonts::new(None).unwrap();
        let style = TextStyle { family: UI.into(), size_px: 13.0, colour: [255; 4], tabular_figures: false, bold: false, italic: false, dpr: 1.0, opacity: 1.0 };
        let shaped = fonts.shape("conversation", &style);
        assert_eq!(fonts.extent("conversation", &style), (shaped.width, shaped.height));
        assert_eq!(fonts.extent("conversation", &TextStyle { colour: [1, 2, 3, 255], ..style.clone() }), (shaped.width, shaped.height));
        assert_eq!(fonts.runs.len(), 1, "one run for one text and one shaping style");
        let bigger = fonts.extent("conversation", &TextStyle { size_px: 26.0, ..style.clone() });
        assert!(bigger.0 > shaped.width && fonts.runs.len() == 2);
    }

    /// A drawn piece is kept: the same text and style draw nothing new, another colour is a piece of its own; a new
    /// scale lets the old pieces go, and so does an engine made again for a new family; the kept pieces stay within their
    /// count and their bytes, the oldest leaving first.
    #[test]
    fn drawn_pieces_are_kept_by_text_style_and_scale_within_their_limits() {
        let mut fonts = Fonts::new(Some("DejaVu Sans")).unwrap();
        let style = TextStyle { family: UI.into(), size_px: 13.0, colour: [200, 100, 50, 255], tabular_figures: false, bold: false, italic: false, dpr: 1.0, opacity: 1.0 };
        let first = fonts.drawn("conversation", &style).map(|p| p.pixels.as_ptr()).unwrap();
        assert_eq!(fonts.drawn("conversation", &style).map(|p| p.pixels.as_ptr()), Some(first), "kept, not drawn again");
        fonts.drawn("conversation", &TextStyle { colour: [1, 2, 3, 255], ..style.clone() }).unwrap();
        assert_eq!(fonts.pictures.len(), 2);
        let piece = fonts.drawn("conversation", &style).unwrap();
        assert!(piece.ink.iter().any(|&(start, end)| start < end) && piece.ink.len() == piece.height as usize);
        // another scale
        let double = TextStyle { dpr: 2.0, ..style.clone() };
        let wide = fonts.drawn("conversation", &double).unwrap().width;
        assert_eq!(fonts.pictures.len(), 1, "the pieces of the old scale went");
        let narrow = fonts.drawn("conversation", &style).unwrap().width;
        assert!(wide > narrow + 10, "{wide} at scale 2, {narrow} at 1");
        assert_eq!(fonts.pictures.len(), 1, "and back");
        // a family the engine lacked is added to it: no other style draws with its faces, so the pieces stay
        if fonts_present() {
            fonts.drawn("conversation", &style).unwrap();
            assert!(fonts.find("DejaVu Sans Mono").is_some());
            assert_eq!(fonts.pictures.len(), 1, "the engine keeps its pieces");
        }
        // the count: two generations of pieces at most
        let mut fonts = Fonts::new(Some("DejaVu Sans")).unwrap();
        for n in 0..2 * PIECES_GENERATION + 5 { fonts.drawn(&n.to_string(), &style).unwrap(); }
        assert!(fonts.pictures.len() <= 2 * PIECES_GENERATION, "{} pieces kept", fonts.pictures.len());
        assert!(fonts.pictures.contains(&piece_key(&(2 * PIECES_GENERATION + 4).to_string(), &style)));
    }
    /// The drawn pieces are kept by their last use within their bytes: a label drawn on every frame stays while new words come
    /// and go (a queue by first draw let it go first, and the next frame drew it again).
    #[test]
    fn a_piece_drawn_on_every_frame_stays_while_new_ones_come_and_go_within_the_bytes() {
        let mut fonts = Fonts::new(Some("DejaVu Sans")).unwrap();
        let style = TextStyle { family: UI.into(), size_px: 13.0, colour: [200, 100, 50, 255], tabular_figures: false, bold: false, italic: false, dpr: 1.0, opacity: 1.0 };
        let size = fonts.drawn("wwww", &style).unwrap().bytes();
        // a generation of about three pieces
        fonts.pictures = Recent::weighed(size * 3);
        let mut heaviest = 0;
        for n in 0..40 {
            fonts.drawn("label", &style).unwrap();
            heaviest = heaviest.max(fonts.drawn(&format!("word {n}"), &style).unwrap().bytes());
            assert!(fonts.pictures.contains(&piece_key("label", &style)), "the label went after {n} new words");
            assert!(fonts.pictures.weight() <= 2 * size * 3 + heaviest, "{} bytes kept", fonts.pictures.weight());
        }
        assert!(!fonts.pictures.contains(&piece_key("word 0", &style)), "a word not drawn again went");
    }

    #[test]
    fn the_desktop_names_the_interface_family() {
        assert_eq!(gtk_font_family("[Settings]\ngtk-application-prefer-dark-theme=true\ngtk-font-name=Inter,  10\n").as_deref(), Some("Inter"));
        assert_eq!(gtk_font_family("[Settings]\ngtk-font-name=Noto Sans Bold 11\n").as_deref(), Some("Noto Sans"));
        assert_eq!(gtk_font_family("[Settings]\ngtk-font-name=Inter, Noto Sans 10\n").as_deref(), Some("Inter"));
        assert_eq!(gtk_font_family("[Settings]\ngtk-font-name=Cantarell\n").as_deref(), Some("Cantarell"));
        assert_eq!(gtk_font_family("[Other]\ngtk-font-name=Inter, 10\n"), None, "only the [Settings] key");
        assert_eq!(gtk_font_family("[Settings]\ngtk-font-name= 10\n"), None);
        assert_eq!(kde_font_family("[Colors:View]\nfont=Wrong,9\n[General]\nColorScheme=X\nfont=Inter,10,-1,5,50,0,0,0,0,0\nfixed=Hack,10\n").as_deref(), Some("Inter"));
        assert_eq!(kde_font_family("[General]\nfixed=Hack,10\n"), None);
    }

    #[test]
    fn gtk_first_then_kde_else_none() {
        let dir = crate::ui::test_dir::TestDir::new("fonts", "gtk_first");
        std::fs::create_dir_all(dir.join("gtk-4.0")).unwrap();
        assert_eq!(desktop_ui_family(&dir), None, "nothing names a font: the window keeps the one it had");
        std::fs::write(dir.join("kdeglobals"), "[General]\nfont=Noto Sans,10,-1,5,50,0,0,0,0,0\n").unwrap();
        assert_eq!(desktop_ui_family(&dir).as_deref(), Some("Noto Sans"));
        std::fs::write(dir.join("gtk-4.0/settings.ini"), "[Settings]\ngtk-font-name=Inter,  10\n").unwrap();
        assert_eq!(desktop_ui_family(&dir).as_deref(), Some("Inter"));
        // the desktop's font is taken only when `--ui-font desktop` asks for it (the owner's decision of 19.11)
        assert_eq!(UiFont::Default.family(Some(&dir)).as_deref(), Some(DEFAULT_UI));
        assert_eq!(UiFont::Desktop.family(Some(&dir)).as_deref(), Some("Inter"));
        assert_eq!(UiFont::Desktop.family(None), None);
        assert_eq!(UiFont::Named("Noto Sans".into()).family(Some(&dir)).as_deref(), Some("Noto Sans"));
    }

    fn fonts_present() -> bool {
        ["/usr/share/fonts/TTF/DejaVuSans.ttf", "/usr/share/fonts/TTF/DejaVuSansMono.ttf"].iter().all(|f| Path::new(f).is_file())
    }

    /// Separate regular and bold files (DejaVu Sans Mono, as Consolas): both are loaded and the engine draws each with its
    /// own face. A collection of many weights (Inter.ttc) is used when the engine draws the faces fontconfig gives for
    /// regular and bold (an engine that took the first heavy face of the file, Black, would be refused: the interface would
    /// stay in `FALLBACK_UI` rather than drawing bold text in Black).
    #[test]
    fn a_family_is_used_only_when_the_engine_draws_the_faces_fontconfig_chose() {
        if !fonts_present() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let mut fonts = Fonts::new(None).unwrap();
        assert_eq!(fonts.find("DejaVu Sans Mono").as_deref(), Some("DejaVu Sans Mono"));
        assert!(fonts.files.iter().any(|f| f.ends_with("DejaVuSansMono-Bold.ttf")), "the bold file is loaded: {:?}", fonts.files);
        let inter = Path::new("/usr/share/fonts/inter/Inter.ttc");
        if !inter.is_file() { return; }
        let config = fc::FcConfig::current();
        let alone = TextEngine::new(&[inter]).unwrap();
        let (drawn, drawn_bold) = (engine_choice(&alone, "Inter", false, false), engine_choice(&alone, "Inter", true, false));
        let regular = fc::match_pattern(&config, "Inter").map(|m| (m.file, m.index));
        let bold = fc::match_pattern(&config, "Inter:bold").map(|m| (m.file, m.index));
        eprintln!("Inter: the engine's faces {drawn:?} {drawn_bold:?}, fontconfig's {regular:?} {bold:?}");
        let used = Fonts::new(Some("Inter")).unwrap();
        assert_eq!(used.ui(), if (&drawn, &drawn_bold) == (&regular, &bold) { "Inter" } else { FALLBACK_UI });
        // the engine of this window picks a collection's face by weight: Bold (700) for bold, Regular (400) upright for regular
        let weight = |face: &Option<(PathBuf, i32)>| { let (path, index) = face.clone().unwrap(); let mut db = cosmic_text::fontdb::Database::new(); db.load_font_file(&path).unwrap(); db.faces().find(|f| f.index as i32 == index).map(|f| (f.weight.0, f.style == cosmic_text::fontdb::Style::Normal)) };
        assert_eq!((weight(&drawn), weight(&drawn_bold)), (Some((400, true)), Some((700, true))));
        assert_eq!(used.ui(), "Inter", "fontconfig gives Inter's Regular and Bold faces, and the engine draws them");
    }

    /// A second family is added to the window's engine, not drawn by an engine made anew of all the files: the runs shaped
    /// and the pieces drawn in the interface font stay, and the interface's files are not read again (an engine made anew
    /// made every face of the interface again at its next use, 1.5–2 ms each on the loop, 3.12).
    #[test]
    fn a_new_family_keeps_what_the_engine_made() {
        if !fonts_present() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let mut fonts = Fonts::new(Some("DejaVu Sans")).unwrap();
        let ui = style_of(UI, false);
        fonts.shape("Mg", &ui);
        assert!(fonts.drawn("Mg", &ui).is_some());
        let families = fonts.engine.families().len();
        let mono = TextStyle { family: "DejaVu Sans Mono".into(), ..style_of(UI, false) };
        fonts.shape("Mg", &mono);
        assert_eq!(fonts.find("DejaVu Sans Mono").as_deref(), Some("DejaVu Sans Mono"));
        assert!(fonts.engine.families().len() > families, "the family's faces are added to the engine");
        assert!(fonts.shaped("Mg", &ui), "the interface's run stays");
        fonts.take_made();
        assert!(fonts.drawn("Mg", &ui).is_some());
        assert_eq!(fonts.take_made().drawn, 0, "the interface's piece stays");
        let mut resolved = mono.clone();
        fonts.resolve(&mut resolved);
        assert!(fonts.engine.face_for(&resolved).is_some_and(|(path, _)| path.ends_with("DejaVuSansMono.ttf")), "drawn with the family's own face");
    }

    /// Without a desktop font the window draws in DejaVu Sans with the faces it had: its regular file for regular text and
    /// its bold file for bold (the engine's choice by weight gives the same files as its earlier "first face of that
    /// boldness").
    #[test]
    fn no_desktop_font_is_the_font_the_window_had() {
        if !fonts_present() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let fonts = Fonts::new(None).unwrap();
        assert_eq!(fonts.ui(), "DejaVu Sans");
        let file = |bold: bool| engine_choice(&fonts.engine, "DejaVu Sans", bold, false).map(|(path, index)| (path.file_name().unwrap().to_string_lossy().into_owned(), index));
        assert_eq!(file(false), Some(("DejaVuSans.ttf".into(), 0)));
        assert_eq!(file(true), Some(("DejaVuSans-Bold.ttf".into(), 0)));
    }

    fn style_of(family: &str, bold: bool) -> TextStyle {
        TextStyle { family: family.into(), size_px: 13.0, colour: [216, 216, 216, 255], tabular_figures: false, bold, italic: false, dpr: 1.0, opacity: 1.0 }
    }

    /// `*italic*` was drawn upright: the style had no italic at all. An italic style is now drawn with the family's italic
    /// file when it has one, in bold too, and a run of it is shaped and drawn apart from the upright one; a family without an
    /// italic file is slanted by the engine.
    #[test]
    fn an_italic_style_is_drawn_with_the_italic_face_of_the_family() {
        if !fonts_present() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let mut fonts = Fonts::new(Some("DejaVu Sans")).unwrap();
        let name = |face: Option<(PathBuf, i32)>| face.unwrap().0.file_name().unwrap().to_string_lossy().into_owned();
        for (family, files) in [("DejaVu Sans", ["DejaVuSans.ttf", "DejaVuSans-Bold.ttf", "DejaVuSans-Oblique.ttf", "DejaVuSans-BoldOblique.ttf"]),
            ("DejaVu Sans Mono", ["DejaVuSansMono.ttf", "DejaVuSansMono-Bold.ttf", "DejaVuSansMono-Oblique.ttf", "DejaVuSansMono-BoldOblique.ttf"])] {
            let engine_name = fonts.find(family).unwrap();
            for (bold, italic, file) in [(false, false, files[0]), (true, false, files[1]), (false, true, files[2]), (true, true, files[3])] {
                assert_eq!(name(engine_choice(&fonts.engine, &engine_name, bold, italic)), file, "{family} bold {bold} italic {italic}");
            }
        }
        let upright = style_of(UI, false);
        let slanted = TextStyle { italic: true, ..upright.clone() };
        fonts.shape("conversation", &upright);
        fonts.shape("conversation", &slanted);
        assert_eq!(fonts.runs.len(), 2, "an italic run is shaped apart from the upright one");
        let ink = |fonts: &mut Fonts, style: &TextStyle| { let p = fonts.drawn("conversation", style).unwrap(); (p.width, p.pixels.clone()) };
        assert_ne!(ink(&mut fonts, &upright), ink(&mut fonts, &slanted), "the italic face draws other pixels");
        assert_eq!(fonts.pictures.len(), 2, "and is kept apart");
    }

    /// A family with no italic file is slanted by the engine: the same face and the same advances as the upright style, other
    /// pixels, and the glyphs lean to the right (the top of the ink is further right than its bottom).
    #[test]
    fn a_face_without_an_italic_is_slanted() {
        let path = Path::new("/usr/share/fonts/TTF/DejaVuSans.ttf");
        if !path.is_file() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let mut fonts = Fonts::new(Some("DejaVu Sans")).unwrap();
        // an engine of the upright file alone, as a family without an italic would be
        fonts.engine = TextEngine::new(&[path]).unwrap();
        fonts.files = vec![path.to_path_buf()];
        fonts.forget_pieces();
        fonts.runs.clear();
        fonts.found.clear();
        let upright = TextStyle { size_px: 40.0, ..style_of(UI, false) };
        let slanted = TextStyle { italic: true, ..upright.clone() };
        let (a, b) = (fonts.shape("l", &upright), fonts.shape("l", &slanted));
        assert_eq!(fonts.engine.face_for(&TextStyle { family: "DejaVu Sans".into(), ..upright.clone() }), fonts.engine.face_for(&TextStyle { family: "DejaVu Sans".into(), ..slanted.clone() }), "no italic file: the same face");
        assert_eq!(a.width, b.width, "a slant leaves the advance");
        let centre = |fonts: &mut Fonts, run: &Run, style: &TextStyle, rows: std::ops::Range<usize>| {
            let mut pixmap = Pixmap::new(run.width.ceil() as u32 + 20, run.height.ceil() as u32 + 4).unwrap();
            fonts.draw(&mut pixmap, run, style);
            let w = pixmap.width() as usize;
            let (mut sum, mut n) = (0.0, 0.0);
            for y in rows { for x in 0..w { let a = f64::from(pixmap.data()[(y * w + x) * 4 + 3]); sum += a * x as f64; n += a; } }
            sum / n
        };
        let h = a.height.ceil() as usize + 4;
        let (top_up, bottom_up) = (centre(&mut fonts, &a, &upright, h / 4..h / 2), centre(&mut fonts, &a, &upright, h / 2..3 * h / 4));
        let (top_sl, bottom_sl) = (centre(&mut fonts, &b, &slanted, h / 4..h / 2), centre(&mut fonts, &b, &slanted, h / 2..3 * h / 4));
        assert!((top_up - bottom_up).abs() < 0.5, "an upright l is upright: {top_up} {bottom_up}");
        assert!(top_sl - bottom_sl > 2.0, "a slanted l leans right: {top_sl} {bottom_sl}");
    }

    /// A family fontconfig does not know is drawn in what fontconfig matches for it, never in nothing.
    #[test]
    fn an_unknown_family_still_draws() {
        if !fonts_present() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let mut fonts = Fonts::new(Some("DejaVu Sans")).unwrap();
        assert!(fonts.shape("abc", &style_of("No Such Family 123", false)).width > 0.0);
    }

    /// A sign the interface font lacks is drawn from the font fontconfig falls back to: the signs of the tab bar and the
    /// section headers have ink in any interface font (the owner's Inter has none of them).
    #[test]
    fn signs_missing_in_the_interface_font_come_from_a_fallback() {
        if !fonts_present() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let ui = if fc::match_pattern(&fc::FcConfig::current(), "Inter").is_some_and(|m| m.file.to_string_lossy().contains("nter")) { "Inter" } else { "DejaVu Sans" };
        let mut fonts = Fonts::new(Some(ui)).unwrap();
        for sign in ["❐", "☰", "⌂", "✎", "▾", "▸"] {
            let style = style_of(UI, false);
            let run = fonts.shape(sign, &style);
            let mut pixmap = Pixmap::new(run.width.ceil() as u32 + 4, run.height.ceil() as u32 + 4).unwrap();
            fonts.draw(&mut pixmap, &run, &style);
            assert!(run.width > 0.0 && pixmap.data().chunks(4).any(|p| p[3] > 0), "{sign} in {ui}");
        }
    }

    /// Ten different control characters of a tool's output (a form feed, an end of transmission, an escape, DEL, a C1
    /// next line…) are shaped as signs the face itself has: the engine is given no character its face lacks (each such one
    /// was a fontconfig fallback sort on the loop, 4–5 ms the first time, w10-json), loads no font for them, and each
    /// stands as a sign one cell wide in the monospace (DEL was drawn as nothing, from a font it had to look up). In a face
    /// without Control Pictures (DejaVu Sans) a control is its "�". A line feed the face has no glyph of is dropped (it drew
    /// nothing), a tab is the shaper's tab stop, as before.
    #[test]
    fn control_characters_are_shaped_as_signs_of_the_face_with_no_font_looked_up() {
        if !fonts_present() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let mut fonts = Fonts::new(Some("DejaVu Sans")).unwrap();
        // A named face, not "monospace": that one is the owner's fontconfig choice, which depends on the home folder.
        let mono = TextStyle { family: "DejaVu Sans Mono".into(), size_px: 14.0, ..style_of(UI, false) };
        let cell = fonts.shape("M", &mono).width;
        let families = fonts.engine.families().len();
        let controls = "\u{0}\u{4}\u{7}\u{8}\u{b}\u{c}\u{e}\u{1b}\u{7f}\u{85}";
        let run = fonts.shape(controls, &mono);
        assert_eq!(fonts.engine.families().len(), families, "no font loaded for a control");
        assert!((run.width - 10.0 * cell).abs() < 0.5, "ten signs of a cell each: {} for a cell of {cell}", run.width);
        let mut resolved = mono.clone();
        fonts.resolve(&mut resolved);
        let face = fonts.engine.face_for(&resolved).unwrap();
        let data = std::fs::read(&face.0).unwrap();
        use cosmic_text::skrifa::MetadataProvider;
        let map = cosmic_text::skrifa::FontRef::from_index(&data, face.1 as u32).unwrap().charmap();
        let given = fonts.signs_of(&resolved).unwrap().shown(controls).unwrap();
        assert!(given.chars().all(|c| map.map(c).is_some()), "every character given to the engine is the face's own: {given:?}");
        if map.map('\u{240c}').is_some() { assert!(given.starts_with('\u{2400}') && given.contains('\u{240c}') && given.contains('\u{2421}'), "{given:?}"); }
        let mut ui = style_of(UI, false);
        fonts.resolve(&mut ui);
        let ui_face = fonts.engine.face_for(&ui).unwrap();
        if ui_face.0.to_string_lossy().contains("DejaVuSans.ttf") {
            assert_eq!(fonts.signs_of(&ui).unwrap().shown("a\u{c}b").as_deref(), Some("a\u{fffd}b"), "DejaVu Sans has no Control Pictures");
        }
        assert_eq!(fonts.shape("a\n", &mono).width, fonts.shape("a", &mono).width, "a line feed draws nothing");
        assert_eq!(fonts.signs_of(&resolved).unwrap().shown("a\tb"), None, "a tab is left to the shaper");
        assert_eq!(fonts.signs_of(&resolved).unwrap().shown("plain text"), None);
    }

    /// What the first use of a face costs the thread that measures (`cargo test --release -p rustam first_use_of_faces --
    /// --ignored --nocapture`): the family, a style of it, a size of it, and the signs of its control characters.
    #[test]
    #[ignore]
    fn first_use_of_faces_time() {
        let ms = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1000.0;
        let mut fonts = Fonts::new(Some("Inter")).unwrap();
        let mono = |size_px: f32, bold: bool| TextStyle { family: "monospace".into(), size_px, bold, ..style_of(UI, false) };
        let t = std::time::Instant::now(); fonts.shape("Mg", &mono(13.2, false)); eprintln!("family monospace, 13.2: {:.2} ms", ms(t));
        let t = std::time::Instant::now(); fonts.shape("Mg", &mono(13.2, true)); eprintln!("13.2 bold: {:.2} ms", ms(t));
        let t = std::time::Instant::now(); fonts.shape("Mg", &mono(14.666667, false)); eprintln!("14.67: {:.2} ms", ms(t));
        let t = std::time::Instant::now(); fonts.shape("Mg", &mono(14.666667, false)); eprintln!("14.67 again: {:.3} ms", ms(t));
        let mut style = mono(13.2, false);
        fonts.resolve(&mut style);
        let face = fonts.engine.face_for(&style).unwrap();
        let t = std::time::Instant::now(); let data = std::fs::read(&face.0).unwrap(); eprintln!("read {} ({} B): {:.2} ms", face.0.display(), data.len(), ms(t));
        let t = std::time::Instant::now(); let _ = Signs::of_face(&face.0, face.1); eprintln!("Signs::of_face: {:.2} ms", ms(t));
        let t = std::time::Instant::now(); fonts.shape("real\t0m1s", &mono(13.2, false)); eprintln!("first text with a control, 13.2: {:.2} ms", ms(t));
        let t = std::time::Instant::now(); fonts.shape("a\u{c}b", &mono(12.0, false)); eprintln!("a control at a new size 12: {:.2} ms", ms(t));
    }

    /// The look of the signs (`RUSTAM_SHOT=<png>`): a line of tool output with ten controls in the reader's monospace.
    #[test]
    #[ignore]
    fn controls_shot() {
        let Some(path) = std::env::var_os("RUSTAM_SHOT") else { return };
        let mut fonts = Fonts::new(Some("DejaVu Sans")).unwrap();
        let lines = ["monospace: \u{1b}[2mCompacted\u{1b}[0m page\u{c}end\u{4} nul\u{0} bel\u{7} bs\u{8} vt\u{b} so\u{e} del\u{7f} nel\u{85}",
            "DejaVu Sans: page\u{c}end\u{4} esc\u{1b} del\u{7f} nel\u{85}"];
        let mut canvas = Pixmap::new(900, 70).unwrap();
        canvas.fill(tiny_skia::Color::from_rgba8(30, 30, 30, 255));
        for (i, line) in lines.iter().enumerate() {
            let style = TextStyle { family: if i == 0 { "monospace".into() } else { UI.into() }, size_px: 14.666667, colour: [216, 216, 216, 255], ..style_of(UI, false) };
            let run = fonts.shape(line, &style);
            let mut piece = Pixmap::new(run.width.ceil() as u32 + 4, run.height.ceil() as u32 + 4).unwrap();
            fonts.draw(&mut piece, &run, &style);
            canvas.draw_pixmap(10, 10 + 28 * i as i32, piece.as_ref(), &tiny_skia::PixmapPaint::default(), tiny_skia::Transform::identity(), None);
        }
        canvas.save_png(path).unwrap();
    }
}
