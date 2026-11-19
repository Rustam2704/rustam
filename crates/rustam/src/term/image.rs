//! The node's own picture of the screen: `cols*cell_w` by `rows*cell_h` pixels, bytes R G B A (opaque), the
//! canvas's own order: the node copies it into the canvas row by row, without a per-pixel swap.
//! One terminal row is one contiguous slice of it, which is what `paint_row` fills.

use std::time::Instant;

use rustam_glyphs::{Cell as GCell, CursorPaint, CursorShape as GShape, Glyphs, Metrics, Underline as GUnderline};
use rustam_term::{Cell, Cursor, CursorShape, Frame, TermCore, Underline};

use super::{Stats, palette};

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
    pub data: Vec<u8>,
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

/// An unfocused window shows the block cursor hollow.
fn cursor_paint(c: Cursor, focused: bool) -> Option<CursorPaint> {
    let shape = match c.shape {
        CursorShape::Block if focused => GShape::Block,
        CursorShape::Block | CursorShape::HollowBlock => GShape::HollowBlock,
        CursorShape::Underline => GShape::Underline,
        CursorShape::Beam => GShape::Beam,
        CursorShape::Hidden => return None,
    };
    Some(CursorPaint { col: c.col, shape, color: palette::CURSOR, wide: c.wide })
}

impl Image {
    pub fn new(cols: u16, rows: u16, metrics: Metrics) -> Self {
        let mut image = Self { preedit: None, cols, rows, cell_w: metrics.cell_w, cell_h: metrics.cell_h, data: Vec::new() };
        let bg = [palette::BG[0], palette::BG[1], palette::BG[2], 255];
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

    fn paint(&mut self, core: &TermCore, glyphs: &mut Glyphs, row: u16, cursor: Option<Cursor>, focused: bool, stats: &Stats) {
        let started = Instant::now();
        let cells = core.row(row);
        let mut converted: Vec<GCell<'_>> = cells.iter().map(glyph_cell).collect();
        let mut cursor = cursor.filter(|c| c.row == row).and_then(|c| cursor_paint(c, focused));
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
                fg: if o.marked { palette::BG } else { palette::FG },
                bg: if o.marked { palette::FG } else { palette::BG },
                bold: false,
                italic: false,
                underline: GUnderline::Single,
                strike: false,
                wide: o.wide,
            }));
        }
        let rb = self.row_bytes();
        let at = usize::from(row) * rb;
        glyphs.paint_row(&mut self.data[at..at + rb], self.cols, palette::BG, &converted, cursor);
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
                    let rb = self.row_bytes();
                    self.data.copy_within(src as usize * rb..(src + n) as usize * rb, top as usize * rb);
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
    use super::*;

    fn p(text: &str, cursor: Option<(usize, usize)>) -> Preedit {
        Preedit { text: text.into(), cursor }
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
}
