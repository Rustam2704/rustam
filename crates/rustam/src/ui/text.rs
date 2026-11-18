use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use crate::app::{Cx, Size};
use crate::panel_render::text::TextStyle;
use rustam_tree::{Color, ImageSpec, Measure, SizePx, Span, TextSpec};
use unicode_segmentation::UnicodeSegmentation;

const CACHE_LIMIT: usize = 1024;

/// How a piece is drawn: its family (none: the interface font, `fonts::UI`; `fonts::Fonts` finds the file of either), size,
/// colour and weight.
pub fn style(span: &Span, opacity: f32) -> TextStyle {
    TextStyle { family: span.family.as_deref().unwrap_or(crate::fonts::UI).into(), size_px: span.size,
        colour: [span.color.r, span.color.g, span.color.b, span.color.a],
        tabular_figures: false, bold: span.weight >= 600, dpr: 1.0,
        opacity: opacity as f64 }
}

#[derive(Clone)]
pub struct Piece { pub x: i32, pub y: i32, pub span: Span, pub text: String }
pub struct Lines { pub pieces: Vec<Piece>, pub size: SizePx }

fn clusters(s: &str) -> Vec<&str> {
    UnicodeSegmentation::graphemes(s, true).collect()
}

pub fn layout(spec: &TextSpec, width: Option<i32>, scale120: u32, mut measure: impl FnMut(&str, &TextStyle) -> Size) -> Lines {
    let mut pieces = Vec::new();
    let mut x = 0_i32;
    let mut y = 0_i32;
    let mut line_h = 0_i32;
    let mut max_w = 0_i32;
    let limit = width.unwrap_or(i32::MAX).max(0);
    for span in &spec.spans {
        // A picture in the text (the reader's thumbnails): a piece of its own size with no text; it goes to the next line
        // when it does not fit, and the line is as high as its highest piece.
        if let Some(image) = &span.image {
            let (w, h) = (rustam_tree::logical_px(image.width, scale120), rustam_tree::logical_px(image.height, scale120));
            if spec.wrap && x > 0 && x + w > limit { max_w = max_w.max(x); x = 0; y += line_h; line_h = 0; }
            pieces.push(Piece { x, y, span: span.clone(), text: String::new() });
            x += w; line_h = line_h.max(h);
            continue;
        }
        let st = style(span, 1.0);
        let empty_h = measure("Mg", &st).h as i32;
        let tokens: Vec<&str> = if spec.wrap { span.text.split_inclusive(char::is_whitespace).collect() } else { vec![span.text.as_str()] };
        for token in tokens {
            if token.is_empty() { continue; }
            if token.contains('\n') {
                for part in token.split_inclusive('\n') {
                    let clean = part.trim_end_matches('\n');
                    if !clean.is_empty() { push_token(clean, span, &st, limit, spec.wrap, &mut measure, &mut pieces, &mut x, &mut y, &mut line_h, &mut max_w, empty_h); }
                    if part.ends_with('\n') { max_w = max_w.max(x); x = 0; y += line_h.max(empty_h); line_h = 0; }
                }
            } else { push_token(token, span, &st, limit, spec.wrap, &mut measure, &mut pieces, &mut x, &mut y, &mut line_h, &mut max_w, empty_h); }
        }
    }
    if spec.ellipsis && !spec.wrap && x > limit {
        while let Some(last) = pieces.last_mut() {
            let st = style(&last.span, 1.0);
            let ell_w = measure("…", &st).w as i32;
            if last.x + measure(&last.text, &st).w as i32 + ell_w <= limit { last.text.push('…'); break; }
            let mut c = clusters(&last.text);
            if c.is_empty() { pieces.pop(); continue; }
            c.pop(); last.text = c.concat();
        }
        x = limit;
    }
    max_w = max_w.max(x);
    let h = y + line_h.max(if spec.spans.is_empty() { 0 } else { (13.0 * scale120 as f32 / 120.0).ceil() as i32 });
    Lines { pieces, size: SizePx { w: max_w.min(limit), h } }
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

/// Measurements remembered by (text, style, width, scale); owned by the Ui so it
/// outlives single layouts. Oldest entries leave first once the limit is reached.
#[derive(Default)]
pub struct MeasureCache { inner: RefCell<(HashMap<String, SizePx>, VecDeque<String>)> }
impl MeasureCache {
    #[cfg(test)]
    pub fn len(&self) -> usize { self.inner.borrow().0.len() }
}

pub struct TextMeasure<'a> { cx: &'a Cx, cache: &'a MeasureCache }
impl<'a> TextMeasure<'a> {
    pub fn new(cx: &'a Cx, cache: &'a MeasureCache) -> Self { Self { cx, cache } }
}
impl Measure for TextMeasure<'_> {
    fn text(&self, spec: &TextSpec, max_width_px: Option<i32>, scale120: u32) -> SizePx {
        let key = format!("{spec:?}:{max_width_px:?}:{scale120}");
        if let Some(size) = self.cache.inner.borrow().0.get(&key) { return *size; }
        let measured = layout(spec, max_width_px, scale120, |s, st| self.cx.measure_text(s, st)).size;
        let mut cache = self.cache.inner.borrow_mut();
        if cache.1.len() >= CACHE_LIMIT && let Some(old) = cache.1.pop_front() { cache.0.remove(&old); }
        cache.1.push_back(key.clone()); cache.0.insert(key, measured);
        measured
    }
    fn image(&self, _spec: &ImageSpec, scale120: u32) -> SizePx { let n = (32 * scale120 / 120) as i32; SizePx { w: n, h: n } }
}

pub fn rgba(r: u8, g: u8, b: u8) -> Color { Color { r, g, b, a: 255 } }

#[cfg(test)]
mod tests {
    use super::*;
    fn stub(s: &str, _: &TextStyle) -> Size { Size { w: s.chars().count() as u32 * 8, h: 16 } }
    fn spec(value: &str, wrap: bool, ellipsis: bool) -> TextSpec { TextSpec { spans: vec![Span { text: value.into(), color: rgba(255, 255, 255), size: 13.0, weight: 400, italic: false, image: None, family: None }], wrap, ellipsis, selectable: false } }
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
        let cx = Cx::with_text(fonts.clone(), 120);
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
    fn measure_cache_remembers_and_stays_bounded() {
        let cx = Cx::default();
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
}
