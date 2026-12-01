//! The window's shared field of lines (`LinesField`): a box of wrapped text held by a `rustam_edit::Editor`, where Enter
//! makes a new line, that grows with its text from `MIN_LINES` to `MAX_LINES` lines and then scrolls to keep the caret in
//! view. It is made of the window's shared pieces: the editor's keys (`overview::edit_key`), its spans with the selection,
//! the caret and the input method's preview (`overview::edit_spans_with`), the pointer of a text view (`reader::ViewPointer`)
//! and the input method's box (`caret::ime_area`). The fit is the composer's (`Composer::fit`), for any text size.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::time::Instant;
use rustam_edit::Editor;
use rustam_tree::{Behave, Caret, Color, Cursor, Edges, Fills, Key, Kind, Laid, Leaf, Measure, Node, Offset, Point, ScrollAxis, ScrollOffsets, ScrollSpec, Span, Stroke, TextSpec, logical_px};
use crate::app::{Board, Cx, ImeArea};
use crate::panel_render::text::TextStyle;
use crate::wl::input::Modifiers;
use super::caret;
use super::overview::{edit_key, edit_spans_with, offset as text_offset};
use super::reader::{CLEAR, ViewPointer, display_rows, spot_in};
use super::reader::field::editor_byte;
use super::text;
use super::widgets::{ACCENT, EDGE, MUTED, PANEL_BG, TEXT, fill, fixed, text as text_node};

/// The fewest lines the box is high, empty or not.
#[allow(dead_code)] // used by the ask panel
pub(in crate::ui) const MIN_LINES: usize = 3;
/// The most lines the box grows to; past them the text scrolls inside it.
#[allow(dead_code)] // used by the ask panel
pub(in crate::ui) const MAX_LINES: usize = 10;
/// The room between the box's edge and its text, logical points (the composer's): the text is the box's width less twice
/// `PAD_X` wide.
#[allow(dead_code)] // used by the ask panel
pub(in crate::ui) const PAD_X: f32 = 10.0;
#[allow(dead_code)] // used by the ask panel
pub(in crate::ui) const PAD_Y: f32 = 6.0;

/// The field's text leaf under its node `key`.
#[allow(dead_code)] // used by the ask panel
pub(in crate::ui) fn text_key(key: Key) -> Key { key.child_text("text") }
/// The field's own vertical scroll under its node `key`.
#[allow(dead_code)] // used by the ask panel
pub(in crate::ui) fn scroll_key(key: Key) -> Key { key.child_text("scroll") }

fn px(logical: f32, scale: u32) -> i32 { logical_px(logical, scale) }
fn logical(device: i32, scale: u32) -> f32 { device as f32 * 120.0 / scale.max(1) as f32 }
fn wrapped((spans, caret): (Vec<Span>, Option<Caret>)) -> TextSpec { TextSpec { spans, wrap: true, ellipsis: false, selectable: false, caret } }

/// A field of lines held by an editor: wrapped text, Enter makes a new line, the box grows with the text from
/// `MIN_LINES` to `MAX_LINES` lines and then scrolls to keep the caret in view.
#[allow(dead_code)] // used by the ask panel
pub(in crate::ui) struct LinesField {
    pub editor: Editor,
    /// The left button held on the field (its caret and selection are the editor's).
    pub pointer: ViewPointer,
    /// The scroll of the field's text, device pixels.
    top: i32,
    /// The editor's revision and caret when the scroll last followed the caret.
    seen: (u64, rustam_edit::Pos),
    /// The height of the box, logical points (from the last `fit`; 0 before the first).
    box_h: f32,
    /// The height of each line of the text on screen by its text, for the width, scale and size (its bits) they were measured
    /// at; only the lines of the text as it is now are kept.
    heights: ((i32, u32, u32), HashMap<u64, i32>),
}
#[allow(dead_code)] // used by the ask panel
impl LinesField {
    pub fn new(text: &str) -> Self {
        let mut editor = Editor::new();
        editor.set_text(text);
        Self { editor, pointer: ViewPointer::default(), top: 0, seen: (u64::MAX, rustam_edit::Pos::START), box_h: 0.0, heights: ((0, 0, 0), HashMap::new()) }
    }
    pub fn text(&self) -> String { self.editor.text() }
    /// The height of the box from the last `fit`, logical points.
    pub fn box_h(&self) -> f32 { self.box_h }
    /// The field's text as spans (selection, caret in `caret` colour, the preview at the caret).
    fn spans(&self, size: f32, caret: Color) -> (Vec<Span>, Option<Caret>) { let (spans, at) = edit_spans_with(&self.editor, size, caret); (spans, Some(at)) }

    /// One key. True when taken. Enter / KP_Enter: new line. Ctrl+Enter, Tab, Shift+Tab, Esc: false (the panel's). Ctrl+C /
    /// Ctrl+X: copy / cut to the clipboard. Everything else: the window's editing keys of a field of lines (`edit_key`).
    pub fn key(&mut self, keysym: u32, unshifted: u32, mods: Modifiers, typed: Option<&str>, cx: &mut Cx) -> bool {
        let e = &mut self.editor;
        match keysym {
            0xff0d | 0xff8d if mods.ctrl => false,
            0xff09 | 0xfe20 | 0xff1b => false,
            _ if mods.ctrl && unshifted == 0x63 => { if let Some(text) = e.selected_text() { cx.copy(Board::Clipboard, text); } true }
            _ if mods.ctrl && unshifted == 0x78 => { if let Some(text) = e.cut() { cx.copy(Board::Clipboard, text); } true }
            _ => edit_key(e, keysym, unshifted, mods, typed, true, cx),
        }
    }
    /// Text pasted from the board (the window's `Pasted` text): inserted at the caret (over the selection), its line ends made
    /// new lines (`\r\n` and a lone `\r` → `\n`).
    pub fn paste(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        if !text.is_empty() { self.editor.insert(&text); }
    }

    /// Fit for a text width in device pixels (the box's width less `2 × PAD_X`): the box's height, logical points, clamped to
    /// `MIN_LINES..=MAX_LINES` lines of the text plus the padding; the scroll that keeps the caret in view is written to
    /// `scroll` (the tree's scroll map) for `scroll_key(key)`. As `Composer::fit`: the whole text measured, then the text up to
    /// the caret with the preview; the scroll follows the caret only when the text or the caret moved. `size`: the text's size,
    /// the same as `node`'s.
    pub fn fit(&mut self, key: Key, width_px: i32, scale120: u32, size: f32, scroll: &mut ScrollOffsets, m: &dyn Measure) -> f32 {
        self.fit_to(key, width_px, scale120, size, None, scroll, m)
    }
    /// `fit` in a box whose height its holder gives (`box_h`, logical points, the padding in it: the draft panel's editor,
    /// as high as the panel): the text scrolls in it to keep the caret in view, a wheel turn's scroll stays.
    #[allow(clippy::too_many_arguments)]
    pub fn fit_in(&mut self, key: Key, width_px: i32, box_h: f32, scale120: u32, size: f32, scroll: &mut ScrollOffsets, m: &dyn Measure) -> f32 {
        self.fit_to(key, width_px, scale120, size, Some(box_h), scroll, m)
    }
    #[allow(clippy::too_many_arguments)]
    fn fit_to(&mut self, key: Key, width_px: i32, scale120: u32, size: f32, given: Option<f32>, scroll: &mut ScrollOffsets, m: &dyn Measure) -> f32 {
        let scale = scale120.max(1);
        let width = width_px.max(1);
        let line_h = m.text(&wrapped((vec![Span::plain("Mg", TEXT, size)], None)), Some(width), scale).h.max(1);
        // The text's height is the sum of its lines' (a line break starts a new line on screen), each line measured once for
        // this width and size and kept by its text (`heights`): a key in a draft of thousands of lines measures the line it
        // changed, not the whole text. The caret's line is measured with the preview of the input method in it.
        let text_lines = self.editor.lines();
        let caret_pos = self.editor.caret();
        let preview = self.editor.preedit().map(|(p, _)| p.to_owned());
        let measure = |line: &str| m.text(&wrapped((vec![Span::plain(line, TEXT, size)], None)), Some(width), scale).h.max(line_h);
        let for_now = (width, scale, size.to_bits());
        let kept = if self.heights.0 == for_now { std::mem::take(&mut self.heights.1) } else { HashMap::new() };
        let mut heights = HashMap::with_capacity(kept.len());
        let (mut total, mut above) = (0, 0);
        for (i, line) in text_lines.iter().enumerate() {
            let h = if i == caret_pos.line && preview.is_some() {
                let mut shown = line.clone();
                let at = text_offset(std::slice::from_ref(line), rustam_edit::Pos { line: 0, col: caret_pos.col }).min(line.len());
                shown.insert_str(at, preview.as_deref().unwrap_or(""));
                measure(&shown)
            } else {
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                line.hash(&mut hasher);
                let id = hasher.finish();
                let h = kept.get(&id).or_else(|| heights.get(&id)).copied().unwrap_or_else(|| measure(line));
                heights.insert(id, h);
                h
            };
            if i < caret_pos.line { above += h; }
            total += h;
        }
        self.heights = (for_now, heights);
        let lines = |n: usize| i32::try_from(n).unwrap_or(i32::MAX).saturating_mul(line_h);
        self.box_h = match given {
            Some(h) => h.max(logical(line_h, scale) + 2.0 * PAD_Y),
            None => logical(total.clamp(lines(MIN_LINES), lines(MAX_LINES)), scale) + 2.0 * PAD_Y,
        };
        let visible = (px(self.box_h, scale) - px(2.0 * PAD_Y, scale)).max(1);
        // The wheel scrolls the field's own scroll in the tree: the text stays where the wheel left it until the text or the
        // caret moves (then it follows the caret again, below).
        if let Some(wheeled) = scroll.get(&scroll_key(key)) { self.top = wheeled.y; }
        // The caret's bottom: the lines above it and its own line up to it.
        let line = text_lines.get(caret_pos.line).map_or("", String::as_str);
        let at = text_offset(std::slice::from_ref(&line.to_owned()), rustam_edit::Pos { line: 0, col: caret_pos.col }).min(line.len());
        let mut head = line[..at].to_string();
        if let Some(preview) = &preview { head.push_str(preview); }
        let caret = Caret { span: 1, at: 0, color: CLEAR, size, scroll: None, selection: None };
        let caret_bottom = above + m.text(&wrapped((vec![Span::plain(head, TEXT, size)], Some(caret))), Some(width), scale).h;
        let mark = (self.editor.revision(), self.editor.caret());
        if mark != self.seen {
            self.seen = mark;
            if caret_bottom - line_h < self.top { self.top = caret_bottom - line_h; }
            if caret_bottom > self.top + visible { self.top = caret_bottom - visible; }
        }
        self.top = self.top.clamp(0, (total - visible).max(0));
        scroll.insert(scroll_key(key), Offset { x: 0, y: self.top });
        self.box_h
    }

    /// The node: a stack keyed `key`, as high as the last `fit`'s box, on the panel's ground with an edge (the accent's, 2 px,
    /// while `focused`), a text cursor and clicks; the hint while the field is empty and shows no preview; the wrapped text
    /// (`text_key(key)`) in a vertical scroll of its own (`scroll_key(key)`), its caret the accent's when `focused`, clear
    /// otherwise (the preview still at its place).
    pub fn node(&self, key: Key, focused: bool, hint: &str, size: f32) -> Node {
        let mut field = Node::new(key, Kind::Stack);
        field.size.w = fill(); field.size.h = fixed(self.box_h);
        field.style.radius = 6.0;
        field.style.padding = Edges { left: PAD_X, top: PAD_Y, right: PAD_X, bottom: PAD_Y };
        field.style.fill = Some(Fills { normal: PANEL_BG, hover: None, pressed: None, disabled: None, selected: None });
        field.style.stroke = Some(Stroke { color: if focused { ACCENT } else { EDGE }, width: if focused { 2.0 } else { 1.0 } });
        field.behave = Behave { click: true, cursor: Cursor::Text, ..Behave::default() };
        if self.editor.is_empty() && self.editor.preedit().is_none() {
            let mut shown = text_node(key.child_text("hint"), hint, MUTED, size, false);
            if let Kind::Leaf(Leaf::Text(spec)) = &mut shown.kind { spec.wrap = true; }
            shown.size.w = fill();
            field.children.push(shown);
        }
        let mut body = Node::new(text_key(key), Kind::Leaf(Leaf::Text(wrapped(self.spans(size, if focused { ACCENT } else { CLEAR })))));
        body.size.w = fill();
        let mut content = Node::new(key.child_text("content"), Kind::Col);
        content.size.w = fill();
        content.children.push(body);
        let mut scroll = Node::new(scroll_key(key), Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: false }));
        scroll.size.w = fill(); scroll.size.h = fill();
        scroll.children.push(content);
        field.children.push(scroll);
        field
    }

    /// The place of the editor's joined text under the device point `point` inside the text `spec` laid out `width` wide, with
    /// the lines on screen (`reader::view_spot`, for any measure: the window's text engine or a test's).
    fn spot(&self, spec: &TextSpec, width: i32, scale: u32, measure: impl Fn(&str, &TextStyle) -> crate::app::Size + Copy, point: (i32, i32)) -> (usize, Vec<(usize, usize)>) {
        let lines = text::layout(spec, Some(width), scale.max(1), measure);
        let drawn: String = spec.spans.iter().map(|s| s.text.as_str()).collect();
        let to_editor = |at: usize| editor_byte(&self.editor, |_| false, at);
        let rows = display_rows(&drawn, &lines).into_iter().map(|(a, b)| (to_editor(a), to_editor(b))).collect();
        (to_editor(spot_in(&drawn, &lines, measure, point)), rows)
    }
    /// Mouse, as the overview's summary: a press on the field (`key` under the device point `p`) puts the caret at the place
    /// (Shift extends, two clicks select the word, three the line on screen; `logical`: the point in logical points, to count
    /// the clicks). True when the press was on the field.
    #[allow(clippy::too_many_arguments)]
    pub fn press(&mut self, root: &Node, laid: &Laid, key: Key, p: Point, logical: (f64, f64), now: Instant, shift: bool, scale120: u32, cx: &Cx) -> bool {
        self.press_by(root, laid, key, p, (logical, now, shift), scale120, |s: &str, st: &TextStyle| cx.measure_text(s, st))
    }
    #[allow(clippy::too_many_arguments)]
    fn press_by(&mut self, root: &Node, laid: &Laid, key: Key, p: Point, (logical, now, shift): ((f64, f64), Instant, bool), scale120: u32, measure: impl Fn(&str, &TextStyle) -> crate::app::Size + Copy) -> bool {
        if !rustam_tree::hit(laid, p).contains(&key) { return false; }
        let Some((spec, inner)) = caret::laid_text(root, laid, text_key(key)) else { return false };
        let (byte, rows) = self.spot(spec, inner.w, scale120, measure, (p.x - inner.x, p.y - inner.y));
        self.pointer.press(&mut self.editor, (byte, &rows), logical, now, shift);
        true
    }
    /// The pointer moved with the button held since a press on the field: the selection runs on to the unit under `p` (past
    /// the box: to the text there, and the next `fit` scrolls to the caret). True when the caret or the selection moved.
    pub fn drag(&mut self, root: &Node, laid: &Laid, key: Key, p: Point, scale120: u32, cx: &Cx) -> bool {
        self.drag_by(root, laid, key, p, scale120, |s: &str, st: &TextStyle| cx.measure_text(s, st))
    }
    fn drag_by(&mut self, root: &Node, laid: &Laid, key: Key, p: Point, scale120: u32, measure: impl Fn(&str, &TextStyle) -> crate::app::Size + Copy) -> bool {
        if !self.pointer.held() { return false; }
        let Some((spec, inner)) = caret::laid_text(root, laid, text_key(key)) else { return false };
        let (byte, rows) = self.spot(spec, inner.w, scale120, measure, (p.x - inner.x, p.y - inner.y));
        self.pointer.drag(&mut self.editor, (byte, &rows))
    }
    /// The button went up (or the window let the gesture go): the press is over; the selected text, for the caller to put on
    /// the primary selection.
    pub fn release(&mut self) -> Option<String> {
        if !self.pointer.release() { return None; }
        self.editor.selected_text().filter(|t| !t.is_empty())
    }
    /// Where the input method's box goes: at the caret of the field's text as laid out and drawn now.
    pub fn ime_area(&self, root: &Node, laid: &Laid, key: Key, scale120: u32, cx: &Cx) -> Option<ImeArea> {
        caret::ime_area(root, laid, text_key(key), scale120, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustam_edit::{Move, Pos};
    use rustam_tree::SizePx;

    fn stub(s: &str, _: &TextStyle) -> crate::app::Size { crate::app::Size { w: s.chars().count() as u32 * 8, h: 16 } }
    /// A measurer without fonts: 8 px a character, 16 a line, wrapped as the window wraps (`text::layout`).
    struct Stub;
    impl Measure for Stub {
        fn text(&self, spec: &TextSpec, width: Option<i32>, scale120: u32) -> SizePx { text::layout(spec, width, scale120, stub).size }
        fn image(&self, _: &rustam_tree::ImageSpec, _: u32) -> SizePx { SizePx { w: 0, h: 0 } }
    }
    const SIZE: f32 = 13.0;
    fn key() -> Key { Key::from_text("test-lines") }
    fn find(node: &Node, key: Key) -> Option<&Node> {
        if node.key == key { return Some(node); }
        node.children.iter().find_map(|c| find(c, key))
    }
    fn drawn(f: &LinesField) -> String {
        let node = f.node(key(), true, "Answer", SIZE);
        let Some(Node { kind: Kind::Leaf(Leaf::Text(spec)), .. }) = find(&node, text_key(key())) else { panic!("no text leaf") };
        spec.spans.iter().map(|s| s.text.as_str()).collect()
    }
    fn hinted(f: &LinesField) -> bool { find(&f.node(key(), true, "Answer", SIZE), key().child_text("hint")).is_some() }
    fn press(f: &mut LinesField, keysym: u32, mods: Modifiers, cx: &mut Cx) -> bool { f.key(keysym, keysym, mods, None, cx) }
    const CTRL: Modifiers = Modifiers { shift: false, ctrl: true, alt: false, logo: false, caps_lock: false, num_lock: false };
    const SHIFT: Modifiers = Modifiers { shift: true, ctrl: false, alt: false, logo: false, caps_lock: false, num_lock: false };

    #[test]
    fn the_box_wraps_grows_to_its_limit_and_then_follows_the_caret() {
        let mut scroll = ScrollOffsets::new();
        let mut f = LinesField::new("");
        let line = 16.0;
        assert_eq!(f.fit(key(), 40, 120, SIZE, &mut scroll, &Stub), 3.0 * line + 2.0 * PAD_Y, "empty: the fewest lines");
        f.editor.set_text("word word word word word word");
        f.fit(key(), 40, 120, SIZE, &mut scroll, &Stub);
        assert_eq!(f.box_h(), 6.0 * line + 2.0 * PAD_Y, "one line wrapped five characters wide: six lines");
        f.editor.set_text("word ".repeat(30).trim_end());
        f.editor.move_caret(Move::TextEnd, false);
        assert_eq!(f.fit(key(), 40, 120, SIZE, &mut scroll, &Stub), 10.0 * line + 2.0 * PAD_Y, "past the limit: the most lines");
        assert_eq!(f.top, 30 * 16 - 10 * 16, "the caret on the last line: the end of the text is in view");
        assert_eq!(scroll.get(&scroll_key(key())).map(|o| o.y), Some(f.top), "and the tree is told");
        f.editor.move_caret(Move::TextStart, false);
        f.fit(key(), 40, 120, SIZE, &mut scroll, &Stub);
        assert_eq!((f.top, scroll.get(&scroll_key(key())).map(|o| o.y)), (0, Some(0)), "the caret at the start: the text follows");
    }
    /// A box of a given height (the draft panel's): the text scrolls in it after the caret; a wheel turn (the tree's scroll of
    /// the field) stays where it went until the caret moves, then the caret is followed again.
    #[test]
    fn a_box_of_a_given_height_follows_the_caret_and_keeps_where_the_wheel_put_it() {
        let mut scroll = ScrollOffsets::new();
        let mut f = LinesField::new(&(0..40).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n"));
        f.editor.move_caret(Move::TextEnd, false);
        let box_h = 5.0 * 16.0 + 2.0 * PAD_Y;
        assert_eq!(f.fit_in(key(), 400, box_h, 120, SIZE, &mut scroll, &Stub), box_h, "the holder's height, not the lines'");
        assert_eq!(f.top, 40 * 16 - 5 * 16, "the caret on the last line is in view");
        scroll.insert(scroll_key(key()), rustam_tree::Offset { x: 0, y: 64 });
        f.fit_in(key(), 400, box_h, 120, SIZE, &mut scroll, &Stub);
        assert_eq!((f.top, scroll.get(&scroll_key(key())).map(|o| o.y)), (64, Some(64)), "the wheel's place stays");
        f.editor.move_caret(Move::Left, false);
        f.fit_in(key(), 400, box_h, 120, SIZE, &mut scroll, &Stub);
        assert_eq!(f.top, 40 * 16 - 5 * 16, "the caret moved: it is in view again");
    }
    /// A key in a long text measures the line it changed, the caret's head and the one line of "Mg", not the whole text
    /// (before: two layouts of the whole text at every key, 1.3 s a key in a draft of 3000 lines in a debug build); the
    /// heights are the same as the whole text's.
    #[test]
    fn a_key_in_a_long_text_measures_only_what_changed() {
        struct Counting(std::cell::Cell<usize>);
        impl Measure for Counting {
            fn text(&self, spec: &TextSpec, width: Option<i32>, scale120: u32) -> SizePx { self.0.set(self.0.get() + 1); Stub.text(spec, width, scale120) }
            fn image(&self, _: &rustam_tree::ImageSpec, _: u32) -> SizePx { SizePx { w: 0, h: 0 } }
        }
        let mut scroll = ScrollOffsets::new();
        let text = (0..3000).map(|i| format!("line {i} of a long text that wraps in a narrow box")).collect::<Vec<_>>().join("\n");
        let mut f = LinesField::new(&text);
        let m = Counting(std::cell::Cell::new(0));
        f.fit_in(key(), 200, 300.0, 120, SIZE, &mut scroll, &m);
        let whole = Stub.text(&wrapped((vec![Span::plain(text.as_str(), TEXT, SIZE)], None)), Some(200), 120).h;
        let visible = px(300.0, 120) - px(2.0 * PAD_Y, 120);
        f.editor.move_caret(Move::TextEnd, false);
        f.fit_in(key(), 200, 300.0, 120, SIZE, &mut scroll, &m);
        assert_eq!(f.top, whole - visible, "the end of the whole text is in view: the sum of the lines is the whole text's height");
        m.0.set(0);
        f.editor.insert("x");
        f.fit_in(key(), 200, 300.0, 120, SIZE, &mut scroll, &m);
        assert_eq!(m.0.get(), 3, "Mg, the changed line and the caret's head");
    }
    #[test]
    fn enter_splits_the_line_and_the_panels_keys_are_not_taken() {
        let mut cx = Cx::default();
        let mut f = LinesField::new("hello world");
        f.editor.set_caret(Pos { line: 0, col: 5 }, false);
        assert!(press(&mut f, 0xff0d, Modifiers::default(), &mut cx));
        assert_eq!((f.text().as_str(), f.editor.caret()), ("hello\n world", Pos { line: 1, col: 0 }));
        assert!(press(&mut f, 0xff8d, Modifiers::default(), &mut cx), "the keypad's Enter too");
        assert_eq!(f.editor.lines().len(), 3);
        for (keysym, mods) in [(0xff0d, CTRL), (0xff8d, CTRL), (0xff09, Modifiers::default()), (0xfe20, SHIFT), (0xff1b, Modifiers::default())] {
            assert!(!press(&mut f, keysym, mods, &mut cx), "{keysym:#x} is the panel's");
        }
        assert_eq!(f.editor.lines().len(), 3, "and changed nothing");
        f.editor.select_all();
        assert!(f.key(0x43, 0x63, CTRL, None, &mut cx));
        assert_eq!(cx.take_copies(), vec![(Board::Clipboard, "hello\n\n world".to_string())]);
    }
    #[test]
    fn up_and_down_move_between_lines_and_shift_down_selects() {
        let mut cx = Cx::default();
        let mut f = LinesField::new("one\ntwo\nthree");
        f.editor.set_caret(Pos { line: 0, col: 1 }, false);
        assert!(press(&mut f, 0xff54, Modifiers::default(), &mut cx));
        assert_eq!(f.editor.caret(), Pos { line: 1, col: 1 });
        assert!(press(&mut f, 0xff52, Modifiers::default(), &mut cx));
        assert_eq!(f.editor.caret(), Pos { line: 0, col: 1 });
        assert!(press(&mut f, 0xff54, SHIFT, &mut cx));
        assert_eq!((f.editor.caret(), f.editor.selected_text().as_deref()), (Pos { line: 1, col: 1 }, Some("ne\nt")));
    }
    #[test]
    fn the_preview_shows_at_the_caret_hides_the_hint_and_its_commit_goes_there() {
        let mut f = LinesField::new("ab\ncd");
        f.editor.set_caret(Pos { line: 0, col: 1 }, false);
        f.editor.set_preedit("при", None);
        assert_eq!(drawn(&f), "aприb\ncd", "the preview at the caret's place");
        assert!(!hinted(&f));
        f.editor.commit_preedit("привет");
        assert_eq!((f.text().as_str(), drawn(&f).as_str()), ("aприветb\ncd", "aприветb\ncd"), "inserted there, the preview gone");
        let mut empty = LinesField::new("");
        assert!(hinted(&empty), "empty: the hint");
        empty.editor.set_preedit("при", None);
        assert_eq!(drawn(&empty), "при");
        assert!(!hinted(&empty), "the preview hides the hint");
        empty.editor.commit_preedit("привет");
        assert_eq!(empty.text(), "привет");
        assert!(!hinted(&empty));
    }
    #[test]
    fn a_paste_of_two_lines_makes_two_lines_at_the_caret() {
        let mut f = LinesField::new("xy");
        f.editor.set_caret(Pos { line: 0, col: 1 }, false);
        f.paste("a\r\nb");
        assert_eq!(f.editor.lines(), ["xa".to_string(), "by".to_string()]);
        assert_eq!(f.editor.caret(), Pos { line: 1, col: 1 });
    }
    #[test]
    fn a_press_on_the_second_line_on_screen_puts_the_caret_there_and_two_select_the_word() {
        let mut scroll = ScrollOffsets::new();
        let mut f = LinesField::new("hello world again");
        // 12 characters wide: "hello world " / "again".
        f.fit(key(), 96, 120, SIZE, &mut scroll, &Stub);
        // In a column, as in a panel: the box is as high as its fit.
        let mut root = Node::new(Key::from_text("test-panel"), Kind::Col);
        root.children.push(f.node(key(), true, "Answer", SIZE));
        let laid = rustam_tree::layout(&root, SizePx { w: 96 + 2 * px(PAD_X, 120), h: 400 }, 120, &Stub, &scroll);
        let inner = laid.get(text_key(key())).unwrap().inner;
        assert_eq!(inner.w, 96);
        assert_eq!(laid.get(key()).unwrap().rect.h, 3 * 16 + 2 * px(PAD_Y, 120), "two lines on screen: the fewest lines' box");
        let t0 = Instant::now();
        let at = |col: i32, y: i32| Point { x: inner.x + 8 * col + 1, y: inner.y + y };
        assert!(f.press_by(&root, &laid, key(), at(2, 20), ((20.0, 30.0), t0, false), 120, stub));
        assert_eq!((f.editor.caret(), f.editor.selected_text()), (Pos { line: 0, col: 14 }, None), "\"ag|ain\" on the second line on screen");
        assert_eq!(f.release(), None, "nothing selected");
        let later = t0 + std::time::Duration::from_secs(2);
        for _ in 0..2 { assert!(f.press_by(&root, &laid, key(), at(8, 5), ((70.0, 10.0), later, false), 120, stub)); }
        assert_eq!(f.editor.selected_text().as_deref(), Some("world"), "two presses: the word");
        assert!(f.drag_by(&root, &laid, key(), at(2, 20), 120, stub), "a drag on goes by words");
        assert_eq!(f.release().as_deref(), Some("world again"), "the release gives the selection");
        assert!(!f.drag_by(&root, &laid, key(), at(1, 5), 120, stub), "the button is up");
        assert!(!f.press_by(&root, &laid, key(), Point { x: inner.x, y: 390 }, ((0.0, 390.0), later, false), 120, stub), "below the box: not the field's");
    }
}
