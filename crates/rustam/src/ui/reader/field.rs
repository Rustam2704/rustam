//! The pointer in a field held by a `rustam_edit::Editor` (the search field, the composer): the place of the editor under a
//! point, and the clicks and the drag of the left button (`FieldPointer`).
use super::*;

/// The place in a field's editor nearest to the device point (`x`, `y`) inside the field's text node: the text as the field
/// draws it (`edit_spans_with`: the input method's preview and the caret mark at the caret), laid out as the painter lays it
/// (`wrap` and `width` as the node's), the boundary of characters nearest (`spot_in`). The preview and the mark are not the
/// editor's text: a point on them is the caret's place. For any field of the window drawn with `edit_spans_with`.
pub(super) fn field_pos(editor: &Editor, look: (f32, bool, Option<i32>), scale: u32, cx: &Cx, point: (i32, i32)) -> Pos {
    field_pos_by(editor, look, scale, |s: &str, st: &TextStyle| cx.measure_text(s, st), point)
}
fn field_pos_by(editor: &Editor, (size, wrap, width): (f32, bool, Option<i32>), scale: u32, measure: impl Fn(&str, &TextStyle) -> crate::app::Size + Copy, (x, y): (i32, i32)) -> Pos {
    let (spans, caret) = edit_spans_with(editor, size, TEXT);
    let spec = TextSpec { spans, wrap, ellipsis: false, selectable: false, caret: Some(caret) };
    let lines = text::layout(&spec, width, scale.max(1), measure);
    let drawn: String = spec.spans.iter().map(|s| s.text.as_str()).collect();
    // A field of one line: wherever the point is in its height, it is on its line.
    let at = spot_in(&drawn, &lines, measure, (x, if wrap { y } else { 0 }));
    pos_of(editor, editor_byte(editor, |_| false, at))
}
/// The byte of the editor's text joined by new lines that the byte `at` of its drawn text stands for. The drawn text is the
/// editor's without the characters `hidden` (the composer's thumbnail anchors: a picture or nothing in their place), with the
/// input method's preview at the caret (the caret's mark adds no text). A place inside the preview is the caret's; a place at
/// hidden characters is after them.
pub(super) fn editor_byte(editor: &Editor, hidden: impl Fn(char) -> bool, at: usize) -> usize {
    let full = editor.lines().join("\n");
    let caret = text_offset(editor.lines(), editor.caret()).min(full.len());
    let shown = |s: &str| s.chars().filter(|c| !hidden(*c)).map(char::len_utf8).sum::<usize>();
    let (caret_drawn, extra) = (shown(&full[..caret]), editor.preedit().map_or(0, |(p, _)| p.len()));
    let at = if at <= caret_drawn { at } else if at < caret_drawn + extra { caret_drawn } else { at - extra };
    let mut seen = 0;
    for (i, c) in full.char_indices() {
        if hidden(c) { continue; }
        if seen >= at { return i; }
        seen += c.len_utf8();
    }
    full.len()
}
/// The byte `byte` of the editor's text joined by new lines, as a line and a column of characters (graphemes, as the editor
/// counts).
pub(super) fn pos_of(editor: &Editor, byte: usize) -> Pos {
    let mut rest = byte;
    for (line, text) in editor.lines().iter().enumerate() {
        if rest <= text.len() { return Pos { line, col: text.get(..rest).unwrap_or(text).graphemes(true).count() }; }
        rest -= text.len() + 1;
    }
    Pos { line: editor.lines().len().saturating_sub(1), col: editor.lines().last().map_or(0, |l| l.graphemes(true).count()) }
}
/// The left button in a field held by a `rustam_edit::Editor`, as a GTK entry takes it: one click puts the caret at the place
/// (with Shift it carries the selection there), two select the word, three the whole text; a drag with the button held carries
/// the selection to the pointer. It keeps the last press (to count the clicks) and whether the button is held since a press in
/// the field. For any field of the window: its owner keeps one of these next to the editor.
#[derive(Default)]
pub(super) struct FieldPointer { last: Option<(Instant, (f64, f64), u8)>, held: bool }
impl FieldPointer {
    /// A press of the left button at the logical point `at` on the place `pos` of `editor`.
    pub(super) fn press(&mut self, editor: &mut Editor, pos: Pos, at: (f64, f64), now: Instant, shift: bool) {
        match self.count(at, now) { 1 => editor.set_caret(pos, shift), 2 => editor.select_word_at(pos), _ => editor.select_all() }
    }
    /// A press at the logical point `at`: which click of a run it is (1, 2 or 3; a fourth begins again), the button held.
    pub(super) fn count(&mut self, at: (f64, f64), now: Instant) -> u8 {
        let n = match self.last {
            Some((t, p, n)) if now.saturating_duration_since(t) <= MULTI_CLICK && (p.0 - at.0).abs() <= CLICK_SLOP && (p.1 - at.1).abs() <= CLICK_SLOP => if n >= 3 { 1 } else { n + 1 },
            _ => 1,
        };
        self.last = Some((now, at, n));
        self.held = true;
        n
    }
    /// The button is held since a press in the field.
    pub(super) fn held(&self) -> bool { self.held }
    /// The pointer moved with the button held, to the place `pos`: the selection runs from where it began to there.
    pub(super) fn drag(&mut self, editor: &mut Editor, pos: Pos) -> bool {
        if !self.held || editor.caret() == pos { return false; }
        editor.set_caret(pos, true);
        true
    }
    /// The button went up: the press is over. True when it was held.
    pub(super) fn release(&mut self) -> bool { std::mem::take(&mut self.held) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::testing::*;

    /// A click in the search field puts its caret between the characters nearest to the pointer (not on the caret's mark);
    /// two clicks select the word, three the whole text, a drag the characters to the pointer.
    #[test]
    fn a_click_in_the_search_field_puts_the_caret_under_the_pointer_and_a_drag_selects() {
        fn stub(s: &str, _: &TextStyle) -> crate::app::Size { crate::app::Size { w: s.chars().count() as u32 * 8, h: 16 } }
        let mut e = Editor::new();
        e.set_text("abcdef ghi");
        let at = |e: &Editor, x| field_pos_by(e, (FIND_SIZE, false, None), 120, stub, (x, 30));
        assert_eq!(at(&e, 17), Pos { line: 0, col: 2 }, "between b and c, the nearer boundary; below the text: its line");
        let mut p = FieldPointer::default();
        let t0 = Instant::now();
        let pos = at(&e, 17);
        p.press(&mut e, pos, (17.0, 5.0), t0, false);
        assert_eq!((e.caret(), e.selection()), (Pos { line: 0, col: 2 }, None));
        assert_eq!(at(&e, 41), Pos { line: 0, col: 5 }, "the caret's mark at col 2 takes no room: the text after it has not moved");
        assert_eq!(at(&e, 19), Pos { line: 0, col: 2 }, "next to the mark: the caret's place");
        let pos = at(&e, 41);
        assert!(p.drag(&mut e, pos) && p.release());
        assert_eq!(e.selected_text().as_deref(), Some("cde"), "the drag selects to the pointer");
        assert!(!p.drag(&mut e, Pos { line: 0, col: 0 }), "the button is up");
        let t1 = t0 + Interval::from_millis(1000);
        p.press(&mut e, Pos { line: 0, col: 8 }, (60.0, 5.0), t1, false);
        p.press(&mut e, Pos { line: 0, col: 8 }, (60.0, 5.0), t1, false);
        assert_eq!(e.selected_text().as_deref(), Some("ghi"), "two clicks: the word");
        p.press(&mut e, Pos { line: 0, col: 8 }, (60.0, 5.0), t1, false);
        assert_eq!(e.selected_text().as_deref(), Some("abcdef ghi"), "three: the whole text");
        p.press(&mut e, Pos { line: 0, col: 1 }, (9.0, 5.0), t1 + Interval::from_millis(1000), true);
        assert_eq!(e.selected_text().as_deref(), Some("a"), "Shift+click carries the selection's moving end (the caret)");
        // In the window: a press on the field gives it the keyboard and holds the pointer until the button goes up.
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let field = centre(&ui, find_key());
        ui.event(InputEvent::PointerMove { x: field.0, y: field.1 }, &mut cx);
        ui.event(InputEvent::PointerButton { x: field.0, y: field.1, button: 0x110, pressed: true }, &mut cx);
        assert_eq!(ui.reader.focus(), Focus::Search);
        assert!(ready_of(&ui).find_pointer.held());
        ui.event(InputEvent::PointerButton { x: field.0, y: field.1, button: 0x110, pressed: false }, &mut cx);
        assert!(!ready_of(&ui).find_pointer.held());
    }
    /// The composer's drawn text leaves the thumbnails' anchors out (a picture or nothing in their place) and has the input
    /// method's preview at the caret: a place in it is turned back into the editor's.
    #[test]
    fn a_place_in_the_drawn_text_is_the_editors_place_past_anchors_and_the_preview() {
        let mut e = Editor::new();
        e.set_text("a\u{E000}@p bc");
        let anchor = |c: char| c == '\u{E000}';
        assert_eq!([0, 1, 2, 5].map(|d| editor_byte(&e, anchor, d)), [0, 4, 5, 8], "past the anchor (3 bytes) after \"a\"");
        e.set_caret(Pos { line: 0, col: 5 }, false);
        e.set_preedit("xy", None);
        assert_eq!([4, 5, 6, 7].map(|d| editor_byte(&e, anchor, d)), [7, 7, 7, 8], "the preview after \"a@p \" is the caret's place");
        assert_eq!(pos_of(&e, editor_byte(&e, anchor, 7)), Pos { line: 0, col: 6 });
    }
}
