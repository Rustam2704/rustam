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
//! - the named badge (`icon:<name>`): the file of that name is found once per name by `Themes` (the rule of GTK's icon
//!   lookup the old hub used, see `Themes`) and kept in `Cache.found`; it is drawn light on clear, at 5/8 of the side
//!   as the old hub's tile shows it (`project_icon`). A name with no file is the initials, as in the old hub.
//! - the pictures of the icon chooser's grid are kept here too, under the name `GRID` (drawn the whole side).
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use tiny_skia::{IntSize, Pixmap, PixmapPaint, Transform};
use rustam_tree::ImageSource;
use super::model::ProjectRow;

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

const PALETTE: [[u8; 3]; 9] = [
    [94, 129, 172], [129, 161, 115], [190, 125, 90], [150, 110, 160], [86, 148, 148],
    [176, 98, 108], [160, 140, 78], [108, 120, 170], [120, 130, 120],
];
/// The colour of the plate of a name: the same name, the same colour.
pub fn plate_color(name: &str) -> [u8; 3] {
    let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3));
    PALETTE[(hash % PALETTE.len() as u64) as usize]
}

/// The text of a node's image source for the badge of a project.
pub fn source(name: &str, icon: Option<&str>) -> ImageSource { ImageSource::Theme(format!("{name}{SEP}{}", icon.unwrap_or(""))) }
/// The name and the badge from the text of a source made by `source`; `None` for any other source text.
pub fn decode(text: &str) -> Option<(&str, Option<&str>)> {
    let (name, icon) = text.split_once(SEP)?;
    Some((name, Some(icon).filter(|i| !i.is_empty())))
}

/// What the painter draws for a badge.
pub enum Picture {
    /// A finished round picture of the badge's size (premultiplied).
    Pixels(Pixmap),
    /// A round plate of a colour; the letters are drawn over it by the painter (it owns the text drawing).
    Plate { color: [u8; 3], letters: String },
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct Key { name: String, icon: Option<String>, size: u32 }

/// The name the icon chooser's grid draws its choices under: a named badge fills the whole side there (the old hub's
/// 34 px image in a grid button), not 5/8 of it.
pub const GRID: &str = "\u{2}grid";
/// The image source of one choice of the chooser's grid (`icon:<name>` or `emoji:<value>`).
pub fn grid_source(icon: &str) -> ImageSource { source(GRID, Some(icon)) }

/// The colour a symbolic badge is drawn in (the text of the menus).
const SYMBOLIC: [u8; 3] = [super::widgets::TEXT.r, super::widgets::TEXT.g, super::widgets::TEXT.b];

/// The pictures made so far, the files found for the names, and how many files were opened to make them.
#[derive(Default)]
pub struct Cache { entries: HashMap<Key, Picture>, reads: usize, themes: Option<Themes>, found: HashMap<String, Option<PathBuf>>, symbols: super::theme_icons::Cache }
impl Cache {
    /// The pictures of the theme icons of the buttons (see `theme_icons.rs`), kept with the badges' for the painter.
    pub fn symbols(&mut self) -> &mut super::theme_icons::Cache { &mut self.symbols }
    /// A cache that looks the named badges up in `themes` (and not in the folders of the environment).
    #[cfg(test)]
    pub fn with_themes(themes: Themes) -> Self { Self { themes: Some(themes), ..Self::default() } }
    /// The picture of badge `icon` of project `name` at `size` device pixels; made now when it is not there yet.
    pub fn picture(&mut self, name: &str, icon: Option<&str>, size: u32) -> &Picture {
        let key = Key { name: name.to_owned(), icon: icon.map(str::to_owned), size };
        if !self.entries.contains_key(&key) {
            let made = self.make(name, icon, size);
            self.entries.insert(key.clone(), made);
        }
        &self.entries[&key]
    }
    /// A new model came: only the pictures of (name, badge) pairs the projects no longer have are dropped (the grid's
    /// stay: they belong to no project).
    pub fn retain(&mut self, projects: &[ProjectRow]) {
        self.entries.retain(|k, _| k.name == GRID || projects.iter().any(|p| p.name == k.name && p.icon == k.icon));
    }
    /// The file of the named badge `name`, looked up once (the themes are read at the first name asked).
    pub fn named_file(&mut self, name: &str) -> Option<PathBuf> {
        if let Some(found) = self.found.get(name) { return found.clone(); }
        let found = self.themes.get_or_insert_with(Themes::from_env).find(name);
        self.found.insert(name.to_owned(), found.clone());
        found
    }
    fn make(&mut self, name: &str, icon: Option<&str>, size: u32) -> Picture {
        let pixels = match parse(icon) {
            Icon::Emoji(value) => emoji(&value, size),
            Icon::File(path) => { self.reads += 1; file(&path, size) }
            Icon::Named(theme_name) => self.named_file(&theme_name).and_then(|path| {
                self.reads += 1;
                let side = if name == GRID { size } else { (size * 5 / 8).max(1) };
                named(&path, theme_name.ends_with("-symbolic"), side, size)
            }),
            Icon::Initials => None,
        };
        pixels.map_or_else(|| Picture::Plate { color: plate_color(name), letters: initials(name) }, Picture::Pixels)
    }
    /// How many badge files were opened (a picture read from the cache opens none).
    #[cfg(test)]
    pub fn reads(&self) -> usize { self.reads }
    #[cfg(test)]
    pub fn len(&self) -> usize { self.entries.len() }
}

/// Where the named badges are found: the old hub asked GTK (`gtk::Image::from_icon_name`), and this is GTK's lookup
/// as far as these names need it:
/// - the folders searched, in order: `$XDG_DATA_HOME/icons` (`~/.local/share/icons`), `~/.icons`, then
///   `<each of $XDG_DATA_DIRS>/icons` (`/usr/local/share/icons`, `/usr/share/icons`);
/// - the themes, in order: the theme GTK is set to (`gtk-icon-theme-name` of `gtk-4.0/settings.ini`, then of
///   `gtk-3.0/settings.ini`, in `$XDG_CONFIG_HOME`), then the themes it inherits (`Inherits=` of its `index.theme`, depth
///   first, each once), then `hicolor`, then `Adwaita` (the theme the old hub's set was checked against);
/// - in a theme: every folder of every root that holds it, the subfolders in the order of `Directories=` of the first
///   `index.theme` found; the first `<name>.svg` is the badge. Only SVG files are taken.
pub struct Themes { order: Vec<(PathBuf, Vec<String>)> }
impl Themes {
    /// The themes of this machine and of the GTK setting of this user.
    pub fn from_env() -> Self {
        let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let home = var("HOME");
        let data_home = var("XDG_DATA_HOME").or_else(|| home.as_ref().map(|h| h.join(".local/share")));
        let mut roots: Vec<PathBuf> = data_home.into_iter().map(|d| d.join("icons")).collect();
        roots.extend(home.as_ref().map(|h| h.join(".icons")));
        let dirs = std::env::var("XDG_DATA_DIRS").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        roots.extend(dirs.split(':').filter(|d| !d.is_empty()).map(|d| PathBuf::from(d).join("icons")));
        let config = var("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config")));
        let start = config.and_then(|c| ["gtk-4.0", "gtk-3.0"].iter().find_map(|v| gtk_theme(&c.join(v).join("settings.ini"))));
        Self::new(&roots, start.as_deref())
    }
    /// The themes found under `roots`, starting from the theme `start`.
    pub fn new(roots: &[PathBuf], start: Option<&str>) -> Self {
        let mut names: Vec<String> = Vec::new();
        // Depth first: a theme, then what it inherits, before the next theme it was inherited beside.
        let mut stack: VecDeque<String> = start.map(str::to_owned).into_iter().collect();
        while let Some(theme) = stack.pop_front() {
            if theme == "hicolor" || names.contains(&theme) { continue; }
            let inherits = index(roots, &theme).map(|i| i.0).unwrap_or_default();
            names.push(theme);
            for parent in inherits.into_iter().rev() { stack.push_front(parent); }
        }
        for last in ["hicolor", "Adwaita"] { if !names.iter().any(|n| n == last) { names.push(last.to_owned()); } }
        let mut order = Vec::new();
        for theme in names {
            let Some((_, dirs)) = index(roots, &theme) else { continue };
            order.extend(roots.iter().map(|r| r.join(&theme)).filter(|d| d.is_dir()).map(|d| (d, dirs.clone())));
        }
        Self { order }
    }
    /// The file of the named badge `name`, or `None`.
    pub fn find(&self, name: &str) -> Option<PathBuf> {
        if name.is_empty() || name.contains('/') { return None; }
        let file = format!("{name}.svg");
        self.order.iter().find_map(|(theme, dirs)| dirs.iter().map(|d| theme.join(d).join(&file)).find(|p| p.is_file()))
    }
}
/// `Inherits=` and `Directories=` (with `ScaledDirectories=`) of the first `index.theme` of `theme` under `roots`.
fn index(roots: &[PathBuf], theme: &str) -> Option<(Vec<String>, Vec<String>)> {
    let text = roots.iter().find_map(|r| std::fs::read_to_string(r.join(theme).join("index.theme")).ok())?;
    let list = |key: &str| -> Vec<String> {
        text.lines().filter_map(|l| l.split_once('=')).filter(|(k, _)| k.trim() == key)
            .flat_map(|(_, v)| v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect::<Vec<_>>()).collect()
    };
    let mut dirs = list("Directories");
    dirs.extend(list("ScaledDirectories").into_iter().filter(|d| !dirs.contains(d)).collect::<Vec<_>>());
    Some((list("Inherits"), dirs))
}
/// `gtk-icon-theme-name` of a GTK `settings.ini`.
fn gtk_theme(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim() == "gtk-icon-theme-name").map(|(_, v)| v.trim().to_owned()).filter(|v| !v.is_empty())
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

/// The named badge's file drawn `glyph` pixels wide in the middle of a clear square of `size`; a symbolic one is
/// drawn in one light colour (GTK colours symbolic icons with the text colour). `None` when nothing was drawn.
fn named(path: &Path, symbolic: bool, glyph: u32, size: u32) -> Option<Pixmap> {
    let mut drawn = svg(&std::fs::read(path).ok()?, glyph.min(size), false)?;
    if symbolic {
        for px in drawn.data_mut().as_chunks_mut::<4>().0 {
            let a = u32::from(px[3]);
            for (k, c) in SYMBOLIC.iter().enumerate() { px[k] = (u32::from(*c) * a / 255) as u8; }
        }
    }
    if drawn.pixels().iter().all(|p| p.alpha() == 0) { return None; }
    let mut out = Pixmap::new(size, size)?;
    let at = ((size - drawn.width()) / 2) as i32;
    out.draw_pixmap(at, at, drawn.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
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
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        let pixmap = Pixmap::decode_png(bytes).ok()?;
        Some((pixmap.width() as usize, pixmap.height() as usize, pixmap.data().to_vec()))
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        decode_jpeg(bytes)
    } else if bytes.starts_with(b"GIF8") {
        decode_other(bytes, image::ImageFormat::Gif)
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        decode_other(bytes, image::ImageFormat::WebP)
    } else if bytes.starts_with(b"BM") {
        decode_other(bytes, image::ImageFormat::Bmp)
    } else { None }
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
    /// A PNG of `w` x `h` opaque red pixels in a file of its own (named by the test), and its path.
    fn red_png(test: &str, w: u32, h: u32) -> PathBuf {
        let mut pixmap = Pixmap::new(w, h).expect("a pixmap");
        pixmap.fill(tiny_skia::Color::from_rgba8(200, 30, 30, 255));
        let path = std::env::temp_dir().join(format!("rustam-icons-{test}-{}.png", std::process::id()));
        std::fs::write(&path, pixmap.encode_png().expect("png bytes")).expect("write the test file");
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
        std::fs::remove_file(&path).expect("remove the test file");
    }
    #[test]
    fn a_file_that_is_not_there_or_not_a_picture_is_the_initials() {
        let mut cache = Cache::default();
        let Picture::Plate { letters, color } = cache.picture("dr-manhattan", Some("file:/nonexistent/rustam/none.png"), 32) else { panic!("a missing file shows the plate") };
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
        std::fs::remove_file(&path).expect("remove the test file");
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
    /// Two icon roots of a test: theme `T` (set by GTK) inherits `U`; `U` has the file in one root, `hicolor` in the other.
    fn themes(test: &str) -> (Vec<PathBuf>, PathBuf) {
        let base = std::env::temp_dir().join(format!("rustam-icons-themes-{test}-{}", std::process::id()));
        let (a, b) = (base.join("a"), base.join("b"));
        let put = |path: PathBuf, text: &str| { std::fs::create_dir_all(path.parent().unwrap()).unwrap(); std::fs::write(path, text).unwrap(); };
        put(a.join("T/index.theme"), "[Icon Theme]\nName=T\nInherits=U,hicolor\nDirectories=16/actions\n");
        put(b.join("U/index.theme"), "[Icon Theme]\nInherits=hicolor\nDirectories=scalable/places,16/places\n");
        put(b.join("U/16/places/folder-symbolic.svg"), SQUARE);
        put(b.join("hicolor/index.theme"), "[Icon Theme]\nDirectories=scalable/apps\n");
        put(b.join("hicolor/scalable/apps/folder-symbolic.svg"), SQUARE);
        put(b.join("hicolor/scalable/apps/only-here.svg"), SQUARE);
        (vec![a, b.clone()], b)
    }
    #[test]
    fn a_name_is_found_along_the_set_theme_what_it_inherits_and_hicolor() {
        let (roots, b) = themes("find");
        let t = Themes::new(&roots, Some("T"));
        assert_eq!(t.find("folder-symbolic"), Some(b.join("U/16/places/folder-symbolic.svg")), "the inherited theme comes before hicolor");
        assert_eq!(t.find("only-here"), Some(b.join("hicolor/scalable/apps/only-here.svg")));
        assert_eq!(t.find("no-such-name"), None);
        assert_eq!(t.find("../U/16/places/folder-symbolic"), None, "a name is not a path");
        assert_eq!(Themes::new(&roots, None).find("folder-symbolic"), Some(b.join("hicolor/scalable/apps/folder-symbolic.svg")), "no setting: hicolor");
    }
    #[test]
    fn a_named_badge_is_a_light_symbol_at_five_eighths_and_the_grid_draws_it_whole() {
        let (roots, _) = themes("draw");
        let mut cache = Cache::with_themes(Themes::new(&roots, Some("T")));
        let Picture::Pixels(p) = cache.picture("x", Some("icon:folder-symbolic"), 32) else { panic!("the file is drawn") };
        assert_eq!((p.width(), p.height()), (32, 32));
        // 20 px of a 16-unit square with 12 units drawn: the symbol spans about 15 px in the middle, the edges are clear.
        assert_eq!((alpha(p, 1, 16), alpha(p, 16, 1)), (0, 0));
        let middle = p.pixel(16, 16).map(|c| c.demultiply()).map(|c| (c.red(), c.green(), c.blue(), c.alpha()));
        assert_eq!(middle, Some((0xd8, 0xd8, 0xd8, 255)), "symbolic: drawn in the light text colour, not the file's dark grey");
        let Picture::Pixels(g) = cache.picture(GRID, Some("icon:folder-symbolic"), 32) else { panic!("the grid draws it") };
        assert!(alpha(g, 4, 16) > 200, "the grid's picture fills the side");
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
            assert!(cache.named_file(name).is_some(), "{name}");
            let Picture::Pixels(p) = cache.picture("x", Some(&format!("icon:{name}")), 40) else { panic!("{name} is drawn") };
            assert_eq!((p.width(), p.height()), (40, 40));
            assert!(p.pixels().iter().filter(|c| c.alpha() > 0).count() > 20, "{name}: the picture is not empty");
        }
    }
    #[test]
    fn an_svg_file_badge_is_a_circle_too() {
        let path = std::env::temp_dir().join(format!("rustam-icons-svg-{}.svg", std::process::id()));
        std::fs::write(&path, SQUARE.replace("M2 2h12v12H2z", "M0 0h16v16H0z")).unwrap();
        let mut cache = Cache::default();
        let Picture::Pixels(p) = cache.picture("x", Some(&format!("file:{}", path.display())), 32) else { panic!("the SVG is read") };
        assert_eq!((alpha(p, 0, 0), alpha(p, 16, 16)), (0, 255));
        std::fs::remove_file(&path).unwrap();
    }
}
