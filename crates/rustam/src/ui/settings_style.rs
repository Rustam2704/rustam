//! The group "Style" of the settings page: which style the window is drawn in, and the editor of the base colours of the
//! owner's own style.
//!
//! Who owns what:
//! - which style is in force, its folder, its list and its problems: `style_owner.rs`. The page only shows them (`StyleView`,
//!   made from the owner again at every rebuild, `Ui::sync_style_page`) and asks it: a choice is the page's pending one (`Ui::style_pick`)
//!   and `Ui::set_style` is called by "Apply" (`Ui::apply_settings`); "New style…" is `rustam_style::create` and then the same choice;
//! - the colours: the style's file. A colour the owner sets in the palette is pending on the page (`Pending::colours`) and shown
//!   on its swatch; "Apply" writes it into `style.toml` (`rustam_style::write_value`, one key) and NOWHERE else: the window takes the new colour by the same path as a
//!   file edited by hand (the watch's event, `Ui::style_heard`). The palette's own state (`Palette`) is only the place the
//!   pointer is at in the square and the strip, so a grey does not forget its hue;
//! - the pictures of the square and the strip: drawn from a number in the image's source (`palette_source`, `picture`), so
//!   the leaf is a change of the tree whenever the hue, the saturation or the value moves, and nothing is kept.
use rustam_edit::Editor;
use rustam_style::{Base, Color, Role};
use rustam_tree::{Anchor, AxisRule, Align, Behave, Cursor, Edges, Fills, Flex, ImageSource, ImageSpec, Justify, Key, Kind, Leaf, Node, Overlay, Side, SizeRule, Stroke};
use tiny_skia::{Paint, PathBuilder, Pixmap, PremultipliedColorU8, Transform};
use super::Ui;
use super::dialog::{Dialog, DialogAct, Reaction};
use super::settings_dialog::Page;
use super::style_owner::DEFAULT;
use super::widgets::{fill, fixed, text};
use crate::app::Cx;
use crate::i18n::{tr, tr_key, trf};
use crate::wl::input::{InputEvent, Modifiers};

/// The focus of "New style…": the places of this group count from here, clear of the page's other places.
pub const FOCUS_NEW: usize = 100;
pub const FOCUS_FOLDER: usize = 101;
/// "More colours: edit style.toml".
pub const FOCUS_FILE: usize = 102;
/// The first swatch (one per `Base::ALL`).
pub const FOCUS_SWATCH: usize = 110;
/// The first choice ("Default"); the styles of the folder follow it.
pub const FOCUS_CHOICE: usize = 130;

/// Whether `focus` is a place of this group.
pub fn is_focus(focus: usize) -> bool { focus >= FOCUS_NEW }

/// What a button of the group does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StyleAct {
    /// A choice: 0 is "Default", `k` the `k - 1`-th style of the folder.
    Pick(usize),
    New,
    Folder,
    File,
    /// The palette of the `Base::ALL`-th colour opens.
    Swatch(usize),
    /// "Reset" of the open palette: the colour's line leaves the file.
    Reset,
    /// Enter in the palette's field: the colour it names is taken.
    Apply,
}

/// What the page shows of the styles, as of the last rebuild.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StyleView {
    /// The id in force ("" is the built-in look).
    pub chosen: String,
    /// The styles of the folder: id and name.
    pub list: Vec<(String, String)>,
    /// The problems of the last load, in words.
    pub problems: Vec<String>,
    /// The base colours of the style in force, in the order of `Base::ALL`.
    pub colours: Vec<Color>,
    /// Per base colour: it is worked out from the style's roots, the file does not give it.
    pub auto: Vec<bool>,
}
impl StyleView {
    /// The style in force is one of the folder: its file is the one the editor writes.
    pub fn editable(&self) -> bool { !self.chosen.is_empty() && self.list.iter().any(|(id, _)| *id == self.chosen) }
    /// The places Tab walks, in the order they are drawn; `colours`: the editor of the colours is shown (`Page::colours_editable`).
    pub fn order(&self, colours: bool) -> Vec<usize> {
        let mut order: Vec<usize> = (0..=self.list.len()).map(|k| FOCUS_CHOICE + k).collect();
        order.push(FOCUS_NEW);
        if self.editable() { order.push(FOCUS_FOLDER); }
        if colours {
            order.extend((0..Base::COUNT).map(|i| FOCUS_SWATCH + i));
            order.push(FOCUS_FILE);
        }
        order
    }
}

/// What the keyboard's Enter or a click does at `focus`.
pub fn act_of(focus: usize) -> StyleAct {
    match focus {
        FOCUS_NEW => StyleAct::New,
        FOCUS_FOLDER => StyleAct::Folder,
        FOCUS_FILE => StyleAct::File,
        f if (FOCUS_SWATCH..FOCUS_SWATCH + Base::COUNT).contains(&f) => StyleAct::Swatch(f - FOCUS_SWATCH),
        f => StyleAct::Pick(f.saturating_sub(FOCUS_CHOICE)),
    }
}

pub fn style_key() -> Key { Key::from_text("style") }
fn choice_key(k: usize) -> Key { style_key().child_text("choice").child_number(k as u64) }
fn new_key() -> Key { style_key().child_text("new") }
fn folder_key() -> Key { style_key().child_text("folder") }
fn file_key() -> Key { style_key().child_text("file") }
pub fn swatch_key(i: usize) -> Key { style_key().child_text("swatch").child_number(i as u64) }
pub fn palette_key() -> Key { style_key().child_text("palette") }
pub fn square_key() -> Key { palette_key().child_text("square") }
pub fn bar_key() -> Key { palette_key().child_text("bar") }
pub fn hex_key() -> Key { palette_key().child_text("hex") }
fn reset_key() -> Key { palette_key().child_text("reset") }

/// The node of the page that has the keyboard at `focus` (for the page's scroll to bring it into view).
pub fn focus_key(focus: usize) -> Key {
    match act_of(focus) {
        StyleAct::Pick(k) => choice_key(k),
        StyleAct::New => new_key(),
        StyleAct::Folder => folder_key(),
        StyleAct::File => file_key(),
        StyleAct::Swatch(i) => swatch_key(i),
        StyleAct::Reset | StyleAct::Apply => palette_key(),
    }
}

/// The meaning of a base colour in the window's language. A match, so a colour added to the table does not compile
/// until its words are here (and in the catalogs); the test below keeps them equal to the table's.
fn meaning(base: Base) -> &'static str {
    match base {
        Base::Background => tr_key("The ground of the window and of the session column"),
        Base::Surface => tr_key("The ground of the panels"),
        Base::Raised => tr_key("The ground of menus, dialogs and popups"),
        Base::Text => tr_key("The text"),
        Base::Muted => tr_key("The dimmed text"),
        Base::Accent => tr_key("The accent: the chosen, the suggested, the links"),
        Base::Edge => tr_key("The thin edges of fields, popups and buttons"),
        Base::Danger => tr_key("The red of an error and of a dangerous item"),
        Base::Alert => tr_key("The strong red of a strip that asks for attention"),
        Base::Warn => tr_key("The orange of a warning"),
        Base::Ok => tr_key("The green of a thing done"),
        Base::Busy => tr_key("The yellow of a thing at work"),
        Base::Selection => tr_key("The colour under selected text"),
        Base::OnAccent => tr_key("The text over an accent fill"),
        Base::OnStrong => tr_key("The text and the marks over a strong coloured fill"),
        Base::Shadow => tr_key("The shade laid over the window under a dialog or a picture"),
        Base::TerminalBackground => tr_key("The ground of the terminal"),
        Base::TerminalText => tr_key("The plain text of the terminal"),
    }
}

/// The key a script names a base colour by: its key in `[base]`, or `section.key` in another section.
pub fn script_key(base: Base) -> String {
    if base.section() == "base" { base.key().to_owned() } else { format!("{}.{}", base.section(), base.key()) }
}
pub fn base_of_script_key(name: &str) -> Option<Base> { Base::ALL.into_iter().find(|base| script_key(*base) == name) }

// ---- colour arithmetic ----

/// A colour as the palette sees it: the hue in degrees, the saturation and the value from 0 to 1.
#[derive(Clone, Copy, Debug)]
pub struct Hsv { pub h: f32, pub s: f32, pub v: f32 }
impl PartialEq for Hsv { fn eq(&self, other: &Self) -> bool { self.h.to_bits() == other.h.to_bits() && self.s.to_bits() == other.s.to_bits() && self.v.to_bits() == other.v.to_bits() } }
impl Eq for Hsv {}
impl Hsv {
    pub fn from_rgb(rgb: [u8; 3]) -> Self {
        let [r, g, b] = rgb.map(|c| f32::from(c) / 255.0);
        let (max, min) = (r.max(g).max(b), r.min(g).min(b));
        let d = max - min;
        let h = if d == 0.0 { 0.0 }
            else if max == r { 60.0 * ((g - b) / d).rem_euclid(6.0) }
            else if max == g { 60.0 * ((b - r) / d + 2.0) }
            else { 60.0 * ((r - g) / d + 4.0) };
        Self { h, s: if max == 0.0 { 0.0 } else { d / max }, v: max }
    }
    pub fn to_rgb(self) -> [u8; 3] {
        let h = self.h.rem_euclid(360.0) / 60.0;
        let c = self.v * self.s;
        let x = c * (1.0 - ((h % 2.0) - 1.0).abs());
        let m = self.v - c;
        let (r, g, b) = match h as u32 { 0 => (c, x, 0.0), 1 => (x, c, 0.0), 2 => (0.0, c, x), 3 => (0.0, x, c), 4 => (x, 0.0, c), _ => (c, 0.0, x) };
        [r, g, b].map(|p| ((p + m) * 255.0).round().clamp(0.0, 255.0) as u8)
    }
    /// `rgb` as the palette's place, the hue and the saturation of the place `self` keeps where `rgb` has none (a grey has
    /// no hue, a black no saturation), so a colour typed in does not throw the pointer's place away.
    pub fn typed(self, rgb: [u8; 3]) -> Self {
        let mut new = Self::from_rgb(rgb);
        if new.s == 0.0 || new.v == 0.0 { new.h = self.h; }
        if new.v == 0.0 { new.s = self.s; }
        new
    }
}
fn hex_of(rgb: [u8; 3]) -> String { format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2]) }

// ---- the pictures ----

/// The asset id of the palette's pictures: the low half of a raster id; the high half says which picture and where its mark is.
pub const PALETTE_ASSET: u64 = 0x5041_4c54;
/// Which of the two pictures of the palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part { Square, Bar }

/// The source of a picture: the square at `hsv` (its mark is where the saturation and the value are), or the strip (its mark is at
/// the hue). The number is the picture: a new number is a new picture, so the diff of the tree marks the leaf.
pub fn palette_source(part: Part, hsv: Hsv) -> ImageSource {
    let hue = ((hsv.h.rem_euclid(360.0) * 10.0).round() as u64).min(3599);
    let level = |x: f32| (x.clamp(0.0, 1.0) * 255.0).round() as u64;
    let kind = u64::from(part == Part::Bar);
    ImageSource::Raster(PALETTE_ASSET | (kind | hue << 1 | level(hsv.s) << 13 | level(hsv.v) << 21) << 32)
}
pub fn is_palette(source: &ImageSource) -> bool { matches!(source, ImageSource::Raster(id) if id & 0xffff_ffff == PALETTE_ASSET) }
fn decode(source: &ImageSource) -> Option<(Part, Hsv)> {
    let ImageSource::Raster(id) = source else { return None };
    if id & 0xffff_ffff != PALETTE_ASSET { return None; }
    let n = id >> 32;
    Some((if n & 1 == 1 { Part::Bar } else { Part::Square }, Hsv { h: ((n >> 1) & 0xfff) as f32 / 10.0, s: ((n >> 13) & 0xff) as f32 / 255.0, v: ((n >> 21) & 0xff) as f32 / 255.0 }))
}
/// The picture of `source` at `w` by `h` device pixels: the square of saturation (across) and value (down) at the hue, or the
/// strip of hues, with the mark over it. The only place the palette's colours are written as numbers: they are worked out.
pub fn picture(source: &ImageSource, w: u32, h: u32) -> Option<Pixmap> {
    let (part, hsv) = decode(source)?;
    let mut pixmap = Pixmap::new(w.max(1), h.max(1))?;
    let (wf, hf) = ((w.max(2) - 1) as f32, (h.max(2) - 1) as f32);
    for (i, pixel) in pixmap.pixels_mut().iter_mut().enumerate() {
        let (x, y) = ((i as u32 % w.max(1)) as f32, (i as u32 / w.max(1)) as f32);
        let at = match part {
            Part::Square => Hsv { h: hsv.h, s: x / wf, v: 1.0 - y / hf },
            Part::Bar => Hsv { h: x / wf * 360.0, s: 1.0, v: 1.0 },
        };
        let [r, g, b] = at.to_rgb();
        *pixel = PremultipliedColorU8::from_rgba(r, g, b, 255).unwrap_or(PremultipliedColorU8::TRANSPARENT);
    }
    let stroke = |pixmap: &mut Pixmap, path: tiny_skia::Path, rgb: [u8; 3], width: f32| {
        let mut paint = Paint::default();
        paint.set_color_rgba8(rgb[0], rgb[1], rgb[2], 255);
        paint.anti_alias = true;
        pixmap.stroke_path(&path, &paint, &tiny_skia::Stroke { width, ..tiny_skia::Stroke::default() }, Transform::identity(), None);
    };
    let (light, dark) = (Role::Text.rgb(), Role::Ground.rgb());
    match part {
        Part::Square => {
            let (cx, cy) = (hsv.s * wf, (1.0 - hsv.v) * hf);
            for (radius, rgb, width) in [(5.5, dark, 3.0), (5.5, light, 1.5)] {
                if let Some(path) = PathBuilder::from_circle(cx, cy, radius) { stroke(&mut pixmap, path, rgb, width); }
            }
        }
        Part::Bar => {
            let x = (hsv.h.rem_euclid(360.0) / 360.0 * wf).clamp(1.0, wf - 1.0);
            for (rgb, width) in [(dark, 4.0), (light, 2.0)] {
                let mut line = PathBuilder::new();
                line.move_to(x, 0.0);
                line.line_to(x, h as f32);
                if let Some(path) = line.finish() { stroke(&mut pixmap, path, rgb, width); }
            }
        }
    }
    Some(pixmap)
}

// ---- the palette's state ----

/// The open palette of one base colour.
#[derive(Clone, Debug)]
pub struct Palette {
    pub base: Base,
    pub hsv: Hsv,
    /// The field with `#RRGGBB`; the pointer writes it, Enter reads it.
    pub hex: Editor,
    /// Tab put the keyboard on "Reset".
    pub on_reset: bool,
    /// The strip or the square the pointer holds.
    pub held: Option<Part>,
}
impl PartialEq for Palette {
    fn eq(&self, other: &Self) -> bool { self.base == other.base && self.hsv == other.hsv && self.hex.text() == other.hex.text() && self.on_reset == other.on_reset && self.held == other.held }
}
impl Eq for Palette {}
impl Palette {
    pub fn new(base: Base, colour: Color) -> Self {
        let mut hex = Editor::new();
        hex.set_text(&hex_of(colour.rgb()));
        hex.select_all();
        Self { base, hsv: Hsv::from_rgb(colour.rgb()), hex, on_reset: false, held: None }
    }
    pub fn rgb(&self) -> [u8; 3] { self.hsv.to_rgb() }
    /// The pointer is at `(across, down)`, each from 0 to 1, of the part it holds: the new colour.
    fn set_from_pointer(&mut self, part: Part, across: f32, down: f32) {
        match part {
            Part::Square => { self.hsv.s = across.clamp(0.0, 1.0); self.hsv.v = 1.0 - down.clamp(0.0, 1.0); }
            Part::Bar => self.hsv.h = (across.clamp(0.0, 1.0) * 360.0).min(359.9),
        }
        self.show_hex();
    }
    fn show_hex(&mut self) {
        let hex = hex_of(self.rgb());
        if self.hex.text() != hex { self.hex.set_text(&hex); self.hex.select_all(); }
    }
    /// The colour the field names, when it names one.
    pub fn typed(&self) -> Option<[u8; 3]> { Color::parse(&self.hex.text()).map(Color::rgb) }
}

impl Page {
    /// The colour of the `i`-th base colour as the page shows it, and whether it is worked out (`auto`): the pending one when one
    /// was set in the palette (a reset one is the default, worked out), else the one of the style in force.
    pub fn colour_shown(&self, i: usize, base: Base) -> (Color, bool) {
        match self.pending.colours.iter().find(|(b, _)| *b == base) {
            Some((_, Some([r, g, b]))) => (Color { r: *r, g: *g, b: *b, a: 255 }, false),
            Some((_, None)) => (base.default(), true),
            None => (self.style.colours.get(i).copied().unwrap_or_else(|| base.default()), self.style.auto.get(i).copied().unwrap_or(false)),
        }
    }
    /// The palette set `base` to `value` (`None`: reset): it is pending, the file is not written (`Ui::apply_settings` does).
    fn pend_colour(&mut self, base: Base, value: Option<[u8; 3]>) {
        self.pending.colours.retain(|(b, _)| *b != base);
        self.pending.colours.push((base, value));
    }
    /// A key while the palette is open: it is the palette's alone. Esc closes it (a second Esc closes the page), Tab moves
    /// between the field and "Reset", Enter takes what the field says (or presses "Reset"), the rest is the field's.
    pub fn palette_key(&mut self, keysym: u32, unshifted: u32, mods: Modifiers, text: Option<&str>, cx: &mut Cx) -> Reaction {
        let Some(palette) = self.palette.as_mut() else { return Reaction::Stay(false) };
        match keysym {
            0xff1b => { self.palette = None; Reaction::Stay(true) }
            0xff09 | 0xfe20 => { palette.on_reset = !palette.on_reset; Reaction::Stay(true) }
            0xff0d | 0xff8d => Reaction::Run(DialogAct::Style(if palette.on_reset { StyleAct::Reset } else { StyleAct::Apply }), None),
            0x20 if palette.on_reset => Reaction::Run(DialogAct::Style(StyleAct::Reset), None),
            _ if palette.on_reset => Reaction::Stay(false),
            _ => Reaction::Stay(super::overview::edit_key(&mut palette.hex, keysym, unshifted, mods, text, false, cx)),
        }
    }
}

// ---- the page's group ----

fn flowed(key: Key, children: Vec<Node>) -> Node {
    let mut row = super::dialog::flow(key, children);
    row.size.w = fill();
    row.size.h = AxisRule { rule: SizeRule::Content, min: Some(32.0), max: None };
    row
}

/// The group "Style" of the page: the choices, "New style…" and "Open folder", the problems of the last load, and the editor
/// of the base colours (or the line that says the built-in style cannot be changed).
pub fn content(page: &Page) -> Vec<Node> {
    let view = &page.style;
    let focus = |at: usize| page.asking.is_none() && page.palette.is_none() && page.focus == at;
    let key = style_key();
    let mut out = vec![text(key.child_text("group"), tr("Style"), Role::TextMuted.color(), 12.0, false)];
    // the chosen one is the pending choice, else the style in force
    let shown = page.style_shown();
    let mut choices = vec![super::dialog::choice_with(choice_key(0), &tr("Default"), shown.is_empty(), focus(FOCUS_CHOICE))];
    for (k, (id, name)) in view.list.iter().enumerate() {
        choices.push(super::dialog::choice_with(choice_key(k + 1), name, id == shown, focus(FOCUS_CHOICE + k + 1)));
    }
    out.push(flowed(key.child_text("choices"), choices));
    let mut actions = vec![super::dialog::button_with(new_key(), &tr("New style…"), false, focus(FOCUS_NEW))];
    if view.editable() { actions.push(super::dialog::button_with(folder_key(), &tr("Open folder"), false, focus(FOCUS_FOLDER))); }
    out.push(flowed(key.child_text("actions"), actions));
    for (i, problem) in view.problems.iter().enumerate() {
        out.push(super::dialog::wrapped_sized(key.child_text("problem").child_number(i as u64), problem, Role::Warn.color(), 12.0));
    }
    if shown.is_empty() {
        out.push(super::dialog::wrapped_sized(key.child_text("builtin"), &tr("The built-in style cannot be changed. Make your own with New style…"), Role::TextMuted.color(), 12.0));
        return out;
    }
    if !page.colours_editable() {
        // a style that is only chosen: its colours are read from its file once it is in force
        if page.style_pending() { out.push(super::dialog::wrapped_sized(key.child_text("colours-later"), &tr("The colours of this style can be edited after Apply."), Role::TextMuted.color(), 12.0)); }
        return out;
    }
    out.push(text(key.child_text("colours"), tr("Base colours"), Role::TextMuted.color(), 12.0, false));
    for (i, base) in Base::ALL.into_iter().enumerate() {
        let (colour, auto) = page.colour_shown(i, base);
        out.push(swatch_row(i, base, colour, auto, focus(FOCUS_SWATCH + i), page.palette.as_ref().is_some_and(|p| p.base == base)));
    }
    out.push(super::dialog::wrapped_sized(key.child_text("more-note"), &tr("The other colours, the pictures, the font and the roundness are set in the file."), Role::TextMuted.color(), 12.0));
    out.push(flowed(key.child_text("more"), vec![super::dialog::button_with(file_key(), &tr("More colours: edit style.toml"), false, focus(FOCUS_FILE))]));
    out
}

/// A row of the editor: the coloured square, what the colour is for, its value. The whole row is the click.
fn swatch_row(i: usize, base: Base, colour: Color, auto: bool, focused: bool, open: bool) -> Node {
    let mut row = Node::new(swatch_key(i), Kind::Row);
    row.size.w = fill();
    row.size.h = AxisRule { rule: SizeRule::Content, min: Some(30.0), max: None };
    row.flex = Flex { gap: 10.0, align: Align::Center, justify: Justify::Start, wrap: None };
    row.style.radius = 6.0;
    row.style.padding = Edges { left: 4.0, top: 3.0, right: 8.0, bottom: 3.0 };
    row.style.fill = open.then(|| Fills { normal: Role::Selected.color(), hover: None, pressed: None, disabled: None, selected: None })
        .or_else(|| Some(Fills { normal: Color { r: 0, g: 0, b: 0, a: 0 }, hover: Some(Role::RowHover.color()), pressed: Some(Role::RowPressed.color()), disabled: None, selected: None }));
    row.style.stroke = focused.then_some(Stroke { color: Role::Accent.color(), width: 2.0 });
    row.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, ..Behave::default() };
    let mut chip = Node::new(swatch_key(i).child_text("chip"), Kind::Stack);
    chip.size.w = fixed(24.0); chip.size.h = fixed(24.0);
    chip.style.radius = 5.0;
    chip.style.fill = Some(Fills { normal: colour.with_alpha(255), hover: None, pressed: None, disabled: None, selected: None });
    chip.style.stroke = Some(Stroke { color: Role::Edge.color(), width: 1.0 });
    row.children.push(chip);
    row.children.push(super::dialog::wrapped_sized(swatch_key(i).child_text("name"), &tr(meaning(base)), Role::Text.color(), 13.0));
    row.children.push(text(swatch_key(i).child_text("value"), hex_of(colour.rgb()), Role::TextMuted.color(), 12.0, false));
    // a colour the file does not give follows the style's roots: the word after the hex says so
    if auto { row.children.push(text(swatch_key(i).child_text("auto"), tr("auto"), Role::TextMuted.color(), 12.0, false)); }
    row
}

/// The palette as a branch of its own over the page, at the swatch it was opened from: the square of saturation and value, the strip
/// of hues, the field with `#RRGGBB` and "Reset". `None` when no palette is open.
pub fn palette_branch(dialog: &Dialog) -> Option<Node> {
    let Dialog::Settings(page) = dialog else { return None };
    let palette = page.palette.as_ref()?;
    let at = Base::ALL.iter().position(|b| *b == palette.base)?;
    let mut col = Node::new(palette_key(), Kind::Col);
    col.size.w = fixed(240.0);
    col.flex = Flex { gap: 10.0, align: Align::Stretch, justify: Justify::Start, wrap: None };
    col.style.padding = Edges { left: 12.0, top: 12.0, right: 12.0, bottom: 12.0 };
    col.style.radius = 8.0;
    col.style.fill = Some(Fills { normal: Role::Popup.color(), hover: None, pressed: None, disabled: None, selected: None });
    col.style.stroke = Some(Stroke { color: Role::Edge.color(), width: 1.0 });
    col.children.push(super::dialog::wrapped_sized(palette_key().child_text("title"), &tr(meaning(palette.base)), Role::TextMuted.color(), 12.0));
    let picture_node =|key: Key, part: Part, h: f32| {
        let mut n = Node::new(key, Kind::Leaf(Leaf::Image(ImageSpec { source: palette_source(part, palette.hsv), tint: None, round: false })));
        n.size.w = fill(); n.size.h = fixed(h);
        n.behave = Behave { cursor: Cursor::Arrow, ..Behave::default() };
        n
    };
    col.children.push(picture_node(square_key(), Part::Square, 150.0));
    col.children.push(picture_node(bar_key(), Part::Bar, 18.0));
    let mut row = Node::new(palette_key().child_text("row"), Kind::Row);
    row.size.w = fill(); row.size.h = fixed(32.0);
    row.flex = Flex { gap: 8.0, align: Align::Center, justify: Justify::Start, wrap: None };
    let mut field = super::dialog::field(hex_key(), !palette.on_reset, &palette.hex, "#RRGGBB");
    if palette.typed().is_none() { field.style.stroke = Some(Stroke { color: Role::Danger.color(), width: 2.0 }); }
    row.children.push(field);
    row.children.push(super::dialog::button_with(reset_key(), &tr("Reset"), false, palette.on_reset));
    col.children.push(row);
    col.overlay = Some(Overlay { anchor: Anchor::NodeRect(swatch_key(at)), min_width_of_anchor: false, prefer: Side::Below, modal: true });
    Some(col)
}

// ---- the window's side ----

impl Ui {
    /// What the page shows of the styles, made from the owner and the style in force.
    fn style_view(&self) -> StyleView {
        let style = rustam_style::current();
        StyleView {
            chosen: self.style_owner.wanted().to_owned(),
            list: self.style_owner.listed().iter().map(|l| (l.id.clone(), l.name.clone())).collect(),
            problems: self.style_owner.problems().iter().map(super::style_owner::problem_words).collect(),
            colours: Base::ALL.iter().map(|b| style.base(*b)).collect(),
            auto: Base::ALL.iter().map(|b| !style.base_given(*b)).collect(),
        }
    }
    /// The open page takes the styles and the language as they are now (called by every rebuild, so the page is never a copy
    /// that lags).
    pub(super) fn sync_style_page(&mut self) {
        let view = if matches!(self.dialog, Some(Dialog::Settings(_))) { self.style_view() } else { return };
        let language = self.settings.language;
        let Some(Dialog::Settings(page)) = self.dialog.as_mut() else { return };
        if page.style != view { page.style = view; }
        // the language in force too (a load of `config.toml` can change it under the page); what was chosen stays pending
        if page.language != language { page.language = language; }
        // the colours of a style that is not in force have no palette
        if page.palette.as_ref().is_some_and(|_| !page.colours_editable()) { page.palette = None; }
    }
    /// A click on a key of the group (or of the open palette). `None`: not one of its keys.
    pub(super) fn style_click(&mut self, key: Key) -> Option<(usize, StyleAct, bool)> {
        let Some(Dialog::Settings(page)) = self.dialog.as_ref() else { return None };
        if page.palette.is_some() {
            if key == reset_key() { return Some((0, StyleAct::Reset, false)); }
            if key == hex_key() { return Some((0, StyleAct::Apply, true)); }
        }
        let view = &page.style;
        let found = (0..=view.list.len()).map(|k| (FOCUS_CHOICE + k, choice_key(k)))
            .chain([(FOCUS_NEW, new_key()), (FOCUS_FOLDER, folder_key()), (FOCUS_FILE, file_key())])
            .chain((0..Base::COUNT).map(|i| (FOCUS_SWATCH + i, swatch_key(i))))
            .find(|(_, k)| *k == key)?;
        Some((found.0, act_of(found.0), false))
    }
    /// What a click or an Enter on the group did.
    pub(super) fn style_clicked(&mut self, key: Key, cx: &mut Cx) -> Option<bool> {
        let (focus, act, field_only) = self.style_click(key)?;
        if field_only {
            // the field is clicked: the keyboard is in it
            if let Some(Dialog::Settings(page)) = self.dialog.as_mut() && let Some(palette) = page.palette.as_mut() { palette.on_reset = false; }
            return Some(true);
        }
        if let Some(Dialog::Settings(page)) = self.dialog.as_mut() && act != StyleAct::Reset { page.focus = focus; }
        self.style_act(act, cx);
        Some(true)
    }
    pub(super) fn style_act(&mut self, act: StyleAct, cx: &mut Cx) {
        match act {
            StyleAct::Pick(0) => self.style_pick(DEFAULT.to_owned(), cx),
            StyleAct::Pick(k) => if let Some(id) = self.style_owner.listed().get(k - 1).map(|l| l.id.clone()) { self.style_pick(id, cx); },
            StyleAct::New => self.style_ask_name(cx),
            StyleAct::Folder => { let dir = self.style_folder(); self.style_owner.open_path(&dir); }
            StyleAct::File => { let file = self.style_folder().join("style.toml"); self.style_owner.open_path(&file); }
            StyleAct::Swatch(i) => self.palette_open(i, cx),
            StyleAct::Reset => self.palette_reset(cx),
            StyleAct::Apply => self.palette_apply(cx),
        }
    }
    /// The folder of the style in force.
    fn style_folder(&self) -> std::path::PathBuf { self.places.paths.config.join("styles").join(self.style_owner.wanted()) }
    /// A click on a style of the page: it is chosen and waits for "Apply"; the window stays in the style in force.
    pub(super) fn style_pick(&mut self, id: String, cx: &mut Cx) {
        let Some(Dialog::Settings(page)) = self.dialog.as_mut() else { return };
        page.palette = None;
        // the colours pending were set for the style chosen before: they go (they are not the new style's)
        page.pending.colours.clear();
        page.pending.style = Some(super::style_owner::normal(&id));
        self.rebuild(cx);
    }
    /// The script's `style ID`: on the open page it is a click on that style (pending); with no page open it puts the style in
    /// force at once.
    pub(super) fn script_style(&mut self, id: &str, cx: &mut Cx) {
        if matches!(self.dialog, Some(Dialog::Settings(_))) { self.style_pick(id.to_owned(), cx); } else { self.set_style(id, cx); }
    }
    /// "New style…": the name is asked as "Rename…" asks one. The page is parked while the question stands in its place and comes
    /// back after it, whatever the answer, with what was pending still pending: with the new style as the chosen one
    /// (`style_create`), or as it was (Cancel, Esc, an empty name: `dialog_reacted`).
    fn style_ask_name(&mut self, cx: &mut Cx) {
        if let Some(Dialog::Settings(page)) = &self.dialog { self.settings_parked = Some(page.clone()); }
        self.close_dialog(cx);
        self.open_dialog(Dialog::prompt(tr("New style"), tr("Name"), "", tr("Create"), DialogAct::NewStyle), cx);
    }
    /// The answer of "New style…": the style's folder is made at once (it is files, not a change of the look) and the page opens
    /// again with the new style as its pending choice.
    pub(super) fn style_create(&mut self, name: &str, cx: &mut Cx) {
        let made = match rustam_style::create(&self.places.paths.config.join("styles"), name) {
            Ok(made) => { self.style_listed(); Some(made.id) }
            Err(why) => { self.toast_error(trf("Could not create the style: {0}", &[&why]), cx); None }
        };
        self.reopen_settings(cx);
        if let Some(id) = made && let Some(Dialog::Settings(page)) = self.dialog.as_mut() {
            page.pending.style = Some(id);
            page.pending.colours.clear();
            self.rebuild(cx);
        }
    }
    fn palette_open(&mut self, i: usize, cx: &mut Cx) {
        let Some(base) = Base::ALL.get(i).copied() else { return };
        let Some(Dialog::Settings(page)) = self.dialog.as_mut() else { return };
        if !page.colours_editable() { return; }
        let colour = page.colour_shown(i, base).0;
        page.palette = Some(Palette::new(base, colour));
        self.rebuild(cx);
    }
    pub(super) fn palette_close(&mut self) -> bool {
        let Some(Dialog::Settings(page)) = self.dialog.as_mut() else { return false };
        page.palette.take().is_some()
    }
    /// "Apply" writes a pending colour of the palette into the style's file, and nowhere else: the window takes it when the
    /// watch hears the file (`style_heard`), as for a file edited by hand.
    pub(super) fn palette_write(&mut self, base: Base, value: Option<[u8; 3]>, cx: &mut Cx) {
        let file = self.style_folder().join("style.toml");
        let hex = value.map(hex_of);
        if let Err(why) = rustam_style::write_value(&file, base.section(), base.key(), hex.as_deref()) {
            self.toast_error(trf("Could not write the style: {0}", &[&why]), cx);
        }
    }
    /// The pointer or a script sets the colour of the open palette: it is pending (`Page::pend_colour`).
    fn palette_set(&mut self, rgb: [u8; 3], cx: &mut Cx) {
        let Some(Dialog::Settings(page)) = self.dialog.as_mut() else { return };
        let Some(palette) = page.palette.as_mut() else { return };
        palette.hsv = palette.hsv.typed(rgb);
        palette.show_hex();
        let base = palette.base;
        page.pend_colour(base, Some(rgb));
        self.rebuild(cx);
    }
    /// Enter in the field: the colour it names, when it names one.
    fn palette_apply(&mut self, cx: &mut Cx) {
        let Some(Dialog::Settings(page)) = self.dialog.as_ref() else { return };
        let Some(rgb) = page.palette.as_ref().and_then(Palette::typed) else { return };
        self.palette_set(rgb, cx);
    }
    /// "Reset": pending, the colour's line leaves the file on "Apply"; the palette shows the colour it has without it.
    fn palette_reset(&mut self, cx: &mut Cx) {
        let Some(Dialog::Settings(page)) = self.dialog.as_mut() else { return };
        let Some(palette) = page.palette.as_mut() else { return };
        let base = palette.base;
        palette.hsv = palette.hsv.typed(base.default().rgb());
        palette.show_hex();
        page.pend_colour(base, None);
        self.rebuild(cx);
    }
    /// The left button and the pointer on the square and the strip of the open palette: a press takes the part under it and
    /// sets the colour, a move with it held sets the colour again, the release lets go. Each sets the pending colour (`Page::pend_colour`).
    pub(super) fn palette_pointer(&mut self, ev: &InputEvent, cx: &mut Cx) -> bool {
        let Some(Dialog::Settings(page)) = self.dialog.as_ref() else { return false };
        let Some(palette) = page.palette.as_ref() else { return false };
        let held = palette.held;
        let (x, y) = match ev {
            InputEvent::PointerButton { x, y, button: 0x110, pressed: true } => (*x, *y),
            InputEvent::PointerMove { x, y } if held.is_some() => (*x, *y),
            InputEvent::PointerButton { button: 0x110, pressed: false, .. } if held.is_some() => {
                if let Some(Dialog::Settings(page)) = self.dialog.as_mut() && let Some(palette) = page.palette.as_mut() { palette.held = None; }
                return true;
            }
            _ => return false,
        };
        let p = self.point(x, y);
        let pressed = matches!(ev, InputEvent::PointerButton { .. });
        let part = if pressed {
            [Part::Square, Part::Bar].into_iter().find(|part| self.palette_rect(*part).is_some_and(|r| p.x >= r.x && p.x < r.x + r.w && p.y >= r.y && p.y < r.y + r.h))
        } else { held };
        let Some(part) = part else { return false };
        let Some(r) = self.palette_rect(part) else { return false };
        let across = (p.x - r.x) as f32 / (r.w - 1).max(1) as f32;
        let down = (p.y - r.y) as f32 / (r.h - 1).max(1) as f32;
        let Some(Dialog::Settings(page)) = self.dialog.as_mut() else { return false };
        let Some(palette) = page.palette.as_mut() else { return false };
        palette.held = Some(part);
        palette.set_from_pointer(part, across, down);
        let (base, rgb) = (palette.base, palette.rgb());
        page.pend_colour(base, Some(rgb));
        self.rebuild(cx);
        true
    }
    fn palette_rect(&self, part: Part) -> Option<rustam_tree::RectPx> {
        self.laid.get(if part == Part::Square { square_key() } else { bar_key() }).map(|item| item.rect)
    }
    // ---- the script's steps ----
    /// `style-new NAME`: the style is made as the answer of "New style…" makes it.
    pub(super) fn script_style_new(&mut self, name: &str, cx: &mut Cx) {
        if !matches!(self.dialog, Some(Dialog::Settings(_))) { self.open_settings(cx); }
        self.style_ask_name(cx);
        if let Some(Dialog::Prompt { editor, .. }) = self.dialog.as_mut() { editor.set_text(name); }
        self.dialog_reacted(Reaction::Run(DialogAct::NewStyle, Some(name.to_owned())), cx);
    }
    /// `style-palette KEY`: the palette of that base colour opens (the page first, when it is not open).
    pub(super) fn script_style_palette(&mut self, key: &str, cx: &mut Cx) {
        let Some(base) = base_of_script_key(key) else { eprintln!("script: no such base colour: {key}"); return };
        if !matches!(self.dialog, Some(Dialog::Settings(_))) { self.open_settings(cx); }
        let at = Base::ALL.iter().position(|b| *b == base).unwrap_or(0);
        self.palette_open(at, cx);
    }
    /// `style-color KEY #RRGGBB`: the palette of the colour (opened when it is not) takes it, by the path the pointer takes.
    pub(super) fn script_style_color(&mut self, key: &str, value: &str, cx: &mut Cx) {
        let Some(rgb) = Color::parse(value).map(Color::rgb) else { eprintln!("script: not a colour: {value}"); return };
        let open = matches!(&self.dialog, Some(Dialog::Settings(p)) if p.palette.as_ref().is_some_and(|p| base_of_script_key(key) == Some(p.base)));
        if !open { self.script_style_palette(key, cx); }
        self.palette_set(rgb, cx);
    }
    /// `style-reset KEY`: "Reset" of that colour's palette.
    pub(super) fn script_style_reset(&mut self, key: &str, cx: &mut Cx) {
        let open = matches!(&self.dialog, Some(Dialog::Settings(p)) if p.palette.as_ref().is_some_and(|p| base_of_script_key(key) == Some(p.base)));
        if !open { self.script_style_palette(key, cx); }
        self.palette_reset(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Content, Size};
    use crate::ui::model::Model;
    use crate::ui::test_dir::TestDir;
    use crate::ui::UiStats;
    use crate::wl::Win;
    use rustam_data::load::Places;

    const ROSE: &str = "name = \"Rose\"\n[base]\naccent = \"#D6336C\"\n";

    fn rig(name: &str) -> (Ui, Cx, TestDir) {
        let dir = TestDir::new("settings-style", name);
        let mut ui = Ui::new(Model::sample(), std::sync::Arc::new(UiStats::default()), std::sync::Arc::default(), Vec::new());
        ui.set_places(std::sync::Arc::new(Places::under(dir.path())));
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        (ui, cx, dir)
    }
    fn write_style(ui: &Ui, id: &str, toml: &str) -> std::path::PathBuf {
        let dir = ui.places.paths.config.join("styles").join(id);
        std::fs::create_dir_all(dir.join("pictures")).unwrap();
        std::fs::write(dir.join("style.toml"), toml).unwrap();
        dir
    }
    /// A window that has listed its styles and shows the settings page.
    fn page_rig(name: &str, styles: &[(&str, &str)]) -> (Ui, Cx, TestDir) {
        let (mut ui, mut cx, dir) = rig(name);
        for (id, toml) in styles { write_style(&ui, id, toml); }
        ui.start_style(&mut cx);
        ui.open_settings(&mut cx);
        (ui, cx, dir)
    }
    fn page(ui: &Ui) -> &Page { match &ui.dialog { Some(Dialog::Settings(page)) => page, _ => panic!("the settings page is not open") } }
    fn find(nodes: &[Node], key: Key) -> Option<&Node> {
        nodes.iter().find_map(|n| if n.key == key { Some(n) } else { find(&n.children, key) })
    }
    fn words(node: &Node) -> String {
        let mut out = String::new();
        if let Kind::Leaf(Leaf::Text(spec)) = &node.kind { for span in &spec.spans { out += &span.text; } }
        for child in &node.children { out += &words(child); }
        out
    }
    fn key_event(ui: &mut Ui, cx: &mut Cx, keysym: u32) {
        ui.event(InputEvent::Key { raw: 40, keysym, unshifted: keysym, base: keysym, keypad: false, text: None, mods: Default::default(), pressed: true, repeat: false }, cx);
        ui.event(InputEvent::Key { raw: 40, keysym, unshifted: keysym, base: keysym, keypad: false, text: None, mods: Default::default(), pressed: false, repeat: false }, cx);
    }
    fn accent() -> Color { Role::Accent.color() }

    #[test]
    fn the_row_shows_default_and_the_styles_of_the_folder_and_marks_the_chosen_one() {
        let (mut ui, mut cx, _dir) = page_rig("row", &[("rose", ROSE), ("blue", "name = \"Blue\"\n")]);
        let labels = |ui: &Ui| -> Vec<(String, bool)> {
            let nodes = content(page(ui));
            (0..3).map(|k| { let n = find(&nodes, choice_key(k)).expect("a choice"); (words(n), n.style.fill.as_ref().unwrap().normal == Role::Pressed.color()) }).collect()
        };
        assert_eq!(labels(&ui), [("Default".to_owned(), true), ("Blue".to_owned(), false), ("Rose".to_owned(), false)]);
        ui.set_style("rose", &mut cx);
        assert_eq!(labels(&ui), [("Default".to_owned(), false), ("Blue".to_owned(), false), ("Rose".to_owned(), true)]);
        assert!(find(&content(page(&ui)), choice_key(3)).is_none());
        // the page is whole in the window: its choices are laid out
        assert!(ui.laid.get(choice_key(2)).is_some_and(|item| item.rect.w > 0));
    }

    /// A click or Enter on a style only chooses it (shown chosen, the window stays in the style in force); "Apply" puts it in force.
    #[test]
    fn a_choice_by_a_click_or_enter_waits_for_apply_and_the_page_stays_open() {
        let (mut ui, mut cx, _dir) = page_rig("pick", &[("rose", ROSE)]);
        assert_ne!(accent(), Color::parse("#D6336C").unwrap());
        assert_eq!(ui.style_clicked(choice_key(1), &mut cx), Some(true));
        assert_eq!(ui.style_owner.wanted(), "", "a click only chooses");
        assert_eq!(accent(), Role::Accent.default());
        assert_eq!((page(&ui).pending.style.as_deref(), page(&ui).style_shown(), page(&ui).is_pending()), (Some("rose"), "rose", true));
        let fill = |ui: &Ui, k: usize| find(&content(page(ui)), choice_key(k)).unwrap().style.fill.as_ref().unwrap().normal;
        assert_eq!((fill(&ui, 1), fill(&ui, 0)), (Role::Pressed.color(), Role::Button.color()), "the pending style is the one shown chosen");
        assert!(find(&content(page(&ui)), swatch_key(0)).is_none() && find(&content(page(&ui)), style_key().child_text("colours-later")).is_some(), "the colours of a style not in force are not shown");
        assert_eq!(page(&ui).focus, FOCUS_CHOICE + 1, "the click moved the keyboard's place there");
        ui.apply_settings(&mut cx);
        assert_eq!(ui.style_owner.wanted(), "rose");
        assert_eq!(accent(), Color::parse("#D6336C").unwrap());
        assert!(!page(&ui).is_pending() && find(&content(page(&ui)), swatch_key(0)).is_some(), "after Apply nothing is pending and the colours are shown");
        // the keyboard: Tab to "Default" and Enter
        let mut p = page(&ui).clone();
        while p.focus != FOCUS_CHOICE { p.tab(false, 3); }
        if let Some(Dialog::Settings(open)) = ui.dialog.as_mut() { **open = p; }
        key_event(&mut ui, &mut cx, 0xff0d);
        assert_eq!((ui.style_owner.wanted(), page(&ui).pending.style.as_deref()), ("rose", Some("")));
        ui.apply_settings(&mut cx);
        assert_eq!(ui.style_owner.wanted(), "");
        assert_eq!(accent(), Role::Accent.default());
        assert!(matches!(ui.dialog, Some(Dialog::Settings(_))));
    }

    /// "New style…" makes the folder at once and the new style is the page's pending choice, with what was pending kept; the
    /// style is in force after "Apply".
    #[test]
    fn new_style_asks_a_name_makes_the_folder_chooses_it_and_apply_puts_it_in_force() {
        let (mut ui, mut cx, _dir) = page_rig("new", &[]);
        ui.dialog_button(crate::ui::settings_dialog::FOCUS_LANG + 1, &mut cx);
        assert_eq!(ui.style_clicked(new_key(), &mut cx), Some(true));
        assert!(matches!(&ui.dialog, Some(Dialog::Prompt { title, .. }) if title == "New style"));
        ui.dialog_reacted(Reaction::Run(DialogAct::NewStyle, Some("My Style".into())), &mut cx);
        let folder = ui.places.paths.config.join("styles").join("my-style");
        assert!(folder.join("style.toml").is_file() && folder.join("pictures").is_dir());
        assert_eq!(ui.style_owner.wanted(), "", "the window is not restyled yet");
        assert_eq!((page(&ui).pending.style.as_deref(), page(&ui).pending.language.is_some()), (Some("my-style"), true), "the new style is chosen and the language choice before it is kept");
        assert_eq!(page(&ui).style.list, [("my-style".to_owned(), "My Style".to_owned())]);
        ui.apply_settings(&mut cx);
        assert_eq!(ui.style_owner.wanted(), "my-style");
        assert!(page(&ui).style.editable() && ui.laid.get(swatch_key(0)).is_some(), "the editor is on the page once the style is in force");
        crate::i18n::set(crate::i18n::Lang::En);
    }

    /// Cancel, Esc and an empty name leave the settings page open again, as the answer does, and make no style.
    #[test]
    fn new_style_cancelled_leaves_the_settings_page_open() {
        let (mut ui, mut cx, _dir) = page_rig("new-cancel", &[]);
        for how in 0..3 {
            assert_eq!(ui.style_clicked(new_key(), &mut cx), Some(true));
            assert!(matches!(&ui.dialog, Some(Dialog::Prompt { .. })), "the question stands in the page's place");
            match how {
                0 => { ui.dialog_button(0, &mut cx); }
                1 => key_event(&mut ui, &mut cx, 0xff1b),
                _ => ui.dialog_reacted(Reaction::Run(DialogAct::NewStyle, Some("  ".into())), &mut cx),
            }
            assert!(matches!(ui.dialog, Some(Dialog::Settings(_))), "way {how}: the page is open again");
        }
        assert!(!ui.places.paths.config.join("styles").exists() || std::fs::read_dir(ui.places.paths.config.join("styles")).unwrap().next().is_none(), "no style was made");
    }

    #[test]
    fn the_problems_of_the_last_load_are_lines_in_the_warning_colour() {
        let (mut ui, mut cx, _dir) = page_rig("problems", &[("bad", "[base]\nacent = \"#112233\"\naccent = \"red\"\n")]);
        assert!(find(&content(page(&ui)), style_key().child_text("problem").child_number(0)).is_none(), "the built-in style has none");
        ui.set_style("bad", &mut cx);
        let nodes = content(page(&ui));
        let first = find(&nodes, style_key().child_text("problem").child_number(0)).expect("a problem line");
        let second = find(&nodes, style_key().child_text("problem").child_number(1)).expect("a second one");
        let both = format!("{} / {}", words(first), words(second));
        assert!(both.contains("acent: no such key") && both.contains("accent: \"red\" is not a colour"), "{both}");
        let Kind::Leaf(Leaf::Text(spec)) = &first.kind else { panic!("a text") };
        assert_eq!(spec.spans[0].color, Role::Warn.color());
        assert!(find(&nodes, style_key().child_text("problem").child_number(2)).is_none());
        ui.set_style("default", &mut cx);
        assert!(find(&content(page(&ui)), style_key().child_text("problem").child_number(0)).is_none());
    }

    #[test]
    fn open_folder_opens_the_chosen_styles_folder_and_default_has_no_such_button() {
        let (mut ui, mut cx, _dir) = page_rig("folder", &[("rose", ROSE)]);
        assert!(find(&content(page(&ui)), folder_key()).is_none() && find(&content(page(&ui)), file_key()).is_none());
        ui.set_style("rose", &mut cx);
        assert!(find(&content(page(&ui)), folder_key()).is_some());
        assert_eq!(ui.style_clicked(folder_key(), &mut cx), Some(true));
        assert_eq!(ui.style_clicked(file_key(), &mut cx), Some(true));
        let styles = ui.places.paths.config.join("styles").join("rose");
        assert_eq!(ui.style_owner.opened, [styles.clone(), styles.join("style.toml")]);
    }

    #[test]
    fn a_style_that_comes_or_goes_in_the_folder_changes_the_row_of_the_open_page() {
        let (mut ui, mut cx, _dir) = page_rig("appears", &[("rose", ROSE)]);
        let event_loop = calloop::EventLoop::<Win>::try_new().unwrap();
        ui.style_attach(&event_loop.handle());
        assert_eq!(page(&ui).style.list.len(), 1);
        write_style(&ui, "blue", "name = \"Blue\"\n");
        ui.style_owner.pump();
        ui.style_heard(&mut cx);
        assert_eq!(page(&ui).style.list.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["blue", "rose"]);
        assert!(find(&content(page(&ui)), choice_key(2)).is_some());
        std::fs::remove_dir_all(ui.places.paths.config.join("styles").join("blue")).unwrap();
        ui.style_owner.pump();
        ui.style_heard(&mut cx);
        assert_eq!(page(&ui).style.list.len(), 1);
    }

    #[test]
    fn the_editor_lists_every_base_colour_in_the_tables_order_and_default_has_none() {
        let (mut ui, mut cx, _dir) = page_rig("editor", &[("rose", ROSE)]);
        let nodes = content(page(&ui));
        assert!(find(&nodes, swatch_key(0)).is_none());
        assert!(words(find(&nodes, style_key().child_text("builtin")).unwrap()).starts_with("The built-in style cannot be changed"));
        ui.set_style("rose", &mut cx);
        let nodes = content(page(&ui));
        assert!(find(&nodes, style_key().child_text("builtin")).is_none());
        for (i, base) in Base::ALL.into_iter().enumerate() {
            let row = find(&nodes, swatch_key(i)).unwrap_or_else(|| panic!("a row for {base:?}"));
            let value = rustam_style::current().base(base);
            assert_eq!(find(&row.children, swatch_key(i).child_text("chip")).unwrap().style.fill.as_ref().unwrap().normal, value.with_alpha(255));
            assert_eq!(words(find(&row.children, swatch_key(i).child_text("name")).unwrap()), meaning(base));
            assert_eq!(words(find(&row.children, swatch_key(i).child_text("value")).unwrap()), hex_of(value.rgb()));
        }
        assert!(find(&nodes, swatch_key(Base::COUNT)).is_none());
        assert!(words(find(&nodes, swatch_key(Base::ALL.iter().position(|b| *b == Base::Accent).unwrap())).unwrap()).contains("#D6336C"));
        assert!(words(find(&nodes, file_key()).unwrap()).contains("More colours: edit style.toml"));
    }

    #[test]
    fn the_words_of_the_colours_are_the_tables_words() {
        for base in Base::ALL { assert_eq!(meaning(base), base.meaning()); }
    }

    /// A colour set in the palette is the page's pending colour: its swatch shows it and the file is not written; "Apply" writes
    /// the one key and the window takes it by the watch; choosing another style drops the pending colours.
    #[test]
    fn a_colour_set_in_the_palette_waits_for_apply_and_the_window_takes_it_by_the_watch() {
        let (mut ui, mut cx, _dir) = page_rig("write", &[]);
        let event_loop = calloop::EventLoop::<Win>::try_new().unwrap();
        ui.style_attach(&event_loop.handle());
        ui.style_create("Mine", &mut cx);
        ui.apply_settings(&mut cx);
        ui.style_owner.pump();
        ui.style_heard(&mut cx);
        let file = ui.places.paths.config.join("styles").join("mine").join("style.toml");
        let before = std::fs::read_to_string(&file).unwrap();
        assert!(before.contains("# A Rustam style.") && before.contains("# The accent: the chosen"));
        let at = Base::ALL.iter().position(|b| *b == Base::Accent).unwrap();
        let swatch = |ui: &Ui| {
            let nodes = content(page(ui));
            let row = find(&nodes, swatch_key(at)).expect("a swatch").clone();
            (find(&row.children, swatch_key(at).child_text("chip")).unwrap().style.fill.as_ref().unwrap().normal, words(find(&row.children, swatch_key(at).child_text("value")).unwrap()), find(&row.children, swatch_key(at).child_text("auto")).is_some())
        };
        ui.script_style_color("accent", "#336699", &mut cx);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), before, "the file is not written before Apply");
        assert_eq!(accent(), Role::Accent.default(), "the window is not painted before Apply");
        assert_eq!(swatch(&ui), (Color::parse("#336699").unwrap(), "#336699".to_owned(), false), "the swatch shows the pending colour");
        assert!(page(&ui).is_pending());
        assert!(!words(&palette_branch(ui.dialog.as_ref().unwrap()).unwrap()).contains("Apply"), "no second Apply on the screen");
        ui.apply_settings(&mut cx);
        let after = std::fs::read_to_string(&file).unwrap();
        assert!(after.contains("accent = \"#336699\"") && after.contains("# The accent: the chosen") && after.contains("# A Rustam style."), "{after}");
        assert!(!page(&ui).is_pending() && page(&ui).palette.is_none());
        assert_eq!(accent(), Role::Accent.default(), "nothing paints the colour but the file");
        ui.style_owner.pump();
        ui.style_heard(&mut cx);
        assert_eq!(accent(), Color::parse("#336699").unwrap());
        assert_eq!(page(&ui).style.colours[at], Color::parse("#336699").unwrap());
        // "Reset": pending, the swatch shows the default; the key leaves the file on Apply
        ui.script_style_reset("accent", &mut cx);
        assert!(std::fs::read_to_string(&file).unwrap().contains("accent = \"#336699\""), "not written before Apply");
        assert_eq!(swatch(&ui), (Role::Accent.default(), hex_of(Role::Accent.default().rgb()), true));
        ui.apply_settings(&mut cx);
        assert!(!std::fs::read_to_string(&file).unwrap().contains("accent = \"#336699\""));
        ui.style_owner.pump();
        ui.style_heard(&mut cx);
        assert_eq!(accent(), Role::Accent.default());
        let end = std::fs::read_to_string(&file).unwrap();
        assert!(end.contains("# A Rustam style.") && end.contains("on_accent = \"#000000\" # The text over an accent fill"), "the other lines and their comments stay: {end}");
        // choosing another style drops the colours pending for this one
        ui.script_style_color("terminal.text", "#102030", &mut cx);
        assert_eq!(page(&ui).pending.colours.len(), 1);
        ui.style_pick("default".to_owned(), &mut cx);
        assert!(page(&ui).pending.colours.is_empty() && page(&ui).palette.is_none(), "the colours went with the choice");
    }

    #[test]
    fn a_hex_typed_into_the_palette_is_taken_by_enter_and_a_wrong_one_is_not() {
        let (mut ui, mut cx, _dir) = page_rig("hex", &[("rose", ROSE)]);
        ui.set_style("rose", &mut cx);
        ui.script_style_palette("terminal.text", &mut cx);
        let Some(Dialog::Settings(p)) = ui.dialog.as_mut() else { panic!() };
        p.palette.as_mut().unwrap().hex.set_text("#102030");
        key_event(&mut ui, &mut cx, 0xff0d);
        assert_eq!(page(&ui).pending.colours, [(Base::TerminalText, Some([0x10, 0x20, 0x30]))]);
        let style_file = ui.places.paths.config.join("styles").join("rose").join("style.toml");
        assert!(!std::fs::read_to_string(&style_file).unwrap().contains("#102030"), "not written before Apply");
        ui.apply_settings(&mut cx);
        let file = std::fs::read_to_string(&style_file).unwrap();
        assert!(file.contains("[terminal]") && file.contains("text = \"#102030\""), "{file}");
        ui.script_style_palette("terminal.text", &mut cx);
        let Some(Dialog::Settings(p)) = ui.dialog.as_mut() else { panic!() };
        p.palette.as_mut().unwrap().hex.set_text("#12");
        key_event(&mut ui, &mut cx, 0xff0d);
        assert!(page(&ui).pending.colours.is_empty(), "nothing is taken for a text that is no colour");
    }

    #[test]
    fn the_pointer_on_the_square_and_the_strip_sets_the_pending_colour_and_lets_go() {
        let (mut ui, mut cx, _dir) = page_rig("pointer", &[("rose", ROSE)]);
        ui.set_style("rose", &mut cx);
        ui.script_style_palette("accent", &mut cx);
        let pending = |ui: &Ui| page(ui).pending.colours.clone();
        let square = ui.laid.get(square_key()).expect("the square is laid out").rect;
        let bar = ui.laid.get(bar_key()).expect("the strip is laid out").rect;
        assert!(square.w > 100 && bar.h > 8);
        let at = |x: i32, y: i32| (f64::from(x), f64::from(y));
        // a press in the square and a move with the button held
        let (x, y) = at(square.x + square.w / 4, square.y + square.h / 4);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, &mut cx);
        let hue = { let Some(Dialog::Settings(p)) = &ui.dialog else { panic!() }; p.palette.as_ref().unwrap().hsv.h };
        let (x, y) = at(square.x + square.w - 1, square.y);
        ui.event(InputEvent::PointerMove { x, y }, &mut cx);
        let want = Hsv { h: hue, s: 1.0, v: 1.0 }.to_rgb();
        assert_eq!(pending(&ui), [(Base::Accent, Some(want))], "the corner of the square is the pure hue {}", hex_of(want));
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, &mut cx);
        // after the release a move changes nothing
        let written = pending(&ui);
        let (x, y) = at(square.x, square.y + square.h - 1);
        ui.event(InputEvent::PointerMove { x, y }, &mut cx);
        assert_eq!(pending(&ui), written);
        // the strip: the left end is red at full colour, the middle is the other side of the wheel
        let (x, y) = at(bar.x + bar.w / 2, bar.y + bar.h / 2);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, &mut cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, &mut cx);
        let Some(Dialog::Settings(p)) = &ui.dialog else { panic!() };
        let palette = p.palette.as_ref().unwrap();
        assert!((palette.hsv.h - 180.0).abs() < 2.0, "{}", palette.hsv.h);
        assert_eq!(pending(&ui), [(Base::Accent, Some(palette.rgb()))]);
    }

    #[test]
    fn the_colour_arithmetic_comes_back_at_the_edges_and_on_a_grid() {
        for rgb in [[0, 0, 0], [255, 255, 255], [255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0], [0, 255, 255], [255, 0, 255], [128, 128, 128], [1, 0, 0], [254, 255, 255]] {
            assert_eq!(Hsv::from_rgb(rgb).to_rgb(), rgb, "{rgb:?}");
        }
        assert_eq!(Hsv::from_rgb([255, 0, 0]).h, 0.0);
        assert!((Hsv::from_rgb([0, 255, 0]).h - 120.0).abs() < 1e-3 && (Hsv::from_rgb([0, 0, 255]).h - 240.0).abs() < 1e-3);
        assert_eq!((Hsv::from_rgb([0, 0, 0]).v, Hsv::from_rgb([255, 255, 255]).s), (0.0, 0.0));
        for r in (0..=255).step_by(5) { for g in (0..=255).step_by(5) { for b in (0..=255).step_by(5) {
            assert_eq!(Hsv::from_rgb([r, g, b]).to_rgb(), [r, g, b]);
        } } }
        // a grey or a black typed in keeps the place's hue (and a black its saturation)
        let place = Hsv { h: 200.0, s: 0.7, v: 0.5 };
        assert_eq!(place.typed([128, 128, 128]).h, 200.0);
        assert_eq!((place.typed([0, 0, 0]).h, place.typed([0, 0, 0]).s), (200.0, 0.7));
        assert_eq!(place.typed([255, 0, 0]).h, 0.0);
    }

    #[test]
    fn the_pictures_are_the_square_and_the_strip_with_a_mark_and_a_new_place_is_a_new_source() {
        let hsv = Hsv { h: 120.0, s: 0.5, v: 0.5 };
        let square = picture(&palette_source(Part::Square, hsv), 60, 40).unwrap();
        let px = |p: &Pixmap, x: u32, y: u32| { let c = p.pixel(x, y).unwrap(); [c.red(), c.green(), c.blue()] };
        assert_eq!(px(&square, 59, 0), [0, 255, 0], "full saturation and value: the pure hue");
        assert_eq!(px(&square, 0, 39), [0, 0, 0]);
        assert_eq!(px(&square, 0, 0), [255, 255, 255]);
        let bar = picture(&palette_source(Part::Bar, hsv), 60, 10).unwrap();
        assert_eq!(px(&bar, 0, 5), [255, 0, 0]);
        assert_ne!(palette_source(Part::Square, hsv), palette_source(Part::Square, Hsv { s: 0.6, ..hsv }));
        assert_ne!(palette_source(Part::Square, hsv), palette_source(Part::Bar, hsv));
        assert!(is_palette(&palette_source(Part::Bar, hsv)) && !is_palette(&ImageSource::Raster(7)));
    }

    #[test]
    fn tab_walks_the_new_places_and_esc_closes_the_palette_before_the_page() {
        let (mut ui, mut cx, _dir) = page_rig("keys", &[("rose", ROSE)]);
        ui.set_style("rose", &mut cx);
        let mut p = page(&ui).clone();
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..80 { p.tab(false, 3); seen.insert(p.focus); }
        let want: Vec<usize> = [FOCUS_CHOICE, FOCUS_CHOICE + 1, FOCUS_NEW, FOCUS_FOLDER, FOCUS_FILE].into_iter().chain((0..Base::COUNT).map(|i| FOCUS_SWATCH + i)).collect();
        for f in want { assert!(seen.contains(&f), "Tab reaches {f}"); }
        // Enter on a swatch opens its palette; the keys are the palette's
        ui.script_style_palette("accent", &mut cx);
        assert!(page(&ui).palette.is_some() && ui.laid.get(palette_key()).is_some());
        key_event(&mut ui, &mut cx, 0xff09);
        assert!(page(&ui).palette.as_ref().unwrap().on_reset);
        key_event(&mut ui, &mut cx, 0xff1b);
        assert!(page(&ui).palette.is_none() && matches!(ui.dialog, Some(Dialog::Settings(_))), "the first Esc closes the palette only");
        key_event(&mut ui, &mut cx, 0xff1b);
        assert!(ui.dialog.is_none(), "the second closes the page");
    }

    #[test]
    fn the_steps_of_the_script_parse() {
        use crate::ui::{ScriptAction, parse_script};
        assert!(matches!(parse_script("style-new My Style").unwrap().as_slice(), [ScriptAction::StyleNew(n)] if n == "My Style"));
        assert!(matches!(parse_script("style-palette accent").unwrap().as_slice(), [ScriptAction::StylePalette(k)] if k == "accent"));
        assert!(matches!(parse_script("style-color accent #112233").unwrap().as_slice(), [ScriptAction::StyleColor(k, v)] if k == "accent" && v == "#112233"));
        assert!(matches!(parse_script("style-reset terminal.text").unwrap().as_slice(), [ScriptAction::StyleReset(k)] if k == "terminal.text"));
        assert_eq!(base_of_script_key("terminal.background"), Some(Base::TerminalBackground));
        assert_eq!(base_of_script_key("background"), Some(Base::Background));
        assert_eq!(base_of_script_key("nothing"), None);
    }
}
