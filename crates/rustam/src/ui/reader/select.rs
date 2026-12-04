//! The selection of the conversation's text: its places (`Spot`), the press and the drag that make it (`Drag`, `Clicks`), the
//! places of a laid-out paragraph under the pointer, the words and the lines on screen, and the boxes under a range of text.
use super::*;

/// Where each piece of a layout begins in the joined text of its spans (the pieces leave the new lines out).
fn piece_starts(full: &str, pieces: &[text::Piece]) -> Vec<usize> {
    let mut at = 0;
    pieces.iter().map(|piece| {
        while full[at..].starts_with('\n') { at += 1; }
        let start = at;
        at += piece.text.len();
        start
    }).collect()
}
/// The boxes under the byte ranges `ranges` of the joined text of `spec`, device pixels inside the paragraph, each with the
/// number of its range; from the same layout the painter makes.
pub(in crate::ui) fn range_boxes(spec: &TextSpec, (width, scale): (i32, u32), cx: &Cx, ranges: &[(usize, usize)]) -> Vec<(usize, i32, i32, i32, i32)> {
    let measure = |s: &str, st: &TextStyle| cx.measure_text(s, st);
    let lines = text::layout(spec, Some(width), scale, measure);
    let full: String = spec.spans.iter().map(|s| s.text.as_str()).collect();
    let starts = piece_starts(&full, &lines.pieces);
    let mut out = Vec::new();
    for (k, &(start, end)) in ranges.iter().enumerate() {
        for (piece, &from) in lines.pieces.iter().zip(&starts) {
            let to = from + piece.text.len();
            let (a, b) = (start.max(from), end.min(to));
            if a >= b { continue; }
            let st = text::style(&piece.span, 1.0);
            let (Some(head), Some(upto)) = (piece.text.get(..a - from), piece.text.get(..b - from)) else { continue };
            let x0 = measure(head, &st).w as i32;
            let x1 = measure(upto, &st).w as i32;
            let height = measure("Mg", &st).h as i32;
            out.push((k, piece.x + x0, piece.y, (x1 - x0).max(1), height.max(1)));
        }
    }
    out
}
/// The boxes of the hits `hits` of one paragraph: where the text of each lies.
pub(super) fn hit_boxes(spec: &TextSpec, body_at: usize, size: (i32, u32), cx: &Cx, hits: &[Hit], (first, current): (usize, Option<usize>)) -> Vec<Box4> {
    let ranges: Vec<_> = hits.iter().map(|h| (h.start + body_at, h.end + body_at)).collect();
    range_boxes(spec, size, cx, &ranges).into_iter().map(|(k, x, y, w, h)| (x, y, w, h, current == Some(first + k))).collect()
}
/// The place in the joined text of a laid-out paragraph nearest to the point (`x`, `y`), device pixels inside the paragraph: on
/// the line the point is on, the boundary of characters nearest to it; above the first line the beginning, below the last the end.
pub(in crate::ui) fn spot_in(full: &str, lines: &text::Lines, measure: impl Fn(&str, &TextStyle) -> crate::app::Size, (x, y): (i32, i32)) -> usize {
    let starts = piece_starts(full, &lines.pieces);
    if y >= lines.size.h { return full.len(); }
    let Some(line) = lines.pieces.iter().map(|p| p.y).filter(|&top| top <= y).max() else { return 0 };
    let on: Vec<usize> = (0..lines.pieces.len()).filter(|&k| lines.pieces[k].y == line).collect();
    let Some(&last) = on.last() else { return 0 };
    for &k in &on {
        let piece = &lines.pieces[k];
        let st = text::style(&piece.span, 1.0);
        if k != last && x >= piece.x + measure(&piece.text, &st).w as i32 { continue; }
        let mut left = 0;
        for (i, g) in piece.text.grapheme_indices(true) {
            let right = measure(&piece.text[..i + g.len()], &st).w as i32;
            if x < piece.x + (left + right) / 2 { return starts[k] + i; }
            left = right;
        }
        return starts[k] + piece.text.len();
    }
    starts[last] + lines.pieces[last].text.len()
}
/// The word of `full` at the byte `at` (the boundaries of words as Unicode gives them; a run of blanks is a word of its own).
pub(in crate::ui) fn word_at(full: &str, at: usize) -> (usize, usize) {
    let mut found = (full.len(), full.len());
    for (start, word) in full.split_word_bound_indices() {
        found = (start, start + word.len());
        if at < start + word.len() { break; }
    }
    found
}
/// The line of `full` at the byte `at`: from the new line before it to the new line after it.
fn line_at(full: &str, at: usize) -> (usize, usize) {
    let at = at.min(full.len());
    let start = full[..at].rfind('\n').map_or(0, |n| n + 1);
    let end = full[at..].find('\n').map_or(full.len(), |n| at + n);
    (start, end)
}
/// The lines on screen of a laid-out paragraph: for each line of the layout, the bytes of the joined text it shows (its
/// pieces, with the blank a wrap leaves at its end). An empty line has no pieces and so no line here.
pub(in crate::ui) fn display_rows(full: &str, lines: &text::Lines) -> Vec<(usize, usize)> {
    let mut rows: Vec<(i32, usize, usize)> = Vec::new();
    for (piece, from) in lines.pieces.iter().zip(piece_starts(full, &lines.pieces)) {
        let to = from + piece.text.len();
        match rows.last_mut() { Some(row) if row.0 == piece.y => row.2 = to, _ => rows.push((piece.y, from, to)) }
    }
    rows.into_iter().map(|(_, a, b)| (a, b)).collect()
}
/// What three clicks in a text field (`field.rs`) select at the byte `at`, as the old hub's text view (`GtkTextView`) does: its line on screen, not the
/// line between new lines (`gtk_text_view_extend_selection`, `GTK_TEXT_EXTEND_SELECTION_LINE`, GTK 4.24). The line on screen
/// is the first of the place's line of text whose end is past the place (else its last); it is selected from its start to
/// its end, and a line that wraps ends before its last character (the blank where it wraps: `move_iter_to_line_end`). A place
/// at the very start of a line on screen (or on an empty line) selects nothing, as there.
pub(super) fn display_line_at(full: &str, rows: &[(usize, usize)], at: usize) -> (usize, usize) {
    let at = at.min(full.len());
    let (start, end) = line_at(full, at);
    let mut found = None;
    for &(a, b) in rows.iter().filter(|&&(a, b)| a >= start && b <= end) {
        found = Some((a, b));
        if at < b { break; }
    }
    let Some((a, b)) = found.filter(|&(a, _)| a != at) else { return (at, at) };
    let b = if b < end { full[..b].chars().next_back().map_or(b, |c| b - c.len_utf8()) } else { b };
    (a, b.max(a))
}
/// The lines on screen of a field's text (see `display_rows`), for three clicks in it.
pub(super) type Rows = Vec<(usize, usize)>;

/// A place in the text of the conversation: the block (its index in the conversation, which is also its paragraph's id) and the
/// byte in the paragraph's whole text (`full_of`). Not a place on the screen: scrolling, zoom and a new layout do not move it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Spot { pub(super) block: usize, pub(super) at: usize }
/// A press of the left button on the text that is waiting for its release: whether it selects by words (two clicks) or by
/// characters (one), the part it selected first, whether the pointer moved since, and whether the selection stays when it
/// did not (two clicks, Shift). `edge`: the
/// pointer is above or below the reader and the last step scrolled it: the device point and the moment of the next step
/// (one moment of the window's shared slot, `Host::edge_due`; it goes with the drag).
/// `ctrl`: one click with Ctrl held, which opens the path or address under it when the pointer does not move (`ctrl_click`).
pub(super) struct Drag { words: bool, origin: (Spot, Spot), moved: bool, keep: bool, ctrl: bool, pub(super) edge: Option<(Point, Instant)> }
/// The time between two steps of the scroll while the pointer is held still above or below the reader: GTK's text view scrolls
/// again at every frame there (the scroll moves its scrollbar, the window lays out anew and sends the pointer's place again,
/// `gtk_window_native_layout` → `gdk_surface_request_motion`), so one frame of 60 Hz.
pub(in crate::ui) const EDGE_STEP: Interval = Interval::from_millis(16);
/// The last press on the text, to tell the second click from the first.
pub(super) struct Clicks { at: Instant, block: usize, point: (f64, f64) }
/// Clicks closer in time than this, on the same place, are one double click (the terminal's value).
pub(in crate::ui) const MULTI_CLICK: Interval = Interval::from_millis(400);
/// ... and closer than this, logical points.
pub(in crate::ui) const CLICK_SLOP: f64 = 4.0;

impl Ready {
    /// The selection in reading order, when it is not empty.
    pub(super) fn ordered(&self) -> Option<(Spot, Spot)> {
        let (a, b) = self.chosen?;
        (a != b).then(|| (a.min(b), a.max(b)))
    }
    /// The part of the text a press or a drag takes at `spot`: the word there (`words`) or the place itself.
    fn part_at(&self, spot: Spot, words: bool) -> (Spot, Spot) {
        let (a, b) = if words { word_at(&full_of(&self.blocks[spot.block]), spot.at) } else { (spot.at, spot.at) };
        (Spot { block: spot.block, at: a }, Spot { block: spot.block, at: b })
    }
    /// How many clicks a press at `point` (logical) on `block` at `now` makes: two when the one before was close in time and
    /// place, and every click that follows as close is the second again. The conversation's text has no selection by three
    /// clicks (the owner's word of 25.11).
    pub(super) fn count_click(&mut self, now: Instant, block: usize, point: (f64, f64)) -> u8 {
        let n = match &self.clicks {
            Some(c) if now.saturating_duration_since(c.at) <= MULTI_CLICK && c.block == block && (c.point.0 - point.0).abs() <= CLICK_SLOP && (c.point.1 - point.1).abs() <= CLICK_SLOP => 2,
            _ => 1,
        };
        self.clicks = Some(Clicks { at: now, block, point });
        n
    }
    /// A press of the left button on the text: with Shift the selection is carried to `spot`; else one click puts its beginning
    /// there, two select the word. The drag that follows goes on by the same part (characters or words).
    pub(super) fn press(&mut self, spot: Spot, clicks: u8, shift: bool) {
        if shift && let Some((anchor, _)) = self.chosen {
            self.chosen = Some((anchor, spot));
            self.drag = Some(Drag { words: false, origin: (anchor, anchor), moved: false, keep: true, ctrl: false, edge: None });
            return;
        }
        let words = clicks >= 2;
        let (a, b) = self.part_at(spot, words);
        self.chosen = Some((a, b));
        self.drag = Some(Drag { words, origin: (a, b), moved: false, keep: words, ctrl: false, edge: None });
    }
    /// The press just made was held with Ctrl: if the button goes up with no move, it is a click that opens what it is on.
    /// A press with Shift (carrying the selection) or of two clicks (words) is not.
    pub(super) fn press_with_ctrl(&mut self) {
        if let Some(drag) = self.drag.as_mut() { drag.ctrl = !drag.words && !drag.keep; }
    }
    /// The button is held after a Ctrl+press that has not moved: the path word under it (`term::open::path_text_in`, on the
    /// paragraph's text as shown), which its release opens. A drag with Ctrl selects as one without; a move that selected
    /// nothing (a hand's tremble within the letter) is still the click.
    pub(super) fn ctrl_click(&self) -> Option<crate::term::open::PathText> {
        let nothing = self.chosen.is_none_or(|(a, b)| a == b);
        let drag = self.drag.as_ref().filter(|d| d.ctrl && (!d.moved || nothing))?;
        let spot = drag.origin.0;
        crate::term::open::path_text_in(&full_of(&self.blocks[spot.block]), spot.at)
    }
    /// The pointer moved with the button held, to `spot`: the selection runs from the part first selected to the part there.
    pub(super) fn drag_to(&mut self, spot: Spot) -> bool {
        let Some(drag) = self.drag.as_ref() else { return false };
        let ((from, to), origin) = (self.part_at(spot, drag.words), drag.origin);
        let next = if from < origin.0 { (origin.1, from) } else { (origin.0, to) };
        if let Some(d) = self.drag.as_mut() { d.moved = true; }
        let changed = self.chosen != Some(next);
        self.chosen = Some(next);
        changed
    }
    /// The button went up: a click without a move leaves no selection; else the selected text (for the primary selection).
    pub(super) fn release(&mut self) -> (bool, Option<String>) {
        let Some(drag) = self.drag.take() else { return (false, None) };
        if !drag.moved && !drag.keep { let had = self.chosen.take().is_some(); return (had, None); }
        (false, self.selected_text())
    }
    /// The selected text, taken from the conversation (not from the screen): as the old hub's text view gives it, each paragraph is
    /// its label line and its text followed by an empty line; the paragraphs the "Tool output" switch hides are left out. The
    /// places count in the text shown (its Markdown rendered); the copy is the text as written (`copy_of`).
    pub(super) fn selected_text(&self) -> Option<String> {
        let (a, b) = self.ordered()?;
        let mut out = String::new();
        for block in a.block..=b.block {
            if !self.shown_block(block) { continue; }
            let (label, doc) = shown_parts(&self.blocks[block]);
            let len = label.len() + doc.text().len();
            let from = if block == a.block { a.at.min(len) } else { 0 };
            let to = if block == b.block { b.at.min(len) } else { len };
            if to > from { out.push_str(&crate::ui::markdown::copy_with_label(&label, &doc, &self.blocks[block].text, from, to)); }
            if block != b.block { out.push_str("\n\n"); }
        }
        (!out.is_empty()).then_some(out)
    }
    /// The script's `reader-select A B`: from the beginning of the `first` word to the end of the `last` one, counting the words
    /// (runs of non-blanks) of the paragraphs shown, from 1.
    pub(super) fn select_words(&mut self, first: usize, last: usize) -> bool {
        let (mut n, mut from, mut to) = (0usize, None, None);
        'blocks: for &block in &self.shown {
            let full = full_of(&self.blocks[block]);
            let mut start = None;
            for (i, c) in full.char_indices().chain(std::iter::once((full.len(), ' '))) {
                match (c.is_whitespace(), start) {
                    (false, None) => start = Some(i),
                    (true, Some(s)) => {
                        n += 1;
                        if n == first { from = Some(Spot { block, at: s }); }
                        if n == last { to = Some(Spot { block, at: i }); break 'blocks; }
                        start = None;
                    }
                    _ => {}
                }
            }
        }
        let (Some(a), Some(b)) = (from, to) else { return false };
        self.chosen = Some((a, b));
        // The words counted from the beginning are mostly far above the end, where the reader stands: the selection made is
        // brought on the screen (its beginning at a third of it, as a hit of the search), else nothing it did is seen.
        if let Some(index) = self.shown.iter().position(|&block| block == a.block) {
            let target = self.pager.y_of(index) - i64::from(self.viewport.max(0)) / 3;
            self.pager.scroll_by(target - self.pager.offset(), self.viewport);
        }
        true
    }
    /// Ctrl+A in the text: the whole conversation shown is selected (the paragraphs the "Tool output" switch hides are not
    /// shown and are not copied). False when there is nothing to select.
    pub(super) fn select_all(&mut self) -> bool {
        let (Some(&first), Some(&last)) = (self.shown.first(), self.shown.last()) else { return false };
        self.drag = None;
        self.chosen = Some((Spot { block: first, at: 0 }, Spot { block: last, at: full_of(&self.blocks[last]).len() }));
        true
    }
    /// Esc in the text: the selection goes. True when there was a selection to see (else Esc goes on to the search).
    pub(super) fn unselect(&mut self) -> bool {
        self.drag = None;
        self.chosen.take().is_some_and(|(a, b)| a != b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::testing::*;

    // ---- the selection of the text, its copy ----
    fn spot(block: usize, at: usize) -> Spot { Spot { block, at } }

    #[test]
    fn a_point_of_a_laid_out_paragraph_is_a_place_in_its_text_and_words_and_lines_are_found() {
        fn stub(s: &str, _: &TextStyle) -> crate::app::Size { crate::app::Size { w: s.chars().count() as u32 * 8, h: 16 } }
        let spec = spec_of(&Block { role: Role::User, time: None, text: "hello world\nnext".into() }, 13.0, None).0;
        let full: String = spec.spans.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(full, "You\nhello world\nnext");
        let lines = text::layout(&spec, Some(1000), 120, stub);
        let at = |x, y| spot_in(&full, &lines, stub, (x, y));
        assert_eq!((at(0, 2), at(13, 2), at(100, 2)), (0, 2, 3), "the label line: between the characters nearest, its end on the right");
        assert_eq!(&full[at(8 * 6 + 1, 20)..], "world\nnext", "the second line, after `hello `");
        assert_eq!(at(3, 40), "You\nhello world\n".len(), "the third line's beginning");
        assert_eq!((at(5, -10), at(5, 500)), (0, full.len()), "above: the beginning; below: the end");
        assert_eq!(word_at(&full, 6), (4, 9), "hello");
        assert_eq!(&full[word_at(&full, 9).0..word_at(&full, 9).1], " ", "a blank is a word of its own");
        assert_eq!(line_at(&full, 6), (4, 15), "hello world");
        assert_eq!(line_at(&full, full.len()), (16, full.len()));
        // Narrow: `hello world` wraps after `hello `. Three clicks in a field take the line on screen, a wrapped one without its blank.
        let narrow = text::layout(&spec, Some(64), 120, stub);
        let rows = display_rows(&full, &narrow);
        assert_eq!(rows, vec![(0, 3), (4, 10), (10, 15), (16, 20)]);
        let line = |at| { let (a, b) = display_line_at(&full, &rows, at); &full[a..b] };
        assert_eq!((line(6), line(12), line(18), line(1)), ("hello", "world", "next", "You"));
        assert_eq!((line(10), line(4)), ("", ""), "at the very start of a line on screen: nothing, as GTK's text view");
        assert_eq!(line(15), "world", "the end of the line of text: its last line on screen");
    }
    #[test]
    fn a_drag_selects_in_one_paragraph_and_across_three_and_two_clicks_a_word() {
        let mut r = Ready::new(transcript(), 1.0, (11.0, None));
        assert_eq!(full_of(&r.blocks[1]), "Claude\nmessage 1");
        r.press(spot(1, 7), 1, false);
        assert!(r.drag_to(spot(1, 14)));
        assert_eq!(r.release(), (false, Some("message".to_string())), "inside one paragraph");
        // Across three paragraphs: the tool output (block 2) is hidden and is not copied; an empty line between the paragraphs.
        r.press(spot(0, 2), 1, false);
        r.drag_to(spot(3, 4));
        assert_eq!(r.release().1.as_deref(), Some("u\nmessage 0\n\nClaude\nmessage 1\n\nYou\n"));
        r.tools = true; r.reshow();
        assert_eq!(r.selected_text().as_deref(), Some("u\nmessage 0\n\nClaude\nmessage 1\n\nTool output\nmessage 2\n\nYou\n"), "shown: copied");
        // Dragged back above where it began: from the press back to the pointer.
        r.press(spot(3, 11), 1, false);
        r.drag_to(spot(3, 4));
        assert_eq!(r.selected_text().as_deref(), Some("message"));
        r.release();
        r.press(spot(1, 9), 2, false);
        assert_eq!(r.release(), (false, Some("message".to_string())), "two clicks: the word, and it stays");
        r.press(spot(1, 9), 2, false);
        r.drag_to(spot(4, 2));
        assert_eq!(r.release().1.as_deref(), Some("message 1\n\nTool output\nmessage 2\n\nYou\nmessage 3\n\nClaude"), "a drag of words ends at a whole word");
        r.press(spot(0, 0), 1, true);
        assert_eq!(r.release().1.as_deref(), Some("You\nmessage 0\n\nClaude\n"), "Shift+click carries the end, the beginning stays");
        r.press(spot(0, 1), 1, false);
        assert_eq!((r.release(), r.chosen), ((true, None), None), "a click without a move leaves nothing selected");
        let now = Instant::now();
        assert_eq!((r.count_click(now, 1, (5.0, 5.0)), r.count_click(now, 1, (6.0, 5.0)), r.count_click(now, 1, (6.0, 5.0)), r.count_click(now, 1, (6.0, 5.0))), (1, 2, 2, 2), "a third click is the second again: the word stays, no line is taken");
        assert_eq!(r.count_click(now + Interval::from_millis(500), 1, (6.0, 5.0)), 1, "too late");
        assert_eq!(r.count_click(now, 2, (6.0, 5.0)), 1, "another paragraph");
    }
    #[test]
    fn the_pointer_drags_a_selection_over_paragraphs_into_the_primary_selection_and_ctrl_c_copies_it() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let ids = ui.reader.paragraphs();
        let on_screen: Vec<u64> = ids.iter().copied().filter(|id| ui.laid.get(para_key(*id)).is_some_and(|i| { let s = ui.laid.get(READER_SCROLL).unwrap().rect; i.rect.y >= s.y && i.rect.bottom() <= s.bottom() })).collect();
        assert!(on_screen.len() >= 3, "{on_screen:?}");
        let (a, c) = (on_screen[0], on_screen[2]);
        let at = |ui: &Ui, id: u64| centre(ui, para_key(id).child_text("text"));
        let (from, to) = (at(&ui, a), at(&ui, c));
        ui.event(InputEvent::PointerMove { x: from.0, y: from.1 }, &mut cx);
        ui.event(InputEvent::PointerButton { x: from.0, y: from.1, button: 0x110, pressed: true }, &mut cx);
        ui.event(InputEvent::PointerMove { x: to.0, y: to.1 }, &mut cx);
        ui.event(InputEvent::PointerButton { x: to.0, y: to.1, button: 0x110, pressed: false }, &mut cx);
        // The test window has no fonts: a point inside a paragraph is the end of its text.
        let b = on_screen[1];
        let expected = format!("\n\n{}\n\n{}", full_of(&ready_of(&ui).blocks[b as usize]), full_of(&ready_of(&ui).blocks[c as usize]));
        assert_eq!(cx.take_copies(), vec![(Board::Primary, expected.clone())], "the selection is the primary selection");
        assert_eq!(ui.reader_holds(), Focus::Text);
        assert!(ui.laid.get(para_key(c).child_text("chosen")).is_some() && ui.laid.get(para_key(b).child_text("chosen")).is_some(), "drawn under the text");
        chord(&mut ui, &mut cx, 'c', false);
        chord(&mut ui, &mut cx, 'c', true);
        assert_eq!(cx.take_copies(), vec![(Board::Clipboard, expected.clone()), (Board::Clipboard, expected)], "Ctrl+C and Ctrl+Shift+C");
        // A drag above the text scrolls the reader up and selects to the beginning of what is there.
        let top = ui.laid.get(READER_SCROLL).unwrap().rect;
        let offset = ready_of(&ui).pager.offset();
        ui.event(InputEvent::PointerButton { x: from.0, y: from.1, button: 0x110, pressed: true }, &mut cx);
        for k in 1..=5 { ui.event(InputEvent::PointerMove { x: from.0, y: f64::from(top.y) - 30.0 * f64::from(k) }, &mut cx); }
        assert!(ready_of(&ui).pager.offset() < offset, "scrolled by the moves out of the text");
        ui.event(InputEvent::PointerButton { x: from.0, y: f64::from(top.y) - 150.0, button: 0x110, pressed: false }, &mut cx);
        let (s, e) = ready_of(&ui).chosen.unwrap();
        assert!(e.block < s.block, "the selection ends above where it began: {s:?} {e:?}");
    }
    /// A finger held on the conversation's text selects the word there at once (one press by words, `Press::Word`), the
    /// same finger dragged to another paragraph carries the selection there by words, past the reader's top it scrolls the
    /// text a step a frame (the reader's own drag), and its lift puts the selection on the primary selection and opens the
    /// text's menu over it, made for a finger. Before: the hold opened the menu at the finger with nothing selected.
    #[test]
    fn a_finger_held_on_the_text_selects_a_word_drags_it_and_its_lift_opens_the_menu_over_it() {
        use crate::ui::touch::{LONG_PRESS, Sample};
        use crate::wl::input::TouchPhase;
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let area = ui.laid.get(READER_SCROLL).unwrap().rect;
        let on_screen: Vec<u64> = ui.reader.paragraphs().into_iter().filter(|id| ui.laid.get(para_key(*id)).is_some_and(|i| i.rect.y >= area.y && i.rect.bottom() <= area.bottom())).collect();
        assert!(on_screen.len() >= 3, "{on_screen:?}");
        let (a, c) = (on_screen[0], on_screen[2]);
        let (from, to) = (centre(&ui, para_key(a).child_text("text")), centre(&ui, para_key(c).child_text("text")));
        let t0 = cx.now();
        let finger = |ui: &mut Ui, cx: &mut Cx, phase, (x, y): (f64, f64), ms: u64| ui.finger_event(Sample { id: 0, phase, x, y, time_ms: ms as u32 }, t0 + Interval::from_millis(ms), cx);
        finger(&mut ui, &mut cx, TouchPhase::Down, from, 0);
        ui.timer(t0 + LONG_PRESS, &mut cx);
        let (s, e) = ready_of(&ui).chosen.expect("the hold selected");
        // The test window has no fonts: a point inside a paragraph is the end of its text, whose word is its last.
        let full = full_of(&ready_of(&ui).blocks[a as usize]);
        assert_eq!((s.block, e.block), (a as usize, a as usize));
        assert_eq!(&full[s.at.min(e.at)..s.at.max(e.at)], full.split_whitespace().last().unwrap(), "the word under the finger");
        assert!(ui.menu.is_none(), "no menu while the finger stays");
        finger(&mut ui, &mut cx, TouchPhase::Move, to, 600);
        assert_eq!(ready_of(&ui).chosen.map(|(_, e)| e.block), Some(c as usize), "the drag carried it to the third paragraph");
        // Past the top: the reader scrolls on its own moments while the finger stays.
        let offset = ready_of(&ui).pager.offset();
        finger(&mut ui, &mut cx, TouchPhase::Move, (from.0, f64::from(area.y) - 40.0), 650);
        let due = ui.reader.edge_due().expect("past the top: the next step");
        ui.timer(due, &mut cx);
        assert!(ready_of(&ui).pager.offset() < offset, "scrolled up");
        finger(&mut ui, &mut cx, TouchPhase::Move, to, 700);
        cx.take_copies();
        finger(&mut ui, &mut cx, TouchPhase::Up, to, 800);
        assert!(ui.reader.edge_due().is_none(), "the lift ends the steps");
        assert!(matches!(cx.take_copies().as_slice(), [(Board::Primary, text)] if !text.is_empty()), "the lift gives the primary selection");
        let menu = ui.menu.clone().expect("the text's menu");
        assert_eq!(menu.target, crate::ui::menu::Target::Reader);
        assert!(menu.finger && menu.items[0].act.is_some(), "made for a finger, Copy works");
        assert!(menu.around.is_some_and(|(key, over)| key == crate::ui::menu::selection_key() && over.h > 0), "it stands over the selection: {:?}", menu.around);
        // The composer, a field of lines with no menu of its own for the pointer: the hold takes a word, the lift opens
        // the fields' menu for a finger.
        ui.run_script(ScriptAction::MenuClose, &mut cx);
        ui.run_script(ScriptAction::Compose("hello world again".into()), &mut cx);
        let field = centre(&ui, compose_text_key());
        finger(&mut ui, &mut cx, TouchPhase::Down, field, 2000);
        ui.timer(t0 + Interval::from_millis(2000) + LONG_PRESS, &mut cx);
        finger(&mut ui, &mut cx, TouchPhase::Up, field, 2700);
        assert!(ui.reader.open.as_ref().and_then(|r| r.compose.editor.selected_text()).is_some_and(|t| !t.is_empty() && !t.contains(' ')), "a word of the composer");
        let menu = ui.menu.clone().expect("the fields' menu");
        assert!(menu.target == crate::ui::menu::Target::Field && menu.finger, "{menu:?}");
    }
    /// The pointer held still above the reader: at every moment of the drag (the loop's shared slot) the reader scrolls one
    /// step more and the selection grows; the button up takes the moment away.
    #[test]
    fn a_pointer_held_still_out_of_the_reader_scrolls_it_at_every_moment_until_the_button_goes_up() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let ids = ui.reader.paragraphs();
        let from = centre(&ui, para_key(*ids.last().unwrap()).child_text("text"));
        let top = ui.laid.get(READER_SCROLL).unwrap().rect;
        ui.event(InputEvent::PointerMove { x: from.0, y: from.1 }, &mut cx);
        ui.event(InputEvent::PointerButton { x: from.0, y: from.1, button: 0x110, pressed: true }, &mut cx);
        assert!(ui.reader.edge_due().is_none(), "inside: no moment");
        let above = f64::from(top.y) - 300.0;
        ui.event(InputEvent::PointerMove { x: from.0, y: above }, &mut cx);
        let offset = |ui: &Ui| ready_of(ui).pager.offset();
        let end = |ui: &Ui| { let (a, b) = ready_of(ui).chosen.unwrap(); a.min(b) };
        let (o1, e1) = (offset(&ui), end(&ui));
        let due = ui.reader.edge_due().expect("out and scrolled: the moment of the next step");
        assert!(ui.due().is_some_and(|t| t <= due), "the moment goes to the loop's slot");
        ui.timer(due, &mut cx);
        let (o2, e2) = (offset(&ui), end(&ui));
        assert!(o2 < o1 && e2 < e1, "the first moment: scrolled up, the selection grew ({o1} {o2} {e1:?} {e2:?})");
        let next = ui.reader.edge_due().expect("still out: the next moment");
        assert!(next > due && ui.due().is_some_and(|t| t <= next));
        ui.timer(next, &mut cx);
        let (o3, e3) = (offset(&ui), end(&ui));
        assert!(o3 < o2 && e3 < e2, "the second moment: again ({o2} {o3} {e2:?} {e3:?})");
        ui.event(InputEvent::PointerButton { x: from.0, y: above, button: 0x110, pressed: false }, &mut cx);
        assert!(ui.reader.edge_due().is_none(), "the button up: no moment");
        let o4 = offset(&ui);
        ui.timer(next + Interval::from_millis(100), &mut cx);
        assert_eq!(offset(&ui), o4, "a slot that comes later does nothing");
        // Back inside with the button held: no moment either.
        ui.event(InputEvent::PointerButton { x: from.0, y: from.1, button: 0x110, pressed: true }, &mut cx);
        ui.event(InputEvent::PointerMove { x: from.0, y: above }, &mut cx);
        assert!(ui.reader.edge_due().is_some());
        ui.event(InputEvent::PointerMove { x: from.0, y: from.1 }, &mut cx);
        assert!(ui.reader.edge_due().is_none(), "back inside: no moment");
        ui.event(InputEvent::PointerButton { x: from.0, y: from.1, button: 0x110, pressed: false }, &mut cx);
    }
    /// The button held and the pointer still, the wheel scrolls the text: the selection's moving end goes to the paragraph now
    /// under the pointer, the anchor stays; without the button the wheel selects nothing.
    #[test]
    fn the_wheel_under_a_still_pointer_carries_the_selection_on() {
        let (mut ui, mut cx) = rig();
        let mut t = transcript();
        more_blocks(&mut t, 1060);
        open(&mut ui, &mut cx, t);
        let area = ui.laid.get(READER_SCROLL).unwrap().rect;
        let at = (f64::from(area.x + 60), f64::from(area.y + 60));
        ui.event(InputEvent::Wheel { x: at.0, y: at.1, horizontal_steps: 0.0, vertical_steps: -400.0, horizontal_pixels: 0.0, vertical_pixels: 0.0 }, &mut cx);
        ui.event(InputEvent::PointerMove { x: at.0, y: at.1 }, &mut cx);
        wheel(&mut ui, &mut cx, 3.0);
        assert!(chosen_text(&ui).is_none(), "no button: the wheel selects nothing");
        ui.event(InputEvent::PointerButton { x: at.0, y: at.1, button: 0x110, pressed: true }, &mut cx);
        let offset = ready_of(&ui).pager.offset();
        for _ in 0..4 { wheel(&mut ui, &mut cx, 3.0); }
        assert!(ready_of(&ui).pager.offset() != offset, "the wheel scrolled the text");
        let (anchor, end) = ready_of(&ui).chosen.expect("the drag has a selection now");
        assert!(end.block != anchor.block, "the moving end is in another paragraph: {anchor:?} {end:?}");
        assert!(ui.laid.get(para_key(end.block as u64)).is_some_and(|i| i.rect.y <= area.y + 60 && i.rect.bottom() > area.y + 60), "and it is the one under the pointer");
        ui.event(InputEvent::PointerButton { x: at.0, y: at.1, button: 0x110, pressed: false }, &mut cx);
    }
    /// The compositor broke the grab (the overview, Alt+Tab): the leave comes without the release. The drag on the text ends
    /// there as its release would (the selection kept, given to the primary selection), the scroll past the edge has no moment
    /// any more, and the moves after it select nothing; a press held in the search field ends the same way.
    #[test]
    fn the_pointer_leaving_mid_drag_ends_the_drag_its_scroll_and_the_press_in_the_search_field() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let ids = ui.reader.paragraphs();
        let from = centre(&ui, para_key(*ids.last().unwrap()).child_text("text"));
        let top = ui.laid.get(READER_SCROLL).unwrap().rect;
        ui.event(InputEvent::PointerMove { x: from.0, y: from.1 }, &mut cx);
        ui.event(InputEvent::PointerButton { x: from.0, y: from.1, button: 0x110, pressed: true }, &mut cx);
        let above = f64::from(top.y) - 300.0;
        ui.event(InputEvent::PointerMove { x: from.0, y: above }, &mut cx);
        let due = ui.reader.edge_due().expect("out and scrolled: the moment of the next step");
        let chosen = ready_of(&ui).chosen;
        assert!(chosen.is_some());
        cx.take_copies();
        ui.event(InputEvent::PointerLeave, &mut cx);
        assert!(!ui.reader.dragging() && ui.reader.edge_due().is_none(), "the leave ends the drag and its moment");
        assert_eq!(ready_of(&ui).chosen, chosen, "the selection made stays");
        assert!(matches!(cx.take_copies().as_slice(), [(Board::Primary, _)]), "and goes to the primary selection, as at the release");
        let offset = ready_of(&ui).pager.offset();
        ui.timer(due, &mut cx);
        assert_eq!(ready_of(&ui).pager.offset(), offset, "the slot that comes after the leave scrolls nothing");
        ui.event(InputEvent::PointerEnter { x: from.0, y: from.1 }, &mut cx);
        ui.event(InputEvent::PointerMove { x: from.0, y: f64::from(top.y) + 5.0 }, &mut cx);
        assert_eq!(ready_of(&ui).chosen, chosen, "a move without the button selects nothing");
        // The same with the press in the search field.
        let field = centre(&ui, find_key());
        ui.event(InputEvent::PointerMove { x: field.0, y: field.1 }, &mut cx);
        ui.event(InputEvent::PointerButton { x: field.0, y: field.1, button: 0x110, pressed: true }, &mut cx);
        assert!(ready_of(&ui).find_pointer.held());
        ui.event(InputEvent::PointerLeave, &mut cx);
        assert!(!ready_of(&ui).find_pointer.held(), "the leave ends the press in the field");
        // The window losing the keyboard lets the drag on the text go too.
        ui.event(InputEvent::PointerMove { x: from.0, y: from.1 }, &mut cx);
        ui.event(InputEvent::PointerButton { x: from.0, y: from.1, button: 0x110, pressed: true }, &mut cx);
        assert!(ui.reader.dragging());
        ui.event(InputEvent::KeyboardFocus(false), &mut cx);
        assert!(!ui.reader.dragging(), "the focus lost ends the drag");
    }
    #[test]
    fn the_selection_lives_through_scrolling_zoom_and_the_same_reading_and_goes_with_another_conversation() {
        let len = Rc::new(Cell::new(5));
        let (mut ui, mut cx, _) = file_rig(&len, None);
        ui.run_script(ScriptAction::ReaderSelect(3, 5), &mut cx);
        assert_eq!(chosen_text(&ui).as_deref(), Some("0\n\nClaude\nmessage"), "words 3 to 5 (`You message 0 Claude message`)");
        assert_eq!(cx.take_copies(), vec![(Board::Primary, "0\n\nClaude\nmessage".to_string())]);
        let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
        ui.event(InputEvent::Wheel { x: f64::from(scroll.x + 60), y: f64::from(scroll.y + 60), horizontal_steps: 0.0, vertical_steps: -400.0, horizontal_pixels: 0.0, vertical_pixels: 0.0 }, &mut cx);
        chord(&mut ui, &mut cx, '=', true);
        assert_eq!(chosen_text(&ui).as_deref(), Some("0\n\nClaude\nmessage"), "scrolled away and zoomed: the same text");
        ui.run_script(ScriptAction::ReaderCopy, &mut cx);
        assert_eq!(cx.take_copies(), vec![(Board::Clipboard, "0\n\nClaude\nmessage".to_string())], "the selection was off screen and not measured");
        // Read again: the same paragraphs keep it; changed ones lose it.
        len.set(6);
        ui.run_script(ScriptAction::ReaderRefresh, &mut cx);
        let mut more = transcript();
        more_blocks(&mut more, 1010);
        assert!(ui.reader.finish(1, Ok(more)));
        assert!(chosen_text(&ui).is_some(), "more blocks at the end: kept");
        len.set(7);
        ui.run_script(ScriptAction::ReaderRefresh, &mut cx);
        let mut changed = transcript();
        changed.blocks[1].text = "another text".into();
        assert!(ui.reader.finish(1, Ok(changed)));
        assert!(chosen_text(&ui).is_none(), "its paragraph changed: gone");
        ui.run_script(ScriptAction::ReaderSelect(1, 1), &mut cx);
        assert!(chosen_text(&ui).is_some());
        ui.reader.sync(None);
        ui.reader.forget(1);
        ui.reader.sync(Some((1, Path::new("/nowhere/a.jsonl"))));
        assert!(ui.reader.finish(1, Ok(transcript())));
        assert!(chosen_text(&ui).is_none(), "the tab closed and opened again: nothing selected");
        let list = crate::ui::parse_script("reader-select 3 7;reader-copy").unwrap();
        assert!(matches!(list.as_slice(), [ScriptAction::ReaderSelect(3, 7), ScriptAction::ReaderCopy]));
        assert!(crate::ui::parse_script("reader-select 4 2").is_err() && crate::ui::parse_script("reader-select 0 2").is_err());
    }
    #[test]
    fn a_change_of_the_selection_marks_only_the_paragraphs_it_touches() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let id = ui.reader.paragraphs()[ui.reader.paragraphs().len() / 2];
        let _ = cx.take_marks(Rect::new(0, 0, 1405, 942));
        ui.reader.ready_mut().unwrap().chosen = Some((spot(id as usize, 0), spot(id as usize, 5)));
        ui.rebuild(&mut cx);
        let marks = cx.take_marks(Rect::new(0, 0, 1405, 942));
        let p = ui.laid.get(para_key(id)).unwrap().rect;
        assert!(!marks.is_empty());
        for m in &marks { assert!(m.x0 >= p.x && m.y0 >= p.y && m.x1 <= p.right() && m.y1 <= p.bottom(), "{m:?} is outside the paragraph {p:?}"); }
    }
    #[test]
    fn the_scripts_selection_far_above_the_end_is_brought_on_the_screen_and_drawn() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        assert!(!laid(&ui, 0), "the reader stands at the end");
        let _ = cx.take_marks(Rect::new(0, 0, 1405, 942));
        let (marks, area) = ui.run_script(ScriptAction::ReaderSelect(3, 5), &mut cx);
        assert!(marks > 0 && area > 0, "the step changed the screen: {marks} {area}");
        let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
        let chosen = ui.laid.get(para_key(0).child_text("chosen-box").child_number(0)).map(|i| i.rect);
        assert!(chosen.is_some_and(|r| r.y >= scroll.y && r.bottom() <= scroll.bottom()), "the selection is drawn inside the visible text: {chosen:?} in {scroll:?}");
    }
    #[test]
    fn escape_in_the_text_lets_the_selection_go_before_the_search_and_ctrl_a_selects_all_shown() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        ui.run_script(ScriptAction::ReaderSearch("needle".into()), &mut cx);
        ui.run_script(ScriptAction::ReaderSelect(1, 2), &mut cx);
        assert!(chosen_text(&ui).is_some() && ui.laid.get(para_key(0).child_text("chosen")).is_some());
        press(&mut ui, &mut cx, 0xff1b, false);
        assert_eq!((chosen_text(&ui), ui.reader.query()), (None, Some("needle")), "the first Esc: the selection goes, the search stays");
        assert!(ui.laid.get(para_key(0).child_text("chosen")).is_none(), "and its boxes");
        press(&mut ui, &mut cx, 0xff1b, false);
        assert_eq!(ui.reader.query(), Some(""), "the second Esc: the search");
        assert!(!cx.take_quit());
        let _ = cx.take_copies();
        chord(&mut ui, &mut cx, 'a', false);
        let r = ready_of(&ui);
        let shown: Vec<String> = r.blocks.iter().filter(|b| b.role != Role::ToolResult).map(full_of).collect();
        let all = shown.join("\n\n");
        assert_eq!(chosen_text(&ui).as_deref(), Some(all.as_str()), "every paragraph shown, the hidden tool outputs left out");
        assert_eq!(cx.take_copies(), vec![(Board::Primary, all)], "the selection is the primary selection");
        let last = *ui.reader.paragraphs().last().unwrap();
        assert!(ui.laid.get(para_key(last).child_text("chosen")).is_some(), "drawn on the paragraphs on screen");
        press(&mut ui, &mut cx, 0xff1b, false);
        assert!(chosen_text(&ui).is_none());
    }
}
