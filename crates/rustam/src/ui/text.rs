use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use crate::app::{Cx, Size};
use crate::panel_render::text::TextStyle;
use rustam_tree::{Color, ImageSpec, Measure, RectPx, SizePx, Span, TextSpec};
use unicode_segmentation::UnicodeSegmentation;

const CACHE_LIMIT: usize = 1024;
/// The room after a picture in the text, logical points.
const PICTURE_GAP: f32 = 4.0;

/// How a piece is drawn: its family (none: the interface font, `fonts::UI`; `fonts::Fonts` finds the file of either), size,
/// colour and weight.
pub fn style(span: &Span, opacity: f32) -> TextStyle {
    TextStyle { family: span.family.as_deref().unwrap_or(crate::fonts::UI).into(), size_px: span.size,
        colour: [span.color.r, span.color.g, span.color.b, span.color.a],
        tabular_figures: false, bold: span.weight >= 600, dpr: 1.0,
        opacity: opacity as f64 }
}

/// A laid piece: its place, the style of its span (`span`, whose own text is left empty: a piece is a word, and a copy of the
/// whole span's text in each word of a paragraph of a megabyte copied it once per word, 26.11) and its text.
#[derive(Clone)]
pub struct Piece { pub x: i32, pub y: i32, pub span: Span, pub text: String }
/// `caret`: where the text's caret stands, when it has one: the left edge of its line, its top and its height, device pixels
/// inside the text. `scroll`: how far a one-line field that keeps its caret in view (`Caret::scroll`) has its text scrolled to
/// the left, device pixels (the pieces and the caret stand where they are drawn); 0 for any other text. `selection`: the boxes
/// under the selected spans (`Caret::selection`), one per laid piece of them, a line of its text high, device pixels inside
/// the text (scrolled with it).
pub struct Lines { pub pieces: Vec<Piece>, pub size: SizePx, pub caret: Option<(i32, i32, i32)>, pub scroll: i32, pub selection: Vec<RectPx> }

fn clusters(s: &str) -> Vec<&str> {
    UnicodeSegmentation::graphemes(s, true).collect()
}

/// One line of text drawn straight on a canvas (not a tree node), shortened by the rule of `layout`'s ellipsis: whole
/// when it is `room` wide or less, else its longest start that fits with "…" after it, else "…" alone.
pub(crate) fn shorten(text: &str, room: i32, mut width: impl FnMut(&str) -> i32) -> String {
    if width(text) <= room { return text.to_owned(); }
    let mut c = clusters(text);
    while !c.is_empty() {
        c.pop();
        let cut = c.concat().trim_end().to_owned() + "…";
        if width(&cut) <= room { return cut; }
    }
    "…".into()
}

pub fn layout(spec: &TextSpec, width: Option<i32>, scale120: u32, mut measure: impl FnMut(&str, &TextStyle) -> Size) -> Lines {
    let mut pieces = Vec::new();
    let mut x = 0_i32;
    let mut y = 0_i32;
    let mut line_h = 0_i32;
    let mut max_w = 0_i32;
    let limit = width.unwrap_or(i32::MAX).max(0);
    // The caret (`TextSpec::caret`): its place is taken where the layout passes its byte; it takes no room, so the text after
    // it stands where it would stand without it. Its line is at least a line of text of its size high (an empty field).
    let caret = spec.caret;
    let caret_h = caret.map_or(0, |c| measure("Mg", &style(&Span::plain("", c.color, c.size), 1.0)).h as i32);
    let mut placed: Option<(i32, i32)> = None;
    // The caret stands here (the layout is at the byte `$b` of the span `$i`).
    macro_rules! here { ($i:expr, $b:expr) => {
        if placed.is_none() && caret.is_some_and(|c| c.span == $i && c.at == $b) { placed = Some((x, y)); line_h = line_h.max(caret_h); }
    } }
    // The first piece of each span (and the end): the selected spans' pieces are `firsts[from]..firsts[to]`.
    let mut firsts = Vec::with_capacity(spec.spans.len() + 1);
    for (i, span) in spec.spans.iter().enumerate() {
        firsts.push(pieces.len());
        here!(i, 0);
        // The span's style without its text: what each of its pieces carries.
        let span = &Span { text: String::new(), color: span.color, size: span.size, weight: span.weight, italic: span.italic, image: span.image.clone(), family: span.family.clone() };
        let text = spec.spans[i].text.as_str();
        // A picture in the text (the reader's thumbnails): a piece of its own size with no text; it goes to the next line
        // when it does not fit, and the line is as high as its highest piece. `PICTURE_GAP` follows it (the old hub's
        // thumbnail had `margin_end(4)`).
        if let Some(image) = &span.image {
            let (w, h) = (rustam_tree::logical_px(image.width, scale120), rustam_tree::logical_px(image.height, scale120));
            if spec.wrap && x > 0 && x + w > limit { max_w = max_w.max(x); x = 0; y += line_h; line_h = 0; }
            pieces.push(Piece { x, y, span: span.clone(), text: String::new() });
            x += w + rustam_tree::logical_px(PICTURE_GAP, scale120); line_h = line_h.max(h);
            continue;
        }
        let st = style(span, 1.0);
        let empty_h = measure("Mg", &st).h as i32;
        let tokens: Vec<&str> = if spec.wrap { text.split_inclusive(char::is_whitespace).collect() } else { vec![text] };
        let mut b = 0;
        for token in tokens {
            for part in token.split_inclusive('\n') {
                here!(i, b);
                let clean = part.trim_end_matches('\n');
                let first = pieces.len();
                if !clean.is_empty() { push_token(clean, span, &st, limit, spec.wrap, &mut measure, &mut pieces, &mut x, &mut y, &mut line_h, &mut max_w, empty_h); }
                // The caret inside the text just laid out (or at its end, before its new line): after the text before it.
                if placed.is_none() && let Some(c) = caret.filter(|c| c.span == i && c.at > b && c.at <= b + clean.len()) {
                    let (rel, mut o) = (c.at - b, 0);
                    for p in &pieces[first..] {
                        if rel <= o + p.text.len() { placed = Some((p.x + measure(p.text.get(..rel - o).unwrap_or(&p.text), &st).w as i32, p.y)); break; }
                        o += p.text.len();
                    }
                }
                if part.ends_with('\n') { max_w = max_w.max(x); x = 0; y += line_h.max(empty_h); line_h = 0; }
                b += part.len();
            }
        }
        here!(i, text.len());
    }
    here!(spec.spans.len(), 0);
    firsts.push(pieces.len());
    // A one-line field with the keyboard (`Caret::scroll`) is not shortened: its text scrolls so that the caret is inside its
    // width, as `gtk_text_adjust_scroll` does it: the scroll it had, held between no scroll and the end of the text (with room
    // for the caret's line after it, so that the text does not move when the caret leaves the end) at the right edge, then
    // moved only as far as brings the caret in at the edge it went past.
    let follow = caret.and_then(|c| c.scroll).filter(|_| !spec.wrap);
    let mut scroll = 0;
    if let (Some(from), Some((at, top))) = (follow, placed) {
        let room = rustam_tree::logical_px(super::caret::CARET_W, scale120).max(1);
        let far = (x.max(at) + room - limit).max(0);
        scroll = from.clamp(0, far);
        if at < scroll { scroll = at; } else if at + room > scroll.saturating_add(limit) { scroll = at + room - limit; }
        for p in &mut pieces { p.x -= scroll; }
        placed = Some((at - scroll, top));
    }
    if spec.ellipsis && !spec.wrap && x > limit && follow.is_none() {
        while let Some(alone) = pieces.last().map(|_| pieces.len() == 1) {
            let Some(last) = pieces.last_mut() else { break };
            let st = style(&last.span, 1.0);
            let ell_w = measure("…", &st).w as i32;
            if last.x + measure(&last.text, &st).w as i32 + ell_w <= limit { last.text.push('…'); break; }
            let mut c = clusters(&last.text);
            // Pango ellipsizes even when that needs more space (GTK's `gtklabel.c` `get_static_size`): the first text
            // keeps the "…" alone where not even it fits, so a label too narrow for its name says "…", not nothing.
            if c.is_empty() && alone && last.span.image.is_none() { last.text = "…".into(); break; }
            if c.is_empty() { pieces.pop(); continue; }
            c.pop(); last.text = c.concat();
        }
        x = limit;
        // The caret past the shortened text is cut off with it (a shortened line has no end to stand at).
        let end = pieces.last().map_or(0, |p| p.x + measure(p.text.trim_end_matches('…'), &style(&p.span, 1.0)).w as i32);
        placed = placed.filter(|&(cx, _)| cx <= end);
    }
    max_w = max_w.max(x);
    let h = y + line_h.max(if spec.spans.is_empty() { 0 } else { (13.0 * scale120 as f32 / 120.0).ceil() as i32 });
    centre_picture_lines(&mut pieces, &mut placed, caret_h, scale120, &mut measure);
    let selection = caret.and_then(|c| c.selection).map_or_else(Vec::new, |(from, to, _)| {
        // A shortened line has lost pieces at its end: what is left of the selected ones.
        let first = |k: usize| firsts.get(k).copied().unwrap_or(pieces.len()).min(pieces.len());
        pieces[first(from)..first(to).max(first(from))].iter().map(|p| {
            let (w, h) = match &p.span.image {
                Some(image) => (rustam_tree::logical_px(image.width, scale120), rustam_tree::logical_px(image.height, scale120)),
                None => { let st = style(&p.span, 1.0); (measure(&p.text, &st).w as i32, measure("Mg", &st).h as i32) }
            };
            RectPx { x: p.x, y: p.y, w, h }
        }).filter(|r| r.w > 0).collect()
    });
    Lines { pieces, size: SizePx { w: max_w.min(limit), h }, caret: placed.map(|(x, y)| (x, y, caret_h.max(1))), scroll, selection }
}

/// The boxes of `lines`' selection laid out with its top left at (`left`, `top`), device pixels of the window: what the painter
/// fills under the selected text.
pub fn selection_boxes(lines: &Lines, (left, top): (i32, i32)) -> impl Iterator<Item = crate::app::Rect> + '_ {
    lines.selection.iter().map(move |r| crate::app::Rect::new(left + r.x, top + r.y, left + r.x + r.w, top + r.y + r.h))
}

/// A line that holds a picture (a thumbnail of the reader's composer) is as high as its highest piece; every piece of it
/// stands at the line's middle, so the text of the line is level with the middle of the thumbnail. Other lines keep their
/// pieces at the top.
/// The caret (`caret`, `caret_h` high) on such a line stands with its text.
fn centre_picture_lines(pieces: &mut [Piece], caret: &mut Option<(i32, i32)>, caret_h: i32, scale120: u32, measure: &mut impl FnMut(&str, &TextStyle) -> Size) {
    if !pieces.iter().any(|p| p.span.image.is_some()) { return; }
    let mut start = 0;
    while start < pieces.len() {
        let y = pieces[start].y;
        let end = start + pieces[start..].iter().take_while(|p| p.y == y).count();
        let line = &mut pieces[start..end];
        if line.iter().any(|p| p.span.image.is_some()) {
            let heights: Vec<i32> = line.iter().map(|p| match &p.span.image {
                Some(image) => rustam_tree::logical_px(image.height, scale120),
                None => measure("Mg", &style(&p.span, 1.0)).h as i32,
            }).collect();
            let top = heights.iter().copied().max().unwrap_or(0);
            for (p, h) in line.iter_mut().zip(heights) { p.y += (top - h) / 2; }
            if let Some(c) = caret.as_mut().filter(|c| c.1 == y) { c.1 += (top - caret_h) / 2; }
        }
        start = end;
    }
}

#[allow(clippy::too_many_arguments)]
fn push_token(token: &str, span: &Span, style: &TextStyle, limit: i32, wrap: bool,
    measure: &mut impl FnMut(&str, &TextStyle) -> Size, pieces: &mut Vec<Piece>,
    x: &mut i32, y: &mut i32, line_h: &mut i32, max_w: &mut i32, empty_h: i32) {
    let w = measure(token, style).w as i32;
    if wrap && *x > 0 && *x + w > limit { *max_w = (*max_w).max(*x); *x = 0; *y += (*line_h).max(empty_h); *line_h = 0; }
    if wrap && w > limit {
        for c in clusters(token) {
            let cw = measure(c, style).w as i32;
            if *x > 0 && *x + cw > limit { *max_w = (*max_w).max(*x); *x = 0; *y += (*line_h).max(empty_h); *line_h = 0; }
            pieces.push(Piece { x: *x, y: *y, span: span.clone(), text: c.into() });
            *x += cw; *line_h = (*line_h).max(empty_h);
        }
    } else {
        pieces.push(Piece { x: *x, y: *y, span: span.clone(), text: token.into() });
        *x += w; *line_h = (*line_h).max(empty_h);
    }
}

/// The key of a text laid out at a width and a scale: the spans' text hashed as bytes, every other field by its `Debug` form
/// (fed to the hasher, not written out). The text of a reader's paragraph can be a megabyte: a key made by formatting the
/// whole spec escaped every character of it on every layout and every paint.
pub fn text_key(spec: &TextSpec, width: Option<i32>, scale120: u32) -> u64 {
    struct Feed<'a>(&'a mut DefaultHasher);
    impl std::fmt::Write for Feed<'_> { fn write_str(&mut self, s: &str) -> std::fmt::Result { self.0.write(s.as_bytes()); Ok(()) } }
    use std::fmt::Write as _;
    let mut h = DefaultHasher::new();
    for span in &spec.spans {
        span.text.hash(&mut h);
        let _ = write!(Feed(&mut h), "{:?}{}{}{}{:?}{:?}", span.color, span.size, span.weight, span.italic, span.image, span.family);
    }
    let _ = write!(Feed(&mut h), "{}{}{}{:?}{width:?}{scale120}", spec.wrap, spec.ellipsis, spec.selectable, spec.caret);
    h.finish()
}

/// Measurements remembered by (text, style, width, scale) (`text_key`); owned by the Ui so it
/// outlives single layouts. Oldest entries leave first once the limit is reached. `handed`: the layouts of wrapped texts made to
/// measure them, by `text_key`, for the painter to take (`LaidTexts::adopt`): a paragraph of the reader coming into the view was
/// laid out twice on the loop thread, once for its height and once for its paint (each of its words placed again).
#[derive(Default)]
pub struct MeasureCache { inner: RefCell<(HashMap<u64, SizePx>, VecDeque<u64>)>, handed: RefCell<VecDeque<(u64, Lines)>> }
/// How many measured layouts wait for the painter: more than the paragraphs one layout of the reader measures.
const HANDED_LIMIT: usize = 64;

/// The texts as the painter laid them out (`layout`), by `text_key`, with the bottom of each piece's line: owned by the Ui
/// so a paint reuses the layout of the paint before. A text that did not change is not laid out again (each of its words was
/// shaped to measure it), and a piece outside the painted area is not drawn. The entry used longest ago leaves first.
#[derive(Default)]
pub struct LaidTexts { laid: HashMap<u64, (Lines, Vec<i32>)>, order: VecDeque<u64>, #[cfg(test)] made: u64, #[cfg(test)] pub misses: Vec<String>, #[cfg(test)] pub lay_ns: u128 }
/// How many texts the painter keeps laid out: more than the leaves of one window's screen.
const LAID_LIMIT: usize = 256;
impl LaidTexts {
    /// The layout of `spec` at `width` and `scale120` (made with `lay` when it is not kept), and the bottom of each piece's line.
    pub fn get(&mut self, spec: &TextSpec, width: Option<i32>, scale120: u32, lay: impl FnOnce() -> Lines) -> &(Lines, Vec<i32>) {
        let key = text_key(spec, width, scale120);
        if self.laid.contains_key(&key) {
            // Used now: it leaves last (a text still on the screen was evicted as the oldest in a long scroll, and laid out again).
            if let Some(at) = self.order.iter().rposition(|k| *k == key) && at + 1 != self.order.len() {
                self.order.remove(at);
                self.order.push_back(key);
            }
        } else {
            if self.order.len() >= LAID_LIMIT && let Some(old) = self.order.pop_front() { self.laid.remove(&old); }
            #[cfg(test)] let at = std::time::Instant::now();
            let lines = lay();
            let bottoms = line_bottoms(&lines);
            #[cfg(test)] {
                self.made += 1;
                self.lay_ns += at.elapsed().as_nanos();
                let len: usize = spec.spans.iter().map(|s| s.text.len()).sum();
                let head: String = spec.spans.iter().flat_map(|s| s.text.chars()).take(30).collect();
                self.misses.push(format!("wrap {} w {width:?} len {len} spans {} kept {} {:?}", spec.wrap, spec.spans.len(), self.order.len(), head));
            }
            self.order.push_back(key);
            self.laid.insert(key, (lines, bottoms));
        }
        &self.laid[&key]
    }
    /// How many layouts the painter has made (a text that was kept is not counted again).
    #[cfg(test)]
    pub fn made(&self) -> u64 { self.made }
    /// Takes the layouts the measures made since the last paint (`MeasureCache::handed`): the paint draws them as they are.
    pub fn adopt(&mut self, cache: &MeasureCache) {
        for (key, lines) in cache.handed.borrow_mut().drain(..) {
            if self.laid.contains_key(&key) { continue; }
            if self.order.len() >= LAID_LIMIT && let Some(old) = self.order.pop_front() { self.laid.remove(&old); }
            let bottoms = line_bottoms(&lines);
            self.order.push_back(key);
            self.laid.insert(key, (lines, bottoms));
        }
    }
}
/// The bottom of each piece's line, device pixels inside the text: the top of the next line, the text's height for the last.
fn line_bottoms(lines: &Lines) -> Vec<i32> {
    let mut bottoms = vec![0; lines.pieces.len()];
    let (mut below, mut line) = (lines.size.h, None);
    for (i, piece) in lines.pieces.iter().enumerate().rev() {
        if line != Some(piece.y) { if let Some(y) = line { below = y; } line = Some(piece.y); }
        bottoms[i] = below.max(piece.y + 1);
    }
    bottoms
}
impl MeasureCache {
    #[cfg(test)]
    pub fn len(&self) -> usize { self.inner.borrow().0.len() }
    /// The size remembered for the text of key `key` (`text_key`), when it was measured.
    pub fn size_of(&self, key: u64) -> Option<SizePx> { self.inner.borrow().0.get(&key).copied() }
    /// The layout of the text of key `key`, made here or on a worker: its size is remembered, and a wrapped text's layout is
    /// handed to the painter (`LaidTexts::adopt`).
    pub fn put(&self, key: u64, lines: Lines, wrap: bool) {
        let measured = lines.size;
        if wrap {
            let mut handed = self.handed.borrow_mut();
            if handed.len() >= HANDED_LIMIT { handed.pop_front(); }
            handed.push_back((key, lines));
        }
        self.put_size(key, measured);
    }
    /// The size of the text of key `key`, measured here or on a worker.
    pub fn put_size(&self, key: u64, measured: SizePx) {
        let mut cache = self.inner.borrow_mut();
        if cache.0.contains_key(&key) { return; }
        if cache.1.len() >= CACHE_LIMIT && let Some(old) = cache.1.pop_front() { cache.0.remove(&old); }
        cache.1.push_back(key); cache.0.insert(key, measured);
    }
}

pub struct TextMeasure<'a> { cx: &'a Cx, cache: &'a MeasureCache }
impl<'a> TextMeasure<'a> {
    pub fn new(cx: &'a Cx, cache: &'a MeasureCache) -> Self { Self { cx, cache } }
}
impl Measure for TextMeasure<'_> {
    fn text(&self, spec: &TextSpec, max_width_px: Option<i32>, scale120: u32) -> SizePx {
        // Without a font engine every text measures empty; that must not be remembered, or the window keeps the empty
        // sizes (labels of no width, a body of one line) after the engine is there.
        if !self.cx.can_measure() { return layout(spec, max_width_px, scale120, |s, st| self.cx.measure_text(s, st)).size; }
        let key = text_key(spec, max_width_px, scale120);
        if let Some(size) = self.cache.inner.borrow().0.get(&key) { return *size; }
        let lines = layout(spec, max_width_px, scale120, |s, st| self.cx.measure_text(s, st));
        let measured = lines.size;
        self.cache.put(key, lines, spec.wrap);
        measured
    }
    fn image(&self, _spec: &ImageSpec, scale120: u32) -> SizePx { let n = (32 * scale120 / 120) as i32; SizePx { w: n, h: n } }
}

pub fn rgba(r: u8, g: u8, b: u8) -> Color { Color { r, g, b, a: 255 } }

#[cfg(test)]
mod tests {
    use super::*;
    fn stub(s: &str, _: &TextStyle) -> Size { Size { w: s.chars().count() as u32 * 8, h: 16 } }
    fn spec(value: &str, wrap: bool, ellipsis: bool) -> TextSpec { TextSpec { spans: vec![Span { text: value.into(), color: rgba(255, 255, 255), size: 13.0, weight: 400, italic: false, image: None, family: None }], wrap, ellipsis, selectable: false, caret: None } }
    #[test]
    fn the_text_of_a_line_with_a_picture_stands_at_its_middle() {
        let mut two = spec("ab ", true, false);
        let picture = rustam_tree::ImageRef { source: rustam_tree::ImageSource::Raster(1), width: 24.0, height: 36.0 };
        two.spans.push(Span { text: String::new(), image: Some(picture), ..two.spans[0].clone() });
        two.spans.push(Span { text: "cd\nnext".into(), ..two.spans[0].clone() });
        let lines = layout(&two, Some(1000), 120, stub);
        let at: Vec<(&str, i32, i32)> = lines.pieces.iter().map(|p| (p.text.as_str(), p.x, p.y)).collect();
        assert_eq!(at, [("ab ", 0, 10), ("", 24, 0), ("cd", 52, 10), ("next", 0, 36)], "36 high, the text of 16 at 10, 4 after the picture; the next line at the top");
        assert_eq!(lines.size.h, 52);
        let plain = layout(&spec("ab\ncd", true, false), Some(1000), 120, stub);
        assert_eq!(plain.pieces.iter().map(|p| p.y).collect::<Vec<_>>(), [0, 16], "a line without a picture is as it was");
    }
    /// The pieces of a wrapped paragraph carry the style of their span, not a copy of the span's whole text: a paragraph of
    /// N words copied its text N times (a pasted file of a megabyte stopped the reader for a third of a second as it came in).
    #[test]
    fn a_laid_piece_carries_its_spans_style_and_not_its_text() {
        let long = "word ".repeat(2000);
        let lines = layout(&spec(&long, true, false), Some(400), 120, stub);
        assert!(lines.pieces.len() >= 2000);
        assert!(lines.pieces.iter().all(|p| p.span.text.is_empty() && p.span.size == 13.0), "each piece keeps the style only");
        assert_eq!(lines.pieces.iter().map(|p| p.text.as_str()).collect::<String>(), long);
    }
    /// The painter's layouts leave by their last use, not by their first: a text painted at every step of a long scroll stays
    /// while the texts that came after it and went push the kept ones out (before: the first laid left first, on the screen or not).
    #[test]
    fn the_painter_keeps_the_layout_it_used_last() {
        let mut laid = LaidTexts::default();
        let lay = |spec: &TextSpec| layout(spec, Some(400), 120, stub);
        let kept = spec("on the screen", true, false);
        laid.get(&kept, Some(400), 120, || lay(&kept));
        for i in 0..LAID_LIMIT * 2 {
            let other = spec(&format!("text {i}"), true, false);
            laid.get(&other, Some(400), 120, || lay(&other));
            laid.get(&kept, Some(400), 120, || panic!("the text in use was laid out again after {i} others"));
        }
        assert!(laid.order.len() <= LAID_LIMIT);
    }
    #[test]
    fn ellipsis_preserves_graphemes_and_wraps_words() {
        let shortened = layout(&spec("a\u{301}bcdef", false, true), Some(40), 120, stub);
        let rendered: String = shortened.pieces.iter().map(|p| p.text.as_str()).collect();
        assert!(rendered.ends_with('…'));
        assert!(rendered.starts_with("a\u{301}"));
        assert!(!rendered.contains("a…"));
        let wrapped = layout(&spec("hello world", true, false), Some(50), 120, stub);
        assert!(wrapped.size.h >= 32);
        assert!(wrapped.pieces.iter().any(|p| p.y > 0));
    }
    /// A name in a place narrower than "…" (a sessions column of 90 px leaves its labels 3 px) still says "…", as Pango does.
    #[test]
    fn a_place_narrower_than_the_ellipsis_keeps_the_ellipsis_alone() {
        let cut = layout(&spec("Session 3", false, true), Some(3), 120, stub);
        assert_eq!(cut.pieces.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(), ["…"]);
        assert_eq!(cut.size.w, 3, "the label keeps the width it was given");
    }
    /// The terminal's strip "Disconnected: … Press Enter to reconnect" beside a right panel was cut at the pane's edge
    /// ("Press Er"); drawn straight on the canvas, it is shortened by the same rule as a node's text.
    #[test]
    fn a_line_drawn_on_the_canvas_is_shortened_with_an_ellipsis() {
        let w = |s: &str| s.chars().count() as i32 * 10;
        assert_eq!(shorten("Press Enter", 110, w), "Press Enter", "whole when it fits");
        assert_eq!(shorten("Press Enter", 70, w), "Press…", "the longest start with \"…\", no space before it");
        assert_eq!(shorten("Press Enter", 5, w), "…");
    }
    #[test]
    fn ellipsis_fits_width_and_wrap_height_grows_when_narrower() {
        let limit = 56;
        let cut = layout(&spec("a very long project title", false, true), Some(limit), 120, stub);
        assert!(cut.size.w <= limit);
        let last = cut.pieces.last().unwrap();
        assert!(last.x + stub(&last.text, &style(&last.span, 1.0)).w as i32 <= limit);
        let whole = layout(&spec("a very long project title", false, true), Some(1000), 120, stub);
        assert!(!whole.pieces.iter().any(|p| p.text.contains('…')));
        let wide = layout(&spec("one two three four five six", true, false), Some(200), 120, stub).size.h;
        let narrow = layout(&spec("one two three four five six", true, false), Some(60), 120, stub).size.h;
        assert!(narrow > wide);
    }
    #[test]
    fn spans_share_a_line_with_own_size_and_colour() {
        let mut two = spec("ab", false, false);
        two.spans.push(Span { text: "cd".into(), color: rgba(1, 2, 3), size: 20.0, weight: 700, italic: false, image: None, family: None });
        let l = layout(&two, None, 120, stub);
        assert_eq!(l.pieces.len(), 2);
        assert_eq!(l.pieces[1].x, 16);
        assert_eq!(l.pieces[1].span.size, 20.0);
        assert_eq!(l.pieces[1].span.color, rgba(1, 2, 3));
        assert_eq!(l.pieces[0].y, l.pieces[1].y);
    }
    /// A piece in the monospace family is measured and drawn with its own file beside pieces of the interface font: narrow
    /// and wide letters step alike there, unlike in the interface font, and the two fonts give other widths.
    #[test]
    fn a_monospace_piece_takes_its_own_file() {
        use std::{cell::RefCell, path::Path, rc::Rc};
        if !["/usr/share/fonts/TTF/DejaVuSans.ttf", "/usr/share/fonts/TTF/DejaVuSansMono.ttf"].iter().all(|f| Path::new(f).is_file()) { eprintln!("skipped: DejaVu fonts missing"); return; }
        let fonts = Rc::new(RefCell::new(crate::fonts::Fonts::new(Some("DejaVu Sans")).unwrap()));
        let cx = Cx::with_text(fonts.clone(), 120, std::time::Instant::now());
        let piece = |text: &str, family: Option<&str>| Span { family: family.map(Into::into), ..Span::plain(text, crate::ui::widgets::TEXT, 13.0) };
        let mono = Some("DejaVu Sans Mono");
        let spec = TextSpec { spans: vec![piece("iiii", None), piece("WWWW", None), piece("iiii", mono), piece("WWWW", mono)], ..TextSpec::default() };
        let lines = layout(&spec, None, 120, |s, st| cx.measure_text(s, st));
        let w: Vec<i32> = lines.pieces.windows(2).map(|p| p[1].x - p[0].x).chain([lines.size.w - lines.pieces[3].x]).collect();
        assert_ne!(w[0], w[1], "the interface font is proportional: {w:?}");
        assert_eq!(w[2], w[3], "monospace: i and W step alike: {w:?}");
        assert_ne!(w[0], w[2], "another file, other widths: {w:?}");
        assert_eq!(style(&lines.pieces[0].span, 1.0).family, crate::fonts::UI);
        // drawn: the monospace run has ink
        let st = style(&lines.pieces[2].span, 1.0);
        let mut engine = fonts.borrow_mut();
        let run = engine.shape("iiii", &st);
        let mut pixmap = tiny_skia::Pixmap::new(run.width.ceil() as u32 + 2, run.height.ceil() as u32 + 2).unwrap();
        engine.draw(&mut pixmap, &run, &st);
        assert!(pixmap.data().chunks(4).any(|p| p[3] > 0));
    }
    #[test]
    fn nothing_is_remembered_while_there_is_no_font_engine() {
        let cache = MeasureCache::default();
        TextMeasure::new(&Cx::default(), &cache).text(&spec("same", false, true), Some(100), 120);
        assert_eq!(cache.len(), 0, "the empty size of an engine-less measure must not be kept");
    }
    #[test]
    fn measure_cache_remembers_and_stays_bounded() {
        use std::{cell::RefCell, path::Path, rc::Rc};
        if !Path::new("/usr/share/fonts/TTF/DejaVuSans.ttf").is_file() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let cx = Cx::with_text(Rc::new(RefCell::new(crate::fonts::Fonts::new(Some("DejaVu Sans")).unwrap())), 120, std::time::Instant::now());
        let cache = MeasureCache::default();
        let m = TextMeasure::new(&cx, &cache);
        let one = spec("same", false, true);
        m.text(&one, Some(100), 120); m.text(&one, Some(100), 120);
        assert_eq!(cache.len(), 1);
        m.text(&one, Some(101), 120);
        assert_eq!(cache.len(), 2);
        for i in 0..CACHE_LIMIT + 50 { m.text(&spec(&format!("t{i}"), false, true), Some(100), 120); }
        assert!(cache.len() <= CACHE_LIMIT);
    }
    /// A wrapped text laid out to measure it is painted with that layout: the painter takes it and lays out nothing again (a
    /// reader's paragraph coming into the view was laid out twice on the loop thread).
    #[test]
    fn a_text_measured_is_painted_as_laid_for_the_measure() {
        use std::{cell::RefCell, path::Path, rc::Rc};
        if !Path::new("/usr/share/fonts/TTF/DejaVuSans.ttf").is_file() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let cx = Cx::with_text(Rc::new(RefCell::new(crate::fonts::Fonts::new(Some("DejaVu Sans")).unwrap())), 120, std::time::Instant::now());
        let cache = MeasureCache::default();
        let long = spec(&"many words of a long paragraph ".repeat(200), true, false);
        let size = TextMeasure::new(&cx, &cache).text(&long, Some(400), 120);
        let mut laid = LaidTexts::default();
        laid.adopt(&cache);
        let (lines, _) = laid.get(&long, Some(400), 120, || panic!("the measured text is laid out again"));
        assert_eq!((lines.size, laid.made()), (size, 0));
        // Handed over once: the measure keeps no layout for a second paint, and what waits stays bounded.
        assert!(cache.handed.borrow().is_empty());
        for i in 0..HANDED_LIMIT + 10 { TextMeasure::new(&cx, &cache).text(&spec(&format!("w{i} x"), true, false), Some(400), 120); }
        assert_eq!(cache.handed.borrow().len(), HANDED_LIMIT);
    }
}
