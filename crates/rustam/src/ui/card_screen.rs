//! The picture of the last screen of the shown card (a dead tab's card, `view::dead_card`): made from the journal's
//! record once per (session and stream, terminal font, scale) while that card is the shown one, and dropped when it is
//! not. The painter blends it into the node that names `SCREEN_ASSET` (`painter.rs`).

use rustam_tree::ImageSource;
use super::model::Card;
use crate::term::Look;

/// The image of the last screen in the tree: its low 32 bits; the high ones are the picture's generation
/// (`CardScreen::shown`).
pub const SCREEN_ASSET: u64 = 0x4c53_4352;
/// Whether `source` names the card's picture of the last screen, of any generation.
pub fn is_screen(source: &ImageSource) -> bool { matches!(source, ImageSource::Raster(id) if id & 0xffff_ffff == SCREEN_ASSET) }

/// What the card's picture node is made from: the picture's size in device pixels and the image source naming it.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown { pub w: u32, pub h: u32, pub source: ImageSource }

/// What the picture was made for: the card's screen and the terminal's look at the window's scale.
#[derive(Clone, PartialEq)]
struct Made { id: u64, family: String, pt_bits: u64, scale120: u32, font_scale_bits: u64 }

/// What the attempt to make the picture for a key came to.
enum Outcome {
    Picture(tiny_skia::Pixmap),
    /// The font or the picture could not be made; the same key is not tried again (the card shows no picture).
    Failed,
}

#[derive(Default)]
pub struct CardScreen {
    made: Option<(Made, Outcome)>,
    /// Counts the pictures made. The picture node names it in its image source (`shown`), so another picture (another
    /// card, a new record of the screen, another font or scale) is a change of the tree that the diff of the next rebuild
    /// marks: the node's pixels come from here, not from the tree, and without it a picture of the same size left the old
    /// one on the screen until something else repainted its rectangle.
    generation: u32,
    /// How many times a picture was tried to be made, failed tries included (the tests count them).
    pub renders: u32,
}
impl CardScreen {
    /// The picture for `card` (the shown card, if any): the outcome is kept while the key is the same, a picture is made
    /// when the key changes (a failure is kept too: it is not tried again until the key changes), dropped when there is
    /// no card or the card has no screen.
    pub fn prepare(&mut self, card: Option<&Card>, look: &Look, scale120: u32) {
        let Some(screen) = card.and_then(|c| c.screen.as_ref()) else { self.made = None; return };
        let key = Made { id: screen.id, family: look.family.clone(), pt_bits: look.pt.to_bits(), scale120, font_scale_bits: screen.font_scale.to_bits() };
        if self.made.as_ref().is_some_and(|(made, _)| *made == key) { return; }
        // The tab's own font scale (Ctrl+wheel): the card shows the screen as it was.
        let outcome = crate::term::glyphs_at(look, scale120, screen.font_scale).ok().and_then(|mut glyphs| {
            let picture = crate::term::last_screen::render(&screen.screen, &mut glyphs);
            let size = tiny_skia::IntSize::from_wh(picture.width, picture.height)?;
            // The picture is opaque, so its bytes are the same premultiplied or not.
            tiny_skia::Pixmap::from_vec(picture.rgba, size)
        }).map_or(Outcome::Failed, Outcome::Picture);
        self.made = Some((key, outcome));
        self.renders += 1;
        self.generation = self.generation.wrapping_add(1);
    }
    /// The picture's size in device pixels.
    pub fn size(&self) -> Option<(u32, u32)> { self.pixmap().map(|p| (p.width(), p.height())) }
    /// The picture's size and the image source of this picture (the asset id with its generation), when there is one.
    pub fn shown(&self) -> Option<Shown> {
        let (w, h) = self.size()?;
        Some(Shown { w, h, source: ImageSource::Raster(SCREEN_ASSET | u64::from(self.generation) << 32) })
    }
    pub fn pixmap(&self) -> Option<&tiny_skia::Pixmap> {
        match &self.made {
            Some((_, Outcome::Picture(p))) => Some(p),
            Some((_, Outcome::Failed)) | None => None,
        }
    }
}

/// The size a picture of `w` x `h` is drawn at in a room `room` wide: as it is, or scaled down to the room keeping its
/// aspect (never up).
pub fn fit(w: u32, h: u32, room: u32) -> (u32, u32) {
    if w <= room || w == 0 { return (w, h); }
    let room = room.max(1);
    (room, ((u64::from(h) * u64::from(room) + u64::from(w) / 2) / u64::from(w)).max(1) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::model::ScreenRef;
    use rustam_client::journal::LastScreen;

    fn card(bytes: &[u8]) -> Card {
        let screen = Some(ScreenRef::new("s", &LastScreen { cols: 20, rows: 3, bytes: bytes.to_vec() }));
        Card { session: "s".into(), title: "t".into(), lines: vec![], can_resume: false, no_id: true, ended: true, tip: String::new(), screen }
    }

    fn find<'a>(node: &'a rustam_tree::Node, name: &str) -> Option<&'a rustam_tree::Node> {
        if node.key == rustam_tree::Key::from_text(name) { return Some(node); }
        node.children.iter().find_map(|c| find(c, name))
    }
    fn row_with(card: Card) -> super::super::model::SessionRow {
        let mut model = super::super::model::Model::sample();
        let mut row = model.sessions.remove(model.sessions.len() - 1);
        row.card = Some(card);
        row
    }
    fn state(width: i32) -> super::super::view::ViewState {
        super::super::view::ViewState { viewport: rustam_tree::SizePx { w: width, h: 900 }, scale120: 120, ..Default::default() }
    }

    #[test]
    fn dead_screen_card_has_caption_and_picture_of_its_size_and_without_a_screen_neither() {
        use super::super::{view::dead_card, widgets::fixed};
        let with = card(b"hi");
        let row = row_with(with.clone());
        let shown = Shown { w: 640, h: 384, source: ImageSource::Raster(SCREEN_ASSET) };
        let node = dead_card(&with, &row, Some(&shown), &state(1400));
        assert!(find(&node, "dead-screen-caption").is_some());
        let picture = find(&node, "dead-screen").expect("the picture node");
        assert!(picture.size.w == fixed(640.0) && picture.size.h == fixed(384.0), "natural size");
        assert!(find(&node, "dead-scroll").is_some(), "the card scrolls");
        // Narrow room: scaled down to the width the card has, aspect kept.
        let narrow = dead_card(&with, &row, Some(&shown), &state(700));
        let picture = find(&narrow, "dead-screen").unwrap();
        let room = state(700).work_width_px() as f32 - 52.0 - 18.0;
        assert!(picture.size.w == fixed(room) && picture.size.h == fixed((384.0 * room / 640.0).round()), "scaled to the room");
        // No screen on the card, or no picture made: as before.
        let bare = Card { screen: None, ..with.clone() };
        for node in [dead_card(&bare, &row, Some(&shown), &state(1400)), dead_card(&with, &row, None, &state(1400))] {
            assert!(find(&node, "dead-screen-caption").is_none() && find(&node, "dead-screen").is_none() && find(&node, "dead-scroll").is_none());
            assert!(find(&node, "resume-tab").is_some());
        }
    }

    /// RU-112: another picture of the same size in the shown card (another record of the screen; another card is the same)
    /// changes the picture node, and the diff of the layouts marks the picture's rectangle. Before, the node named the
    /// same asset whatever the pixels, the diff saw no change and the old picture stayed on the screen.
    #[test]
    fn another_picture_of_the_same_size_changes_the_node_and_the_diff_marks_its_rectangle() {
        use super::super::view::dead_card;
        struct Letters;
        impl rustam_tree::Measure for Letters {
            fn text(&self, spec: &rustam_tree::TextSpec, max: Option<i32>, scale120: u32) -> rustam_tree::SizePx {
                super::super::text::layout(spec, max, scale120, |s, _| crate::app::Size { w: s.chars().count() as u32 * 8, h: 16 }).size
            }
            fn image(&self, _: &rustam_tree::ImageSpec, _: u32) -> rustam_tree::SizePx { rustam_tree::SizePx::default() }
        }
        let (look, mut held) = (Look::default(), CardScreen::default());
        let (first, second) = (card(b"hi"), card(b"other"));
        let row = row_with(first.clone());
        let laid_with = |shown: &Shown| {
            let node = dead_card(&first, &row, Some(shown), &state(1400));
            let laid = rustam_tree::layout(&node, rustam_tree::SizePx { w: 1400, h: 900 }, 120, &Letters, &rustam_tree::ScrollOffsets::new());
            (node, laid)
        };
        held.prepare(Some(&first), &look, 120);
        let before = held.shown().expect("the first picture");
        held.prepare(Some(&second), &look, 120);
        let after = held.shown().expect("the second picture");
        assert_eq!((before.w, before.h), (after.w, after.h), "the same size: only the pixels differ");
        assert!(is_screen(&before.source) && is_screen(&after.source), "both name the card's picture");
        assert_ne!(before.source, after.source, "a new picture is a new source");
        let ((old_node, old_laid), (new_node, new_laid)) = (laid_with(&before), laid_with(&after));
        assert_ne!(find(&old_node, "dead-screen"), find(&new_node, "dead-screen"), "the picture node changed");
        let rect = new_laid.get(rustam_tree::Key::from_text("dead-screen")).expect("the picture is laid out").rect;
        let marks = rustam_tree::diff(&old_laid, &new_laid);
        assert!(marks.iter().any(|m| m.x <= rect.x && m.y <= rect.y && m.right() >= rect.right() && m.bottom() >= rect.bottom()), "the picture's rectangle {rect:?} is marked ({marks:?})");
        // The same picture kept: the same source, nothing to mark.
        held.prepare(Some(&second), &look, 120);
        assert_eq!(held.shown(), Some(after));
    }

    #[test]
    fn dead_card_names_the_last_screen_of_its_record_and_none_without_one() {
        let sample = super::super::model::Model::sample();
        let sample_card = sample.sessions.iter().find_map(|s| s.card.as_ref()).unwrap();
        let screen = sample_card.screen.as_ref().expect("the sample card has a screen");
        assert_eq!((screen.screen.cols, screen.screen.rows), (80, 24));
        assert_ne!(ScreenRef::new("a", &screen.screen).id, ScreenRef::new("b", &screen.screen).id, "the session is part of the identity");
    }

    #[test]
    fn a_wide_picture_is_scaled_to_the_room_keeping_its_aspect_and_a_narrow_one_is_not_scaled() {
        assert_eq!(fit(800, 400, 400), (400, 200));
        assert_eq!(fit(800, 401, 400), (400, 201));
        assert_eq!(fit(300, 100, 400), (300, 100));
        assert_eq!(fit(400, 100, 400), (400, 100));
    }

    /// A tab that ended with the font scale 1.5 (Ctrl+wheel) has its picture drawn with cells 1.5 times those of a tab at 1.0
    /// (to the pixel the font rounds to), and a changed scale makes the picture again.
    #[test]
    fn the_picture_is_drawn_with_the_font_scale_the_tab_ended_with() {
        let (look, mut held) = (Look::default(), CardScreen::default());
        let plain = card(b"hi");
        let cols = u32::from(plain.screen.as_ref().unwrap().screen.cols);
        held.prepare(Some(&plain), &look, 120);
        let (w1, h1) = held.size().expect("the picture");
        let zoomed = Card { screen: plain.screen.clone().map(|s| s.with_font_scale(1.5)), ..plain.clone() };
        held.prepare(Some(&zoomed), &look, 120);
        assert_eq!(held.renders, 2, "the scale is part of the picture's key");
        let (w2, h2) = held.size().expect("the picture");
        let (cell1, cell2) = (w1 / cols, w2 / cols);
        assert!(cell2 > cell1 && cell2.abs_diff(cell1 * 3 / 2) <= 1, "cell {cell1} at 1.0, {cell2} at 1.5");
        assert!(h2 > h1, "{h1} -> {h2}");
    }

    /// A font that cannot be made (size zero here) gives no picture, and the same key is not tried again at every rebuild of
    /// the window; a changed key is tried once.
    #[test]
    fn a_failed_picture_is_remembered_under_its_key_and_tried_again_only_when_the_key_changes() {
        let (look, mut held) = (Look { pt: 0.0, ..Look::default() }, CardScreen::default());
        let shown = card(b"hi");
        for _ in 0..3 { held.prepare(Some(&shown), &look, 120); }
        assert_eq!(held.renders, 1, "a failure is kept under the key");
        assert!(held.pixmap().is_none() && held.size().is_none());
        held.prepare(Some(&shown), &look, 180);
        assert_eq!(held.renders, 2, "another scale is another key");
        held.prepare(Some(&shown), &Look::default(), 180);
        assert_eq!(held.renders, 3, "a font that works is tried and gives the picture");
        assert!(held.pixmap().is_some());
    }

    #[test]
    fn the_holder_renders_once_per_key_and_drops_the_picture_with_the_card() {
        let (look, mut held) = (Look::default(), CardScreen::default());
        let shown = card(b"\x1b[31mhi\x1b[0m");
        held.prepare(Some(&shown), &look, 120);
        assert_eq!(held.renders, 1);
        let (w, h) = held.size().expect("the picture");
        assert!(w > 0 && h > 0);
        held.prepare(Some(&shown.clone()), &look, 120);
        assert_eq!(held.renders, 1, "the same key renders nothing new");
        held.prepare(Some(&shown), &look, 180);
        assert_eq!(held.renders, 2, "another scale renders again");
        held.prepare(Some(&card(b"other")), &look, 180);
        assert_eq!(held.renders, 3, "another stream renders again");
        held.prepare(Some(&Card { screen: None, ..shown }), &look, 180);
        assert!(held.pixmap().is_none(), "a card with no screen drops it");
        held.prepare(None, &look, 180);
        assert_eq!(held.renders, 3);
    }
}
