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
//! The named badge (`icon:<theme name>`) has no themes behind it in this window yet: it shows the initials.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tiny_skia::{IntSize, Pixmap};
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

/// The pictures made so far, and how many files were opened to make them.
#[derive(Default)]
pub struct Cache { entries: HashMap<Key, Picture>, reads: usize }
impl Cache {
    /// The picture of badge `icon` of project `name` at `size` device pixels; made now when it is not there yet.
    pub fn picture(&mut self, name: &str, icon: Option<&str>, size: u32) -> &Picture {
        use std::collections::hash_map::Entry;
        match self.entries.entry(Key { name: name.to_owned(), icon: icon.map(str::to_owned), size }) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(v) => v.insert(make(name, icon, size, &mut self.reads)),
        }
    }
    /// A new model came: only the pictures of (name, badge) pairs the projects no longer have are dropped.
    pub fn retain(&mut self, projects: &[ProjectRow]) {
        self.entries.retain(|k, _| projects.iter().any(|p| p.name == k.name && p.icon == k.icon));
    }
    /// How many badge files were opened (a picture read from the cache opens none).
    #[cfg(test)]
    pub fn reads(&self) -> usize { self.reads }
    #[cfg(test)]
    pub fn len(&self) -> usize { self.entries.len() }
}

fn make(name: &str, icon: Option<&str>, size: u32, reads: &mut usize) -> Picture {
    let pixels = match parse(icon) {
        Icon::Emoji(value) => emoji(&value, size),
        Icon::File(path) => { *reads += 1; file(&path, size) }
        Icon::Named(_) | Icon::Initials => None,
    };
    pixels.map_or_else(|| Picture::Plate { color: plate_color(name), letters: initials(name) }, Picture::Pixels)
}

/// The main character of an emoji (a variation selector, a joiner or a keycap mark is not one), drawn in colour.
fn emoji(value: &str, size: u32) -> Option<Pixmap> {
    let main = value.chars().find(|c| !matches!(*c as u32, 0xfe00..=0xfe0f | 0x200d | 0x20e3))?;
    let picture = rustam_glyphs::color_picture(main, size)?;
    Pixmap::from_vec(picture.rgba, IntSize::from_wh(picture.size, picture.size)?)
}

/// A PNG or JPEG file as a round picture, cut from the middle like an avatar.
fn file(path: &Path, size: u32) -> Option<Pixmap> {
    let bytes = std::fs::read(path).ok()?;
    let (w, h, rgba) = decode_picture(&bytes)?;
    circle(w, h, &rgba, size)
}

/// The bytes of a PNG or a JPEG (told by their first bytes) as width, height and premultiplied RGBA; the one decoder of
/// the window's pictures (the badges, and the reader's pasted pictures and thumbnails).
pub(crate) fn decode_picture(bytes: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        let pixmap = Pixmap::decode_png(bytes).ok()?;
        Some((pixmap.width() as usize, pixmap.height() as usize, pixmap.data().to_vec()))
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        decode_jpeg(bytes)
    } else { None }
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
        let Picture::Plate { .. } = cache.picture("n", Some("icon:folder"), 32) else { panic!("a named badge shows the plate for now") };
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
}
