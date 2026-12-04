//! The node's own picture of the screen: `cols*cell_w` by `rows*cell_h` pixels, bytes R G B A (opaque): the node
//! copies it into the canvas row by row, and the copy puts it in the canvas's order (`app::Canvas::copy_block`).
//! One terminal row is one contiguous slice of it, which is what `paint_row` fills.
//! The rows are a ring: terminal row `r` lives at slot `(first + r) % rows`, so a shift of the screen moves `first`
//! instead of the pixels. `parts` hands the picture out in screen order as two runs of rows, before and after the seam.

use std::time::Instant;

use rustam_glyphs::{Cell as GCell, CursorPaint, CursorShape as GShape, Glyphs, Metrics, Underline as GUnderline};
use rustam_term::{Cell, Cursor, CursorShape, Frame, TermCore, Underline};

use super::Stats;

/// The text an input method is composing: drawn over the cursor row from the cursor cell, never written to the core.
/// `cursor` is the input method's marked range in bytes of `text`; a non-empty range is drawn reversed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Preedit {
    pub text: String,
    pub cursor: Option<(usize, usize)>,
}

/// One cell of the preview.
#[derive(Debug, PartialEq, Eq)]
pub struct PreeditCell {
    pub col: u16,
    pub c: char,
    pub extra: Vec<char>,
    pub wide: bool,
    pub marked: bool,
}

impl Preedit {
    /// The preview laid out from column `col` on a row of `cols` columns, each character as wide as the core makes it
    /// when it is printed (`rustam_term::char_width`); what does not fit is cut off.
    pub fn cells(&self, col: u16, cols: u16) -> Vec<PreeditCell> {
        let mut out: Vec<PreeditCell> = Vec::new();
        let mut at = col;
        for (index, c) in self.text.char_indices() {
            // control characters are not drawn, as the core does not print them
            let Some(width) = rustam_term::char_width(c) else { continue };
            let width = width.min(2) as u16;
            if width == 0 {
                // a zero-width character rides on the cell before it
                if let Some(last) = out.last_mut() {
                    last.extra.push(c);
                }
                continue;
            }
            if u32::from(at) + u32::from(width) > u32::from(cols) {
                break;
            }
            let marked = self.cursor.is_some_and(|(from, to)| from < to && (from..to).contains(&index));
            out.push(PreeditCell { col: at, c, extra: Vec::new(), wide: width == 2, marked });
            at += width;
        }
        out
    }
}

pub struct Image {
    /// What the input method is composing, if anything.
    pub preedit: Option<Preedit>,
    pub cols: u16,
    pub rows: u16,
    pub cell_w: u32,
    pub cell_h: u32,
    /// The ring of rows, `rows` slots of `row_bytes`; read in screen order through `parts`.
    data: Vec<u8>,
    /// The slot of terminal row 0.
    first: u16,
}

fn underline(u: Underline) -> GUnderline {
    match u {
        Underline::None => GUnderline::None,
        Underline::Single => GUnderline::Single,
        Underline::Double => GUnderline::Double,
        Underline::Curly => GUnderline::Curly,
        Underline::Dotted => GUnderline::Dotted,
        Underline::Dashed => GUnderline::Dashed,
    }
}

fn glyph_cell(c: &Cell) -> GCell<'_> {
    GCell {
        col: c.col,
        c: c.c,
        extra: &c.extra,
        fg: c.fg,
        bg: c.bg,
        bold: c.bold,
        italic: c.italic,
        underline: underline(c.underline),
        strike: c.strike,
        wide: c.wide,
    }
}

/// An unfocused window shows the block cursor hollow. `color` is the core's (the program's OSC 12, or the table's);
/// the letter under a block cursor is the role `TermCursorText`.
fn cursor_paint(c: Cursor, focused: bool, color: [u8; 3]) -> Option<CursorPaint> {
    let shape = match c.shape {
        CursorShape::Block if focused => GShape::Block,
        CursorShape::Block | CursorShape::HollowBlock => GShape::HollowBlock,
        CursorShape::Underline => GShape::Underline,
        CursorShape::Beam => GShape::Beam,
        CursorShape::Hidden => return None,
    };
    Some(CursorPaint { col: c.col, shape, color, text: rustam_style::Role::TermCursorText.rgb(), wide: c.wide })
}

impl Image {
    pub fn new(cols: u16, rows: u16, metrics: Metrics) -> Self {
        let mut image = Self {
            preedit: None,
            cols,
            rows,
            cell_w: metrics.cell_w,
            cell_h: metrics.cell_h,
            data: Vec::new(),
            first: 0,
        };
        let [r, g, b] = rustam_style::Role::TermBackground.rgb();
        let bg = [r, g, b, 255];
        image.data = bg.repeat(image.width() as usize * image.height() as usize);
        image
    }

    pub fn width(&self) -> u32 {
        u32::from(self.cols) * self.cell_w
    }
    pub fn height(&self) -> u32 {
        u32::from(self.rows) * self.cell_h
    }
    fn row_bytes(&self) -> usize {
        self.width() as usize * self.cell_h as usize * 4
    }

    /// The byte offset of terminal row `row` in the ring.
    fn at(&self, row: u16) -> usize {
        (usize::from(self.first) + usize::from(row)) % usize::from(self.rows.max(1)) * self.row_bytes()
    }

    /// The picture in screen order: two runs of whole pixel rows, each with the pixel row of the picture it starts
    /// at. The second run is empty when the ring is not turned.
    pub fn parts(&self) -> [(u32, &[u8]); 2] {
        let seam = usize::from(self.first) * self.row_bytes();
        let below = u32::from(self.rows - self.first) * self.cell_h;
        [(0, &self.data[seam..]), (below, &self.data[..seam])]
    }

    /// The picture in screen order, as one buffer.
    #[cfg(test)]
    pub fn in_order(&self) -> Vec<u8> {
        let [(_, head), (_, tail)] = self.parts();
        [head, tail].concat()
    }

    /// Move terminal rows `[top, bottom)` to show what stood `shift` rows below them (above for a negative shift);
    /// every row outside the range that is not in `repainted` keeps its pixels. Whichever is fewer is copied: when
    /// the rows to keep are fewer than the moved ones, the ring turns by `shift` and the kept rows are copied to
    /// their new slots; otherwise the moved rows are copied in place.
    fn shift(&mut self, shift: i32, top: u16, bottom: u16, repainted: &[u16]) {
        let rb = self.row_bytes();
        let kept: Vec<bool> = (0..self.rows).map(|r| (r < top || r >= bottom) && !repainted.contains(&r)).collect();
        let n = usize::from(bottom - top);
        // a moved range shorter than the shift may leave a cycle of kept rows (below); the core never gives one
        if kept.iter().filter(|k| **k).count() >= n || n < shift.unsigned_abs() as usize {
            let src = (i32::from(top) + shift) as u16;
            for n in 0..bottom - top {
                // rows are walked in the direction that never reads a row this shift already wrote
                let row = if shift > 0 { n } else { bottom - top - 1 - n };
                let (from, to) = (self.at(src + row), self.at(top + row));
                self.data.copy_within(from..from + rb, to);
            }
            return;
        }
        let old = self.first;
        self.first = (i32::from(old) + shift).rem_euclid(i32::from(self.rows)) as u16;
        // The new slot of kept row r is the old slot of row r + shift (round the ring): it never holds a moved row
        // (r + shift lies outside the moved range too), but it can hold another kept row, which must be copied
        // first. So the kept rows go in chains: from a row whose new slot holds nothing kept, back by the shift
        // while the rows are kept. The moved range is at least `shift` rows long and so breaks every chain.
        let rows = i32::from(self.rows);
        let step = |r: u16, by: i32| (i32::from(r) + by).rem_euclid(rows) as u16;
        for end in (0..self.rows).filter(|&r| kept[usize::from(r)] && !kept[usize::from(step(r, shift))]) {
            let mut r = end;
            loop {
                let from = usize::from(step(old, i32::from(r))) * rb;
                let to = self.at(r);
                self.data.copy_within(from..from + rb, to);
                r = step(r, -shift);
                if !kept[usize::from(r)] {
                    break;
                }
            }
        }
    }

    fn paint(&mut self, core: &TermCore, glyphs: &mut Glyphs, row: u16, cursor: Option<Cursor>, focused: bool, stats: &Stats) {
        let started = Instant::now();
        let cells = core.row(row);
        let mut converted: Vec<GCell<'_>> = cells.iter().map(glyph_cell).collect();
        let mut cursor = cursor.filter(|c| c.row == row).and_then(|c| cursor_paint(c, focused, core.cursor_color()));
        // The preview stands on the cursor's cell and to the right of it; the terminal's own cursor is not drawn
        // under it (the input method has its own).
        let preview = match (&self.preedit, core.cursor_cell()) {
            (Some(p), Some((r, col))) if r == row => Some(p.cells(col, self.cols)),
            _ => None,
        };
        if let Some(over) = &preview {
            cursor = None;
            let from = over.first().map_or(0, |c| c.col);
            let to = over.last().map_or(0, |c| c.col + if c.wide { 2 } else { 1 });
            converted.retain(|g| g.col + if g.wide { 2 } else { 1 } <= from || g.col >= to);
            converted.extend(over.iter().map(|o| GCell {
                col: o.col,
                c: o.c,
                extra: &o.extra,
                fg: if o.marked { rustam_style::Role::TermBackground.rgb() } else { rustam_style::Role::TermText.rgb() },
                bg: if o.marked { rustam_style::Role::TermText.rgb() } else { rustam_style::Role::TermBackground.rgb() },
                bold: false,
                italic: false,
                underline: GUnderline::Single,
                strike: false,
                wide: o.wide,
            }));
        }
        let rb = self.row_bytes();
        let at = self.at(row);
        glyphs.paint_row(&mut self.data[at..at + rb], self.cols, rustam_style::Role::TermBackground.rgb(), &converted, cursor);
        stats.bump(&stats.0.rows, 1);
        stats.bump(&stats.0.paint_us, started.elapsed().as_micros() as u64);
    }

    /// Apply one frame; the result is the changed row ranges `[top, bottom)`.
    pub fn apply(&mut self, core: &TermCore, frame: &Frame, glyphs: &mut Glyphs, focused: bool, stats: &Stats) -> Vec<(u16, u16)> {
        let mut dirty = Vec::new();
        let cursor = core.cursor();
        let mut repaint = Vec::new();
        if frame.shift != 0 && !frame.full {
            let (top, bottom) = (i64::from(frame.shift_top), i64::from(frame.shift_bottom).min(i64::from(self.rows)));
            let src = top + i64::from(frame.shift);
            let n = bottom - top;
            if n > 0 {
                if src >= 0 && src + n <= i64::from(self.rows) {
                    let repainted: Vec<u16> = frame.rows.iter().copied().filter(|r| *r < self.rows).collect();
                    self.shift(frame.shift, top as u16, bottom as u16, &repainted);
                    stats.bump(&stats.0.shifts, 1);
                } else {
                    // A range that does not fit the picture is drawn again, not trusted.
                    repaint.extend(top as u16..bottom as u16);
                }
                dirty.push((top as u16, bottom as u16));
            }
        }
        for row in repaint.into_iter().chain(frame.rows.iter().copied()) {
            if row < self.rows {
                self.paint(core, glyphs, row, cursor, focused, stats);
                dirty.push((row, row + 1));
            }
        }
        dirty
    }
}

#[cfg(test)]
mod tests {
    use super::super::palette;
    use super::*;

    fn p(text: &str, cursor: Option<(usize, usize)>) -> Preedit {
        Preedit { text: text.into(), cursor }
    }

    fn glyphs() -> Glyphs {
        super::super::glyphs_at(&super::super::Look::default(), 120, 1.0).unwrap()
    }

    /// The rows of the test screen. The core takes a frame as a shift when at least half the rows match.
    const R: u16 = 12;

    /// A core of 20×R cells with 100 rows of history and its picture, painted whole once.
    fn screen(glyphs: &mut Glyphs, bytes: &[u8]) -> (TermCore, Image) {
        let mut core = TermCore::new(20, R, 100, palette::palette());
        core.feed(bytes);
        let mut image = Image::new(20, R, glyphs.metrics());
        let frame = core.take_frame();
        image.apply(&core, &frame, glyphs, true, &Stats::default());
        (core, image)
    }

    /// The picture of the core's screen as it is now, every row painted afresh.
    fn repainted(core: &TermCore, glyphs: &mut Glyphs) -> Vec<u8> {
        let mut image = Image::new(20, R, glyphs.metrics());
        let frame = Frame { rows: (0..R).collect(), full: true, shift_bottom: R, ..Frame::default() };
        image.apply(core, &frame, glyphs, true, &Stats::default());
        image.in_order()
    }

    fn lines(from: u32, to: u32) -> Vec<u8> {
        (from..to).map(|i| format!("\r\nline {i}")).collect::<String>().into_bytes()
    }

    /// A screen full of lines `line 0` … `line 11`, the cursor hidden.
    fn full() -> Vec<u8> {
        [b"\x1b[?25lline 0".to_vec(), lines(1, u32::from(R))].concat()
    }

    /// Feeds `bytes`, applies the frame and checks the picture against a fresh one; returns the frame's shift.
    fn step(core: &mut TermCore, image: &mut Image, glyphs: &mut Glyphs, bytes: &[u8], scroll: i32) -> Frame {
        core.feed(bytes);
        core.scroll(scroll);
        let frame = core.take_frame();
        let stats = Stats::default();
        image.apply(core, &frame, glyphs, true, &stats);
        assert_eq!(stats.shifts(), u64::from(frame.shift != 0), "the frame was taken as a shift: {frame:?}");
        assert!(image.in_order() == repainted(core, glyphs), "the shifted picture differs from a full repaint: {frame:?}");
        frame
    }

    #[test]
    fn a_shift_by_one_turns_the_ring_and_copies_only_the_kept_rows() {
        let mut g = glyphs();
        let (mut core, mut image) = screen(&mut g, &full());
        let frame = step(&mut core, &mut image, &mut g, &lines(12, 13), 0);
        assert_eq!((frame.shift, frame.shift_top, frame.shift_bottom), (1, 0, 11));
        assert_eq!(image.first, 1, "the ring turned by one row instead of moving eleven rows of pixels");
        step(&mut core, &mut image, &mut g, &lines(13, 14), 0);
        assert_eq!(image.first, 2);
    }

    #[test]
    fn shifts_by_several_rows_and_by_half_the_screen_match_a_full_repaint() {
        let mut g = glyphs();
        let (mut core, mut image) = screen(&mut g, &full());
        let frame = step(&mut core, &mut image, &mut g, &lines(12, 15), 0);
        assert_eq!((frame.shift, image.first), (3, 3));
        let frame = step(&mut core, &mut image, &mut g, &lines(15, 21), 0);
        assert_eq!((frame.shift, image.first), (6, 9), "the largest shift the core takes: half the screen");
        let frame = step(&mut core, &mut image, &mut g, &lines(21, 25), 0);
        assert_eq!((frame.shift, image.first), (4, 1), "the ring wraps around its end");
        // more new rows than the screen holds: nothing is left to shift, every row is drawn
        assert_eq!(step(&mut core, &mut image, &mut g, &lines(25, 50), 0).shift, 0);
        step(&mut core, &mut image, &mut g, &lines(50, 51), 0);
    }

    #[test]
    fn scrolling_the_history_back_and_forth_turns_the_ring_both_ways() {
        let mut g = glyphs();
        let (mut core, mut image) = screen(&mut g, &[full(), lines(12, 40)].concat());
        let frame = step(&mut core, &mut image, &mut g, b"", 1);
        assert_eq!((frame.shift, frame.shift_top, frame.shift_bottom), (-1, 1, R), "one row back into the history");
        assert_eq!(image.first, R - 1, "every row moved, none is kept: the ring turned back");
        assert_eq!(step(&mut core, &mut image, &mut g, b"", 4).shift, -4);
        assert_eq!(step(&mut core, &mut image, &mut g, b"", -2).shift, 2);
        step(&mut core, &mut image, &mut g, b"", -3);
        assert_eq!(core.display_offset(), 0);
    }

    #[test]
    fn rows_outside_a_scroll_region_keep_their_pixels() {
        let mut g = glyphs();
        // a status row at the bottom, the region above it scrolls: the ring turns and the status row is copied back
        let start = [b"\x1b[?25l\x1b[12;1H\x1b[7mstatus\x1b[0m\x1b[1;11r\x1b[1;1Hline 0".to_vec(), lines(1, 11)].concat();
        let (mut core, mut image) = screen(&mut g, &start);
        let frame = step(&mut core, &mut image, &mut g, b"\r\nf", 0);
        assert_eq!((frame.shift, frame.shift_top, frame.shift_bottom), (1, 0, 10));
        assert_eq!(image.first, 1);
        // a region of seven rows in the middle, five rows kept around it
        let frame = step(&mut core, &mut image, &mut g, b"\x1b[3;9r\x1b[9;1H\r\nx", 0);
        assert_eq!((frame.shift, frame.shift_top, frame.shift_bottom, image.first), (1, 2, 8, 2));
        // the same region scrolled down (a negative shift)
        let frame = step(&mut core, &mut image, &mut g, b"\x1b[3;1H\x1bM", 0);
        assert_eq!((frame.shift, frame.shift_top, frame.shift_bottom, image.first), (-1, 3, 9, 1));
        step(&mut core, &mut image, &mut g, b"\x1b[r\x1b[12;1H\r\nz", 0);
    }

    /// Every slot of the ring filled with the number of the terminal row it shows.
    fn numbered(glyphs: &Glyphs) -> Image {
        let mut image = Image::new(4, R, glyphs.metrics());
        let rb = image.row_bytes();
        for r in 0..R {
            let at = image.at(r);
            image.data[at..at + rb].fill(r as u8);
        }
        image
    }

    fn shown(image: &Image) -> Vec<u8> {
        image.in_order().chunks(image.row_bytes()).map(|row| row[0]).collect()
    }

    /// The core never gives such a frame (it takes a shift only when half the rows match), but a range with more
    /// rows kept around it than moved is copied in place, and one shorter than its shift too; up and down.
    #[test]
    fn a_short_range_with_many_kept_rows_is_copied_in_place() {
        let g = glyphs();
        let mut image = numbered(&g);
        image.shift(1, 2, 5, &[5]);
        assert_eq!(image.first, 0, "three rows move, eight are kept: the ring stays");
        assert_eq!(shown(&image), [0, 1, 3, 4, 5, 5, 6, 7, 8, 9, 10, 11], "rows 2..5 show rows 3..6; row 5 waits for its paint");
        let mut image = numbered(&g);
        image.shift(-2, 4, 7, &[2, 3]);
        assert_eq!(shown(&image), [0, 1, 2, 3, 2, 3, 4, 7, 8, 9, 10, 11]);
        let mut image = numbered(&g);
        image.shift(3, 0, 2, &[]);
        assert_eq!(shown(&image), [3, 4, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11], "a range shorter than its shift");
    }

    #[test]
    fn a_turn_copies_the_kept_rows_round_the_end_of_the_ring_in_chain_order() {
        let g = glyphs();
        let mut image = numbered(&g);
        // rows 0, 1 and 11 kept, 2..10 move up by two, 9 and 10 wait for their paint
        image.shift(2, 2, 9, &[9, 10]);
        assert_eq!(image.first, 2, "seven rows move, three are kept: the ring turns");
        assert_eq!(&shown(&image)[..9], [0, 1, 4, 5, 6, 7, 8, 9, 10]);
        assert_eq!(shown(&image)[11], 11);
        image.shift(-1, 1, 12, &[0]);
        assert_eq!(image.first, 1);
        assert_eq!(&shown(&image)[1..10], [0, 1, 4, 5, 6, 7, 8, 9, 10]);
    }

    #[test]
    fn kept_rows_above_and_below_a_region_survive_a_turn_round_the_end_of_the_ring() {
        let mut g = glyphs();
        // a title on the first row, a status on the last, the rows between scroll: the last row's new slot is the
        // old slot of the first row, so the first row must be copied before it is overwritten
        let start = [
            b"\x1b[?25l\x1b[1;1H\x1b[7mtitle\x1b[0m\x1b[12;1H\x1b[7mstatus\x1b[0m\x1b[2;11r\x1b[2;1Hline 1".to_vec(),
            lines(2, 11),
        ]
        .concat();
        let (mut core, mut image) = screen(&mut g, &start);
        for i in 0..14 {
            let frame = step(&mut core, &mut image, &mut g, format!("\r\nnew {i}").as_bytes(), 0);
            assert_eq!((frame.shift, frame.shift_top, frame.shift_bottom), (1, 1, 10));
        }
        assert_eq!(image.first, 2, "14 turns of one row on a ring of 12");
    }

    #[test]
    fn the_cursor_and_the_selection_are_drawn_where_they_are_after_a_shift() {
        let mut g = glyphs();
        // the cursor shown, a selection on row 3
        let (mut core, mut image) = screen(&mut g, &full()[6..]);
        core.select_start(3, 0, false, rustam_term::SelectKind::Cell);
        core.select_update(3, 5, true);
        step(&mut core, &mut image, &mut g, b"", 0);
        let frame = step(&mut core, &mut image, &mut g, b"\r\nline 12", 0);
        assert_eq!((frame.shift, image.first), (1, 1), "{frame:?}");
        assert!(frame.rows.contains(&(R - 1)), "the cursor's new row is drawn: {frame:?}");
        assert_eq!(core.selection_text().as_deref(), Some("line 3"), "the selection rode up with its text");
        step(&mut core, &mut image, &mut g, b"\x1b[2;3H", 0);
    }

    #[test]
    fn the_picture_is_handed_out_in_screen_order_around_the_seam() {
        let mut g = glyphs();
        let (mut core, mut image) = screen(&mut g, &full());
        step(&mut core, &mut image, &mut g, &lines(12, 15), 0);
        let rb = image.row_bytes();
        let [(y0, head), (y1, tail)] = image.parts();
        assert_eq!((y0, y1), (0, 9 * image.cell_h), "rows 0..9 stand before the seam, 9..12 after it");
        assert_eq!((head.len(), tail.len()), (9 * rb, 3 * rb));
    }

    #[test]
    fn the_preview_stands_from_the_cursor_cell_one_column_per_letter() {
        let cells = p("при", None).cells(4, 20);
        assert_eq!(cells.iter().map(|c| (c.col, c.c, c.wide)).collect::<Vec<_>>(), vec![(4, 'п', false), (5, 'р', false), (6, 'и', false)]);
    }

    #[test]
    fn wide_letters_take_two_columns_and_marks_ride_on_the_letter_before() {
        let cells = p("你e\u{301}", None).cells(0, 20);
        assert_eq!(cells.len(), 2);
        assert!(cells[0].wide && cells[0].col == 0);
        assert_eq!((cells[1].col, cells[1].extra.clone()), (2, vec!['\u{301}']));
    }

    #[test]
    fn the_preview_takes_the_columns_the_core_gives_the_same_text() {
        // 🚀 (U+1F680) and ✅ (U+2705) are wide in the core, the Hangul filler U+1160 is zero-width: the preview's own
        // table gave the first two one column and the filler a cell of its own
        let text = "a🚀✅e\u{301}你\u{1160}z";
        let mut core = TermCore::new(40, 2, 0, palette::palette());
        core.feed(text.as_bytes());
        let from_core: Vec<(u16, char, Vec<char>, bool)> =
            core.row(0).into_iter().filter(|c| c.c != ' ').map(|c| (c.col, c.c, c.extra, c.wide)).collect();
        let from_preview: Vec<_> = p(text, None).cells(0, 40).into_iter().map(|c| (c.col, c.c, c.extra, c.wide)).collect();
        assert_eq!(from_preview, from_core);
        assert_eq!(from_preview.last().map(|c| c.0), Some(8), "a 1, 🚀 2, ✅ 2, e 1, 你 2: z stands at column 8");
    }

    #[test]
    fn what_does_not_fit_the_row_is_cut_off() {
        assert_eq!(p("abcd", None).cells(2, 4).len(), 2);
        assert_eq!(p("a你", None).cells(1, 4).len(), 2, "a wide letter needs both columns");
        assert_eq!(p("a你", None).cells(2, 4).len(), 1);
        assert!(p("a", None).cells(4, 4).is_empty());
    }

    #[test]
    fn the_marked_range_is_in_bytes_and_empty_ranges_mark_nothing() {
        let cells = p("абв", Some((2, 4))).cells(0, 10);
        assert_eq!(cells.iter().map(|c| c.marked).collect::<Vec<_>>(), vec![false, true, false]);
        assert!(p("абв", Some((2, 2))).cells(0, 10).iter().all(|c| !c.marked));
    }

    /// The picture of `core` as it is now, every row painted afresh, at any size.
    fn repainted_at(core: &TermCore, glyphs: &mut Glyphs, focused: bool) -> Vec<u8> {
        let (cols, rows) = core.size();
        let mut image = Image::new(cols, rows, glyphs.metrics());
        let frame = Frame { rows: (0..rows).collect(), full: true, shift_bottom: rows, ..Frame::default() };
        image.apply(core, &frame, glyphs, focused, &Stats::default());
        image.in_order()
    }

    /// The rows of the picture that differ from a full repaint.
    fn stale_rows(image: &Image, core: &TermCore, glyphs: &mut Glyphs, focused: bool) -> Vec<u16> {
        let fresh = repainted_at(core, glyphs, focused);
        let rb = image.row_bytes();
        image.in_order().chunks(rb).zip(fresh.chunks(rb)).enumerate().filter(|(_, (a, b))| a != b).map(|(i, _)| i as u16).collect()
    }

    /// 400 numbered lines and a footer like Claude Code's below them, the cursor on the footer's row 15.
    fn numbered_lines(cols: u16, rows: u16) -> TermCore {
        let mut core = TermCore::new(cols, rows, 1000, palette::palette());
        let body: String = (1..=400).map(|i| format!("\x1b[34m{i}\x1b[m\r\n")).collect();
        core.feed(body.as_bytes());
        core.feed(b"\r\n* Worked for 4s\r\n\r\n------ p1-4 -\r\n> \r\n------\r\n  >> bypass permissions on\x1b[5A\x1b[3G");
        core
    }

    /// Takes a frame, applies it as the pane does and checks the picture against a fresh one.
    fn frame_matches(core: &mut TermCore, image: &mut Image, glyphs: &mut Glyphs, focused: bool, log: &[String]) -> Frame {
        let frame = core.take_frame();
        image.apply(core, &frame, glyphs, focused, &Stats::default());
        let stale = stale_rows(image, core, glyphs, focused);
        assert!(stale.is_empty(), "stale rows {stale:?} after {log:#?}, last frame {frame:?}");
        frame
    }

    /// A block cursor drawn hollow while the window had no focus, the view scrolled and the focus back before the frame:
    /// the row with the hollow cursor matched the cursor's new row and was moved there by the shift, so the focused window
    /// showed a hollow cursor (the pane drew the cursor row at the focus change outside a frame; the core never knew).
    #[test]
    fn a_focus_change_between_a_scroll_and_its_frame_draws_the_cursor_row_again() {
        let mut g = glyphs();
        let mut core = numbered_lines(30, 21);
        let mut image = Image::new(30, 21, g.metrics());
        frame_matches(&mut core, &mut image, &mut g, false, &[]);
        assert_eq!(core.cursor().map(|c| c.row), Some(15));
        core.scroll(5);
        core.set_focused(true);
        let frame = frame_matches(&mut core, &mut image, &mut g, true, &["scroll 5, focus".into()]);
        assert_eq!(frame.shift, -5, "{frame:?}");
        assert!(frame.rows.contains(&20), "the cursor's row is drawn, not carried: {frame:?}");
    }

    /// Steps of the view as a touchpad makes them (several between frames, either way), output, cursor-row repaints and
    /// focus changes between them, on a narrow and a wide grid: after every frame the picture equals a full repaint.
    #[test]
    fn scroll_steps_between_frames_leave_no_stale_rows() {
        let mut g = glyphs();
        for &(cols, rows) in &[(30u16, 21u16), (80, 21)] {
            for seed in 0..30u64 {
                let mut core = numbered_lines(cols, rows);
                let mut image = Image::new(cols, rows, g.metrics());
                let mut focused = false;
                let mut log = Vec::new();
                frame_matches(&mut core, &mut image, &mut g, focused, &log);
                let mut s = seed;
                for _ in 0..60 {
                    s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    let r = (s >> 33) as u32;
                    match r % 6 {
                        0 | 1 => {
                            let k = (r / 6 % 10) as i32 + 1;
                            let k = if (r / 60).is_multiple_of(3) { -k } else { k };
                            core.scroll(k);
                            log.push(format!("scroll {k}"));
                        }
                        2 => {
                            log.push("frame".into());
                            frame_matches(&mut core, &mut image, &mut g, focused, &log);
                        }
                        3 => {
                            if let Some((row, _)) = core.cursor_cell() {
                                image.apply(&core, &Frame { rows: vec![row], ..Frame::default() }, &mut g, focused, &Stats::default());
                                core.row_repainted(row);
                                log.push(format!("cursor row {row}"));
                            }
                        }
                        4 => {
                            focused = !focused;
                            core.set_focused(focused);
                            log.push(format!("focus {focused}"));
                        }
                        _ => {
                            core.feed(b"\x1b7\x1b[16;1H\x1b[2K* Worked for 5s\x1b8");
                            log.push("output".into());
                        }
                    }
                }
            }
        }
    }

    /// The colours seen in the cell (`row`, `col`) of the picture.
    fn cell_colors(image: &Image, row: u16, col: u16) -> std::collections::HashSet<[u8; 3]> {
        let pixels = image.in_order();
        let width = image.width() as usize;
        let (x0, y0) = (usize::from(col) * image.cell_w as usize, usize::from(row) * image.cell_h as usize);
        let mut seen = std::collections::HashSet::new();
        for y in y0..y0 + image.cell_h as usize {
            for x in x0..x0 + image.cell_w as usize {
                let p = (y * width + x) * 4;
                seen.insert([pixels[p], pixels[p + 1], pixels[p + 2]]);
            }
        }
        seen
    }

    /// The block cursor takes the program's colour (OSC 12) and the table's again after OSC 112; the letter under it
    /// is the role `TermCursorText` on any background, not the cell's background (as the old hub's VTE draws it).
    #[test]
    fn the_cursor_is_the_programs_color_and_its_letter_the_tables() {
        let mut g = glyphs();
        // a letter on blue, the cursor brought back onto it
        let (mut core, mut image) = screen(&mut g, b"\x1b[44mW\x1b[m\x1b[D");
        let seen = cell_colors(&image, 0, 0);
        assert!(seen.contains(&rustam_style::Role::TermCursor.rgb()) && seen.contains(&rustam_style::Role::TermCursorText.rgb()), "{seen:?}");
        assert!(!seen.contains(&rustam_style::Role::ansi(4).rgb()), "not the cell's background: {seen:?}");
        core.feed(b"\x1b]12;#ff0000\x07");
        let frame = core.take_frame();
        image.apply(&core, &frame, &mut g, true, &Stats::default());
        let seen = cell_colors(&image, 0, 0);
        assert!(seen.contains(&[0xff, 0, 0]) && !seen.contains(&rustam_style::Role::TermCursor.rgb()), "OSC 12: {seen:?}");
        core.feed(b"\x1b]112\x07");
        let frame = core.take_frame();
        image.apply(&core, &frame, &mut g, true, &Stats::default());
        assert!(cell_colors(&image, 0, 0).contains(&rustam_style::Role::TermCursor.rgb()), "OSC 112 gives the table's colour back");
    }
}
