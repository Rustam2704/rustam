//! The badges of the projects: what the registry gives a project (`emoji:🦊`, `file:/abs/pic.jpg`, `icon:name`) or,
//! with nothing usable, a round plate with its initials — as the old hub shows them.
//!
//! Who owns what:
//! - which badge a project has: the registry (`ProjectRow::icon`); nothing here keeps a second copy of it;
//! - the picture made from it: `Cache`, kept by `Ui`. A picture is made once per (name, badge, size in device pixels) at
//!   the first time a row is painted (the file is read then), and dropped when a new model no longer has that
//!   (name, badge) pair (`Cache::retain`). The scale is part of the size, so a change of scale makes new pictures;
//! - the node in the tree only says which badge it is (`source`): the painter asks the cache for the picture.
//!
//! - the named badge (`icon:<name>`): the file of that name is found by the one icon lookup of the window
//!   (`theme_icons::Themes`, the freedesktop rule GTK's lookup in the old hub follows), once per (name, side), and kept
//!   with the buttons' icons (`theme_icons::Cache`); it is drawn light on clear, at 5/8 of the side as the old hub's
//!   tile shows it (`project_icon`). A name with no file is the initials, as in the old hub.
//! - the pictures of the icon chooser's grid are kept here too, under the name `GRID` (drawn the whole side).
use std::path::{Path, PathBuf};
use tiny_skia::{IntSize, Pixmap, PixmapPaint, Transform};
use rustam_tree::ImageSource;
use super::model::ProjectRow;
use super::style_owner::Kept;
#[cfg(test)]
use super::theme_icons::Themes;

/// Between the name and the badge in the text of a node's source.
const SEP: char = '\u{1f}';

/// The badge as the registry writes it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Icon { Emoji(String), File(PathBuf), Named(String), Initials }

/// The registry's text as a badge; anything else (no text, no colon, an empty value, a relative path) is the initials.
pub fn parse(raw: Option<&str>) -> Icon {
    match raw.and_then(|v| v.split_once(':')) {
        Some(("icon", name)) if !name.is_empty() => Icon::Named(name.to_owned()),
        Some(("emoji", value)) if !value.is_empty() => Icon::Emoji(value.to_owned()),
        Some(("file", path)) if Path::new(path).is_absolute() => Icon::File(PathBuf::from(path)),
        _ => Icon::Initials,
    }
}

/// The first letters of the first two words of the name (words end at `-`, `_`, `.` and spaces), upper case.
pub fn initials(name: &str) -> String {
    let letters: String = name.split(|c: char| matches!(c, '-' | '_' | '.') || c.is_whitespace())
        .filter(|w| !w.is_empty()).take(2).filter_map(|w| w.chars().next()).flat_map(char::to_uppercase).collect();
    if letters.is_empty() { "?".to_owned() } else { letters }
}

/// How many colours the style gives the plates of names (`Role::plate(0..9)`).
const PLATE_COLOURS: u64 = 9;
/// The colour of the plate of a name: the same name, the same colour.
pub fn plate_color(name: &str) -> [u8; 3] {
    let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3));
    rustam_style::Role::plate((hash % PLATE_COLOURS) as usize).rgb()
}

/// The text of a node's image source for the badge of a project.
pub fn source(name: &str, icon: Option<&str>) -> ImageSource { ImageSource::Theme(format!("{name}{SEP}{}", icon.unwrap_or(""))) }
/// Before the name in the text of a dimmed badge's source (`dimmed_source`).
const DIM: char = '\u{3}';
/// The source of a badge of the project column (its rows, its rail, its search results): the old hub dims those
/// avatars, in the list and the rail alike (`.rail-avatar { filter: brightness(60%) }`, the owner 03.11).
pub fn dimmed_source(name: &str, icon: Option<&str>) -> ImageSource { ImageSource::Theme(format!("{DIM}{name}{SEP}{}", icon.unwrap_or(""))) }
/// The name and the badge from the text of a source made by `source`; `None` for any other source text.
#[cfg(test)]
pub fn decode(text: &str) -> Option<(&str, Option<&str>)> { decode_badge(text).map(|(name, icon, _)| (name, icon)) }
/// The name, the badge and whether it is dimmed, from the text of a source made by `source` or `dimmed_source`.
pub fn decode_badge(text: &str) -> Option<(&str, Option<&str>, bool)> {
    let (name, icon) = text.split_once(SEP)?;
    let (name, dim) = name.strip_prefix(DIM).map_or((name, false), |n| (n, true));
    Some((name, Some(icon).filter(|i| !i.is_empty()), dim))
}
/// What the old hub's `brightness(60%)` leaves of a colour channel.
fn dimmed(channel: u8) -> u8 { (u16::from(channel) * 6 / 10) as u8 }

/// What the painter draws for a badge.
pub enum Picture {
    /// A finished round picture of the badge's size (premultiplied).
    Pixels(Pixmap),
    /// A round plate of a colour; the letters are drawn over it by the painter (it owns the text drawing) in grey `ink`.
    Plate { color: [u8; 3], letters: String, ink: u8 },
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct Key { name: String, icon: Option<String>, size: u32, dim: bool }

/// The name the icon chooser's grid draws its choices under: a named badge fills the whole side there (the old hub's
/// 34 px image in a grid button), not 5/8 of it.
pub const GRID: &str = "\u{2}grid";
/// The image source of one choice of the chooser's grid (`icon:<name>` or `emoji:<value>`).
pub fn grid_source(icon: &str) -> ImageSource { source(GRID, Some(icon)) }

/// The pictures of the project sections' bands: the old hub's PNGs (`data/icons/section-*.png`, 62 px drawn at 44
/// logical px, `sidebar.rs:159-180`), built into the binary as the old hub built them in.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Section { Pinned, Recent, All }
impl Section {
    const ALL: [Self; 3] = [Self::Pinned, Self::Recent, Self::All];
    fn bytes(self) -> &'static [u8] {
        match self {
            Self::Pinned => include_bytes!("../../assets/sections/section-pinned.png"),
            Self::Recent => include_bytes!("../../assets/sections/section-recent.png"),
            Self::All => include_bytes!("../../assets/sections/section-all.png"),
        }
    }
    /// The style's picture that may replace this one.
    fn picture(self) -> rustam_style::Picture {
        match self { Self::Pinned => rustam_style::Picture::SectionPinned, Self::Recent => rustam_style::Picture::SectionRecent, Self::All => rustam_style::Picture::SectionAll }
    }
    /// The image source of the section's picture (the painter asks `Cache::section` for it).
    pub fn source(self) -> ImageSource { ImageSource::Raster(SECTION_ASSET + self as u64) }
    /// The section a source made by `source` names; `None` for any other source.
    pub fn of(source: &ImageSource) -> Option<Self> {
        let ImageSource::Raster(id) = source else { return None };
        Self::ALL.into_iter().find(|s| SECTION_ASSET + *s as u64 == *id)
    }
}
/// The first asset id of the sections' pictures (`Section::source`): ids of their own, as `usage::RING_ASSET`.
const SECTION_ASSET: u64 = 0x5345_4354_0000;

/// The chevron of a column's fold toggle: the old hub's `panel_icon` (`collapsible.rs:5-23`), one stroke of 2 units with
/// round ends in a 20-unit box, pointing where the column goes (`Unfold`: `>`, `Fold`: `<`), in the button's colour. The
/// same stroke turned marks a list that opens downwards (`Down`: `v`) and one that closes upwards (`Up`: `^`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Chevron { Fold, Unfold, Down, Up }
impl Chevron {
    /// The image source of the chevron (the painter asks `Cache::chevron` for it).
    pub fn source(self) -> ImageSource { ImageSource::Raster(CHEVRON_ASSET + self as u64) }
    /// The chevron a source made by `source` names; `None` for any other source.
    pub fn of(source: &ImageSource) -> Option<Self> {
        let ImageSource::Raster(id) = source else { return None };
        [Self::Fold, Self::Unfold, Self::Down, Self::Up].into_iter().find(|c| CHEVRON_ASSET + *c as u64 == *id)
    }
    /// The old hub's drawing as an SVG: from the tail at (tail, 3.5) to the tip at (tip, 10) and back to (tail, 16.5);
    /// `Down` and `Up` are the same turned a quarter: the tail and tip on the vertical.
    fn svg(self) -> String {
        let (tip, tail) = match self { Self::Unfold | Self::Down => (13.25, 6.75), Self::Fold | Self::Up => (6.75, 13.25) };
        // the horizontal chevrons run from (tail, 3.5) through (tip, 10); the vertical ones are the same stroke with x and y swapped
        let d = match self {
            Self::Unfold | Self::Fold => format!("M{tail} 3.5L{tip} 10L{tail} 16.5"),
            Self::Down | Self::Up => format!("M3.5 {tail}L10 {tip}L16.5 {tail}"),
        };
        format!(r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20"><path d="{d}" fill="none" stroke="#ffffff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/></svg>"##)
    }
}
const CHEVRON_ASSET: u64 = 0x4348_4556_0000;

/// The arrow of a menu opened from a node (the tail of the old hub's GtkPopover, `menu::ARROW_W` × `menu::ARROW_H`): a
/// triangle in the menu's background with its two sides in the menu's edge colour, pointing `Up` at the node above the
/// menu or `Down` at the node under it. Its base lies one edge width over the menu's own edge, so the edge under the
/// arrow is covered and the outline runs on along the arrow's sides, as GTK draws the popover and its tail as one shape.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Arrow { Up, Down }
impl Arrow {
    /// The image source of the arrow (the painter asks `Cache::arrow` for it).
    pub fn source(self) -> ImageSource { ImageSource::Raster(ARROW_ASSET + self as u64) }
    /// The arrow a source made by `source` names; `None` for any other source.
    pub fn of(source: &ImageSource) -> Option<Self> {
        let ImageSource::Raster(id) = source else { return None };
        [Self::Up, Self::Down].into_iter().find(|a| ARROW_ASSET + *a as u64 == *id)
    }
    /// The arrow as an SVG of `w` × `h` device pixels, `edge` the device width of the menu's edge: the triangle from the
    /// base (the full height, over the menu's edge) to the tip, and its two sides stroked down to the middle of the
    /// menu's edge.
    fn svg(self, w: u32, h: u32, edge: f32) -> String {
        let (w, h) = (w as f32, h as f32);
        let half = edge / 2.0;
        let (base, tip, side_end) = (h, half, h - edge + half);
        let y = |v: f32| match self { Self::Up => v, Self::Down => h - v };
        let bg = rustam_style::Role::Popup.color();
        let line = rustam_style::Role::Edge.color();
        format!(concat!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">"##,
            r##"<path d="M0 {b}L{m} {t}L{w} {b}Z" fill="rgb({br},{bg},{bb})"/>"##,
            r##"<path d="M0 {s}L{m} {t}L{w} {s}" fill="none" stroke="rgb({lr},{lg},{lb})" stroke-width="{edge}" stroke-linejoin="miter"/>"##,
            "</svg>"),
            w = w, h = h, m = w / 2.0, b = y(base), t = y(tip), s = y(side_end), edge = edge,
            br = bg.r, bg = bg.g, bb = bg.b, lr = line.r, lg = line.g, lb = line.b)
    }
}
const ARROW_ASSET: u64 = 0x4152_524f_0000;

/// The pictures made so far, the files found for the names, and how many files were opened to make them.
#[derive(Default)]
pub struct Cache { entries: Kept<Key, Picture>, reads: usize, symbols: super::theme_icons::Cache, sections: Kept<(Section, u32), Option<Pixmap>>, chevrons: Kept<(Chevron, u32, [u8; 3]), Option<Pixmap>>, arrows: Kept<(Arrow, u32, u32, u32), Option<Pixmap>> }
impl Cache {
    /// A menu's arrow `w` × `h` device pixels at `scale120`, its edge as wide as the menu's 1 logical pixel (the painter
    /// strokes the menu's edge at that width, 1.5 px at 150 %), made once per (arrow, size, scale).
    pub fn arrow(&mut self, arrow: Arrow, w: u32, h: u32, scale120: u32) -> Option<&Pixmap> {
        self.arrows.fresh().entry((arrow, w, h, scale120)).or_insert_with(|| {
            let edge = (scale120 as f32 / 120.0).max(1.0);
            let tree = resvg::usvg::Tree::from_data(arrow.svg(w, h, edge).as_bytes(), &resvg::usvg::Options::default()).ok()?;
            let mut pixmap = Pixmap::new(w.max(1), h.max(1))?;
            resvg::render(&tree, Transform::identity(), &mut pixmap.as_mut());
            Some(pixmap)
        }).as_ref()
    }
    /// The fold toggle's chevron `side` device pixels square in `colour`, made once per (chevron, side, colour).
    pub fn chevron(&mut self, chevron: Chevron, side: u32, colour: [u8; 3]) -> Option<&Pixmap> {
        self.chevrons.fresh().entry((chevron, side, colour)).or_insert_with(|| {
            let mut drawn = svg(chevron.svg().as_bytes(), side.max(1), false)?;
            super::theme_icons::recolour(&mut drawn, colour);
            Some(drawn)
        }).as_ref()
    }
    /// The picture of `section` scaled to a square of `side` device pixels, made once per (section, side).
    pub fn section(&mut self, section: Section, side: u32) -> Option<&Pixmap> {
        self.sections.fresh().entry((section, side)).or_insert_with(|| match super::style_owner::picture(section.picture()) {
            // the style's own picture (a PNG or an SVG); the built-in one is the old hub's PNG
            Some(bytes) => super::theme_icons::draw(&bytes, side.max(1)),
            None => scaled_png(section.bytes(), side),
        }).as_ref()
    }
    /// The pictures of the theme icons of the buttons (see `theme_icons.rs`), kept with the badges' for the painter.
    pub fn symbols(&mut self) -> &mut super::theme_icons::Cache { &mut self.symbols }
    /// A cache that looks the named badges (and the buttons' icons) up in `themes`, not in the folders of the environment.
    #[cfg(test)]
    pub fn with_themes(themes: Themes) -> Self { Self { symbols: super::theme_icons::Cache::with_themes(themes), ..Self::default() } }
    /// The picture of badge `icon` of project `name` at `size` device pixels; made now when it is not there yet.
    #[cfg(test)]
    pub fn picture(&mut self, name: &str, icon: Option<&str>, size: u32) -> &Picture { self.badge(name, icon, size, false) }
    /// The picture of `picture`, dimmed as the old hub's `brightness(60%)` (`dim`): every colour at 60 %, the clear
    /// stays clear; made once per (name, badge, size, dim) as the plain one.
    pub fn badge(&mut self, name: &str, icon: Option<&str>, size: u32, dim: bool) -> &Picture {
        let key = Key { name: name.to_owned(), icon: icon.map(str::to_owned), size, dim };
        if !self.entries.fresh().contains_key(&key) {
            let mut made = self.make(name, icon, size);
            if dim {
                match &mut made {
                    Picture::Pixels(pixmap) => for p in pixmap.data_mut().as_chunks_mut::<4>().0 { for c in &mut p[..3] { *c = dimmed(*c); } },
                    Picture::Plate { color, ink, .. } => { *color = color.map(dimmed); *ink = dimmed(*ink); }
                }
            }
            self.entries.fresh().insert(key.clone(), made);
        }
        &self.entries.fresh()[&key]
    }
    /// A new model came: only the pictures of (name, badge) pairs the projects no longer have are dropped (the grid's
    /// stay: they belong to no project).
    pub fn retain(&mut self, projects: &[ProjectRow]) {
        self.entries.fresh().retain(|k, _| k.name == GRID || projects.iter().any(|p| p.name == k.name && p.icon == k.icon));
    }
    /// The file of the named badge `name` drawn `side` device pixels wide: the lookup of the buttons' icons, at scale 1
    /// (the side is already in device pixels), done once per (name, side).
    pub fn named_file(&mut self, name: &str, side: u32) -> Option<PathBuf> { self.symbols.file_of(name, side.max(1), 1) }
    fn make(&mut self, name: &str, icon: Option<&str>, size: u32) -> Picture {
        // A project's emoji or named badge lies on the tile's plate; a choice of the chooser's grid is the bare picture.
        let tile = |picture: Pixmap| if name == GRID { Some(picture) } else { on_plate(&picture, size) };
        let pixels = match parse(icon) {
            Icon::Emoji(value) => emoji(&value, size).and_then(tile),
            Icon::File(path) => { self.reads += 1; file(&path, size) }
            Icon::Named(theme_name) => {
                let side = if name == GRID { size } else { (size * 5 / 8).max(1) };
                self.named_file(&theme_name, side.min(size)).and_then(|path| {
                    self.reads += 1;
                    named(&path, theme_name.ends_with("-symbolic"), side, size)
                }).and_then(tile)
            }
            Icon::Initials => None,
        };
        pixels.map_or_else(|| Picture::Plate { color: plate_color(name), letters: initials(name), ink: 255 }, Picture::Pixels)
    }
    /// How many badge files were opened (a picture read from the cache opens none).
    #[cfg(test)]
    pub fn reads(&self) -> usize { self.reads }
    #[cfg(test)]
    pub fn len(&self) -> usize { self.entries.len_now() }
}

/// An SVG drawn into a square of `side` pixels: whole and centred (`cover` false), or filling it (`cover` true).
fn svg(bytes: &[u8], side: u32, cover: bool) -> Option<Pixmap> {
    let tree = resvg::usvg::Tree::from_data(bytes, &resvg::usvg::Options::default()).ok()?;
    let (w, h) = (tree.size().width(), tree.size().height());
    if w <= 0.0 || h <= 0.0 { return None; }
    let scale = side as f32 / if cover { w.min(h) } else { w.max(h) };
    let (dx, dy) = ((side as f32 - w * scale) / 2.0, (side as f32 - h * scale) / 2.0);
    let mut pixmap = Pixmap::new(side, side)?;
    resvg::render(&tree, Transform::from_row(scale, 0.0, 0.0, scale, dx, dy), &mut pixmap.as_mut());
    Some(pixmap)
}

/// A PNG scaled smoothly to a square of `side` pixels (GTK draws a texture at the asked pixel size the same way).
fn scaled_png(bytes: &[u8], side: u32) -> Option<Pixmap> {
    let source = Pixmap::decode_png(bytes).ok()?;
    let mut out = Pixmap::new(side.max(1), side.max(1))?;
    let (sx, sy) = (side as f32 / source.width() as f32, side as f32 / source.height() as f32);
    let paint = PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..PixmapPaint::default() };
    out.draw_pixmap(0, 0, source.as_ref(), &paint, Transform::from_scale(sx, sy), None);
    Some(out)
}

/// The named badge's file (SVG or PNG, drawn as the buttons' icons are) `glyph` pixels wide in the middle of a clear
/// square of `size`; a symbolic one is drawn in one light colour (GTK colours symbolic icons with the text colour).
/// `None` when nothing was drawn.
fn named(path: &Path, symbolic: bool, glyph: u32, size: u32) -> Option<Pixmap> {
    let mut drawn = super::theme_icons::draw(&std::fs::read(path).ok()?, glyph.min(size).max(1))?;
    if symbolic { super::theme_icons::recolour(&mut drawn, rustam_style::Role::Text.rgb()); }
    if drawn.pixels().iter().all(|p| p.alpha() == 0) { return None; }
    let mut out = Pixmap::new(size, size)?;
    let at = ((size - drawn.width()) / 2) as i32;
    out.draw_pixmap(at, at, drawn.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
    Some(out)
}

/// `picture` over the middle of a round plate `size` pixels wide (the old hub's tile is as wide as the badge).
fn on_plate(picture: &Pixmap, size: u32) -> Option<Pixmap> {
    let mut out = Pixmap::new(size, size)?;
    let half = size as f32 / 2.0;
    let mut paint = tiny_skia::Paint::default();
    let plate = rustam_style::Role::IconGround.rgb();
    paint.set_color_rgba8(plate[0], plate[1], plate[2], 255);
    paint.anti_alias = true;
    out.fill_path(&tiny_skia::PathBuilder::from_circle(half, half, half)?, &paint, tiny_skia::FillRule::Winding, Transform::identity(), None);
    let at = |side: u32| (i64::from(size) - i64::from(side)).div_euclid(2) as i32;
    out.draw_pixmap(at(picture.width()), at(picture.height()), picture.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
    Some(out)
}

/// The main character of an emoji (a variation selector, a joiner or a keycap mark is not one), drawn in colour.
fn emoji(value: &str, size: u32) -> Option<Pixmap> {
    let main = value.chars().find(|c| !matches!(*c as u32, 0xfe00..=0xfe0f | 0x200d | 0x20e3))?;
    let picture = rustam_glyphs::color_picture(main, size)?;
    Pixmap::from_vec(picture.rgba, IntSize::from_wh(picture.size, picture.size)?)
}

/// A PNG, JPEG or SVG file (the kinds the old hub's chooser takes) as a round picture, cut from the middle like an avatar.
fn file(path: &Path, size: u32) -> Option<Pixmap> {
    let bytes = std::fs::read(path).ok()?;
    if let Some((w, h, rgba)) = decode_picture(&bytes) { return circle(w, h, &rgba, size); }
    let square = svg(&bytes, size, true)?;
    circle(size as usize, size as usize, square.data(), size)
}

/// The bytes of a PNG, a JPEG, a GIF (its first frame), a WebP or a BMP (told by their first bytes) as width, height and
/// premultiplied RGBA; the one decoder of the window's pictures (the badges, and the reader's pasted pictures and thumbnails).
pub(crate) fn decode_picture(bytes: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    match picture_mime(bytes)? {
        "image/png" => {
            let pixmap = Pixmap::decode_png(bytes).ok()?;
            Some((pixmap.width() as usize, pixmap.height() as usize, pixmap.data().to_vec()))
        }
        "image/jpeg" => decode_jpeg(bytes),
        "image/gif" => decode_other(bytes, image::ImageFormat::Gif),
        "image/webp" => decode_other(bytes, image::ImageFormat::WebP),
        _ => decode_other(bytes, image::ImageFormat::Bmp),
    }
}

/// The type of a picture the decoder takes, told by its first bytes (never by a file's name): `image/png`, `image/jpeg`,
/// `image/gif`, `image/webp` or `image/bmp`.
pub(crate) fn picture_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) { Some("image/png") }
    else if bytes.starts_with(&[0xff, 0xd8]) { Some("image/jpeg") }
    else if bytes.starts_with(b"GIF8") { Some("image/gif") }
    else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" { Some("image/webp") }
    else if bytes.starts_with(b"BM") { Some("image/bmp") }
    else { None }
}

/// Premultiplied RGBA of a GIF (the first frame, as gdk-pixbuf's static image of it), a WebP or a BMP.
fn decode_other(bytes: &[u8], format: image::ImageFormat) -> Option<(usize, usize, Vec<u8>)> {
    let picture = image::load_from_memory_with_format(bytes, format).ok()?.into_rgba8();
    let (w, h) = (picture.width() as usize, picture.height() as usize);
    let mut pixels = picture.into_raw();
    for p in pixels.as_chunks_mut::<4>().0 {
        let a = u16::from(p[3]);
        for c in &mut p[..3] { *c = ((u16::from(*c) * a + 127) / 255) as u8; }
    }
    (w > 0 && h > 0 && pixels.len() == w * h * 4).then_some((w, h, pixels))
}

/// Opaque RGBA of a JPEG.
fn decode_jpeg(bytes: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    use zune_jpeg::JpegDecoder;
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    let pixels = decoder.decode().ok()?;
    let (w, h) = decoder.dimensions()?;
    (pixels.len() == w * h * 4).then_some((w, h, pixels))
}

/// The middle square of a premultiplied RGBA image, scaled to `size` by averaging, inside a circle of that diameter.
fn circle(sw: usize, sh: usize, src: &[u8], size: u32) -> Option<Pixmap> {
    let n = size as usize;
    if sw == 0 || sh == 0 || n == 0 || src.len() < sw * sh * 4 { return None; }
    let side = sw.min(sh) as f32;
    let (left, top) = ((sw as f32 - side) / 2.0, (sh as f32 - side) / 2.0);
    let step = side / n as f32;
    let radius = n as f32 / 2.0;
    let mut out = vec![0u8; n * n * 4];
    for y in 0..n { for x in 0..n {
        let (dx, dy) = (x as f32 + 0.5 - radius, y as f32 + 0.5 - radius);
        let cover = (radius - (dx * dx + dy * dy).sqrt() + 0.5).clamp(0.0, 1.0);
        if cover <= 0.0 { continue; }
        let x0 = ((left + x as f32 * step) as usize).min(sw - 1);
        let y0 = ((top + y as f32 * step) as usize).min(sh - 1);
        let x1 = ((left + (x + 1) as f32 * step).ceil() as usize).clamp(x0 + 1, sw);
        let y1 = ((top + (y + 1) as f32 * step).ceil() as usize).clamp(y0 + 1, sh);
        let count = ((x1 - x0) * (y1 - y0)) as f32;
        let mut sum = [0u32; 4];
        for yy in y0..y1 { for xx in x0..x1 { for (k, s) in sum.iter_mut().enumerate() { *s += u32::from(src[(yy * sw + xx) * 4 + k]); } } }
        let at = (y * n + x) * 4;
        for (k, s) in sum.iter().enumerate() { out[at + k] = (*s as f32 / count * cover).round() as u8; }
    }}
    Pixmap::from_vec(out, IntSize::from_wh(size, size)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::model::Status;
    use crate::ui::test_dir::TestDir;

    fn row(name: &str, icon: Option<&str>) -> ProjectRow {
        ProjectRow { id: 0, name: name.into(), path: String::new(), dir: PathBuf::new(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: icon.map(str::to_owned) }
    }
    #[test]
    fn a_gif_a_webp_and_a_bmp_are_read_as_premultiplied_rgba() {
        use image::{ImageFormat, Rgba, RgbaImage};
        // an opaque orange pixel, and a see-through one beside it
        let picture = RgbaImage::from_fn(3, 2, |x, _| Rgba(if x == 0 { [200, 100, 40, 255] } else { [200, 100, 40, 0] }));
        for format in [ImageFormat::Gif, ImageFormat::WebP, ImageFormat::Bmp] {
            let mut bytes = std::io::Cursor::new(Vec::new());
            picture.write_to(&mut bytes, format).unwrap();
            let (w, h, rgba) = decode_picture(bytes.get_ref()).unwrap_or_else(|| panic!("{format:?} is read"));
            assert_eq!((w, h, rgba.len()), (3, 2, 24), "{format:?}");
            let near = |a: u8, b: u8| a.abs_diff(b) <= 8;
            assert!(rgba[3] == 255 && near(rgba[0], 200) && near(rgba[1], 100) && near(rgba[2], 40), "{format:?}: {:?}", &rgba[..4]);
            assert_eq!(&rgba[4..8], &[0, 0, 0, 0], "{format:?}: see-through is premultiplied to nothing");
        }
        assert!(decode_picture(b"GIF89a broken").is_none() && decode_picture(b"RIFF0000WEBP").is_none() && decode_picture(b"BM").is_none());
    }
    #[test]
    fn a_gif_gives_its_first_frame() {
        use image::codecs::gif::GifEncoder;
        use image::{Delay, Frame, Rgba, RgbaImage};
        let frame = |c: [u8; 4]| Frame::from_parts(RgbaImage::from_pixel(2, 2, Rgba(c)), 0, 0, Delay::from_numer_denom_ms(100, 1));
        let mut bytes = Vec::new();
        GifEncoder::new(&mut bytes).encode_frames([frame([0, 0, 255, 255]), frame([255, 0, 0, 255])]).unwrap();
        let (_, _, rgba) = decode_picture(&bytes).unwrap();
        assert!(rgba[2] > 200 && rgba[0] < 50, "the first frame (blue), not the last: {:?}", &rgba[..4]);
    }
    /// A PNG of `w` x `h` opaque red pixels in a folder of its own (named by the test), read as the file; dropping it removes the folder.
    fn red_png(test: &str, w: u32, h: u32) -> TestDir {
        let mut pixmap = Pixmap::new(w, h).expect("a pixmap");
        pixmap.fill(tiny_skia::Color::from_rgba8(200, 30, 30, 255));
        let path = TestDir::new("icons", test).file("red.png");
        std::fs::write(&*path, pixmap.encode_png().expect("png bytes")).expect("write the test file");
        path
    }
    fn alpha(p: &Pixmap, x: u32, y: u32) -> u8 { p.pixel(x, y).map_or(0, |c| c.alpha()) }

    #[test]
    fn the_four_kinds_and_garbage_are_told_apart() {
        assert_eq!(parse(Some("emoji:🦊")), Icon::Emoji("🦊".into()));
        assert_eq!(parse(Some("emoji:🖱️")), Icon::Emoji("🖱️".into()));
        assert_eq!(parse(Some("file:/a/b.jpg")), Icon::File("/a/b.jpg".into()));
        assert_eq!(parse(Some("icon:folder")), Icon::Named("folder".into()));
        for garbage in [None, Some(""), Some("emoji"), Some("emoji:"), Some("icon:"), Some("file:relative.png"), Some("file:"), Some("star:x"), Some(":")] {
            assert_eq!(parse(garbage), Icon::Initials, "{garbage:?}");
        }
    }
    #[test]
    fn initials_are_the_first_letters_of_the_first_two_words() {
        assert_eq!(initials("dr-manhattan"), "DM");
        assert_eq!(initials("67-agents"), "6A");
        assert_eq!(initials("Viksa_notebook"), "VN");
        assert_eq!(initials("x"), "X");
        assert_eq!(initials("мой проект.v2 три"), "МП");
        assert_eq!(initials("--"), "?");
    }
    /// What the cache made with the colours of a style (a letter plate's colour, a menu arrow's fill) is made again once
    /// the style's generation is another: no entry of the old generation is shown.
    #[test]
    fn what_the_cache_made_of_colours_is_made_again_for_another_style() {
        let mut cache = Cache::default();
        let plate = |cache: &mut Cache| match cache.picture("dr-manhattan", None, 32) { Picture::Plate { color, .. } => *color, Picture::Pixels(_) => panic!("a plate") };
        let before = plate(&mut cache);
        let arrow = cache.arrow(Arrow::Up, 20, 10, 120).unwrap().data().to_vec();
        let mut text = String::from("[base]\nraised = \"#FF0000\"\n[colors]\n");
        for i in 1..=9 { text.push_str(&format!("plate_{i} = \"#010203\"\n")); }
        rustam_style::set(rustam_style::Style::from_text("t", &text).0);
        assert_ne!(before, [1, 2, 3]);
        assert_eq!(plate(&mut cache), [1, 2, 3]);
        assert_ne!(cache.arrow(Arrow::Up, 20, 10, 120).unwrap().data(), &arrow[..], "the arrow is in the new popup colour");
        assert_eq!(cache.len(), 1, "only the new generation's picture is kept");
    }
    #[test]
    fn the_colour_of_a_plate_is_stable_and_differs_between_names() {
        assert_eq!(plate_color("dr-manhattan"), plate_color("dr-manhattan"));
        let colours: std::collections::HashSet<[u8; 3]> = (0..30).map(|i| plate_color(&format!("project-{i}"))).collect();
        assert!(colours.len() >= 6, "{} colours for 30 names", colours.len());
    }
    #[test]
    fn the_source_text_round_trips() {
        let ImageSource::Theme(text) = source("dr-manhattan", Some("emoji:🦊")) else { panic!("a theme source") };
        assert_eq!(decode(&text), Some(("dr-manhattan", Some("emoji:🦊"))));
        let ImageSource::Theme(text) = source("p", None) else { panic!("a theme source") };
        assert_eq!(decode(&text), Some(("p", None)));
        assert_eq!(decode("Session 1"), None);
        let ImageSource::Theme(text) = dimmed_source("dr-manhattan", Some("emoji:🦊")) else { panic!("a theme source") };
        assert_eq!(decode_badge(&text), Some(("dr-manhattan", Some("emoji:🦊"), true)));
        let ImageSource::Theme(text) = source("dr-manhattan", None) else { panic!("a theme source") };
        assert_eq!(decode_badge(&text), Some(("dr-manhattan", None, false)));
    }
    /// The old hub dims the project column's avatars (`.rail-avatar { filter: brightness(60%) }`): a picture's colours
    /// and a plate with its letters at 60 %, the clear corners clear; the plain picture stays as it is beside it.
    #[test]
    fn a_dimmed_badge_is_the_picture_at_sixty_percent() {
        let path = red_png("dim", 40, 40);
        let icon = format!("file:{}", path.display());
        let mut cache = Cache::default();
        let Picture::Pixels(p) = cache.badge("x", Some(&icon), 32, true) else { panic!("the file is read") };
        assert_eq!(p.pixel(16, 16).map(|c| (c.red(), c.green(), c.blue(), c.alpha())), Some((120, 18, 18, 255)));
        assert_eq!(alpha(p, 0, 0), 0);
        let Picture::Pixels(p) = cache.picture("x", Some(&icon), 32) else { panic!("the file is read") };
        assert_eq!(p.pixel(16, 16).map(|c| c.red()), Some(200), "the plain picture is not dimmed");
        let Picture::Plate { color, ink, .. } = cache.badge("dr-manhattan", None, 32, true) else { panic!("the plate") };
        assert_eq!((*color, *ink), (plate_color("dr-manhattan").map(|c| (u16::from(c) * 6 / 10) as u8), 153));
    }
    #[test]
    fn an_emoji_is_a_colour_picture_of_the_asked_size() {
        let mut cache = Cache::default();
        // The fox and the fire are orange; the mouse of the owner's list is grey, so it would not show colour in this check.
        for value in ["emoji:🦊", "emoji:🔥"] {
            let Picture::Pixels(p) = cache.picture("x", Some(value), 32) else { eprintln!("skipped: no colour emoji font for {value} in this environment, it falls back to initials"); return };
            assert_eq!((p.width(), p.height()), (32, 32));
            let coloured = p.pixels().iter().map(|c| c.demultiply()).filter(|c| c.alpha() > 200).filter(|c| c.red().max(c.green()).max(c.blue()) - c.red().min(c.green()).min(c.blue()) > 40).count();
            assert!(coloured > 50, "{value}: only {coloured} coloured pixels, a mask is one colour");
        }
        assert_eq!(cache.reads(), 0, "an emoji needs no file");
    }
    #[test]
    fn a_png_file_becomes_a_circle_of_the_asked_diameter_with_clear_corners() {
        let path = red_png("circle", 100, 60);
        let mut cache = Cache::default();
        let icon = format!("file:{}", path.display());
        let Picture::Pixels(p) = cache.picture("x", Some(&icon), 32) else { panic!("the file should be read") };
        assert_eq!((p.width(), p.height()), (32, 32));
        for (x, y) in [(0, 0), (31, 0), (0, 31), (31, 31)] { assert_eq!(alpha(p, x, y), 0, "corner {x},{y}"); }
        assert_eq!(alpha(p, 16, 16), 255);
        let middle = p.pixel(16, 16).map(|c| (c.red(), c.green(), c.blue()));
        assert_eq!(middle, Some((200, 30, 30)));
        // The middle of the long side is cut from the middle: the same colour at the edges of the circle.
        assert!(alpha(p, 16, 1) > 200 && alpha(p, 1, 16) > 200);
    }
    #[test]
    fn a_file_that_is_not_there_or_not_a_picture_is_the_initials() {
        let mut cache = Cache::default();
        let Picture::Plate { letters, color, .. } = cache.picture("dr-manhattan", Some("file:/nonexistent/rustam/none.png"), 32) else { panic!("a missing file shows the plate") };
        assert_eq!((letters.as_str(), *color), ("DM", plate_color("dr-manhattan")));
        let mut cache = Cache::with_themes(Themes::new(&[], None));
        let Picture::Plate { letters, .. } = cache.picture("n", Some("icon:folder-symbolic"), 32) else { panic!("a name with no file shows the plate") };
        assert_eq!(letters, "N");
        let Picture::Plate { letters, .. } = cache.picture("Viksa_notebook", None, 32) else { panic!("no badge shows the plate") };
        assert_eq!(letters, "VN");
    }
    #[test]
    fn the_second_request_does_not_read_the_file_and_a_new_size_makes_a_new_picture() {
        let path = red_png("cache", 40, 40);
        let icon = format!("file:{}", path.display());
        let mut cache = Cache::default();
        cache.picture("x", Some(&icon), 32);
        cache.picture("x", Some(&icon), 32);
        assert_eq!(cache.reads(), 1);
        cache.picture("x", Some(&icon), 48);
        assert_eq!((cache.reads(), cache.len()), (2, 2));
    }
    #[test]
    fn a_new_model_drops_only_the_pictures_whose_badge_changed() {
        let mut cache = Cache::default();
        cache.picture("a", Some("emoji:🦊"), 32);
        cache.picture("a", Some("emoji:🦊"), 48);
        cache.picture("b", Some("emoji:🔥"), 32);
        cache.picture("c", None, 32);
        assert_eq!(cache.len(), 4);
        // `a` gets another badge, `b` and `c` stay as they were.
        cache.retain(&[row("a", Some("emoji:🐱")), row("b", Some("emoji:🔥")), row("c", None)]);
        assert_eq!(cache.len(), 2);
        // A project that is gone loses its picture too.
        cache.retain(&[row("c", None)]);
        assert_eq!(cache.len(), 1);
    }

    const SQUARE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path fill="#2e3436" d="M2 2h12v12H2z"/></svg>"##;
    /// Two icon roots of a test: theme `T` (set by the desktop) inherits `U`; `U` has the file in one root, `hicolor`
    /// and `Adwaita` in the other.
    fn themes(test: &str) -> (Vec<PathBuf>, PathBuf, TestDir) {
        let base = TestDir::new("icons-themes", test);
        let (a, b) = (base.join("a"), base.join("b"));
        let put = |path: PathBuf, text: &str| { std::fs::create_dir_all(path.parent().unwrap()).unwrap(); std::fs::write(path, text).unwrap(); };
        put(a.join("T/index.theme"), "[Icon Theme]\nName=T\nInherits=U,hicolor\nDirectories=16/actions\n\n[16/actions]\nSize=16\nType=Fixed\n");
        put(b.join("U/index.theme"), "[Icon Theme]\nInherits=hicolor\nDirectories=scalable/places,16/places\n\n[scalable/places]\nSize=16\nMinSize=64\nMaxSize=512\nType=Scalable\n\n[16/places]\nSize=16\nType=Threshold\nThreshold=8\n");
        put(b.join("U/16/places/folder-symbolic.svg"), SQUARE);
        let scalable = "[Icon Theme]\nDirectories=scalable/apps\n\n[scalable/apps]\nSize=48\nMinSize=8\nMaxSize=512\nType=Scalable\n";
        put(b.join("hicolor/index.theme"), scalable);
        put(b.join("hicolor/scalable/apps/folder-symbolic.svg"), SQUARE);
        put(b.join("hicolor/scalable/apps/only-here.svg"), SQUARE);
        put(b.join("hicolor/scalable/apps/both.svg"), SQUARE);
        put(b.join("Adwaita/index.theme"), scalable);
        put(b.join("Adwaita/scalable/apps/both.svg"), SQUARE);
        (vec![a, b.clone()], b, base)
    }
    #[test]
    fn a_name_is_found_along_the_set_theme_what_it_inherits_and_hicolor() {
        let (roots, b, _dir) = themes("find");
        let mut cache = Cache::with_themes(Themes::new(&roots, Some("T")));
        assert_eq!(cache.named_file("folder-symbolic", 20), Some(b.join("U/16/places/folder-symbolic.svg")), "the inherited theme comes before hicolor");
        assert_eq!(cache.named_file("only-here", 20), Some(b.join("hicolor/scalable/apps/only-here.svg")));
        assert_eq!(cache.named_file("no-such-name", 20), None);
        assert_eq!(cache.named_file("../U/16/places/folder-symbolic", 20), None, "a name is not a path");
        let mut fallback = Cache::with_themes(Themes::new(&roots, None));
        assert_eq!(fallback.named_file("folder-symbolic", 20), Some(b.join("hicolor/scalable/apps/folder-symbolic.svg")), "no setting: hicolor");
    }
    #[test]
    fn a_badge_is_looked_up_as_a_buttons_icon_is_hicolor_last_and_png_too() {
        let (roots, b, _dir) = themes("one-lookup");
        let mut cache = Cache::with_themes(Themes::new(&roots, Some("T")));
        // The specification's order, the buttons' order: hicolor is the last theme, after the fallback Adwaita.
        assert_eq!(cache.named_file("both", 20), Some(b.join("Adwaita/scalable/apps/both.svg")));
        assert_eq!(cache.symbols().file_of("both", 20, 1), cache.named_file("both", 20), "one lookup for the badges and the buttons");
        // A PNG icon is a badge too (GTK draws it), not the initials.
        let mut pixmap = Pixmap::new(16, 16).expect("a pixmap");
        pixmap.fill(tiny_skia::Color::from_rgba8(200, 30, 30, 255));
        std::fs::write(b.join("U/16/places/png-only.png"), pixmap.encode_png().expect("png bytes")).expect("write the test file");
        let Picture::Pixels(p) = cache.picture("x", Some("icon:png-only"), 32) else { panic!("the PNG is drawn") };
        assert_eq!(alpha(p, 16, 16), 255);
    }
    #[test]
    fn a_named_badge_is_a_light_symbol_at_five_eighths_and_the_grid_draws_it_whole() {
        let (roots, _, _dir) = themes("draw");
        let mut cache = Cache::with_themes(Themes::new(&roots, Some("T")));
        let Picture::Pixels(p) = cache.picture("x", Some("icon:folder-symbolic"), 32) else { panic!("the file is drawn") };
        assert_eq!((p.width(), p.height()), (32, 32));
        // 20 px of a 16-unit square with 12 units drawn: the symbol spans about 15 px in the middle; around it is the
        // round plate of the old hub's tile (#141414), and the corners of the square are clear.
        let plate = p.pixel(2, 16).map(|c| c.demultiply()).map(|c| (c.red(), c.green(), c.blue(), c.alpha()));
        assert_eq!(plate, Some((0x14, 0x14, 0x14, 255)), "the plate under the symbol");
        assert_eq!((alpha(p, 0, 0), alpha(p, 31, 31), alpha(p, 1, 1)), (0, 0, 0));
        let middle = p.pixel(16, 16).map(|c| c.demultiply()).map(|c| (c.red(), c.green(), c.blue(), c.alpha()));
        assert_eq!(middle, Some((0xd8, 0xd8, 0xd8, 255)), "symbolic: drawn in the light text colour, not the file's dark grey");
        let Picture::Pixels(g) = cache.picture(GRID, Some("icon:folder-symbolic"), 32) else { panic!("the grid draws it") };
        assert!(alpha(g, 4, 16) > 200, "the grid's picture fills the side");
        assert_eq!(alpha(g, 16, 1), 0, "and has no plate under it");
        assert_eq!(cache.reads(), 2);
        let Picture::Plate { letters, .. } = cache.picture("dr-manhattan", Some("icon:unknown-name-symbolic"), 32) else { panic!("an unknown name is the plate") };
        assert_eq!(letters, "DM");
        // The grid's pictures are no project's and stay when a model comes.
        cache.retain(&[]);
        assert_eq!(cache.len(), 1);
    }
    #[test]
    fn every_name_of_the_old_hubs_set_has_a_file_on_this_machine_and_a_picture() {
        let usr = PathBuf::from("/usr/share/icons");
        if !usr.join("Adwaita/index.theme").is_file() { eprintln!("skipped: no Adwaita theme here"); return; }
        let mut cache = Cache::with_themes(Themes::new(&[usr], None));
        for name in super::super::icon_picker::PROJECT_ICONS {
            assert!(cache.named_file(name, 25).is_some(), "{name}");
            let Picture::Pixels(p) = cache.picture("x", Some(&format!("icon:{name}")), 40) else { panic!("{name} is drawn") };
            assert_eq!((p.width(), p.height()), (40, 40));
            assert!(p.pixels().iter().filter(|c| c.alpha() > 0).count() > 20, "{name}: the picture is not empty");
        }
    }
    #[test]
    fn an_svg_file_badge_is_a_circle_too() {
        let path = TestDir::new("icons-svg", "badge").file("badge.svg");
        std::fs::write(&*path, SQUARE.replace("M2 2h12v12H2z", "M0 0h16v16H0z")).unwrap();
        let mut cache = Cache::default();
        let Picture::Pixels(p) = cache.picture("x", Some(&format!("file:{}", path.display())), 32) else { panic!("the SVG is read") };
        assert_eq!((alpha(p, 0, 0), alpha(p, 16, 16)), (0, 255));
    }
    #[test]
    fn the_four_chevrons_are_four_pictures_that_name_themselves() {
        let mut cache = Cache::default();
        let all = [Chevron::Fold, Chevron::Unfold, Chevron::Down, Chevron::Up];
        let pictures: Vec<Vec<u8>> = all.iter().map(|c| cache.chevron(*c, 20, [216, 216, 216]).expect("drawn").data().to_vec()).collect();
        for (i, a) in pictures.iter().enumerate() {
            assert!(a.iter().any(|b| *b != 0), "{:?} has ink", all[i]);
            for b in &pictures[i + 1..] { assert_ne!(a, b, "{:?} differs from the others", all[i]); }
            assert_eq!(Chevron::of(&all[i].source()), Some(all[i]));
        }
        let mut ink = |c: Chevron, x: u32, y: u32| cache.chevron(c, 20, [216, 216, 216]).and_then(|p| p.pixel(x, y)).map_or(0, |p| p.alpha());
        // the tip of "v" is at the bottom in the middle, of "^" at the top; the tails the other way round
        assert!(ink(Chevron::Down, 10, 13) > 128 && ink(Chevron::Down, 10, 7) == 0, "v");
        assert!(ink(Chevron::Up, 10, 7) > 128 && ink(Chevron::Up, 10, 13) == 0, "^");
    }
}
