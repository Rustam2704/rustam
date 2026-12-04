//! The pointer in a field held by a `rustam_edit::Editor` (the search field, the composer, and the window's one-line fields
//! through `ui::field_mouse`): the place of the editor under a point, and the clicks and the drag of the left button
//! (`FieldPointer`); the same for a field of lines as a text view takes them (`ViewPointer`: the composer, the overview's
//! summary).
use super::*;

/// The place in a field's editor nearest to the device point (`x`, `y`) inside the field's text node: the node's text as the
/// window drew it (`spec`, from `edit_spans_with`: the input method's preview at the caret, scrolled to the caret while the field
/// has the keyboard), laid out as the painter lays it in the node's `width`, the boundary of characters nearest (`spot_in`). The
/// preview is not the editor's text: a point on it is the caret's place. For any field of the window drawn with
/// `edit_spans_with`.
pub(in crate::ui) fn field_pos(editor: &Editor, spec: &TextSpec, width: i32, scale: u32, cx: &Cx, point: (i32, i32)) -> Pos {
    field_pos_by(editor, spec, Some(width), scale, |s: &str, st: &TextStyle| cx.measure_text(s, st), point)
}
fn field_pos_by(editor: &Editor, spec: &TextSpec, width: Option<i32>, scale: u32, measure: impl Fn(&str, &TextStyle) -> crate::app::Size + Copy, (x, y): (i32, i32)) -> Pos {
    let lines = text::layout(spec, width, scale.max(1), measure);
    let drawn: String = spec.spans.iter().map(|s| s.text.as_str()).collect();
    // A field of one line: wherever the point is in its height, it is on its line.
    let at = spot_in(&drawn, &lines, measure, (x, if spec.wrap { y } else { 0 }));
    pos_of(editor, editor_byte(editor, |_| false, at))
}
/// The byte of the editor's text joined by new lines that the byte `at` of its drawn text stands for. The drawn text is the
/// editor's without the characters `hidden` (the composer's thumbnail anchors: a picture or nothing in their place), with the
/// input method's preview at the caret (the caret's mark adds no text). A place inside the preview is the caret's; a place at
/// hidden characters is after them.
pub(in crate::ui) fn editor_byte(editor: &Editor, hidden: impl Fn(char) -> bool, at: usize) -> usize {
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
/// How a press of the left button takes a text: a click, counted with the clicks before it (one puts the caret, two take
/// the word, three the line); a click with Shift held, which carries the selection there; or a finger held on the text,
/// which takes the word under it at once and counts no click (`touch_text.rs`: it is no second click of anything).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Press { Click, Shift, Word }
/// A press of the pointer: with Shift held or not.
impl From<bool> for Press { fn from(shift: bool) -> Self { if shift { Press::Shift } else { Press::Click } } }
/// What a press in a field selects by, and the drag after it: characters (one click), words (two) or lines (three), as a
/// text view of GTK does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unit { Char, Word, Line }
/// The left button in a field held by a `rustam_edit::Editor`, as a GTK entry takes it: one click puts the caret at the place
/// (with Shift it carries the selection there), two select the word, three the whole text; a drag with the button held carries
/// the selection on by the unit of the press, from the part the press selected, as the composer's (`ViewPointer`). It keeps the
/// last press (to count the clicks), whether the button is held since a press in the field, and `origin`: the unit and the
/// bytes of the editor's text joined by new lines that the press selected. For any field of the window: its owner keeps one of
/// these next to the editor.
#[derive(Default)]
pub(in crate::ui) struct FieldPointer { last: Option<(Instant, (f64, f64), u8)>, held: bool, origin: Option<(Unit, usize, usize)> }
/// The part of a field's text `full` that `unit` takes at the byte `at`; a field's line is its whole text (three clicks in a
/// GTK entry select all of it).
fn field_unit_at(full: &str, unit: Unit, at: usize) -> (usize, usize) {
    match unit { Unit::Char => (at, at), Unit::Word => word_at(full, at), Unit::Line => (0, full.len()) }
}
/// The selection of `editor` from the byte `anchor` to the byte `caret` of its joined text (the caret at the moving end).
fn select_bytes(editor: &mut Editor, anchor: usize, caret: usize) {
    let (a, c) = (pos_of(editor, anchor), pos_of(editor, caret));
    editor.set_caret(a, false);
    editor.set_caret(c, true);
}
impl FieldPointer {
    /// A press of the left button at the logical point `at` on the place `pos` of `editor`.
    pub(in crate::ui) fn press(&mut self, editor: &mut Editor, pos: Pos, at: (f64, f64), now: Instant, press: impl Into<Press>) {
        let press = press.into();
        let n = self.clicks(at, now, press);
        let full = editor.lines().join("\n");
        let byte = text_offset(editor.lines(), pos).min(full.len());
        if n == 1 && press == Press::Shift {
            // Shift: the selection runs from its other end (the anchor stays) to the place, and a drag goes on by characters.
            editor.set_caret(pos, true);
            let anchor = editor.selection().map_or(byte, |(a, b)| text_offset(editor.lines(), if a == pos { b } else { a }));
            self.origin = Some((Unit::Char, anchor, anchor));
            return;
        }
        let unit = match n { 1 => Unit::Char, 2 => Unit::Word, _ => Unit::Line };
        let (a, b) = field_unit_at(&full, unit, byte);
        select_bytes(editor, a, b);
        self.origin = Some((unit, a, b));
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
    /// The clicks `press` makes (`count`); a finger's hold is the word's two at once, and the run of clicks is left as it
    /// was. The button is held.
    fn clicks(&mut self, at: (f64, f64), now: Instant, press: Press) -> u8 {
        if press == Press::Word { self.held = true; 2 } else { self.count(at, now) }
    }
    /// The button is held since a press in the field.
    pub(in crate::ui) fn held(&self) -> bool { self.held }
    /// The pointer moved with the button held, to the place `pos`: the selection runs from the part the press selected to the
    /// unit there (`gtk_text_view_extend_selection`, as the composer: before it, the caret at the unit's start; after, at its
    /// end). True when the caret or the selection moved.
    pub(in crate::ui) fn drag(&mut self, editor: &mut Editor, pos: Pos) -> bool {
        let Some((unit, a, b)) = self.origin.filter(|_| self.held) else { return false };
        let full = editor.lines().join("\n");
        let (s, e) = field_unit_at(&full, unit, text_offset(editor.lines(), pos).min(full.len()));
        let before = (editor.caret(), editor.selection());
        if s < a { select_bytes(editor, b, s) } else { select_bytes(editor, a, e.max(b)) }
        before != (editor.caret(), editor.selection())
    }
    /// The button went up: the press is over. True when it was held.
    pub(in crate::ui) fn release(&mut self) -> bool { self.origin = None; std::mem::take(&mut self.held) }
}

/// The place of a field of lines (wrapped, drawn with `edit_spans_with`: the overview's summary) under the device point (`x`,
/// `y`) inside its text node laid out `width` wide, as a byte of the editor's text joined by new lines, with the lines on screen
/// as bytes of the same text: what `ViewPointer` takes. Above the first line the start, below the last the end (`spot_in`).
pub(in crate::ui) fn view_spot(editor: &Editor, spec: &TextSpec, width: i32, scale: u32, cx: &Cx, point: (i32, i32)) -> (usize, Rows) {
    let measure = |s: &str, st: &TextStyle| cx.measure_text(s, st);
    let lines = text::layout(spec, Some(width), scale.max(1), measure);
    let drawn: String = spec.spans.iter().map(|s| s.text.as_str()).collect();
    let to_editor = |at: usize| editor_byte(editor, |_| false, at);
    let rows = display_rows(&drawn, &lines).into_iter().map(|(a, b)| (to_editor(a), to_editor(b))).collect();
    (to_editor(spot_in(&drawn, &lines, measure, point)), rows)
}
/// The part of a text of lines `full` that `unit` takes at the byte `at`: a line is the line on screen (`rows`).
fn view_unit_at(full: &str, rows: &[(usize, usize)], unit: Unit, at: usize) -> (usize, usize) {
    match unit { Unit::Char => (at, at), Unit::Word => word_at(full, at), Unit::Line => display_line_at(full, rows, at) }
}
/// The left button in a field of lines held by a `rustam_edit::Editor` (the composer, the overview's summary), as the old hub's
/// text view (`GtkTextView`, `gtk_text_view_click_gesture_pressed` and `gtk_text_view_extend_selection`, GTK 4.24) takes it:
/// one click puts the caret at the place (with Shift it carries the selection there from its other end), two select the word,
/// three the line on screen (`display_line_at`); a drag with the button held carries the selection on by the same unit, from
/// the part the press selected. The clicks are counted as in any field (`FieldPointer`); `origin`: the unit and the bytes of
/// the editor's joined text the press selected. The field's owner keeps one next to its editor and finds the place under the
/// pointer in its text as it draws it (the composer's `spot`, with its thumbnails; `view_spot` for a plain one).
#[derive(Default)]
pub(in crate::ui) struct ViewPointer { clicks: FieldPointer, origin: Option<(Unit, usize, usize)> }
impl ViewPointer {
    pub(in crate::ui) fn held(&self) -> bool { self.clicks.held() }
    /// The button went up (or the window let the gesture go). True when it was held.
    pub(in crate::ui) fn release(&mut self) -> bool { self.origin = None; self.clicks.release() }
    /// A press at the logical point `at` (to count the clicks) on the byte `byte` of `editor`'s joined text, whose lines on
    /// screen are `rows`.
    pub(in crate::ui) fn press(&mut self, editor: &mut Editor, (byte, rows): (usize, &[(usize, usize)]), at: (f64, f64), now: Instant, press: impl Into<Press>) {
        let press = press.into();
        let full = editor.lines().join("\n");
        let byte = byte.min(full.len());
        let n = self.clicks.clicks(at, now, press);
        if n == 1 && press == Press::Shift {
            // Shift: the selection runs from its other end (the anchor stays) to the place, and a drag goes on by characters.
            let pos = pos_of(editor, byte);
            editor.set_caret(pos, true);
            let anchor = editor.selection().map_or(byte, |(a, b)| text_offset(editor.lines(), if a == pos { b } else { a }));
            self.origin = Some((Unit::Char, anchor, anchor));
            return;
        }
        let unit = match n { 1 => Unit::Char, 2 => Unit::Word, _ => Unit::Line };
        let (a, b) = view_unit_at(&full, rows, unit, byte);
        select_bytes(editor, a, b);
        self.origin = Some((unit, a, b));
    }
    /// The pointer moved with the button held since a press in the field, to the byte `byte` (lines on screen `rows`): the
    /// selection runs from the part the press selected to the unit there (`gtk_text_view_extend_selection`: before it, the caret
    /// at its start; after, at its end). True when the caret or the selection moved.
    pub(in crate::ui) fn drag(&mut self, editor: &mut Editor, (byte, rows): (usize, &[(usize, usize)])) -> bool {
        let Some((unit, a, b)) = self.origin.filter(|_| self.held()) else { return false };
        let full = editor.lines().join("\n");
        let (s, e) = view_unit_at(&full, rows, unit, byte.min(full.len()));
        let before = (editor.caret(), editor.selection());
        if s < a { select_bytes(editor, b, s) } else { select_bytes(editor, a, e.max(b)) }
        before != (editor.caret(), editor.selection())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::testing::*;
    fn stub(s: &str, _: &TextStyle) -> crate::app::Size { crate::app::Size { w: s.chars().count() as u32 * 8, h: 16 } }
    /// The search field's text as the reader draws it while the field has the keyboard.
    fn drawn(e: &Editor) -> TextSpec { let (spans, caret) = edit_spans_with(e, FIND_SIZE, rustam_style::Role::Accent.color()); TextSpec { spans, caret: Some(caret), ..TextSpec::default() } }

    /// A drag after two clicks carries the selection on by words, from the word the clicks selected (the composer's way):
    /// forward to the end of the word under the pointer, back to the start of it with the clicked word kept; after three
    /// clicks the whole text stays selected.
    #[test]
    fn a_drag_after_two_clicks_in_the_search_field_selects_by_words() {
        let mut e = Editor::new();
        e.set_text("abcdef ghi jkl");
        let (mut p, t0) = (FieldPointer::default(), Instant::now());
        p.press(&mut e, Pos { line: 0, col: 8 }, (60.0, 5.0), t0, false);
        p.press(&mut e, Pos { line: 0, col: 8 }, (60.0, 5.0), t0, false);
        assert_eq!(e.selected_text().as_deref(), Some("ghi"));
        assert!(p.drag(&mut e, Pos { line: 0, col: 12 }));
        assert_eq!((e.selected_text().as_deref(), e.caret()), (Some("ghi jkl"), Pos { line: 0, col: 14 }), "on into \"jkl\": all of it, not \"ghi j\"");
        assert!(p.drag(&mut e, Pos { line: 0, col: 2 }));
        assert_eq!((e.selected_text().as_deref(), e.caret()), (Some("abcdef ghi"), Pos { line: 0, col: 0 }), "back into \"abcdef\": from its start to the end of \"ghi\"");
        assert!(!p.drag(&mut e, Pos { line: 0, col: 1 }), "within the same word: nothing moves");
        assert!(p.release());
        p.press(&mut e, Pos { line: 0, col: 1 }, (9.0, 5.0), t0 + Interval::from_millis(1000), false);
        assert!(p.drag(&mut e, Pos { line: 0, col: 3 }));
        assert_eq!(e.selected_text().as_deref(), Some("bc"), "one click: a drag by characters, as before");
        p.release();
        let t2 = t0 + Interval::from_millis(3000);
        for _ in 0..3 { p.press(&mut e, Pos { line: 0, col: 1 }, (9.0, 5.0), t2, false); }
        assert!(!p.drag(&mut e, Pos { line: 0, col: 9 }));
        assert_eq!(e.selected_text().as_deref(), Some("abcdef ghi jkl"), "three clicks: the whole text, the drag keeps it");
    }
    /// A press on the search field scrolled to its caret takes the text where it is drawn (the scroll the editor keeps, `drawn`),
    /// not where it would stand from the field's start or from no scroll.
    #[test]
    fn a_press_on_the_scrolled_search_field_takes_the_text_where_it_is_drawn() {
        let mut e = Editor::new();
        e.set_text("abcdefghij");
        e.set_caret(Pos { line: 0, col: 0 }, false);
        assert_eq!(field_pos_by(&e, &drawn(&e), Some(48), 120, stub, (1, 0)), Pos { line: 0, col: 0 }, "the caret at the start: no scroll");
        e.set_caret(Pos { line: 0, col: 10 }, false);
        let laid = text::layout(&drawn(&e), Some(48), 120, stub);
        assert_eq!(laid.scroll, 33, "the caret at the end of 80 in 48, its line after the text");
        e.set_scroll(laid.scroll);
        assert_eq!(field_pos_by(&e, &drawn(&e), Some(48), 120, stub, (1, 0)), Pos { line: 0, col: 4 }, "the field's left edge shows 33 px in: after \"abcd\"");
        assert_eq!(field_pos_by(&e, &drawn(&e), Some(48), 120, stub, (47, 0)), Pos { line: 0, col: 10 }, "its right edge: the end");
        // One back: the text stays where it was drawn (from 0 it would stand at 25, and the same point would be after "abc").
        e.set_caret(Pos { line: 0, col: 9 }, false);
        assert_eq!(field_pos_by(&e, &drawn(&e), Some(48), 120, stub, (1, 0)), Pos { line: 0, col: 4 });
        e.set_scroll(0);
        assert_eq!(field_pos_by(&e, &drawn(&e), Some(48), 120, stub, (1, 0)), Pos { line: 0, col: 3 });
    }
    /// In the window: the search field with a text longer than it and the caret at the end shows the caret inside the field
    /// and keeps the scroll it is drawn with; without the keyboard it is drawn from its start again.
    #[test]
    fn the_search_fields_caret_at_the_end_of_a_long_text_is_inside_the_field() {
        use std::path::Path;
        if !Path::new("/usr/share/fonts/TTF/DejaVuSans.ttf").is_file() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let (mut ui, _) = rig();
        // A real font: the text has a width to scroll.
        let mut cx = Cx::with_text(Rc::new(RefCell::new(crate::fonts::Fonts::new(Some("DejaVu Sans")).unwrap())), 120, Instant::now());
        ui.resize(crate::app::Size { w: 1405, h: 942 }, 120, &mut cx);
        open(&mut ui, &mut cx, transcript());
        let field = centre(&ui, find_key());
        ui.event(InputEvent::PointerMove { x: field.0, y: field.1 }, &mut cx);
        ui.event(InputEvent::PointerButton { x: field.0, y: field.1, button: 0x110, pressed: true }, &mut cx);
        ui.event(InputEvent::PointerButton { x: field.0, y: field.1, button: 0x110, pressed: false }, &mut cx);
        assert_eq!(ui.reader_holds(), Focus::Search);
        ui.reader.ready_mut().unwrap().find.set_text(&"a long query ".repeat(40));
        ui.rebuild(&mut cx);
        let inner = ui.laid.get(find_text_key()).unwrap().inner;
        let caret = super::super::caret::ime_area(&ui.root, &ui.laid, find_text_key(), ui.state.scale120, &cx).expect("the caret is drawn").rect;
        assert!(caret.x0 >= inner.x && caret.x0 < inner.x + inner.w, "the caret {caret:?} is inside the field {inner:?}");
        let scroll = ready_of(&ui).find.scroll();
        assert!(scroll > 0, "the text is scrolled to the caret and the field keeps it: {scroll}");
        ui.rebuild(&mut cx);
        assert_eq!(ready_of(&ui).find.scroll(), scroll, "laid out again: the text stays where it is");
        ui.reader.ready_mut().unwrap().find.set_caret(Pos { line: 0, col: 0 }, false);
        ui.rebuild(&mut cx);
        assert_eq!(ready_of(&ui).find.scroll(), 0, "the caret at the start: the text follows it back");
    }

    /// A click in the search field puts its caret between the characters nearest to the pointer (not on the caret's mark);
    /// two clicks select the word, three the whole text, a drag the characters to the pointer.
    #[test]
    fn a_click_in_the_search_field_puts_the_caret_under_the_pointer_and_a_drag_selects() {
        let mut e = Editor::new();
        e.set_text("abcdef ghi");
        let at = |e: &Editor, x| field_pos_by(e, &drawn(e), None, 120, stub, (x, 30));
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
        assert_eq!(ui.reader_holds(), Focus::Search);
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
