//! The icons of the desktop's icon theme on the window's buttons, where the old hub put a symbolic icon by name
//! (`gtk::Button::from_icon_name("list-add-symbolic")` and the like, 16 px): the bar over the terminal, the "+" of the
//! column heads, the fold of the delegates' runs in the search, the head of the archived projects, the account menu.
//!
//! Who owns what:
//! - which icon a node shows: the node itself (`symbol`: the name, the glyph that stands in for it, the colour of the text
//!   of its button in `ImageSpec::tint`). `view::dimmed` dims the tint as it dims the text;
//! - where the file of a name is: `Themes`, the lookup of the freedesktop Icon Theme specification (the theme of the
//!   desktop, what it inherits, the fallbacks, the directory of the best size). The answer is kept in `Cache` per
//!   (name, size, scale): a name is looked up and its file read once;
//! - the picture: `Cache` too, per (name, side in device pixels, colour), made at the first paint that needs it. A new
//!   scale or colour is a new picture from the bytes already read. The cache lives in the window's picture cache
//!   (`icons::Cache::symbols`), which the painter is given.
//! - a name no theme has: the glyph of the node is drawn in its place (one line in the log when the name is looked up).
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use rustam_tree::{Align, Color, ImageSource, ImageSpec, Justify, Key, Kind, Leaf, Node};
use tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};
use super::widgets::fixed;

/// The side of a symbolic icon of a button (GTK's `-gtk-icon-size` of a button, the old hub's `set_pixel_size(16)`).
pub const SIZE: f32 = 16.0;
/// The size the glyph that stands in for a missing icon is drawn at (the text of `widgets::icon_button`).
pub const GLYPH_SIZE: f32 = 13.0;
/// The first character of the text of a theme icon's image source; then the name, `SEP` and the stand-in glyph. Not
/// `icons::SEP`: a badge's source is told apart by that one.
const MARK: char = '\u{1e}';
const SEP: char = '\u{1d}';

/// The image source of the theme icon `name` with `glyph` standing in for it.
pub fn source(name: &str, glyph: &str) -> ImageSource { ImageSource::Theme(format!("{MARK}{name}{SEP}{glyph}")) }
/// The name and the glyph of a source made by `source`; `None` for any other source text.
pub fn decode(text: &str) -> Option<(&str, &str)> { text.strip_prefix(MARK)?.split_once(SEP) }

/// A node of the theme icon `name`, `SIZE` square, drawn in `color` (a symbolic icon) or in its own colours.
pub fn symbol(key: Key, name: &str, glyph: &str, color: Color) -> Node {
    let mut n = Node::new(key, Kind::Leaf(Leaf::Image(ImageSpec { source: source(name, glyph), tint: Some(color), round: false })));
    n.size.w = fixed(SIZE); n.size.h = fixed(SIZE);
    n
}
/// `button` with the theme icon `name` in place of its first text child (the glyph of an icon button): the same key,
/// the text's colour, the text as the glyph that stands in for a missing icon.
pub fn with_symbol(mut button: Node, name: &str) -> Node {
    for child in &mut button.children {
        let Kind::Leaf(Leaf::Text(spec)) = &child.kind else { continue };
        let glyph: String = spec.spans.iter().map(|s| s.text.as_str()).collect();
        let color = spec.spans.first().map_or(rustam_style::Role::Text.color(), |s| s.color);
        *child = symbol(child.key, name, &glyph, color);
        // The icon is in the middle of its button, as GTK's image in an icon button: the middle of the whole button, so
        // no side keeps a label's room (a labelled button's left or right padding left one side wider and the icon off
        // the middle, the owner's "⋮" and "refresh" of 6.12).
        button.flex.align = Align::Center; button.flex.justify = Justify::Center;
        button.style.padding.left = 0.0; button.style.padding.right = 0.0;
        break;
    }
    button
}

/// `Type=` of a directory of a theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Type { Fixed, Scalable, Threshold }
/// A directory of a theme as its `index.theme` describes it (the defaults are the specification's).
#[derive(Clone, Debug)]
struct Dir { name: String, size: u32, scale: u32, kind: Type, min: u32, max: u32, threshold: u32 }
impl Dir {
    /// `DirectoryMatchesSize` of the specification.
    fn matches(&self, size: u32, scale: u32) -> bool {
        if self.scale != scale { return false; }
        match self.kind {
            Type::Fixed => self.size == size,
            Type::Scalable => (self.min..=self.max).contains(&size),
            Type::Threshold => (self.size.saturating_sub(self.threshold)..=self.size + self.threshold).contains(&size),
        }
    }
    /// `DirectorySizeDistance` of the specification (in device pixels).
    fn distance(&self, size: u32, scale: u32) -> u32 {
        let want = size * scale;
        let (low, high) = match self.kind {
            Type::Fixed => (self.size, self.size),
            Type::Scalable => (self.min, self.max),
            Type::Threshold => (self.size.saturating_sub(self.threshold), self.size + self.threshold),
        };
        let (low, high) = (low * self.scale, high * self.scale);
        if self.kind == Type::Fixed { return want.abs_diff(low); }
        low.saturating_sub(want).max(want.saturating_sub(high))
    }
}
/// A theme: the folders of the roots that hold it, and its directories in the order of its `index.theme`.
struct Theme { bases: Vec<PathBuf>, dirs: Vec<Dir> }

/// The parts of an `index.theme`: what the theme inherits and its directories.
fn parse_index(text: &str) -> (Vec<String>, Vec<Dir>) {
    let mut sections: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut current = String::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') { continue; }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) { current = name.to_owned(); continue; }
        if let Some((k, v)) = line.split_once('=') { sections.entry(current.clone()).or_default().insert(k.trim().to_owned(), v.trim().to_owned()); }
    }
    let empty = HashMap::new();
    let head = sections.get("Icon Theme").unwrap_or(&empty);
    let list = |key: &str| -> Vec<String> { head.get(key).map(|v| v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect()).unwrap_or_default() };
    let mut names = list("Directories");
    for scaled in list("ScaledDirectories") { if !names.contains(&scaled) { names.push(scaled); } }
    let dirs = names.into_iter().filter_map(|name| {
        let keys = sections.get(&name)?;
        let num = |k: &str| keys.get(k).and_then(|v| v.parse::<u32>().ok());
        let size = num("Size")?;
        let kind = match keys.get("Type").map(String::as_str) { Some("Fixed") => Type::Fixed, Some("Scalable") => Type::Scalable, _ => Type::Threshold };
        Some(Dir { size, scale: num("Scale").unwrap_or(1).max(1), kind, min: num("MinSize").unwrap_or(size), max: num("MaxSize").unwrap_or(size), threshold: num("Threshold").unwrap_or(2), name })
    }).collect();
    (list("Inherits"), dirs)
}
/// The `index.theme` of `theme` in the first root that has one, read.
fn index(roots: &[PathBuf], theme: &str) -> Option<(Vec<String>, Vec<Dir>)> {
    roots.iter().find_map(|r| std::fs::read_to_string(r.join(theme).join("index.theme")).ok()).map(|t| parse_index(&t))
}
/// The value of `key` in section `[section]` of an ini file's text.
fn ini_value(text: &str, section: &str, key: &str) -> Option<String> {
    let mut inside = false;
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) { inside = name == section; continue; }
        if !inside { continue; }
        if let Some((k, v)) = line.split_once('=') && k.trim() == key { return Some(v.trim().to_owned()).filter(|v| !v.is_empty()); }
    }
    None
}

/// The files the extensions of an icon are looked for in, in this order (the window draws SVG and PNG).
const EXTS: [&str; 2] = ["svg", "png"];
/// The themes searched after the desktop's own chain, in this order.
const FALLBACKS: [&str; 4] = ["breeze", "breeze-dark", "Adwaita", "hicolor"];

/// The icon lookup of the freedesktop Icon Theme specification: the theme of the desktop, then what it inherits
/// (`Inherits=`, depth first, each theme once), then `FALLBACKS`; in a theme, the first directory that matches the
/// size and scale exactly, else the directory of the least `DirectorySizeDistance` (a theme's closest file comes
/// before an exact one of the themes after it, as `LookupIcon` of the specification has it).
pub struct Themes { chain: Vec<Theme> }
impl Themes {
    /// The icon folders of this machine (`$XDG_DATA_HOME/icons`, `~/.icons`, `<$XDG_DATA_DIRS>/icons`) and the theme of
    /// the desktop: `Theme=` of `[Icons]` in `kdeglobals`, else the GTK setting the old hub's GTK read
    /// (`gtk-icon-theme-name` of `gtk-4.0`, then `gtk-3.0` `settings.ini`).
    pub fn from_env() -> Self {
        let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let home = var("HOME");
        let data_home = var("XDG_DATA_HOME").or_else(|| home.as_ref().map(|h| h.join(".local/share")));
        let mut roots: Vec<PathBuf> = data_home.into_iter().map(|d| d.join("icons")).collect();
        roots.extend(home.as_ref().map(|h| h.join(".icons")));
        let dirs = std::env::var("XDG_DATA_DIRS").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        roots.extend(dirs.split(':').filter(|d| !d.is_empty()).map(|d| PathBuf::from(d).join("icons")));
        let config = var("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config")));
        Self::new(&roots, config.and_then(|c| desktop_theme(&c)).as_deref())
    }
    /// The themes found under `roots`, starting from the theme `start`.
    pub fn new(roots: &[PathBuf], start: Option<&str>) -> Self {
        let mut names: Vec<String> = Vec::new();
        let mut stack: VecDeque<String> = start.map(str::to_owned).into_iter().collect();
        while let Some(theme) = stack.pop_front() {
            // hicolor is the last theme of every chain (the specification), not one in the middle of it.
            if theme == "hicolor" || names.contains(&theme) { continue; }
            let inherits = index(roots, &theme).map(|i| i.0).unwrap_or_default();
            names.push(theme);
            for parent in inherits.into_iter().rev() { stack.push_front(parent); }
        }
        for last in FALLBACKS { if !names.iter().any(|n| n == last) { names.push(last.to_owned()); } }
        let chain = names.iter().filter_map(|theme| {
            let (_, dirs) = index(roots, theme)?;
            let bases: Vec<PathBuf> = roots.iter().map(|r| r.join(theme)).filter(|d| d.is_dir()).collect();
            Some(Theme { bases, dirs })
        }).collect();
        Self { chain }
    }
    /// The file of icon `name` for `size` logical pixels at integer `scale`, or `None` when no theme has it.
    pub fn find(&self, name: &str, size: u32, scale: u32) -> Option<PathBuf> {
        if name.is_empty() || name.contains('/') { return None; }
        let file_in = |theme: &Theme, dir: &Dir| theme.bases.iter().flat_map(|b| EXTS.iter().map(move |e| b.join(&dir.name).join(format!("{name}.{e}")))).find(|p| p.is_file());
        for theme in &self.chain {
            if let Some(found) = theme.dirs.iter().filter(|d| d.matches(size, scale)).find_map(|d| file_in(theme, d)) { return Some(found); }
            let mut best: Option<(u32, PathBuf)> = None;
            for dir in &theme.dirs {
                let distance = dir.distance(size, scale);
                if best.as_ref().is_some_and(|(b, _)| *b <= distance) { continue; }
                if let Some(path) = file_in(theme, dir) { best = Some((distance, path)); }
            }
            if let Some((_, path)) = best { return Some(path); }
        }
        None
    }
}
/// The icon theme of the desktop under the config folder `config`.
fn desktop_theme(config: &Path) -> Option<String> {
    let read = |p: PathBuf| std::fs::read_to_string(p).ok();
    read(config.join("kdeglobals")).and_then(|t| ini_value(&t, "Icons", "Theme"))
        .or_else(|| ["gtk-4.0", "gtk-3.0"].iter().find_map(|v| read(config.join(v).join("settings.ini")).and_then(|t| ini_value(&t, "Settings", "gtk-icon-theme-name"))))
}

/// The bytes of an icon file drawn whole and centred into a clear square of `side` pixels (SVG by resvg, PNG scaled).
pub(super) fn draw(bytes: &[u8], side: u32) -> Option<Pixmap> {
    let mut out = Pixmap::new(side, side)?;
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        let png = Pixmap::decode_png(bytes).ok()?;
        let scale = side as f32 / png.width().max(png.height()) as f32;
        let (dx, dy) = ((side as f32 - png.width() as f32 * scale) / 2.0, (side as f32 - png.height() as f32 * scale) / 2.0);
        let paint = PixmapPaint { quality: FilterQuality::Bicubic, ..PixmapPaint::default() };
        out.draw_pixmap(0, 0, png.as_ref(), &paint, Transform::from_row(scale, 0.0, 0.0, scale, dx, dy), None);
        return Some(out);
    }
    let tree = resvg::usvg::Tree::from_data(bytes, &resvg::usvg::Options::default()).ok()?;
    let (w, h) = (tree.size().width(), tree.size().height());
    if w <= 0.0 || h <= 0.0 { return None; }
    let scale = side as f32 / w.max(h);
    let (dx, dy) = ((side as f32 - w * scale) / 2.0, (side as f32 - h * scale) / 2.0);
    resvg::render(&tree, Transform::from_row(scale, 0.0, 0.0, scale, dx, dy), &mut out.as_mut());
    Some(out)
}
/// A symbolic icon in one colour, as GTK draws one: every painted pixel takes the colour of the text, its coverage
/// stays (Breeze and Papirus paint `currentColor` of `ColorScheme-Text`, Adwaita one fill `#2e3436`; both come out the
/// same, and the parts drawn half-transparent stay half-transparent).
pub(super) fn recolour(pixmap: &mut Pixmap, color: [u8; 3]) {
    for px in pixmap.data_mut().as_chunks_mut::<4>().0 {
        let a = u32::from(px[3]);
        for (k, c) in color.iter().enumerate() { px[k] = (u32::from(*c) * a / 255) as u8; }
    }
}

/// The icons the old hub drew from its own files, not from the theme (`project_page.rs:129-133, 307`): Dolphin's folder
/// (Breeze `places/22/folder.svg`, tinted with the text), the chain link of "Copy reference" (tinted), the nail of
/// "Pin" (its own colours). Drawn from the window's bytes, never looked up; a `-symbolic` name takes the text colour.
pub const FOLDER: &str = "rustam-folder-symbolic";
pub const LINK: &str = "rustam-link-symbolic";
pub const PIN: &str = "rustam-section-pinned";
/// The microphone of the dictation button of a text field (`ask/voice.rs`), drawn as the chain link is.
pub const MIC: &str = "rustam-mic-symbolic";
const OWN: [(&str, &[u8]); 4] = [
    (FOLDER, include_bytes!("../../assets/icons/folder.svg")),
    (LINK, include_bytes!("../../assets/icons/link.svg")),
    (MIC, include_bytes!("../../assets/icons/mic.svg")),
    (PIN, include_bytes!("../../assets/icons/section-pinned.png")),
];
/// The fold toggle of a column head that points to the start (the column hides): the old hub's drawn chevron
/// (`collapsible.rs:7-23`, `panel_icon(false)`: 20 × 20, a 2 px line with round ends from (13.25, 3.5) to (6.75, 10)
/// to (13.25, 16.5), in the button's text colour).
pub const FOLD_HIDE: &str = "rustam-fold-hide-symbolic";
/// The same chevron pointing to the end (the folded column shows again, `panel_icon(true)`).
pub const FOLD_SHOW: &str = "rustam-fold-show-symbolic";
/// The picture of the session column's "Open" band (the old hub's `data/icons/section-open.png`, `workspace.rs:29`).
pub const SECTION_OPEN: &str = "rustam-section-open";
/// The picture of the session column's band of the saved conversations ("Sessions"; `section-closed.png`).
pub const SECTION_CLOSED: &str = "rustam-section-closed";
/// The pictures the window carries itself, under names no theme uses: the old hub's own icon files and its drawn icons.
/// They are drawn as a theme's file is (`draw`; a `-symbolic` one in the colour of its node).
fn builtin(name: &str) -> Option<&'static [u8]> {
    match name {
        FOLD_HIDE => Some(br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20"><path d="M13.25 3.5 L6.75 10 L13.25 16.5" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/></svg>"##),
        FOLD_SHOW => Some(br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20"><path d="M6.75 3.5 L13.25 10 L6.75 16.5" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/></svg>"##),
        SECTION_OPEN => Some(include_bytes!("../../assets/icons/section-open.png")),
        SECTION_CLOSED => Some(include_bytes!("../../assets/icons/section-closed.png")),
        _ => OWN.iter().find(|(own, _)| *own == name).map(|(_, bytes)| *bytes),
    }
}

/// The picture of a style that may replace the window's own picture `name`.
fn style_picture_of(name: &str) -> Option<rustam_style::Picture> {
    use rustam_style::Picture;
    match name {
        FOLDER => Some(Picture::Folder),
        LINK => Some(Picture::Link),
        PIN => Some(Picture::Pin),
        SECTION_OPEN => Some(Picture::SectionOpen),
        SECTION_CLOSED => Some(Picture::SectionClosed),
        _ => None,
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct Lookup { name: String, size: u32, scale: u32 }
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct Made { name: String, side: u32, color: [u8; 3] }

/// The files found for the names, their bytes, and the pictures made from them.
#[derive(Default)]
pub struct Cache {
    themes: Option<Themes>,
    found: HashMap<Lookup, Option<PathBuf>>,
    files: HashMap<PathBuf, Option<Vec<u8>>>,
    pictures: super::style_owner::Kept<Made, Option<Pixmap>>,
    reads: usize,
}
impl Cache {
    /// A cache that looks the names up in `themes` (and not in the folders of the environment).
    #[cfg(test)]
    pub fn with_themes(themes: Themes) -> Self { Self { themes: Some(themes), ..Self::default() } }
    /// The picture of icon `name` filling `side` device pixels at window scale `scale120` (120 = 1), a symbolic one in
    /// `color`; `None` when no theme has the name or its file draws nothing (the glyph stands in then).
    pub fn picture(&mut self, name: &str, side: u32, scale120: u32, color: [u8; 3]) -> Option<&Pixmap> {
        let made = Made { name: name.to_owned(), side, color };
        if !self.pictures.fresh().contains_key(&made) {
            let picture = self.make(name, side, scale120.max(1), color);
            self.pictures.fresh().insert(made.clone(), picture);
        }
        self.pictures.fresh()[&made].as_ref()
    }
    fn make(&mut self, name: &str, side: u32, scale120: u32, color: [u8; 3]) -> Option<Pixmap> {
        // The style may replace the window's own pictures: its file when it draws, else the built-in one.
        let own = style_picture_of(name).and_then(super::style_owner::picture);
        if let Some(bytes) = own.as_deref().or_else(|| builtin(name)) {
            let mut pixmap = draw(bytes, side.max(1))?;
            if name.ends_with("-symbolic") { recolour(&mut pixmap, color); }
            return Some(pixmap);
        }
        let scale = scale120.div_ceil(120).max(1);
        let size = ((side * 120 + scale120 / 2) / scale120).max(1);
        let path = self.file_of(name, size, scale)?;
        let bytes = match self.files.get(&path) {
            Some(bytes) => bytes.clone(),
            None => {
                self.reads += 1;
                let bytes = std::fs::read(&path).ok();
                self.files.insert(path.clone(), bytes.clone());
                bytes
            }
        }?;
        let mut pixmap = draw(&bytes, side.max(1))?;
        if name.ends_with("-symbolic") { recolour(&mut pixmap, color); }
        pixmap.pixels().iter().any(|p| p.alpha() > 0).then_some(pixmap)
    }
    /// The file of `name` at `size` and `scale`, looked up once (the themes are read at the first name asked). The one
    /// lookup of the window's theme icons: the buttons' (here) and the projects' named badges (`icons::Cache`).
    pub(super) fn file_of(&mut self, name: &str, size: u32, scale: u32) -> Option<PathBuf> {
        let lookup = Lookup { name: name.to_owned(), size, scale };
        if let Some(found) = self.found.get(&lookup) { return found.clone(); }
        let found = self.themes.get_or_insert_with(Themes::from_env).find(name, size, scale);
        if found.is_none() { eprintln!("rustam: no icon theme has {name} ({size} px, scale {scale}); its stand-in is drawn"); }
        self.found.insert(lookup, found.clone());
        found
    }
    /// How many icon files were read.
    #[cfg(test)]
    pub fn reads(&self) -> usize { self.reads }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::test_dir::TestDir;

    /// Breeze's way: `currentColor` of the class `ColorScheme-Text`, its colour set by the file's style sheet.
    const BREEZE: &str = r##"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><defs><style type="text/css" id="current-color-scheme">.ColorScheme-Text { color: #fcfcfc; }</style></defs><path class="ColorScheme-Text" style="fill:currentColor" d="M2 2h12v12H2z"/></svg>"##;
    /// Adwaita's way: one fill colour, a part of it half transparent.
    const ADWAITA: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><path fill="#2e3436" d="M0 0h8v16H0z"/><path fill="#2e3436" fill-opacity="0.5" d="M8 0h8v16H8z"/></svg>"##;

    /// A tree of icon roots of a test (a folder of its own, removed with the returned guard): theme `T` in root `a` inherits `U` of root `b`; `U` has
    /// `pick-symbolic` at 16 and 32, `far-symbolic` at 32 only; `hicolor` has `pick-symbolic` and `only-here`.
    fn roots(test: &str) -> (Vec<PathBuf>, PathBuf, TestDir) {
        let base = TestDir::new("theme-icons", test);
        let (a, b) = (base.join("a"), base.join("b"));
        let put = |path: PathBuf, text: &str| { std::fs::create_dir_all(path.parent().unwrap()).unwrap(); std::fs::write(path, text).unwrap(); };
        put(a.join("T/index.theme"), "[Icon Theme]\nName=T\nInherits=U,hicolor\nDirectories=16/actions\n\n[16/actions]\nSize=16\nType=Fixed\n");
        put(b.join("U/index.theme"), "[Icon Theme]\nInherits=hicolor\nDirectories=32/actions,16/actions,16@2x/actions\n\n[32/actions]\nSize=32\nType=Fixed\n\n[16/actions]\nSize=16\nType=Fixed\n\n[16@2x/actions]\nSize=16\nScale=2\nType=Fixed\n");
        put(b.join("U/32/actions/pick-symbolic.svg"), BREEZE);
        put(b.join("U/16/actions/pick-symbolic.svg"), BREEZE);
        put(b.join("U/16@2x/actions/pick-symbolic.svg"), BREEZE);
        put(b.join("U/32/actions/far-symbolic.svg"), ADWAITA);
        put(b.join("hicolor/index.theme"), "[Icon Theme]\nDirectories=scalable/apps\n\n[scalable/apps]\nSize=48\nMinSize=8\nMaxSize=512\nType=Scalable\n");
        put(b.join("hicolor/scalable/apps/pick-symbolic.svg"), ADWAITA);
        put(b.join("hicolor/scalable/apps/only-here.svg"), ADWAITA);
        (vec![a, b.clone()], b, base)
    }

    #[test]
    fn a_name_is_found_along_the_theme_what_it_inherits_and_hicolor_by_size_and_scale() {
        let (roots, b, _dir) = roots("find");
        let t = Themes::new(&roots, Some("T"));
        assert_eq!(t.find("pick-symbolic", 16, 1), Some(b.join("U/16/actions/pick-symbolic.svg")), "the inherited theme before hicolor, the exact size");
        assert_eq!(t.find("pick-symbolic", 16, 2), Some(b.join("U/16@2x/actions/pick-symbolic.svg")), "the directory of the scale");
        assert_eq!(t.find("pick-symbolic", 30, 1), Some(b.join("U/32/actions/pick-symbolic.svg")), "no exact size: the closest of the theme");
        assert_eq!(t.find("far-symbolic", 16, 1), Some(b.join("U/32/actions/far-symbolic.svg")), "a theme's closest before hicolor's exact");
        assert_eq!(t.find("only-here", 16, 1), Some(b.join("hicolor/scalable/apps/only-here.svg")));
        assert_eq!(t.find("no-such-name", 16, 1), None);
        assert_eq!(t.find("../U/16/actions/pick-symbolic", 16, 1), None, "a name is not a path");
        assert_eq!(Themes::new(&roots, None).find("pick-symbolic", 16, 1), Some(b.join("hicolor/scalable/apps/pick-symbolic.svg")), "no theme set: the fallbacks");
    }
    #[test]
    fn the_desktop_theme_is_the_one_of_kdeglobals_else_the_gtk_setting() {
        let config = TestDir::new("theme-icons", "config");
        std::fs::create_dir_all(config.join("gtk-3.0")).unwrap();
        std::fs::write(config.join("gtk-3.0/settings.ini"), "[Settings]\ngtk-icon-theme-name=G\n").unwrap();
        assert_eq!(desktop_theme(&config).as_deref(), Some("G"));
        std::fs::write(config.join("kdeglobals"), "[General]\nTheme=not-this\n\n[Icons]\nTheme=K\n").unwrap();
        assert_eq!(desktop_theme(&config).as_deref(), Some("K"));
    }
    #[test]
    fn a_symbolic_icon_takes_the_colour_of_the_text_whatever_way_its_file_colours_it() {
        let (roots, _, _dir) = roots("colour");
        let mut cache = Cache::with_themes(Themes::new(&roots, Some("T")));
        let colour = [0xd8, 0xd8, 0xd8];
        let rgba = |p: &Pixmap, x: u32, y: u32| p.pixel(x, y).map(|c| c.demultiply()).map(|c| (c.red(), c.green(), c.blue(), c.alpha()));
        // Breeze's `currentColor` (#fcfcfc in the file) at 16 px, scale 1.
        let p = cache.picture("pick-symbolic", 16, 120, colour).expect("drawn").clone();
        assert_eq!((p.width(), p.height()), (16, 16));
        assert_eq!(rgba(&p, 8, 8), Some((0xd8, 0xd8, 0xd8, 255)));
        assert_eq!(rgba(&p, 0, 0).map(|c| c.3), Some(0), "the edge of the file is clear");
        // Adwaita's one dark fill (#2e3436), its half-transparent half stays half: a dimmed colour.
        let q = cache.picture("far-symbolic", 16, 120, [0x8a, 0x8a, 0x8a]).expect("drawn").clone();
        assert_eq!(rgba(&q, 3, 8), Some((0x8a, 0x8a, 0x8a, 255)));
        let half = rgba(&q, 12, 8).expect("a pixel");
        // Premultiplied at half coverage, the colour comes back within one step.
        assert!([half.0, half.1, half.2].iter().all(|c| c.abs_diff(0x8a) <= 1) && (120..=135).contains(&half.3), "{half:?}");
        // A non-symbolic icon keeps its own colours.
        let own = cache.picture("only-here", 16, 120, colour).expect("drawn").clone();
        assert_eq!(rgba(&own, 3, 8), Some((0x2e, 0x34, 0x36, 255)));
    }
    #[test]
    fn a_file_is_read_once_and_a_new_scale_or_colour_draws_it_again_from_the_bytes() {
        let (roots, _, _dir) = roots("cache");
        let mut cache = Cache::with_themes(Themes::new(&roots, Some("T")));
        cache.picture("pick-symbolic", 16, 120, [1, 2, 3]);
        cache.picture("pick-symbolic", 16, 120, [1, 2, 3]);
        cache.picture("pick-symbolic", 16, 120, [9, 9, 9]);
        assert_eq!(cache.reads(), 1);
        // 1.5: 24 device pixels, the directory of scale 2.
        assert_eq!(cache.picture("pick-symbolic", 24, 180, [1, 2, 3]).map(|p| p.width()), Some(24));
        assert_eq!(cache.reads(), 2, "another file: 16@2x");
    }
    #[test]
    fn a_name_no_theme_has_is_no_picture_and_its_node_keeps_the_glyph() {
        let (roots, _, _dir) = roots("missing");
        let mut cache = Cache::with_themes(Themes::new(&roots, Some("T")));
        assert!(cache.picture("no-such-name-symbolic", 16, 120, [1, 2, 3]).is_none());
        assert!(cache.picture("no-such-name-symbolic", 16, 120, [1, 2, 3]).is_none());
        assert_eq!(cache.reads(), 0);
        let button = with_symbol(super::super::widgets::icon_button(Key::from_text("b"), "+"), "no-such-name-symbolic");
        let Some(Kind::Leaf(Leaf::Image(spec))) = button.children.first().map(|c| &c.kind) else { panic!("an image node") };
        let ImageSource::Theme(text) = &spec.source else { panic!("a theme source") };
        assert_eq!(decode(text), Some(("no-such-name-symbolic", "+")), "the glyph goes with the name");
        assert_eq!(spec.tint, Some(rustam_style::Role::Text.color()));
        assert_eq!(button.children[0].key, Key::from_text("b").child_text("label"));
        assert_eq!(super::super::icons::decode(text), None, "not taken for a project's badge");
    }
    #[test]
    fn the_old_hubs_own_icons_are_drawn_from_the_windows_bytes_and_never_looked_up() {
        let (roots, _, _dir) = roots("own");
        let mut cache = Cache::with_themes(Themes::new(&roots, Some("T")));
        for name in [FOLDER, LINK] {
            let p = cache.picture(name, 20, 120, [10, 200, 30]).unwrap_or_else(|| panic!("{name} draws"));
            // (Premultiplied: the colour of a pixel is exact only where it is nearly opaque.)
            let solid: Vec<_> = p.pixels().iter().filter(|px| px.alpha() > 200).map(|px| px.demultiply()).collect();
            assert!(!solid.is_empty() && solid.iter().all(|px| px.green().abs_diff(200) <= 3 && px.red().abs_diff(10) <= 3), "{name} takes the text colour");
        }
        let pin = cache.picture(PIN, 31, 120, [10, 200, 30]).expect("the nail draws").clone();
        assert!(pin.pixels().iter().any(|px| px.alpha() > 0 && px.demultiply().green() != 200), "the nail keeps its own colours");
        assert_eq!(cache.reads(), 0, "no file is read and no theme is asked");
    }
}
