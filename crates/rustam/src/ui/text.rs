use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use crate::app::{Cx, Size};
use crate::panel_render::text::TextStyle;
use rustam_tree::{Color, ImageSpec, Measure, RectPx, SizePx, Span, TextSpec};
use unicode_segmentation::UnicodeSegmentation;

/// The room after a picture in the text, logical points.
const PICTURE_GAP: f32 = 4.0;

/// How a piece is drawn: its family (none: the interface font, `fonts::UI`; `fonts::Fonts` finds the file of either), size,
/// colour and weight.
pub fn style(span: &Span, opacity: f32) -> TextStyle {
    TextStyle { family: span.family.as_deref().unwrap_or(crate::fonts::UI).into(), size_px: span.size,
        colour: [span.color.r, span.color.g, span.color.b, span.color.a],
        tabular_figures: false, bold: span.weight >= 600, italic: span.italic, dpr: 1.0,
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
/// when it is `room` wide or less, else its longest start that fits with "…" after it, else "…" alone. A longer start is
/// never narrower, so the start is searched by halves, as `layout`'s ellipsis: the terminal's status strip measured its
/// line once for each character it lost, on every frame it drew.
pub(crate) fn shorten(text: &str, room: i32, mut width: impl FnMut(&str) -> i32) -> String {
    if width(text) <= room { return text.to_owned(); }
    let c = clusters(text);
    let cut = |k: usize| c[..k].concat().trim_end().to_owned() + "…";
    // The whole text does not fit: the answer is the largest k < c.len() whose cut fits, if any (`hi`: none from it on).
    let (mut lo, mut hi) = (0, c.len());
    while lo < hi { let mid = (lo + hi) / 2; if width(&cut(mid)) <= room { lo = mid + 1; } else { hi = mid; } }
    lo.checked_sub(1).map_or_else(|| "…".into(), cut)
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
    // The caret stands here (the layout is at the byte `$b` of the span `$i`): before what comes next, so it is placed where
    // that next piece goes (`pending`) — at the start of the next line on screen when the text wraps there, as a text view
    // shows a caret at a soft wrap (the place after the blank where a line wraps is the next line's start, not the end of
    // the line before it). A new line or the end of the text places it where the layout stands.
    let mut pending = false;
    macro_rules! here { ($i:expr, $b:expr) => {
        if placed.is_none() && caret.is_some_and(|c| c.span == $i && c.at == $b) { pending = true; }
    } }
    macro_rules! settle { ($at:expr) => {
        if std::mem::take(&mut pending) && placed.is_none() { placed = Some($at); line_h = line_h.max(caret_h); }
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
            settle!((x, y));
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
                // A caret waiting before this text: at its first piece, where the wrap put it.
                if let Some(p) = pieces.get(first) { settle!((p.x, p.y)); }
                // The caret inside the text just laid out (or at its end before its new line; at the end of a part that goes
                // on, it is the next part's start): after the text before it.
                let inside = |at: usize| at > b && (at < b + clean.len() || (at == b + clean.len() && part.ends_with('\n')));
                if placed.is_none() && let Some(c) = caret.filter(|c| c.span == i && inside(c.at)) {
                    let (rel, mut o) = (c.at - b, 0);
                    for p in &pieces[first..] {
                        if rel <= o + p.text.len() { placed = Some((p.x + measure(p.text.get(..rel - o).unwrap_or(&p.text), &st).w as i32, p.y)); break; }
                        o += p.text.len();
                    }
                }
                if part.ends_with('\n') { settle!((x, y)); max_w = max_w.max(x); x = 0; y += line_h.max(empty_h); line_h = 0; }
                b += part.len();
            }
        }
        here!(i, text.len());
    }
    here!(spec.spans.len(), 0);
    settle!((x, y));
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
            // The longest start of the piece that fits with the "…" after it. A start is never narrower than a shorter
            // one, so it is searched by halves: a long name cut in a narrow column was measured once for each character it
            // lost, every one a new text to shape (a session's path in the project column: ~2 ms per row coming into view,
            // 26.11).
            let c = clusters(&last.text);
            let start = |k: usize| -> String { c[..k].concat() };
            let fits = |k: usize, measure: &mut dyn FnMut(&str, &TextStyle) -> Size| last.x + measure(&start(k), &st).w as i32 + ell_w <= limit;
            let found = if fits(c.len(), &mut measure) { Some(c.len()) } else {
                // fits(lo) is known false above `hi`; the answer is the largest k < c.len() that fits, if any.
                let (mut lo, mut hi) = (0, c.len());
                while lo < hi { let mid = (lo + hi) / 2; if fits(mid, &mut measure) { lo = mid + 1; } else { hi = mid; } }
                lo.checked_sub(1)
            };
            match found {
                Some(k) => { let mut kept = start(k); kept.push('…'); last.text = kept; break; }
                // Pango ellipsizes even when that needs more space (GTK's `gtklabel.c` `get_static_size`): the first text
                // keeps the "…" alone where not even it fits, so a label too narrow for its name says "…", not nothing.
                None if alone && last.span.image.is_none() => { last.text = "…".into(); break; }
                None => { pieces.pop(); }
            }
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

/// The hasher of the text keys (`text_key`): rustc's FxHash step (a rotate, a xor and a multiply per 8 bytes) with
/// murmur3's finish, so the keys spread over the maps that take them as they are (`Ids`). The text keys are made for every
/// text of every layout and paint; SipHash, the standard maps' hasher, was a twentieth of a divider's drag (p-perf, 26.11).
#[derive(Default, Clone, Copy)]
pub struct Fx(u64);
impl Fx {
    fn add(&mut self, word: u64) { self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95); }
}
impl Hasher for Fx {
    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for word in words { self.add(u64::from_le_bytes(*word)); }
        if !rest.is_empty() { let mut last = [0_u8; 8]; last[..rest.len()].copy_from_slice(rest); self.add(u64::from_le_bytes(last)); }
    }
    fn write_u8(&mut self, n: u8) { self.add(u64::from(n)); }
    fn write_u16(&mut self, n: u16) { self.add(u64::from(n)); }
    fn write_u32(&mut self, n: u32) { self.add(u64::from(n)); }
    fn write_u64(&mut self, n: u64) { self.add(n); }
    fn write_usize(&mut self, n: usize) { self.add(n as u64); }
    fn finish(&self) -> u64 {
        let mut h = self.0;
        h ^= h >> 33; h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
        h ^= h >> 33; h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
        h ^ (h >> 33)
    }
}
/// The hasher of a map whose keys are already hashes (`text_key`): the key is its own hash.
#[derive(Default, Clone, Copy)]
pub struct Id(u64);
impl Hasher for Id {
    fn write(&mut self, bytes: &[u8]) { for &b in bytes { self.0 = self.0.rotate_left(8) ^ u64::from(b); } }
    fn write_u64(&mut self, n: u64) { self.0 = n; }
    fn finish(&self) -> u64 { self.0 }
}
/// The maps keyed by `text_key`.
pub type Ids = std::hash::BuildHasherDefault<Id>;

/// The key of a text laid out at a width and a scale: every field of the spec fed to the hasher as it is (each text with its
/// length first, so that two spans cannot run into each other). The text of a reader's paragraph can be a megabyte: a key made
/// by formatting the whole spec escaped every character of it on every layout and every paint; the fields after it were still
/// written out by their `Debug` forms into SipHash on every measure (26.11).
pub fn text_key(spec: &TextSpec, width: Option<i32>, scale120: u32) -> u64 {
    fn colour(h: &mut Fx, c: Color) { h.write_u32(u32::from_le_bytes([c.r, c.g, c.b, c.a])); }
    let mut h = Fx::default();
    h.write_usize(spec.spans.len());
    for span in &spec.spans {
        h.write_usize(span.text.len());
        h.write(span.text.as_bytes());
        colour(&mut h, span.color);
        h.write_u32(span.size.to_bits());
        h.write_u32(u32::from(span.weight) << 1 | u32::from(span.italic));
        match &span.image {
            None => h.write_u8(0),
            Some(image) => {
                match &image.source {
                    rustam_tree::ImageSource::Raster(id) => { h.write_u8(1); id.hash(&mut h); }
                    rustam_tree::ImageSource::Svg(id) => { h.write_u8(2); id.hash(&mut h); }
                    rustam_tree::ImageSource::Theme(name) => { h.write_u8(3); h.write_usize(name.len()); h.write(name.as_bytes()); }
                }
                h.write_u64(u64::from(image.width.to_bits()) << 32 | u64::from(image.height.to_bits()));
            }
        }
        match &span.family { None => h.write_u8(0), Some(family) => { h.write_usize(family.len() + 1); h.write(family.as_bytes()); } }
    }
    h.write_u8(u8::from(spec.wrap) | u8::from(spec.ellipsis) << 1 | u8::from(spec.selectable) << 2);
    match spec.caret {
        None => h.write_u8(0),
        Some(c) => {
            h.write_u8(1);
            h.write_usize(c.span); h.write_usize(c.at); colour(&mut h, c.color); h.write_u32(c.size.to_bits());
            match c.scroll { None => h.write_u8(0), Some(px) => { h.write_u8(1); h.write_u32(px as u32); } }
            match c.selection { None => h.write_u8(0), Some((from, to, bg)) => { h.write_u8(1); h.write_usize(from); h.write_usize(to); colour(&mut h, bg); } }
        }
    }
    match width { None => h.write_u8(0), Some(w) => { h.write_u8(1); h.write_u32(w as u32); } }
    h.write_u32(scale120);
    h.finish()
}

/// Measured sizes by `text_key`, kept by their last use: a size asked for is moved into the generation being filled (`now`),
/// and when that one is full it becomes the one before (`before`) and the one before goes. Every text a layout asks for stays
/// while the texts asked since its last use are fewer than `GENERATION`. It was a queue of 1024 by first measure (26.11):
/// a scroll of the project list brings new rows in, and their new texts pushed out the oldest ones, which are the ones every
/// layout asks for (the window's own labels, measured first); the next layout measured those again, and pushed out more.
type Kept = Recent<u64, SizePx, GENERATION>;
/// How many sizes one generation of `Kept` holds: more than every text one layout of a full window asks for (the owner's
/// window at its project column asked for ~ 600 distinct texts per layout, 26.11).
const GENERATION: usize = 4096;
/// Values kept by their last use in two generations of `N`: a value asked for (`get`) or put is in the generation being
/// filled (`now`); when that one is full it becomes the one before (`before`) and the one before goes. So a value stays
/// while fewer than `N` others were used since its own last use, and at most `2 N` are kept. The caches of the window's
/// texts (`Kept`, `LaidTexts`, `Fonts::runs`): a queue by first use, or a clear when full, threw out the texts every frame
/// asks for (the window's own labels, met first) when new ones came, and the next frame made them again.
/// A value may have a weight (`put_weighed`: the bytes of a drawn piece, `Fonts::pictures`): a generation is also full when
/// its weights would pass `most` (`weighed`), so at most `2 most` are kept (and the one value heavier than that alone).
pub(crate) struct Recent<K, V, const N: usize, S = Ids> { now: HashMap<K, (V, usize), S>, before: HashMap<K, (V, usize), S>, weights: (usize, usize), most: usize }
impl<K, V, const N: usize, S: Default> Default for Recent<K, V, N, S> {
    fn default() -> Self { Self { now: HashMap::default(), before: HashMap::default(), weights: (0, 0), most: usize::MAX } }
}
impl<K: Hash + Eq, V, const N: usize, S: std::hash::BuildHasher + Default> Recent<K, V, N, S> {
    /// Values with weights: a generation holds `N` values and at most `most` of weight.
    pub(crate) fn weighed(most: usize) -> Self { Self { most, ..Self::default() } }
    /// The value kept for `key`, now the latest used.
    pub(crate) fn get(&mut self, key: &K) -> Option<&V> {
        if self.now.contains_key(key) { return self.now.get(key).map(|(v, _)| v); }
        let (key, (value, weight)) = self.before.remove_entry(key)?;
        self.weights.1 -= weight;
        Some(self.put_weighed(key, value, weight))
    }
    /// Keep `value` for `key` as the latest used.
    pub(crate) fn put(&mut self, key: K, value: V) -> &V { self.put_weighed(key, value, 0) }
    /// Keep `value` of weight `weight` for `key` as the latest used.
    pub(crate) fn put_weighed(&mut self, key: K, value: V, weight: usize) -> &V {
        if !self.now.contains_key(&key) && !self.now.is_empty() && (self.now.len() >= N || self.weights.0.saturating_add(weight) > self.most) {
            self.before = std::mem::take(&mut self.now);
            self.weights = (0, self.weights.0);
        }
        if let Some((_, gone)) = self.before.remove(&key) { self.weights.1 -= gone; }
        if let Some((_, old)) = self.now.get(&key) { self.weights.0 -= old; }
        self.weights.0 += weight;
        &self.now.entry(key).insert_entry((value, weight)).into_mut().0
    }
    /// The value kept for `key`, now the latest used; made with `make` when none is kept.
    pub(crate) fn get_or_put(&mut self, key: K, make: impl FnOnce() -> V) -> &V {
        if self.now.contains_key(&key) { return &self.now[&key].0; }
        let (value, weight) = self.before.remove(&key).unwrap_or_else(|| (make(), 0));
        self.weights.1 -= weight;
        self.put_weighed(key, value, weight)
    }
    pub(crate) fn contains(&self, key: &K) -> bool { self.now.contains_key(key) || self.before.contains_key(key) }
    pub(crate) fn clear(&mut self) { self.now.clear(); self.before.clear(); self.weights = (0, 0); }
    /// The weight of the values kept.
    #[cfg(test)]
    pub(crate) fn weight(&self) -> usize { self.weights.0 + self.weights.1 }
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize { self.now.len() + self.before.len() }
}

/// Measurements remembered by (text, style, width, scale) (`text_key`) and kept by their last use (`Kept`); owned by the Ui
/// so it outlives single layouts. A text that does not wrap is measured once at no width, whatever width it is asked for
/// (`TextMeasure::text`). `handed`: the layouts of wrapped texts made to measure them, by `text_key`, for the painter to
/// take (`LaidTexts::adopt`): a paragraph of the reader coming into the view was laid out twice on the loop thread, once for
/// its height and once for its paint (each of its words placed again).
#[derive(Default)]
pub struct MeasureCache { inner: RefCell<Kept>, handed: RefCell<VecDeque<(u64, Lines)>>, counts: std::cell::Cell<MeasureCounts> }
/// What the measures of one piece of work cost (the debug journal, `RUSTAM_TIMING`): how many texts were asked, how many of
/// them were not kept and were laid out, and the time those layouts took.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MeasureCounts { pub asked: u32, pub missed: u32, pub missed_ns: u64 }
impl MeasureCache {
    /// The counts since the last call, which starts them again.
    pub fn take_counts(&self) -> MeasureCounts { self.counts.take() }
    fn count(&self, missed: Option<std::time::Duration>) {
        let mut c = self.counts.get();
        c.asked += 1;
        if let Some(took) = missed { c.missed += 1; c.missed_ns += took.as_nanos() as u64; }
        self.counts.set(c);
    }
}
/// How many measured layouts wait for the painter: more than the paragraphs one layout of the reader measures.
const HANDED_LIMIT: usize = 64;

/// The texts as the painter laid them out (`layout`), by `text_key`, with the bottom of each piece's line: owned by the Ui
/// so a paint reuses the layout of the paint before. A text that did not change is not laid out again (each of its words was
/// shaped to measure it), and a piece outside the painted area is not drawn. Kept by their last use (`Recent`): a queue by
/// first layout threw out the texts every paint draws (the window's own labels) as new rows came into view.
#[derive(Default)]
pub struct LaidTexts { laid: Recent<u64, (Lines, Vec<i32>), LAID_GENERATION>, #[cfg(test)] made: u64, #[cfg(test)] pub misses: Vec<String>, #[cfg(test)] pub lay_ns: u128 }
/// How many texts one generation of the painter's layouts holds: more than the leaves of one window's screen.
const LAID_GENERATION: usize = 256;
impl LaidTexts {
    /// The layout of `spec` at `width` and `scale120` (made with `lay` when it is not kept), and the bottom of each piece's line.
    pub fn get(&mut self, spec: &TextSpec, width: Option<i32>, scale120: u32, lay: impl FnOnce() -> Lines) -> &(Lines, Vec<i32>) {
        let key = text_key(spec, width, scale120);
        #[cfg(test)] let kept = self.laid.len();
        self.laid.get_or_put(key, || {
            #[cfg(test)] let at = std::time::Instant::now();
            let lines = lay();
            let bottoms = line_bottoms(&lines);
            #[cfg(test)] {
                self.made += 1;
                self.lay_ns += at.elapsed().as_nanos();
                let len: usize = spec.spans.iter().map(|s| s.text.len()).sum();
                let head: String = spec.spans.iter().flat_map(|s| s.text.chars()).take(30).collect();
                self.misses.push(format!("wrap {} w {width:?} len {len} spans {} kept {kept} {:?}", spec.wrap, spec.spans.len(), head));
            }
            (lines, bottoms)
        })
    }
    /// How many layouts the painter has made (a text that was kept is not counted again).
    #[cfg(test)]
    pub fn made(&self) -> u64 { self.made }
    /// Takes the layouts the measures made since the last paint (`MeasureCache::handed`): the paint draws them as they are.
    pub fn adopt(&mut self, cache: &MeasureCache) {
        for (key, lines) in cache.handed.borrow_mut().drain(..) {
            if self.laid.contains(&key) { continue; }
            let bottoms = line_bottoms(&lines);
            self.laid.put(key, (lines, bottoms));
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
    pub fn len(&self) -> usize { self.inner.borrow().len() }
    /// The size remembered for the text of key `key` (`text_key`), when it was measured (a use of it: it is kept).
    pub fn size_of(&self, key: u64) -> Option<SizePx> { self.inner.borrow_mut().get(&key).copied() }
    /// The layout of the text of key `key`, made here or on a worker: its size is remembered, and a wrapped text's layout is
    /// handed to the painter (`LaidTexts::adopt`).
    pub fn put(&self, key: u64, lines: Lines, wrap: bool) {
        let measured = lines.size;
        if wrap {
            let mut handed = self.handed.borrow_mut();
            if handed.len() >= HANDED_LIMIT { handed.pop_front(); }
            handed.push_back((key, lines));
        }
        self.inner.borrow_mut().put(key, measured);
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
        // A text that does not wrap has one size at no width, and at a width the layout keeps its height and cuts its width to
        // that width (an ellipsis takes the width it is given, a scrolled field's text is as wide as its box): it is measured
        // once, not once per width a row is laid out at.
        let width = if spec.wrap { max_width_px } else { None };
        let key = text_key(spec, width, scale120);
        let cut = |size: SizePx| if spec.wrap { size } else { SizePx { w: size.w.min(max_width_px.map_or(i32::MAX, |w| w.max(0))), h: size.h } };
        let kept = self.cache.inner.borrow_mut().get(&key).copied();
        if let Some(size) = kept { self.cache.count(None); return cut(size); }
        let began = crate::timing::on().then(std::time::Instant::now);
        let lines = layout(spec, width, scale120, |s, st| self.cx.measure_text(s, st));
        let took = began.map_or_else(Default::default, |at| at.elapsed());
        self.cache.count(Some(took));
        // The journal names a text whose layout alone takes a share of a frame.
        if took.as_secs_f64() > 0.001 {
            let head: String = spec.spans.iter().flat_map(|s| s.text.chars()).take(32).collect();
            let bytes: usize = spec.spans.iter().map(|s| s.text.len()).sum();
            crate::timing::mark(format_args!("slow text {:.2} ms, {bytes} B, wrap {} width {width:?}: {head:?}", took.as_secs_f64() * 1000.0, spec.wrap));
        }
        let measured = lines.size;
        self.cache.put(key, lines, spec.wrap);
        cut(measured)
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
        for i in 0..LAID_GENERATION * 2 {
            let other = spec(&format!("text {i}"), true, false);
            laid.get(&other, Some(400), 120, || lay(&other));
            laid.get(&kept, Some(400), 120, || panic!("the text in use was laid out again after {i} others"));
        }
        assert!(laid.laid.len() <= 2 * LAID_GENERATION);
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
    /// A long text cut to a narrow place keeps its longest start that fits with the "…", found by a few measures, not one per
    /// character it loses (a session's path in the project column was measured ~300 times as a row came into view, 26.11).
    #[test]
    fn a_long_text_is_cut_with_a_few_measures() {
        let long = "/home/someone/projects/".repeat(13);
        let mut calls = 0;
        let cut = layout(&spec(&long, false, true), Some(100), 120, |s, st| { calls += 1; stub(s, st) });
        let shown: String = cut.pieces.iter().map(|p| p.text.as_str()).collect();
        // 8 px a character: 11 characters and the "…" of 8 px are the most that fit in 100
        assert_eq!(shown, format!("{}…", &long[..11]));
        assert!(calls < 30, "{calls} measures for a text of {} characters", long.len());
        for limit in [0, 7, 8, 9, 15, 16, 17, 2000] {
            let cut = layout(&spec("abcdef", false, true), Some(limit), 120, stub);
            let shown: String = cut.pieces.iter().map(|p| p.text.as_str()).collect();
            let expected = if limit >= 48 { "abcdef".to_owned() } else if limit < 16 { "…".to_owned() } else { format!("{}…", &"abcdef"[..(limit as usize - 8) / 8]) };
            assert_eq!(shown, expected, "at {limit}");
        }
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
    /// The strip's line is cut with a few measures (by halves), not one per character lost, and to the same text as the
    /// loop that took off one character at a time, at every room.
    #[test]
    fn a_line_drawn_on_the_canvas_is_cut_with_a_few_measures_to_the_same_text() {
        let line = "Disconnected: the session ended (exit 1). Press Enter to reconnect, or close the tab";
        let w = |s: &str| s.chars().map(|c| if c == ' ' { 4 } else if c.is_uppercase() { 11 } else { 8 }).sum::<i32>();
        let by_one = |room: i32| {
            if w(line) <= room { return line.to_owned(); }
            let mut c = clusters(line);
            while !c.is_empty() {
                c.pop();
                let cut = c.concat().trim_end().to_owned() + "…";
                if w(&cut) <= room { return cut; }
            }
            "…".to_owned()
        };
        for room in 0..=w(line) + 5 {
            let mut measures = 0;
            let cut = shorten(line, room, |s| { measures += 1; w(s) });
            assert_eq!(cut, by_one(room), "room {room}");
            assert!(measures <= 9, "room {room}: {measures} measures for {} characters", line.chars().count());
        }
    }
    /// A value used again and again stays kept while others come and go; one not used while a generation of others was
    /// goes; never more than two generations are kept.
    #[test]
    fn a_value_used_again_stays_kept_while_new_ones_come_and_go() {
        let mut kept: Recent<u64, u64, 8> = Recent::default();
        kept.put(0, 100);
        kept.put(1, 101);
        for i in 2..200 {
            assert_eq!(kept.get(&0), Some(&100), "after {i}");
            kept.put(i, i + 100);
            assert!(kept.len() <= 16);
        }
        assert_eq!(kept.get(&1), None, "a value not used for long went");
        assert_eq!(kept.get_or_put(0, || 7), &100, "kept: not made again");
        assert_eq!(kept.get_or_put(1, || 7), &7);
        kept.clear();
        assert_eq!(kept.len(), 0);
    }
    /// The painter's layouts: a label drawn on every paint is not laid out again while the texts of new rows come into
    /// view (by first layout, the 256th new text threw it out, and every paint after laid it out again).
    #[test]
    fn a_text_painted_on_every_frame_stays_laid_while_new_ones_come_and_go() {
        let mut laid = LaidTexts::default();
        let label = spec("Overview", false, true);
        for frame in 0..100 {
            laid.get(&label, Some(120), 120, || layout(&label, Some(120), 120, stub));
            for i in 0..20 {
                let row = spec(&format!("row {frame} {i}"), false, true);
                laid.get(&row, Some(180), 120, || layout(&row, Some(180), 120, stub));
            }
        }
        assert_eq!(laid.made(), 1 + 100 * 20, "the label was laid out once");
        assert!(laid.laid.len() <= 2 * LAID_GENERATION);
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
        let piece = |text: &str, family: Option<&str>| Span { family: family.map(Into::into), ..Span::plain(text, rustam_style::Role::Text.color(), 13.0) };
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
        let one = spec("same", true, false);
        m.text(&one, Some(100), 120); m.text(&one, Some(100), 120);
        assert_eq!(cache.len(), 1);
        m.text(&one, Some(101), 120);
        assert_eq!(cache.len(), 2, "a wrapped text is measured per width");
        for i in 0..3 * GENERATION { m.text(&spec(&format!("t{i}"), false, true), Some(100), 120); }
        assert!(cache.len() <= 2 * GENERATION);
    }
    /// A text every layout asks for stays measured however many new texts come and go (a scroll of the project list brings
    /// new rows in): it was a queue by first measure, and the window's own labels, measured first, left first and were
    /// measured again on the next layout (26.11).
    #[test]
    fn a_text_asked_for_on_every_layout_stays_measured_while_new_ones_come_and_go() {
        use std::{cell::RefCell, path::Path, rc::Rc};
        if !Path::new("/usr/share/fonts/TTF/DejaVuSans.ttf").is_file() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let cx = Cx::with_text(Rc::new(RefCell::new(crate::fonts::Fonts::new(Some("DejaVu Sans")).unwrap())), 120, std::time::Instant::now());
        let cache = MeasureCache::default();
        let m = TextMeasure::new(&cx, &cache);
        let labels: Vec<TextSpec> = (0..200).map(|i| spec(&format!("label {i}"), false, true)).collect();
        for layout in 0..40 {
            for label in &labels { m.text(label, Some(120), 120); }
            // each layout brings in the texts of new rows
            for i in 0..200 { m.text(&spec(&format!("row {layout} {i}"), false, true), Some(180), 120); }
        }
        cache.take_counts();
        for label in &labels { m.text(label, Some(120), 120); }
        assert_eq!(cache.take_counts().missed, 0, "the labels every layout asked for are all kept");
    }
    /// A text that does not wrap is laid out once, whatever widths it is asked at, and each width gets the size its own
    /// layout gives: the height of all its lines, the width cut to the one given (with or without an ellipsis).
    #[test]
    fn a_text_that_does_not_wrap_is_measured_once_for_every_width() {
        use std::{cell::RefCell, path::Path, rc::Rc};
        if !Path::new("/usr/share/fonts/TTF/DejaVuSans.ttf").is_file() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let cx = Cx::with_text(Rc::new(RefCell::new(crate::fonts::Fonts::new(Some("DejaVu Sans")).unwrap())), 120, std::time::Instant::now());
        let cache = MeasureCache::default();
        let m = TextMeasure::new(&cx, &cache);
        for (text, ellipsis) in [("a project title of some length", true), ("a project title of some length", false), ("two\nlines, the second longer", true)] {
            let one = spec(text, false, ellipsis);
            cache.take_counts();
            for w in [None, Some(-5), Some(0), Some(3), Some(40), Some(90), Some(150), Some(400)] {
                let own = layout(&one, w, 120, |s, st| cx.measure_text(s, st)).size;
                assert_eq!(m.text(&one, w, 120), own, "{text:?} at {w:?}");
            }
            assert_eq!(cache.take_counts().missed, 1, "{text:?}: laid out once");
        }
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
