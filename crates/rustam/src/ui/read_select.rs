//! The selection of read-only text over the text leaves of a panel (the Reports panel; any panel whose text is a tree of
//! text leaves can hold one): a press and a drag of the left button select from the place pressed to the place under the
//! pointer, two clicks select the word and the drag goes on by words, three the line and the drag goes on by lines, a
//! click without a move leaves no selection. The places are found as the reader's (`reader::spot_in`, `reader::word_at`, the same clicks and slop); the selection is drawn
//! as an editable field's is (the leaf's spans cut at its ends, the caret's `selection` on `SELECTION_BG`).
//!
//! The panel names each of its texts while it is made (`text`, in reading order) with what joins it to the next one in a
//! copy (`Join`); the selection's ends are a text's key and a byte of it, so they keep their places through every rebuild
//! that keeps the texts, and the order is the one of the last build (`built`). A press that becomes a drag is not a click:
//! its owner lets the tree's press go once the drag moves the selection, so a link or a heading under it is not clicked.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;
use rustam_tree::{Caret, Color, Key, Kind, Laid, Leaf, Node, Point, RectPx, Span, TextSpec};
use crate::app::Cx;
use crate::panel_render::text::TextStyle;
use super::reader::{CLICK_SLOP, MULTI_CLICK, Press, spot_in, word_at};
use super::text;
use super::widgets::SELECTION_BG;

/// What a copy puts after a text when the selection runs on past it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Join { Nothing, Tab, Line }
impl Join {
    fn text(self) -> &'static str { match self { Join::Nothing => "", Join::Tab => "\t", Join::Line => "\n" } }
}
/// What a copy gives of the bytes `from..to` of a text that is not shown as written (a message's Markdown rendered copies
/// the Markdown).
pub(in crate::ui) type CopyOf = Rc<dyn Fn(usize, usize) -> String>;
/// One text of the panel: its leaf's key, its text as made (no cuts), what joins it to the next, and what a copy of it gives
/// when that is not its text shown.
#[derive(Clone)]
struct Piece { key: Key, spec: TextSpec, join: Join, copy: Option<CopyOf> }
fn full_of(spec: &TextSpec) -> String { spec.spans.iter().map(|s| s.text.as_str()).collect() }

/// One end of the selection: a text (its key) and a byte of its text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) struct End { pub key: Key, pub at: usize }

/// What a press selects and its drag goes on by: one click a place, two a word, three a line (the text between two new
/// lines, over the texts joined to it by `Join::Nothing` or `Join::Tab`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unit { Place, Word, Line }
impl Unit {
    fn of(clicks: u8) -> Self { match clicks { 0 | 1 => Unit::Place, 2 => Unit::Word, _ => Unit::Line } }
}

/// The left button held since a press on a text: the part the press selected, by what unit, whether it moved.
type Held = ((End, End), Unit, bool);

#[derive(Default)]
pub(in crate::ui) struct ReadSelect {
    /// The texts of the last build, in reading order, and the place of each key in it.
    shown: RefCell<Vec<Piece>>,
    rank: RefCell<HashMap<Key, usize>>,
    /// The texts of the build under way.
    next: RefCell<Vec<Piece>>,
    /// The selection: where it began and where it runs to (in any order).
    chosen: Cell<Option<(End, End)>>,
    /// The left button held since a press on a text: the part the press selected, by what unit, whether it moved.
    drag: Cell<Option<Held>>,
    /// The last press (time, logical point, key, its count of clicks), to tell the second and the third click.
    clicks: Option<(Instant, (f64, f64), Key, u8)>,
    /// The place in a text the last press of the left button was on (none: it was on no text).
    pressed: Option<End>,
}

impl ReadSelect {
    fn order(&self, e: End) -> Option<(usize, usize)> { self.rank.borrow().get(&e.key).map(|&r| (r, e.at)) }
    /// The selection in reading order, when it is not empty.
    fn ordered(&self) -> Option<((usize, usize), (usize, usize))> {
        let (a, b) = self.chosen.get()?;
        let (a, b) = (self.order(a)?, self.order(b)?);
        (a != b).then(|| (a.min(b), a.max(b)))
    }
    /// The text leaf `node` of the panel, named in reading order, with the selection drawn on it when it covers it.
    pub(in crate::ui) fn text(&self, node: Node, join: Join) -> Node { self.named(node, join, None) }
    /// As `text`, for a text whose copy is not its text shown: `copy` gives the copy of its bytes `from..to`.
    pub(in crate::ui) fn text_mapped(&self, node: Node, join: Join, copy: CopyOf) -> Node { self.named(node, join, Some(copy)) }
    fn named(&self, mut node: Node, join: Join, copy: Option<CopyOf>) -> Node {
        let Kind::Leaf(Leaf::Text(spec)) = &mut node.kind else { return node };
        // A text of the selection may be selected (a finger held on it takes a word, `touch_text.rs`).
        spec.selectable = true;
        self.next.borrow_mut().push(Piece { key: node.key, spec: spec.clone(), join, copy });
        let Some((a, b)) = self.ordered() else { return node };
        let Some(rank) = self.rank.borrow().get(&node.key).copied() else { return node };
        if rank < a.0 || rank > b.0 { return node; }
        let len = full_of(spec).len();
        let (from, to) = (if rank == a.0 { a.1.min(len) } else { 0 }, if rank == b.0 { b.1.min(len) } else { len });
        if to > from { cut(spec, from, to); }
        node
    }
    /// The text named last is joined to the next by `join` (the last word of a line, the last text of a table's cell).
    pub(in crate::ui) fn join_last(&self, join: Join) { if let Some(last) = self.next.borrow_mut().last_mut() { last.join = join; } }
    /// The build is done: its texts are the ones shown. An end whose text is gone takes the selection with it.
    pub(in crate::ui) fn built(&self) {
        let shown = std::mem::take(&mut *self.next.borrow_mut());
        let rank: HashMap<Key, usize> = shown.iter().enumerate().map(|(r, p)| (p.key, r)).collect();
        if self.chosen.get().is_some_and(|(a, b)| !rank.contains_key(&a.key) || !rank.contains_key(&b.key)) { self.chosen.set(None); self.drag.set(None); }
        *self.shown.borrow_mut() = shown;
        *self.rank.borrow_mut() = rank;
    }
    /// The place of the texts nearest to the device point `p`: in the text under it; else, on a text's line, its start
    /// or end; else the end of the last text above it (the start of the first when none is). `None`: no text is shown.
    fn end_at(&self, laid: &Laid, p: Point, scale: u32, cx: &Cx, exact: bool) -> Option<End> {
        let shown = self.shown.borrow();
        let placed: Vec<(&Piece, RectPx)> = shown.iter().filter_map(|piece| laid.get(piece.key).filter(|i| !i.culled).map(|i| (piece, i.inner))).collect();
        let inside = |r: &RectPx| p.x >= r.x && p.x < r.right() && p.y >= r.y && p.y < r.bottom();
        let place = |piece: &Piece, r: RectPx| {
            let measure = |s: &str, st: &TextStyle| cx.measure_text(s, st);
            let lines = text::layout(&piece.spec, Some(r.w.max(1)), scale.max(1), measure);
            End { key: piece.key, at: spot_in(&full_of(&piece.spec), &lines, measure, (p.x - r.x, p.y - r.y)) }
        };
        if let Some((piece, r)) = placed.iter().find(|(_, r)| inside(r)) { return Some(place(piece, *r)); }
        if exact { return None; }
        let on_line = placed.iter().filter(|(_, r)| p.y >= r.y && p.y < r.bottom()).min_by_key(|(_, r)| if p.x < r.x { r.x - p.x } else { p.x - r.right() });
        if let Some((piece, r)) = on_line { return Some(place(piece, *r)); }
        match placed.iter().rev().find(|(_, r)| r.bottom() <= p.y) {
            Some((piece, _)) => Some(End { key: piece.key, at: full_of(&piece.spec).len() }),
            None => placed.first().map(|(piece, _)| End { key: piece.key, at: 0 }),
        }
    }
    fn part(&self, e: End, unit: Unit) -> (End, End) {
        match unit {
            Unit::Place => (e, e),
            Unit::Word => {
                let full = self.order(e).and_then(|(r, _)| self.shown.borrow().get(r).map(|p| full_of(&p.spec))).unwrap_or_default();
                let (a, b) = word_at(&full, e.at.min(full.len()));
                (End { key: e.key, at: a }, End { key: e.key, at: b })
            }
            Unit::Line => self.line_at(e),
        }
    }
    /// The line the place `e` is on: back to the new line before it, or to the start of the first text after one that ends
    /// a line (`Join::Line`); on to the new line after it, or to the end of the text that ends its line. A new line is not
    /// part of it, as a terminal's three clicks take a line.
    fn line_at(&self, e: End) -> (End, End) {
        let shown = self.shown.borrow();
        let Some((rank, _)) = self.order(e) else { return (e, e) };
        let end_of = |r: usize, at: usize| End { key: shown[r].key, at };
        let (mut r, mut cut) = (rank, e.at);
        let start = loop {
            let full = full_of(&shown[r].spec);
            if let Some(i) = full.get(..cut.min(full.len())).and_then(|s| s.rfind('\n')) { break end_of(r, i + 1); }
            if r == 0 || shown[r - 1].join == Join::Line { break end_of(r, 0); }
            (r, cut) = (r - 1, usize::MAX);
        };
        let (mut r, mut from) = (rank, e.at);
        let end = loop {
            let full = full_of(&shown[r].spec);
            let from_c = from.min(full.len());
            if let Some(i) = full.get(from_c..).and_then(|s| s.find('\n')) { break end_of(r, from_c + i); }
            if shown[r].join == Join::Line || r + 1 == shown.len() { break end_of(r, full.len()); }
            (r, from) = (r + 1, 0);
        };
        (start, end)
    }
    /// A press of the left button at the device point `p` (logical `at`): on a text it puts the selection's start there,
    /// or selects the word on the second click and the line on the third; elsewhere the selection goes. `near`: a press
    /// beside the texts (in a message's margin, between two messages) starts at the nearest place of them (`end_at`), as
    /// a press on a text does. True when what is shown changed.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::ui) fn press(&mut self, laid: &Laid, p: Point, (at, now, press): ((f64, f64), Instant, Press), scale: u32, near: bool, cx: &Cx) -> bool {
        let had = self.ordered().is_some();
        self.pressed = self.end_at(laid, p, scale, cx, !near);
        let Some(end) = self.pressed else {
            self.chosen.set(None); self.drag.set(None); self.clicks = None;
            return had;
        };
        // A finger's hold takes the word at once and is no click of a run (`Press::Word`); the panel has no Shift+click.
        let count = match self.clicks {
            _ if press == Press::Word => 2,
            Some((t, q, key, n)) if key == end.key && now.saturating_duration_since(t) <= MULTI_CLICK && (q.0 - at.0).abs() <= CLICK_SLOP && (q.1 - at.1).abs() <= CLICK_SLOP => if n >= 3 { 1 } else { n + 1 },
            _ => 1,
        };
        if press != Press::Word { self.clicks = Some((now, at, end.key, count)); }
        let unit = Unit::of(count);
        let part = self.part(end, unit);
        self.chosen.set(Some(part));
        self.drag.set(Some((part, unit, false)));
        had || unit != Unit::Place
    }
    /// The pointer moved with the button held since a press on a text: the selection runs from the part pressed to the
    /// place (or word) under it. True when it changed.
    pub(in crate::ui) fn drag_to(&mut self, laid: &Laid, p: Point, scale: u32, cx: &Cx) -> bool {
        let Some((origin, unit, _)) = self.drag.get() else { return false };
        let Some(end) = self.end_at(laid, p, scale, cx, false) else { return false };
        let (from, to) = self.part(end, unit);
        let (Some(o), Some(f)) = (self.order(origin.0), self.order(from)) else { return false };
        let next = if f < o { (origin.1, from) } else { (origin.0, to) };
        let changed = self.chosen.get() != Some(next);
        if changed { self.drag.set(Some((origin, unit, true))); }
        self.chosen.set(Some(next));
        changed
    }
    /// The button went up: a click without a move leaves no selection (true when that took one off the screen); a drag
    /// leaves its selection. The selected text comes with it.
    pub(in crate::ui) fn release(&mut self) -> (bool, Option<String>) {
        let Some((_, unit, moved)) = self.drag.take() else { return (false, None) };
        if !moved && unit == Unit::Place { let had = self.ordered().is_some(); self.chosen.set(None); return (had, None); }
        (false, self.selected())
    }
    /// The text and the byte of it the last press of the left button was on (`end_at` at the press); none when it was on no
    /// text. A click without a drag reads it to know what is under it (a link of a message).
    pub(in crate::ui) fn pressed(&self) -> Option<End> { self.pressed }
    /// Whether the left button is held since a press on a text.
    pub(in crate::ui) fn held(&self) -> bool { self.drag.get().is_some() }
    /// The selection goes (another part of the window took the pointer or the keyboard). True when one was shown.
    pub(in crate::ui) fn clear(&mut self) -> bool {
        let had = self.ordered().is_some();
        self.drag.set(None);
        self.chosen.set(None);
        had
    }
    /// Every text shown is selected. False when there is none.
    pub(in crate::ui) fn select_all(&mut self) -> bool {
        let shown = self.shown.borrow();
        let (Some(first), Some(last)) = (shown.first(), shown.last()) else { return false };
        self.drag.set(None);
        self.chosen.set(Some((End { key: first.key, at: 0 }, End { key: last.key, at: full_of(&last.spec).len() })));
        true
    }
    /// The selected text: the texts' parts in reading order, each joined to the next by its `Join`.
    pub(in crate::ui) fn selected(&self) -> Option<String> {
        let (a, b) = self.ordered()?;
        let mut out = String::new();
        let shown = self.shown.borrow();
        for r in a.0..=b.0 {
            let Some(piece) = shown.get(r) else { break };
            let full = full_of(&piece.spec);
            let from = if r == a.0 { a.1.min(full.len()) } else { 0 };
            let to = if r == b.0 { b.1.min(full.len()) } else { full.len() };
            match &piece.copy {
                Some(copy) => if to > from { out.push_str(&copy(from, to)); },
                None => out.push_str(full.get(from..to.max(from)).unwrap_or_default()),
            }
            if r != b.0 { out.push_str(piece.join.text()); }
        }
        (!out.is_empty()).then_some(out)
    }
    #[cfg(test)]
    /// The tests' selection: from byte `from` of the text `a` to byte `to` of the text `b`.
    pub(in crate::ui) fn select(&mut self, a: End, b: End) { self.drag.set(None); self.chosen.set(Some((a, b))); }
}

/// The spans of `spec` cut at the bytes `from` and `to` of its text, the ones between drawn selected (an invisible caret
/// that carries the selection, as an editable field without the keyboard draws it).
fn cut(spec: &mut TextSpec, from: usize, to: usize) {
    let mut spans: Vec<Span> = Vec::new();
    let (mut first, mut last, mut at) = (None, 0, 0);
    for span in std::mem::take(&mut spec.spans) {
        let end = at + span.text.len();
        let mut bounds = vec![at, end];
        for b in [from, to] { if b > at && b < end && span.text.is_char_boundary(b - at) { bounds.push(b); } }
        bounds.sort_unstable(); bounds.dedup();
        for w in bounds.windows(2) {
            let piece = Span { text: span.text[w[0] - at..w[1] - at].to_owned(), ..span.clone() };
            if w[0] >= from && w[1] <= to { first.get_or_insert(spans.len()); last = spans.len() + 1; }
            spans.push(piece);
        }
        at = end;
    }
    let size = spans.first().map_or(13.0, |s| s.size);
    spec.spans = spans;
    if let Some(first) = first {
        spec.caret = Some(Caret { span: 0, at: 0, color: Color { r: 0, g: 0, b: 0, a: 0 }, size, scroll: None, selection: Some((first, last, SELECTION_BG)) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(key: &str, value: &str) -> Node { super::super::widgets::text(Key::from_text(key), value, Color { r: 255, g: 255, b: 255, a: 255 }, 13.0, false) }

    #[test]
    fn the_cut_spans_keep_the_text_and_carry_the_selection() {
        let Kind::Leaf(Leaf::Text(mut spec)) = leaf("a", "hello world").kind else { unreachable!() };
        cut(&mut spec, 2, 7);
        assert_eq!(spec.spans.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), ["he", "llo w", "orld"]);
        assert_eq!(spec.caret.and_then(|c| c.selection).map(|(a, b, _)| (a, b)), Some((1, 2)));
        assert_eq!(spec.caret.map(|c| c.color.a), Some(0), "no caret is drawn");
    }

    #[test]
    fn a_selection_runs_over_the_texts_in_reading_order_and_is_copied_with_their_joins() {
        let mut sel = ReadSelect::default();
        let build = |sel: &ReadSelect| -> Vec<Node> { vec![sel.text(leaf("t", "Title"), Join::Line), sel.text(leaf("w1", "one "), Join::Nothing), sel.text(leaf("w2", "two"), Join::Line), sel.text(leaf("c1", "a"), Join::Tab), sel.text(leaf("c2", "b"), Join::Line)] };
        build(&sel);
        sel.built();
        let k = Key::from_text;
        sel.select(End { key: k("c1"), at: 1 }, End { key: k("t"), at: 2 });
        assert_eq!(sel.selected().as_deref(), Some("tle\none two\na"), "backwards too, in reading order");
        let nodes = build(&sel);
        sel.built();
        let selected = |n: &Node| match &n.kind { Kind::Leaf(Leaf::Text(s)) => s.caret.and_then(|c| c.selection).map(|(a, b, _)| s.spans[a..b].iter().map(|x| x.text.as_str()).collect::<String>()), _ => None };
        assert_eq!(nodes.iter().map(selected).collect::<Vec<_>>(), [Some("tle".into()), Some("one ".into()), Some("two".into()), Some("a".into()), None]);
        assert!(sel.select_all());
        assert_eq!(sel.selected().as_deref(), Some("Title\none two\na\tb"));
        // A rebuild without one of the ends' texts takes the selection away.
        let _ = sel.text(leaf("t", "Title"), Join::Line);
        sel.built();
        assert_eq!(sel.selected(), None);
    }

    #[test]
    fn a_click_without_a_move_leaves_no_selection_and_a_drag_keeps_its_own() {
        let mut sel = ReadSelect::default();
        let _ = sel.text(leaf("t", "Title"), Join::Line);
        sel.built();
        let none = (End { key: Key::from_text("t"), at: 0 }, End { key: Key::from_text("t"), at: 0 });
        sel.chosen.set(Some(none));
        sel.drag.set(Some((none, Unit::Place, false)));
        assert_eq!(sel.release(), (false, None));
        sel.drag.set(Some((none, Unit::Place, true)));
        sel.chosen.set(Some((End { key: Key::from_text("t"), at: 0 }, End { key: Key::from_text("t"), at: 3 })));
        assert_eq!(sel.release(), (false, Some("Tit".into())));
    }

    /// Three clicks take the line of the place: within a text between its new lines, and over the texts joined to it
    /// without a new line (the words of a line of the Reports panel), up to the texts that end a line.
    #[test]
    fn a_line_is_the_text_between_new_lines_over_the_texts_of_one_line() {
        let sel = ReadSelect::default();
        let k = Key::from_text;
        for (key, value, join) in [("m", "You · 20:24\nfirst line\nsecond line", Join::Line), ("w1", "one ", Join::Nothing), ("w2", "two", Join::Tab), ("w3", "three", Join::Line), ("n", "next", Join::Line)] {
            let _ = sel.text(leaf(key, value), join);
        }
        sel.built();
        let line = |sel: &ReadSelect, key: &str, at: usize| { sel.chosen.set(Some(sel.line_at(End { key: k(key), at }))); sel.selected().unwrap_or_default() };
        assert_eq!(line(&sel, "m", 15), "first line", "the middle line of a message");
        assert_eq!(line(&sel, "m", 2), "You · 20:24", "its first line, up to the new line");
        assert_eq!(line(&sel, "m", 30), "second line", "its last line, up to its end");
        assert_eq!(line(&sel, "w2", 1), "one two\tthree", "the texts of one line");
        assert_eq!(line(&sel, "n", 0), "next");
        assert_eq!(Unit::of(1), Unit::Place);
        assert_eq!(Unit::of(2), Unit::Word);
        assert_eq!(Unit::of(3), Unit::Line);
    }
}
