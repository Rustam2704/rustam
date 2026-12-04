//! The window's shared field of lines (`LinesField`): a box of wrapped text held by a `rustam_edit::Editor`, where Enter
//! makes a new line, that grows with its text from `MIN_LINES` to `MAX_LINES` lines and then scrolls to keep the caret in
//! view. It is made of the window's shared pieces: the editor's keys (`overview::edit_key`), its spans with the selection,
//! the caret and the input method's preview (`overview::edit_spans_in`), the pointer of a text view (`reader::ViewPointer`)
//! and the input method's box (`caret::ime_box`). The fit is the composer's (`Composer::fit`), for any text size.
//!
//! The field owns its lines on screen (`Wrap`): each line of the text laid out once at the field's width and kept by its
//! height until the editor says it changed (`Editor::splices_since`). From them the fit sums the text's height and finds the
//! lines in view; only those are drawn (with room of their height above and below, so the scroll is the whole text's), and
//! the caret's moves by lines on screen (Up, Down, Home, End, Page Up, Page Down) lay out only the lines they cross. A key
//! in a draft of thousands of lines lays out the line it changed, not the text.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Instant;
use rustam_edit::{Editor, Pos};
use rustam_tree::{Behave, Caret, Cursor, Edges, Fills, Key, Kind, Laid, Leaf, Node, Offset, Point, ScrollAxis, ScrollOffsets, ScrollSpec, Span, Stroke, TextSpec, logical_px};
use unicode_segmentation::UnicodeSegmentation;
use crate::app::{Board, Cx, ImeArea, Size};
use crate::panel_render::text::TextStyle;
use crate::wl::input::Modifiers;
use super::caret;
use super::overview::{edit_key, edit_spans_in, offset as text_offset};
use super::reader::{CLEAR, ViewPointer, display_rows, spot_in};
use super::text::{self, Lines};
use super::widgets::{fill, fixed, text as text_node};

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
/// The column (graphemes, as the editor counts) of the byte `byte` of `line`.
fn col_of(line: &str, byte: usize) -> usize { line.get(..byte).unwrap_or(line).graphemes(true).count() }
/// The byte of the column `col` of `line`.
fn byte_of(line: &str, col: usize) -> usize { line.grapheme_indices(true).nth(col).map_or(line.len(), |(i, _)| i) }
/// The tops of the lines on screen of a laid-out text (one for an empty text).
fn row_tops(lines: &Lines) -> Vec<i32> {
    let mut tops: Vec<i32> = lines.pieces.iter().map(|p| p.y).collect();
    tops.dedup();
    if tops.is_empty() { tops.push(0); }
    tops
}
/// The end of the line on screen `(a, b)` of `full` for a place `at` on it: a place at the end of a line on screen that wraps
/// (the next one starts there) shows at the next one's start, so this line's own end is before its last character (the blank
/// where it wraps), as three clicks take it (`display_line_at`).
fn before_wrap(full: &str, (a, b): (usize, usize), at: usize) -> usize {
    if at != b || b <= a || b >= full.len() || full[b..].starts_with('\n') { return at; }
    full[..b].chars().next_back().map_or(b, |c| b - c.len_utf8())
}

/// The field's text as wrapped on screen at one width, scale and size (see the module's head).
#[derive(Default)]
struct Wrap {
    /// The width (device pixels), scale and text size (its bits) the lines are laid out for.
    at: (i32, u32, u32),
    /// The height of a line of text, device pixels.
    line_h: i32,
    /// The editor's revision the heights are of.
    revision: u64,
    /// The height of each line of the text on screen; `None` while it is not laid out since it changed.
    heights: Vec<Option<i32>>,
    /// The widths of the words laid out at this size: a line laid out again measures only its new words.
    words: RefCell<HashMap<String, Size>>,
}

/// The lines of the text the field draws now (those in view, from the last fit) and the room of the lines above and below
/// them, device pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Shown { first: usize, last: usize, before: i32, after: i32 }
impl Default for Shown { fn default() -> Self { Self { first: 0, last: usize::MAX, before: 0, after: 0 } } }

/// A move of the caret by lines on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Screen { Up(usize), Down(usize), Home, End }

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
    /// The height of the text's view in the box, device pixels (from the last `fit`): Page Up and Page Down go as far.
    view_h: i32,
    wrap: Wrap,
    shown: Shown,
    /// Where on its line on screen the caret goes by Up and Down (device pixels from the text's left), with the editor's
    /// revision and caret it was kept at: any other move of the caret forgets it.
    goal: Option<(u64, Pos, i32)>,
}
#[allow(dead_code)] // used by the ask panel
impl LinesField {
    pub fn new(text: &str) -> Self {
        let mut editor = Editor::new();
        editor.set_text(text);
        Self { editor, pointer: ViewPointer::default(), top: 0, seen: (u64::MAX, rustam_edit::Pos::START), box_h: 0.0, view_h: 0, wrap: Wrap::default(), shown: Shown::default(), goal: None }
    }
    pub fn text(&self) -> String { self.editor.text() }
    /// The height of the box from the last `fit`, logical points.
    pub fn box_h(&self) -> f32 { self.box_h }

    /// One key. True when taken. Enter / KP_Enter: new line. Ctrl+Enter, Tab, Shift+Tab, Esc: false (the panel's). Ctrl+C /
    /// Ctrl+X: copy / cut to the clipboard. Up, Down, Page Up, Page Down, Home and End (Shift: selecting) go by the lines on
    /// screen once the field is fitted; Ctrl+Home and Ctrl+End to the text's start and end. Everything else: the window's
    /// editing keys of a field of lines (`edit_key`).
    pub fn key(&mut self, keysym: u32, unshifted: u32, mods: Modifiers, typed: Option<&str>, cx: &mut Cx) -> bool {
        let page = usize::try_from(self.view_h / self.wrap.line_h.max(1)).unwrap_or(1).max(1);
        let screen = match keysym {
            0xff52 => Some(Screen::Up(1)),
            0xff54 => Some(Screen::Down(1)),
            0xff55 => Some(Screen::Up(page)),
            0xff56 => Some(Screen::Down(page)),
            0xff50 if !mods.ctrl => Some(Screen::Home),
            0xff57 if !mods.ctrl => Some(Screen::End),
            _ => None,
        };
        if let Some(by) = screen.filter(|_| self.wrap.at.0 > 0) {
            self.screen_move(by, mods.shift, |s: &str, st: &TextStyle| cx.measure_text(s, st));
            return true;
        }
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

    /// `line` laid out alone at the field's width (`caret`: a caret at that byte, its place in `Lines::caret`), its words
    /// measured once (`Wrap::words`).
    fn lay(&self, line: &str, caret: Option<usize>, measure: impl Fn(&str, &TextStyle) -> Size + Copy) -> Lines {
        let (width, scale, size) = self.wrap.at;
        let size = f32::from_bits(size);
        let caret = caret.map(|at| Caret { span: 0, at, color: CLEAR, size, scroll: None, selection: None });
        let words = &self.wrap.words;
        let measured = |s: &str, st: &TextStyle| {
            if let Some(&known) = words.borrow().get(s) { return known; }
            let size = measure(s, st);
            words.borrow_mut().insert(s.to_owned(), size);
            size
        };
        text::layout(&wrapped((vec![Span::plain(line, rustam_style::Role::Text.color(), size)], caret)), Some(width), scale, measured)
    }
    /// The caret's line as drawn (the input method's preview in it), laid out: its height and the caret's place on it.
    fn lay_caret(&self, measure: impl Fn(&str, &TextStyle) -> Size + Copy) -> (i32, (i32, i32, i32)) {
        let caret = self.editor.caret();
        let mut line = self.editor.lines().get(caret.line).cloned().unwrap_or_default();
        let mut at = byte_of(&line, caret.col);
        if let Some((preview, _)) = self.editor.preedit() { line.insert_str(at, preview); at += preview.len(); }
        let laid = self.lay(&line, Some(at), measure);
        (laid.size.h.max(self.wrap.line_h), laid.caret.unwrap_or((0, 0, self.wrap.line_h)))
    }
    /// The lines are laid out for this width, scale and size and follow the editor's text: the lines it changed since (its
    /// splices) are laid out again, the others keep their height; another width or size lays out every line.
    fn sync(&mut self, width: i32, scale: u32, size: f32, measure: impl Fn(&str, &TextStyle) -> Size + Copy) {
        let at = (width, scale, size.to_bits());
        let count = self.editor.lines().len();
        if self.wrap.at != at {
            self.wrap = Wrap { at, ..Wrap::default() };
            self.wrap.line_h = self.lay("Mg", None, measure).size.h.max(1);
            self.wrap.heights = vec![None; count];
        } else if self.wrap.revision != self.editor.revision() {
            match self.editor.splices_since(self.wrap.revision) {
                Some(splices) => for s in splices {
                    let end = (s.at + s.removed).min(self.wrap.heights.len());
                    self.wrap.heights.splice(s.at.min(end)..end, std::iter::repeat_n(None, s.inserted));
                },
                None => self.wrap.heights = vec![None; count],
            }
        }
        self.wrap.revision = self.editor.revision();
        debug_assert_eq!(self.wrap.heights.len(), count, "the splices lead to the text's lines");
        if self.wrap.heights.len() != count { self.wrap.heights = vec![None; count]; }
        let line_h = self.wrap.line_h;
        for i in 0..count {
            if self.wrap.heights[i].is_none() {
                let h = self.lay(&self.editor.lines()[i], None, measure).size.h.max(line_h);
                self.wrap.heights[i] = Some(h);
            }
        }
    }

    /// Fit for a text width in device pixels (the box's width less `2 × PAD_X`): the box's height, logical points, clamped to
    /// `MIN_LINES..=MAX_LINES` lines of the text plus the padding; the scroll that keeps the caret in view is written to
    /// `scroll` (the tree's scroll map) for `scroll_key(key)`, and the lines in view are the ones `node` draws. As
    /// `Composer::fit`: the text's height is its lines' (`Wrap`), the caret's line is laid out with the preview; the scroll
    /// follows the caret only when the text or the caret moved. `size`: the text's size, the same as `node`'s.
    pub fn fit(&mut self, key: Key, width_px: i32, scale120: u32, size: f32, scroll: &mut ScrollOffsets, measure: impl Fn(&str, &TextStyle) -> Size + Copy) -> f32 {
        self.fit_to(key, width_px, scale120, size, None, scroll, measure)
    }
    /// `fit` in a box whose height its holder gives (`box_h`, logical points, the padding in it: the draft panel's editor,
    /// as high as the panel): the text scrolls in it to keep the caret in view, a wheel turn's scroll stays.
    #[allow(clippy::too_many_arguments)]
    pub fn fit_in(&mut self, key: Key, width_px: i32, box_h: f32, scale120: u32, size: f32, scroll: &mut ScrollOffsets, measure: impl Fn(&str, &TextStyle) -> Size + Copy) -> f32 {
        self.fit_to(key, width_px, scale120, size, Some(box_h), scroll, measure)
    }
    #[allow(clippy::too_many_arguments)]
    fn fit_to(&mut self, key: Key, width_px: i32, scale120: u32, size: f32, given: Option<f32>, scroll: &mut ScrollOffsets, measure: impl Fn(&str, &TextStyle) -> Size + Copy) -> f32 {
        let scale = scale120.max(1);
        self.sync(width_px.max(1), scale, size, measure);
        let line_h = self.wrap.line_h;
        let caret_line = self.editor.caret().line;
        let (caret_h, (_, caret_y, caret_line_h)) = self.lay_caret(measure);
        let heights = &self.wrap.heights;
        let h = |i: usize| if i == caret_line { caret_h } else { heights[i].unwrap_or(line_h) };
        let above: i32 = (0..caret_line).map(h).sum();
        let total: i32 = above + (caret_line..heights.len()).map(h).sum::<i32>();
        let lines = |n: usize| i32::try_from(n).unwrap_or(i32::MAX).saturating_mul(line_h);
        self.box_h = match given {
            Some(h) => h.max(logical(line_h, scale) + 2.0 * PAD_Y),
            None => logical(total.clamp(lines(MIN_LINES), lines(MAX_LINES)), scale) + 2.0 * PAD_Y,
        };
        let visible = (px(self.box_h, scale) - px(2.0 * PAD_Y, scale)).max(1);
        self.view_h = visible;
        // The wheel scrolls the field's own scroll in the tree: the text stays where the wheel left it until the text or the
        // caret moves (then it follows the caret again, below).
        if let Some(wheeled) = scroll.get(&scroll_key(key)) { self.top = wheeled.y; }
        // The caret's bottom: the lines above it and its own line down to it.
        let caret_bottom = above + caret_y + caret_line_h.max(line_h);
        let mark = (self.editor.revision(), self.editor.caret());
        if mark != self.seen {
            self.seen = mark;
            if caret_bottom - line_h < self.top { self.top = caret_bottom - line_h; }
            if caret_bottom > self.top + visible { self.top = caret_bottom - visible; }
        }
        self.top = self.top.clamp(0, (total - visible).max(0));
        scroll.insert(scroll_key(key), Offset { x: 0, y: self.top });
        // The lines in view: from the first whose bottom is below the top to the last whose top is above the bottom.
        let (mut y, mut shown) = (0, Shown { first: 0, last: 0, before: 0, after: 0 });
        let mut found = false;
        for i in 0..heights.len() {
            let bottom = y + h(i);
            if !found && (bottom > self.top || i + 1 == heights.len()) { shown.first = i; shown.before = y; found = true; }
            if found { shown.last = i; }
            y = bottom;
            if found && y >= self.top + visible { break; }
        }
        shown.after = (total - y).max(0);
        self.shown = shown;
        self.box_h
    }

    /// The node: a stack keyed `key`, as high as the last `fit`'s box, on the panel's ground with an edge (the accent's, 2 px,
    /// while `focused`), a text cursor and clicks; the hint while the field is empty and shows no preview; the wrapped text
    /// (`text_key(key)`: the lines in view, with the room of the lines above and below them) in a vertical scroll of its own
    /// (`scroll_key(key)`), its caret the accent's when `focused`, clear otherwise (the preview still at its place).
    pub fn node(&self, key: Key, focused: bool, hint: &str, size: f32) -> Node {
        let mut field = Node::new(key, Kind::Stack);
        field.size.w = fill(); field.size.h = fixed(self.box_h);
        field.style.radius = 6.0;
        field.style.padding = Edges { left: PAD_X, top: PAD_Y, right: PAD_X, bottom: PAD_Y };
        field.style.fill = Some(Fills { normal: rustam_style::Role::Panel.color(), hover: None, pressed: None, disabled: None, selected: None });
        field.style.stroke = Some(Stroke { color: if focused { rustam_style::Role::Accent.color() } else { rustam_style::Role::Edge.color() }, width: if focused { 2.0 } else { 1.0 } });
        field.behave = Behave { click: true, cursor: Cursor::Text, ..Behave::default() };
        if self.editor.is_empty() && self.editor.preedit().is_none() {
            let mut shown = text_node(key.child_text("hint"), hint, rustam_style::Role::TextMuted.color(), size, false);
            if let Kind::Leaf(Leaf::Text(spec)) = &mut shown.kind { spec.wrap = true; }
            shown.size.w = fill();
            field.children.push(shown);
        }
        let (spans, caret) = edit_spans_in(&self.editor, self.shown.first..=self.shown.last, size, if focused { rustam_style::Role::Accent.color() } else { CLEAR });
        let mut body = Node::new(text_key(key), Kind::Leaf(Leaf::Text(wrapped((spans, Some(caret))))));
        body.size.w = fill();
        let scale = self.wrap.at.1.max(1);
        let room = |name: &str, h: i32| { let mut n = Node::new(key.child_text(name), Kind::Col); n.size.w = fill(); n.size.h = fixed(logical(h, scale)); n };
        let mut content = Node::new(key.child_text("content"), Kind::Col);
        content.size.w = fill();
        content.children.push(room("before", self.shown.before));
        content.children.push(body);
        content.children.push(room("after", self.shown.after));
        let mut scroll = Node::new(scroll_key(key), Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: false }));
        scroll.size.w = fill(); scroll.size.h = fill();
        scroll.children.push(content);
        field.children.push(scroll);
        field
    }

    /// The byte of the editor's joined text that the byte `at` of the drawn text (the lines in view, the preview at the caret)
    /// stands for: a place inside the preview is the caret's.
    fn editor_byte(&self, at: usize) -> usize {
        let lines = self.editor.lines();
        let base = text_offset(lines, Pos { line: self.shown.first.min(lines.len().saturating_sub(1)), col: 0 });
        let caret = self.editor.caret();
        if !(self.shown.first..=self.shown.last).contains(&caret.line) { return base + at; }
        let c = text_offset(lines, caret) - base;
        let extra = self.editor.preedit().map_or(0, |(p, _)| p.len());
        base + if at <= c { at } else if at < c + extra { c } else { at - extra }
    }
    /// The place of the editor's joined text under the device point `point` inside the text `spec` laid out `width` wide, with
    /// the lines on screen (`reader::view_spot`, for any measure: the window's text engine or a test's). A point past the end
    /// of a line on screen that wraps is before its last character (`before_wrap`).
    fn spot(&self, spec: &TextSpec, width: i32, scale: u32, measure: impl Fn(&str, &TextStyle) -> Size + Copy, point: (i32, i32)) -> (usize, Vec<(usize, usize)>) {
        let lines = text::layout(spec, Some(width), scale.max(1), measure);
        let drawn: String = spec.spans.iter().map(|s| s.text.as_str()).collect();
        let rows = display_rows(&drawn, &lines);
        let mut at = spot_in(&drawn, &lines, measure, point);
        let row = row_tops(&lines).iter().filter(|&&top| top <= point.1).count().checked_sub(1);
        if point.1 < lines.size.h && let Some(&row) = row.and_then(|r| rows.get(r)) { at = before_wrap(&drawn, row, at); }
        let rows = rows.into_iter().map(|(a, b)| (self.editor_byte(a), self.editor_byte(b))).collect();
        (self.editor_byte(at), rows)
    }
    /// The caret goes by lines on screen (Shift: the selection goes with it), keeping its place along them (`goal`): Up and
    /// Down to the line on screen above and below (by several for a page), on the first line Up goes to the text's start and
    /// on the last Down to its end; Home and End to the start and end of the caret's line on screen.
    fn screen_move(&mut self, by: Screen, extend: bool, measure: impl Fn(&str, &TextStyle) -> Size + Copy) {
        let caret = self.editor.caret();
        let lines = self.editor.lines();
        let mut li = caret.line.min(lines.len() - 1);
        let mut laid = self.lay(&lines[li], Some(byte_of(&lines[li], caret.col)), measure);
        let (x, y, _) = laid.caret.unwrap_or((0, 0, 0));
        let mut tops = row_tops(&laid);
        let mut ri = tops.iter().rposition(|&top| top <= y).unwrap_or(0);
        let goal = match self.goal { Some((rev, at, x)) if rev == self.editor.revision() && at == caret => x, _ => x };
        let (n, down) = match by {
            Screen::Home | Screen::End => {
                let line = &lines[li];
                let row = display_rows(line, &laid).get(ri).copied().unwrap_or((0, line.len()));
                let at = if by == Screen::Home { row.0 } else { before_wrap(line, row, row.1) };
                self.editor.set_caret(Pos { line: li, col: col_of(line, at) }, extend);
                self.goal = None;
                return;
            }
            Screen::Up(n) => (n, false),
            Screen::Down(n) => (n, true),
        };
        let mut moved = 0;
        while moved < n {
            if down && ri + 1 < tops.len() { ri += 1; }
            else if !down && ri > 0 { ri -= 1; }
            else if down && li + 1 < lines.len() { li += 1; laid = self.lay(&lines[li], None, measure); tops = row_tops(&laid); ri = 0; }
            else if !down && li > 0 { li -= 1; laid = self.lay(&lines[li], None, measure); tops = row_tops(&laid); ri = tops.len() - 1; }
            else { break; }
            moved += 1;
        }
        let to = if moved == 0 {
            // No line on screen that way: the text's start or end.
            if down { Pos { line: lines.len() - 1, col: col_of(&lines[lines.len() - 1], lines[lines.len() - 1].len()) } } else { Pos::START }
        } else {
            let line = &lines[li];
            let mut at = spot_in(line, &laid, measure, (goal, tops[ri]));
            if let Some(&row) = display_rows(line, &laid).get(ri) { at = before_wrap(line, row, at); }
            Pos { line: li, col: col_of(line, at) }
        };
        self.editor.set_caret(to, extend);
        self.goal = Some((self.editor.revision(), self.editor.caret(), goal));
    }
    /// Mouse, as the overview's summary: a press on the field (`key` under the device point `p`) puts the caret at the place
    /// (Shift extends, two clicks select the word, three the line on screen; `logical`: the point in logical points, to count
    /// the clicks). True when the press was on the field.
    #[allow(clippy::too_many_arguments)]
    pub fn press(&mut self, root: &Node, laid: &Laid, key: Key, p: Point, logical: (f64, f64), now: Instant, press: impl Into<super::reader::Press>, scale120: u32, cx: &Cx) -> bool {
        self.press_by(root, laid, key, p, (logical, now, press), scale120, |s: &str, st: &TextStyle| cx.measure_text(s, st))
    }
    #[allow(clippy::too_many_arguments)]
    fn press_by(&mut self, root: &Node, laid: &Laid, key: Key, p: Point, (logical, now, press): ((f64, f64), Instant, impl Into<super::reader::Press>), scale120: u32, measure: impl Fn(&str, &TextStyle) -> Size + Copy) -> bool {
        if !rustam_tree::hit(laid, p).contains(&key) { return false; }
        let Some((spec, inner)) = caret::laid_text(root, laid, text_key(key)) else { return false };
        let (byte, rows) = self.spot(spec, inner.w, scale120, measure, (p.x - inner.x, p.y - inner.y));
        self.pointer.press(&mut self.editor, (byte, &rows), logical, now, press);
        true
    }
    /// The pointer moved with the button held since a press on the field: the selection runs on to the unit under `p` (past
    /// the box: to the text there, and the next `fit` scrolls to the caret). True when the caret or the selection moved.
    pub fn drag(&mut self, root: &Node, laid: &Laid, key: Key, p: Point, scale120: u32, cx: &Cx) -> bool {
        self.drag_by(root, laid, key, p, scale120, |s: &str, st: &TextStyle| cx.measure_text(s, st))
    }
    fn drag_by(&mut self, root: &Node, laid: &Laid, key: Key, p: Point, scale120: u32, measure: impl Fn(&str, &TextStyle) -> Size + Copy) -> bool {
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
    /// Where the input method's box goes: at the caret of the field's text as laid out now — the caret's line laid out alone
    /// (with the preview), below the lines drawn above it. None when the caret's line is not in view or the field is not laid
    /// out.
    pub fn ime_area(&self, root: &Node, laid: &Laid, key: Key, _scale120: u32, cx: &Cx) -> Option<ImeArea> {
        self.ime_area_by(root, laid, key, |s: &str, st: &TextStyle| cx.measure_text(s, st))
    }
    fn ime_area_by(&self, root: &Node, laid: &Laid, key: Key, measure: impl Fn(&str, &TextStyle) -> Size + Copy) -> Option<ImeArea> {
        let caret = self.editor.caret().line;
        if !(self.shown.first..=self.shown.last).contains(&caret) || self.wrap.at.0 == 0 { return None; }
        let (_, inner) = caret::laid_text(root, laid, text_key(key))?;
        let above: i32 = (self.shown.first..caret).map(|i| self.wrap.heights.get(i).copied().flatten().unwrap_or(self.wrap.line_h)).sum();
        let (_, (x, y, h)) = self.lay_caret(measure);
        Some(caret::ime_box(inner.x + x, inner.y + above + y, h))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use rustam_edit::{Move, Pos};
    use rustam_tree::{Measure, SizePx, SizeRule};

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
        assert_eq!(f.fit(key(), 40, 120, SIZE, &mut scroll, stub), 3.0 * line + 2.0 * PAD_Y, "empty: the fewest lines");
        f.editor.set_text("word word word word word word");
        f.fit(key(), 40, 120, SIZE, &mut scroll, stub);
        assert_eq!(f.box_h(), 6.0 * line + 2.0 * PAD_Y, "one line wrapped five characters wide: six lines");
        f.editor.set_text("word ".repeat(30).trim_end());
        f.editor.move_caret(Move::TextEnd, false);
        assert_eq!(f.fit(key(), 40, 120, SIZE, &mut scroll, stub), 10.0 * line + 2.0 * PAD_Y, "past the limit: the most lines");
        assert_eq!(f.top, 30 * 16 - 10 * 16, "the caret on the last line: the end of the text is in view");
        assert_eq!(scroll.get(&scroll_key(key())).map(|o| o.y), Some(f.top), "and the tree is told");
        f.editor.move_caret(Move::TextStart, false);
        f.fit(key(), 40, 120, SIZE, &mut scroll, stub);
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
        assert_eq!(f.fit_in(key(), 400, box_h, 120, SIZE, &mut scroll, stub), box_h, "the holder's height, not the lines'");
        assert_eq!(f.top, 40 * 16 - 5 * 16, "the caret on the last line is in view");
        scroll.insert(scroll_key(key()), rustam_tree::Offset { x: 0, y: 64 });
        f.fit_in(key(), 400, box_h, 120, SIZE, &mut scroll, stub);
        assert_eq!((f.top, scroll.get(&scroll_key(key())).map(|o| o.y)), (64, Some(64)), "the wheel's place stays");
        f.editor.move_caret(Move::Left, false);
        f.fit_in(key(), 400, box_h, 120, SIZE, &mut scroll, stub);
        assert_eq!(f.top, 40 * 16 - 5 * 16, "the caret moved: it is in view again");
    }
    /// A key in a long text lays out the line it changed and measures only its new word, not the whole text (before: two
    /// layouts of the whole text at every key, 1.3 s a key in a draft of 3000 lines in a debug build); the heights are the
    /// same as the whole text's; only the lines in view are drawn, with the room of the others around them.
    #[test]
    fn a_key_in_a_long_text_measures_only_what_changed() {
        let counted = std::cell::Cell::new(0);
        let m = |s: &str, st: &TextStyle| { counted.set(counted.get() + 1); stub(s, st) };
        let mut scroll = ScrollOffsets::new();
        let text = (0..3000).map(|i| format!("line {i} of a long text that wraps in a narrow box")).collect::<Vec<_>>().join("\n");
        let mut f = LinesField::new(&text);
        f.fit_in(key(), 200, 300.0, 120, SIZE, &mut scroll, m);
        let whole = Stub.text(&wrapped((vec![Span::plain(text.as_str(), rustam_style::Role::Text.color(), SIZE)], None)), Some(200), 120).h;
        let visible = px(300.0, 120) - px(2.0 * PAD_Y, 120);
        f.editor.move_caret(Move::TextEnd, false);
        f.fit_in(key(), 200, 300.0, 120, SIZE, &mut scroll, m);
        assert_eq!(f.top, whole - visible, "the end of the whole text is in view: the sum of the lines is the whole text's height");
        counted.set(0);
        f.editor.insert("x");
        f.fit_in(key(), 200, 300.0, 120, SIZE, &mut scroll, m);
        assert_eq!(counted.get(), 1, "the changed line's one new word, \"boxx\"");
        let shown = drawn(&f);
        assert!(shown.starts_with("line 29") && shown.ends_with("narrow boxx") && shown.lines().count() < 20, "the lines in view: {shown:?}");
        let node = f.node(key(), true, "Answer", SIZE);
        let room = |name: &str| match find(&node, key().child_text(name)).map(|n| n.size.h.rule) { Some(SizeRule::Fixed(h)) => h as i32, other => panic!("{other:?}") };
        let body = Stub.text(&wrapped((vec![Span::plain(shown.as_str(), rustam_style::Role::Text.color(), SIZE)], None)), Some(200), 120).h;
        let grown = Stub.text(&wrapped((vec![Span::plain(f.text().as_str(), rustam_style::Role::Text.color(), SIZE)], None)), Some(200), 120).h;
        assert_eq!(room("before") + body + room("after"), grown, "the room above and below and the lines drawn: the whole text's height");
    }
    /// Up and Down go by the lines on screen of a wrapped line, keeping the caret's place along them (wide characters and an
    /// empty line between); on the first line Up goes to the start, on the last Down to the end; Home and End go to the
    /// start and end of the line on screen (before the blank where it wraps), Ctrl+Home and Ctrl+End to the text's; Shift
    /// selects; Page Down goes the field's height.
    #[test]
    fn up_and_down_go_by_lines_on_screen_and_home_and_end_by_the_line_on_screen() {
        let mut cx = Cx::default();
        let mut scroll = ScrollOffsets::new();
        // 12 characters wide: "hello world " / "again" ; "" ; "日本語の文字" (6 wide characters, 8 px each in the stub).
        let mut f = LinesField::new("hello world again\n\n日本語の文字");
        f.fit(key(), 96, 120, SIZE, &mut scroll, stub);
        // `key` measures with the window's engine; the test moves by the stub.
        let mv = |f: &mut LinesField, by: Screen, shift: bool| f.screen_move(by, shift, stub);
        f.editor.set_caret(Pos { line: 0, col: 3 }, false);
        mv(&mut f, Screen::Down(1), false);
        assert_eq!(f.editor.caret(), Pos { line: 0, col: 15 }, "\"aga|in\": the second line on screen of the same line");
        mv(&mut f, Screen::Down(1), false);
        assert_eq!(f.editor.caret(), Pos { line: 1, col: 0 }, "the empty line");
        mv(&mut f, Screen::Down(1), false);
        assert_eq!(f.editor.caret(), Pos { line: 2, col: 3 }, "the place along the lines is kept over the empty line: \"日本語|\"");
        mv(&mut f, Screen::Down(1), false);
        assert_eq!(f.editor.caret(), Pos { line: 2, col: 6 }, "the last line: Down goes to the end");
        mv(&mut f, Screen::Up(1), false);
        assert_eq!(f.editor.caret(), Pos { line: 1, col: 0 });
        mv(&mut f, Screen::Up(1), true);
        assert_eq!((f.editor.caret(), f.editor.selected_text().as_deref()), (Pos { line: 0, col: 15 }, Some("in\n")), "Shift selects, at the place kept");
        mv(&mut f, Screen::Up(1), false);
        assert_eq!(f.editor.caret(), Pos { line: 0, col: 3 }, "\"hel|lo\" on the first line on screen");
        mv(&mut f, Screen::Up(1), false);
        assert_eq!(f.editor.caret(), Pos::START, "the first line: Up goes to the start");
        f.editor.set_caret(Pos { line: 0, col: 2 }, false);
        mv(&mut f, Screen::End, false);
        assert_eq!(f.editor.caret(), Pos { line: 0, col: 11 }, "End: before the blank where the line wraps");
        mv(&mut f, Screen::Down(1), false);
        assert_eq!(f.editor.caret(), Pos { line: 0, col: 17 }, "past the end of the shorter line on screen below: its end");
        mv(&mut f, Screen::Home, true);
        assert_eq!((f.editor.caret(), f.editor.selected_text().as_deref()), (Pos { line: 0, col: 12 }, Some("again")), "Shift+Home on the second line on screen: to its start");
        mv(&mut f, Screen::End, false);
        assert_eq!(f.editor.caret(), Pos { line: 0, col: 17 }, "the line's last line on screen: its end");
        assert!(press(&mut f, 0xff50, CTRL, &mut cx));
        assert_eq!(f.editor.caret(), Pos::START, "Ctrl+Home: the text's start");
        assert!(press(&mut f, 0xff57, CTRL, &mut cx));
        assert_eq!(f.editor.caret(), Pos { line: 2, col: 6 }, "Ctrl+End: the text's end");
        // A page: the field of twenty lines is as high as the most lines; Page Down from the top goes that many lines on screen.
        let mut long = LinesField::new(&(0..20).map(|i| format!("l{i}")).collect::<Vec<_>>().join("\n"));
        long.fit(key(), 96, 120, SIZE, &mut scroll, stub);
        long.editor.set_caret(Pos::START, false);
        long.screen_move(Screen::Down(long.view_h as usize / 16), false, stub);
        assert_eq!(long.editor.caret(), Pos { line: 10, col: 0 }, "the box is ten lines high: a page is ten lines");
    }
    /// The caret at a soft wrap shows at the next line on screen's start (as typing there puts the text), not after the blank
    /// at the end of the line before.
    #[test]
    fn the_caret_at_a_wrap_stands_at_the_next_lines_start() {
        let mut scroll = ScrollOffsets::new();
        let mut f = LinesField::new("hello world again");
        f.fit(key(), 96, 120, SIZE, &mut scroll, stub);
        f.editor.set_caret(Pos { line: 0, col: 12 }, false);
        let (spans, caret) = edit_spans_in(&f.editor, 0..=0, SIZE, rustam_style::Role::Accent.color());
        let laid = text::layout(&wrapped((spans, Some(caret))), Some(96), 120, stub);
        assert_eq!(laid.caret.map(|c| (c.0, c.1)), Some((0, 16)), "at \"|again\"");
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
        f.fit(key(), 96, 120, SIZE, &mut scroll, stub);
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
