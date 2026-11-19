//! Window-side terminal state and row-oriented frame changes.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::Instant;

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionRange, SelectionType};
use alacritty_terminal::term::cell::{Cell as TermCell, Flags};
use alacritty_terminal::term::{Config, MIN_COLUMNS, MIN_SCREEN_LINES, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, Processor};
use rustam_keys::{KittyFlags, Modes, MouseEncoding, MouseMode};

pub use alacritty_terminal::vte::ansi::CursorShape;

/// The cells a character takes on this core's grid, as the core counts them when it is printed (`Term::input`:
/// `c.width()` of `unicode-width`): `None` is not printed (a control character), 0 rides on the cell before it,
/// 2 is a wide character. Text the core does not hold (the input method's preview) is laid out by the same count.
pub fn char_width(c: char) -> Option<usize> {
    unicode_width::UnicodeWidthChar::width(c)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub fg: [u8; 3],
    pub bg: [u8; 3],
    pub cursor: [u8; 3],
    pub ansi: [[u8; 3]; 16],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Underline {
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Cell {
    pub col: u16,
    pub c: char,
    pub extra: Vec<char>,
    pub fg: [u8; 3],
    pub bg: [u8; 3],
    pub bold: bool,
    pub italic: bool,
    pub underline: Underline,
    pub strike: bool,
    pub wide: bool,
}

/// One character of a row with its place (see `TermCore::row_cells`): the one table of widths is the core's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowChar {
    pub c: char,
    /// The column of the cell the character stands in.
    pub col: u16,
    /// The cells it takes: 1, 2 for a wide character, 0 for a combining mark.
    pub width: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub row: u16,
    pub col: u16,
    pub shape: CursorShape,
    pub wide: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    pub shift: i32,
    pub shift_top: u16,
    pub shift_bottom: u16,
    pub rows: Vec<u16>,
    pub full: bool,
}

/// How a selection grows while the pointer moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectKind {
    Cell,
    Word,
    Line,
    Block,
}

/// A link found under a cell. `spans` are `(row, from_col, to_col_exclusive)` in visible rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub url: String,
    pub spans: Vec<(u16, u16, u16)>,
}

const SCHEMES: [&str; 4] = ["https://", "http://", "file://", "mailto:"];

struct NoEvents;
impl EventListener for NoEvents {
    fn send_event(&self, _: Event) {}
}

struct Size {
    cols: u16,
    rows: u16,
}
impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        usize::from(self.rows)
    }
    fn screen_lines(&self) -> usize {
        usize::from(self.rows)
    }
    fn columns(&self) -> usize {
        usize::from(self.cols)
    }
}

#[derive(Clone, Copy, Default)]
struct Fingerprint {
    hash: u64,
    occupied: bool,
}

#[derive(Hash)]
struct CellView<'a> {
    col: u16,
    c: char,
    extra: &'a [char],
    fg: [u8; 3],
    bg: [u8; 3],
    bold: bool,
    italic: bool,
    underline: Underline,
    strike: bool,
    wide: bool,
}

impl CellView<'_> {
    fn owned(&self) -> Cell {
        Cell {
            col: self.col,
            c: self.c,
            extra: self.extra.to_vec(),
            fg: self.fg,
            bg: self.bg,
            bold: self.bold,
            italic: self.italic,
            underline: self.underline,
            strike: self.strike,
            wide: self.wide,
        }
    }
}

pub struct TermCore {
    term: Term<NoEvents>,
    parser: Processor,
    cols: u16,
    rows: u16,
    scrollback: usize,
    palette: Palette,
    shown: Vec<Fingerprint>,
    full: bool,
    selection_fg: [u8; 3],
    selection_bg: [u8; 3],
}

impl TermCore {
    fn terminal(cols: u16, rows: u16, scrollback: usize) -> (Term<NoEvents>, Processor) {
        let config = Config {
            kitty_keyboard: true,
            scrolling_history: scrollback,
            ..Config::default()
        };
        (
            Term::new(config, &Size { cols, rows }, NoEvents),
            Processor::new(),
        )
    }

    /// The core's grid cannot be smaller than `MIN_COLUMNS` × `MIN_SCREEN_LINES` (a zero-sized grid panics in it);
    /// like alacritty's `SizeInfo`, the owner of the size clamps it before handing it to the core.
    fn grid_size(cols: u16, rows: u16) -> (u16, u16) {
        (cols.max(MIN_COLUMNS as u16), rows.max(MIN_SCREEN_LINES as u16))
    }

    pub fn new(cols: u16, rows: u16, scrollback: usize, palette: Palette) -> Self {
        let (cols, rows) = Self::grid_size(cols, rows);
        let (term, parser) = Self::terminal(cols, rows, scrollback);
        Self {
            term,
            parser,
            cols,
            rows,
            scrollback,
            palette,
            shown: Vec::new(),
            full: true,
            selection_fg: [0x0C; 3],
            selection_bg: [0xF3; 3],
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        let before = self.selected_text_if_any();
        self.parser.advance(&mut self.term, bytes);
        self.drop_selection_if_text_changed(before);
    }

    /// Text under the selection, `None` when nothing is selected.
    fn selected_text_if_any(&self) -> Option<Option<String>> {
        self.term
            .selection
            .is_some()
            .then(|| self.term.selection_to_string())
    }

    /// The core drops a selection when lines are erased or scrolled out, but not when a program
    /// prints over selected cells; output that changes the selected text ends the selection.
    fn drop_selection_if_text_changed(&mut self, before: Option<Option<String>>) {
        if let Some(before) = before
            && self.term.selection.is_some()
            && self.term.selection_to_string() != before
        {
            self.term.selection = None;
        }
    }
    pub fn sync_deadline(&self) -> Option<Instant> {
        self.parser.sync_timeout().sync_timeout()
    }
    pub fn in_sync_block(&self) -> bool {
        self.sync_deadline().is_some()
    }
    pub fn expire_sync(&mut self) {
        if self
            .sync_deadline()
            .is_some_and(|deadline| deadline <= Instant::now())
        {
            let before = self.selected_text_if_any();
            self.parser.stop_sync(&mut self.term);
            self.drop_selection_if_text_changed(before);
        }
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        let (cols, rows) = Self::grid_size(cols, rows);
        self.cols = cols;
        self.rows = rows;
        self.term.resize(Size { cols, rows });
        self.full = true;
    }

    pub fn reset(&mut self) {
        (self.term, self.parser) = Self::terminal(self.cols, self.rows, self.scrollback);
        self.full = true;
    }

    pub fn set_palette(&mut self, palette: Palette) {
        self.palette = palette;
        self.full = true;
    }
    pub fn size(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }
    pub fn display_offset(&self) -> usize {
        self.term.grid().display_offset()
    }
    pub fn history_len(&self) -> usize {
        self.term.grid().history_size()
    }
    pub fn scroll(&mut self, lines: i32) {
        self.term.scroll_display(Scroll::Delta(lines));
    }
    pub fn scroll_to_bottom(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
    }

    pub fn modes(&self) -> Modes {
        let m = self.term.mode();
        let mouse = if m.contains(TermMode::MOUSE_MOTION) {
            MouseMode::Motion
        } else if m.contains(TermMode::MOUSE_DRAG) {
            MouseMode::Drag
        } else if m.contains(TermMode::MOUSE_REPORT_CLICK) {
            MouseMode::PressRelease
        } else {
            MouseMode::Off
        };
        let mouse_enc = if m.contains(TermMode::SGR_MOUSE) {
            MouseEncoding::Sgr
        } else if m.contains(TermMode::UTF8_MOUSE) {
            MouseEncoding::Utf8
        } else {
            MouseEncoding::X10
        };
        Modes {
            app_cursor: m.contains(TermMode::APP_CURSOR),
            app_keypad: m.contains(TermMode::APP_KEYPAD),
            alt_sends_esc: true,
            kitty: KittyFlags {
                disambiguate: m.contains(TermMode::DISAMBIGUATE_ESC_CODES),
                report_events: m.contains(TermMode::REPORT_EVENT_TYPES),
                report_alternates: m.contains(TermMode::REPORT_ALTERNATE_KEYS),
                report_all_as_esc: m.contains(TermMode::REPORT_ALL_KEYS_AS_ESC),
                report_text: m.contains(TermMode::REPORT_ASSOCIATED_TEXT),
            },
            bracketed_paste: m.contains(TermMode::BRACKETED_PASTE),
            focus_events: m.contains(TermMode::FOCUS_IN_OUT),
            mouse,
            mouse_enc,
            alternate_scroll: m.contains(TermMode::ALTERNATE_SCROLL),
            alt_screen: m.contains(TermMode::ALT_SCREEN),
        }
    }

    /// Where the program's cursor stands as a visible (row, column), whether the program shows it or not:
    /// Claude Code hides the terminal cursor and draws its own caret at that cell. `None` when scrolled out of view.
    pub fn cursor_cell(&self) -> Option<(u16, u16)> {
        let point = self.term.grid().cursor.point;
        let row = point.line.0 + self.display_offset() as i32;
        (row >= 0 && row < i32::from(self.rows)).then_some((row as u16, point.column.0 as u16))
    }

    pub fn cursor(&self) -> Option<Cursor> {
        let rendered = self.term.renderable_content().cursor;
        if rendered.shape == CursorShape::Hidden {
            return None;
        }
        let row = rendered.point.line.0 + self.display_offset() as i32;
        if row < 0 || row >= i32::from(self.rows) {
            return None;
        }
        let wide = self.term.grid()[rendered.point]
            .flags
            .contains(Flags::WIDE_CHAR);
        Some(Cursor {
            row: row as u16,
            col: rendered.point.column.0 as u16,
            shape: rendered.shape,
            wide,
        })
    }

    fn color(&self, color: Color) -> [u8; 3] {
        match color {
            Color::Spec(rgb) => [rgb.r, rgb.g, rgb.b],
            Color::Indexed(index) => self.color_index(usize::from(index)),
            Color::Named(named) => self.color_index(named as usize),
        }
    }

    fn color_index(&self, index: usize) -> [u8; 3] {
        if let Some(rgb) = self.term.colors()[index] {
            return [rgb.r, rgb.g, rgb.b];
        }
        match index {
            0..=15 => self.palette.ansi[index],
            16..=231 => {
                let n = index - 16;
                let component = |v: usize| if v == 0 { 0 } else { (55 + 40 * v) as u8 };
                [component(n / 36), component((n / 6) % 6), component(n % 6)]
            }
            232..=255 => {
                let gray = (8 + 10 * (index - 232)) as u8;
                [gray; 3]
            }
            256 | 267 => self.palette.fg,
            257 | 268 => self.palette.bg,
            258 => self.palette.cursor,
            259..=266 => self.palette.ansi[index - 259].map(|v| (u16::from(v) * 2 / 3) as u8),
            _ => self.palette.fg,
        }
    }

    fn cell<'a>(&self, col: u16, source: &'a TermCell, selected: bool) -> Option<CellView<'a>> {
        let flags = source.flags;
        if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            return None;
        }
        let mut fg = self.color(source.fg);
        let mut bg = self.color(source.bg);
        if flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if flags.contains(Flags::DIM) {
            fg = fg.map(|v| (u16::from(v) * 2 / 3) as u8);
        }
        if flags.contains(Flags::HIDDEN) {
            fg = bg;
        }
        if selected {
            fg = self.selection_fg;
            bg = self.selection_bg;
        }
        let underline = if flags.contains(Flags::DOUBLE_UNDERLINE) {
            Underline::Double
        } else if flags.contains(Flags::UNDERCURL) {
            Underline::Curly
        } else if flags.contains(Flags::DOTTED_UNDERLINE) {
            Underline::Dotted
        } else if flags.contains(Flags::DASHED_UNDERLINE) {
            Underline::Dashed
        } else if flags.contains(Flags::UNDERLINE) {
            Underline::Single
        } else {
            Underline::None
        };
        let extra = source.zerowidth().unwrap_or_default();
        let visible = selected
            || source.c != ' ' && source.c != '\t'
            || !extra.is_empty()
            || bg != self.palette.bg
            || underline != Underline::None
            || flags.contains(Flags::STRIKEOUT);
        visible.then_some(CellView {
            col,
            c: source.c,
            extra,
            fg,
            bg,
            bold: flags.contains(Flags::BOLD),
            italic: flags.contains(Flags::ITALIC),
            underline,
            strike: flags.contains(Flags::STRIKEOUT),
            wide: flags.contains(Flags::WIDE_CHAR),
        })
    }

    pub fn row(&self, row: u16) -> Vec<Cell> {
        if row >= self.rows {
            return Vec::new();
        }
        let line = Line(i32::from(row) - self.display_offset() as i32);
        let grid = self.term.grid();
        let range = self.selection_range();
        (0..self.cols)
            .filter_map(|col| {
                let source = &grid[line][Column(usize::from(col))];
                let selected = in_selection(range.as_ref(), line, col, source);
                self.cell(col, source, selected).map(|cell| cell.owned())
            })
            .collect()
    }

    fn selection_range(&self) -> Option<SelectionRange> {
        self.term
            .selection
            .as_ref()
            .and_then(|selection| selection.to_range(&self.term))
    }

    fn fingerprints(&self) -> Vec<Fingerprint> {
        let cursor = self.cursor();
        let range = self.selection_range();
        (0..self.rows)
            .map(|row| {
                let line = Line(i32::from(row) - self.display_offset() as i32);
                let grid = self.term.grid();
                let mut hasher = DefaultHasher::new();
                let mut occupied = false;
                for col in 0..self.cols {
                    let source = &grid[line][Column(usize::from(col))];
                    let selected = in_selection(range.as_ref(), line, col, source);
                    if let Some(cell) = self.cell(col, source, selected) {
                        cell.hash(&mut hasher);
                        occupied = true;
                    }
                }
                if let Some(c) = cursor.filter(|c| c.row == row) {
                    c.col.hash(&mut hasher);
                    (c.shape as u8).hash(&mut hasher);
                    c.wide.hash(&mut hasher);
                }
                Fingerprint {
                    hash: hasher.finish(),
                    occupied,
                }
            })
            .collect()
    }

    fn visible_point(&self, row: u16, col: u16) -> Point {
        let row = row.min(self.rows.saturating_sub(1));
        let col = col.min(self.cols.saturating_sub(1));
        Point::new(
            Line(i32::from(row) - self.display_offset() as i32),
            Column(usize::from(col)),
        )
    }

    fn visible_cell(&self, row: u16, col: u16) -> &TermCell {
        let line = Line(i32::from(row) - self.display_offset() as i32);
        &self.term.grid()[line][Column(usize::from(col))]
    }

    /// Starts a selection at a visible cell; `right_half` is the pointer in the right half of it.
    pub fn select_start(&mut self, row: u16, col: u16, right_half: bool, kind: SelectKind) {
        if self.rows == 0 || self.cols == 0 {
            return;
        }
        let ty = match kind {
            SelectKind::Cell => SelectionType::Simple,
            SelectKind::Word => SelectionType::Semantic,
            SelectKind::Line => SelectionType::Lines,
            SelectKind::Block => SelectionType::Block,
        };
        let side = if right_half { Side::Right } else { Side::Left };
        let point = self.visible_point(row, col);
        self.term.selection = Some(Selection::new(ty, point, side));
    }

    pub fn select_update(&mut self, row: u16, col: u16, right_half: bool) {
        if self.rows == 0 || self.cols == 0 {
            return;
        }
        let side = if right_half { Side::Right } else { Side::Left };
        let point = self.visible_point(row, col);
        if let Some(selection) = self.term.selection.as_mut() {
            selection.update(point, side);
        }
    }

    pub fn select_clear(&mut self) {
        self.term.selection = None;
    }

    /// Selects everything the terminal holds: the history and the screen (VTE's `select_all`).
    pub fn select_all(&mut self) {
        if self.rows == 0 || self.cols == 0 {
            return;
        }
        let grid = self.term.grid();
        let (top, bottom, last) = (grid.topmost_line(), grid.bottommost_line(), grid.last_column());
        let mut selection = Selection::new(SelectionType::Simple, Point::new(top, Column(0)), Side::Left);
        selection.update(Point::new(bottom, last), Side::Right);
        self.term.selection = Some(selection);
    }

    pub fn has_selection(&self) -> bool {
        self.term
            .selection
            .as_ref()
            .is_some_and(|selection| !selection.is_empty())
    }

    pub fn selection_text(&self) -> Option<String> {
        if !self.has_selection() {
            return None;
        }
        self.term
            .selection_to_string()
            .filter(|text| !text.is_empty())
    }

    pub fn set_selection_colors(&mut self, fg: [u8; 3], bg: [u8; 3]) {
        self.selection_fg = fg;
        self.selection_bg = bg;
    }

    /// Characters of a visible row without trailing blanks.
    pub fn row_text(&self, row: u16) -> String {
        if row >= self.rows {
            return String::new();
        }
        let mut text = String::new();
        for col in 0..self.cols {
            let source = self.visible_cell(row, col);
            if source
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            text.push(source.c);
            if let Some(extra) = source.zerowidth() {
                text.extend(extra);
            }
        }
        text.truncate(text.trim_end().len());
        text
    }

    /// The characters of a visible row as the core laid them out: each with the column it starts at and the cells it
    /// takes (2 for a wide character, 0 for a combining mark riding on the character before it), from the cells'
    /// flags. The second cell of a wide character is not a character; trailing blanks are dropped, as in `row_text`.
    pub fn row_cells(&self, row: u16) -> Vec<RowChar> {
        if row >= self.rows {
            return Vec::new();
        }
        let mut out = Vec::new();
        for col in 0..self.cols {
            let source = self.visible_cell(row, col);
            if source
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let width = if source.flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 };
            out.push(RowChar { c: source.c, col, width });
            if let Some(extra) = source.zerowidth() {
                out.extend(extra.iter().map(|&c| RowChar { c, col, width: 0 }));
            }
        }
        while out.last().is_some_and(|last| last.c.is_whitespace()) {
            out.pop();
        }
        out
    }

    /// The link under a visible cell: an OSC 8 link first, otherwise an address in the text.
    pub fn link_at(&self, row: u16, col: u16) -> Option<Link> {
        if row >= self.rows || col >= self.cols {
            return None;
        }
        self.explicit_link(row, col)
            .or_else(|| self.text_link(row, col))
    }

    fn explicit_link(&self, row: u16, col: u16) -> Option<Link> {
        let cols = usize::from(self.cols);
        let link = self.visible_cell(row, col).hyperlink()?;
        let same = |index: usize| {
            let source = self.visible_cell((index / cols) as u16, (index % cols) as u16);
            source.hyperlink().is_some_and(|other| other == link)
        };
        let total = cols * usize::from(self.rows);
        let at = usize::from(row) * cols + usize::from(col);
        let mut first = at;
        while first > 0 && same(first - 1) {
            first -= 1;
        }
        let mut last = at;
        while last + 1 < total && same(last + 1) {
            last += 1;
        }
        let spans = (first / cols..=last / cols)
            .map(|r| {
                let from = if r == first / cols { first % cols } else { 0 };
                let to = if r == last / cols {
                    last % cols + 1
                } else {
                    cols
                };
                (r as u16, from as u16, to as u16)
            })
            .collect();
        Some(Link {
            url: link.uri().to_owned(),
            spans,
        })
    }

    fn wraps(&self, row: u16) -> bool {
        self.visible_cell(row, self.cols - 1)
            .flags
            .contains(Flags::WRAPLINE)
    }

    fn text_link(&self, row: u16, col: u16) -> Option<Link> {
        let mut first = row;
        while first > 0 && self.wraps(first - 1) {
            first -= 1;
        }
        let mut last = row;
        while last + 1 < self.rows && self.wraps(last) {
            last += 1;
        }
        // (char, row, col, width) of every glyph of the wrapped logical line.
        let mut glyphs: Vec<(char, u16, u16, u16)> = Vec::new();
        let mut hit = None;
        for r in first..=last {
            for c in 0..self.cols {
                let source = self.visible_cell(r, c);
                if source
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                let width = if source.flags.contains(Flags::WIDE_CHAR) {
                    2
                } else {
                    1
                };
                if r == row && (c..c + width).contains(&col) {
                    hit = Some(glyphs.len());
                }
                glyphs.push((source.c, r, c, width));
            }
        }
        let hit = hit?;
        let separator = |c: char| c.is_whitespace() || c.is_control();
        if separator(glyphs[hit].0) {
            return None;
        }
        let mut from = hit;
        while from > 0 && !separator(glyphs[from - 1].0) {
            from -= 1;
        }
        let mut to = hit + 1;
        while to < glyphs.len() && !separator(glyphs[to].0) {
            to += 1;
        }
        let token: Vec<char> = glyphs[from..to].iter().map(|g| g.0).collect();
        let starts: Vec<(usize, usize)> = (0..token.len())
            .filter(|&i| i == 0 || !token[i - 1].is_alphanumeric())
            .filter_map(|i| scheme_len(&token[i..]).map(|len| (i, len)))
            .collect();
        let index = starts.iter().rposition(|&(start, _)| start <= hit - from)?;
        let (start, scheme) = starts[index];
        let mut end = starts.get(index + 1).map_or(token.len(), |&(next, _)| next);
        end = trimmed_end(&token, start, end);
        if end <= start + scheme || hit - from >= end {
            return None;
        }
        let mut spans: Vec<(u16, u16, u16)> = Vec::new();
        for &(_, r, c, width) in &glyphs[from + start..from + end] {
            match spans.last_mut() {
                Some(span) if span.0 == r => span.2 = c + width,
                _ => spans.push((r, c, c + width)),
            }
        }
        Some(Link {
            url: token[start..end].iter().collect(),
            spans,
        })
    }

    pub fn take_frame(&mut self) -> Frame {
        if self.in_sync_block() {
            return Frame::default();
        }
        let next = self.fingerprints();
        let n = next.len();
        if self.full || self.shown.len() != n {
            self.shown = next;
            self.full = false;
            return Frame {
                rows: (0..self.rows).collect(),
                full: true,
                shift_bottom: self.rows,
                ..Frame::default()
            };
        }
        let (shift, top, bottom) = best_shift(&self.shown, &next);
        let rows = (0..n)
            .filter(|&i| {
                if i >= top && i < bottom {
                    return false;
                }
                next[i].hash != self.shown[i].hash
            })
            .map(|i| i as u16)
            .collect();
        self.shown = next;
        Frame {
            shift,
            shift_top: top as u16,
            shift_bottom: bottom as u16,
            rows,
            full: false,
        }
    }
}

fn in_selection(range: Option<&SelectionRange>, line: Line, col: u16, source: &TermCell) -> bool {
    let Some(range) = range else {
        return false;
    };
    let column = usize::from(col);
    range.contains(Point::new(line, Column(column)))
        || source.flags.contains(Flags::WIDE_CHAR)
            && range.contains(Point::new(line, Column(column + 1)))
}

/// Length of the address scheme the text starts with, if any.
fn scheme_len(text: &[char]) -> Option<usize> {
    SCHEMES.iter().find_map(|scheme| {
        let len = scheme.chars().count();
        let matches = text.len() >= len
            && text
                .iter()
                .zip(scheme.chars())
                .all(|(a, b)| a.eq_ignore_ascii_case(&b));
        matches.then_some(len)
    })
}

/// End of an address inside `token[start..end]` without trailing punctuation that is not part of it.
fn trimmed_end(token: &[char], start: usize, mut end: usize) -> usize {
    let count =
        |from: usize, to: usize, c: char| token[from..to].iter().filter(|&&x| x == c).count();
    while end > start {
        let drop = match token[end - 1] {
            '.' | ',' | '\'' | '"' => true,
            ')' => count(start, end, '(') < count(start, end, ')'),
            ']' => count(start, end, '[') < count(start, end, ']'),
            _ => false,
        };
        if !drop {
            break;
        }
        end -= 1;
    }
    end
}

fn best_shift(old: &[Fingerprint], new: &[Fingerprint]) -> (i32, usize, usize) {
    let n = new.len();
    if old.iter().zip(new).all(|(a, b)| a.hash == b.hash) {
        return (0, 0, 0);
    }
    let mut best = (0, 0, 0);
    for shift in -(n as i32 - 1)..=(n as i32 - 1) {
        if shift == 0 {
            continue;
        }
        let mut start = 0;
        let mut occupied = false;
        for (i, entry) in new
            .iter()
            .map(Some)
            .chain(std::iter::once(None))
            .enumerate()
        {
            let j = i as i32 + shift;
            let matched = entry
                .is_some_and(|entry| j >= 0 && j < n as i32 && entry.hash == old[j as usize].hash);
            if matched {
                if !occupied {
                    occupied = entry.is_some_and(|entry| entry.occupied);
                }
            } else {
                if occupied && i - start > best.2 - best.1 {
                    best = (shift, start, i);
                }
                start = i + 1;
                occupied = false;
            }
        }
    }
    if best.2 - best.1 < n.div_ceil(2) {
        (0, 0, 0)
    } else {
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn palette() -> Palette {
        let mut ansi = [[0; 3]; 16];
        ansi[1] = [180, 20, 30];
        Palette {
            fg: [230, 231, 232],
            bg: [1, 2, 3],
            cursor: [255; 3],
            ansi,
        }
    }

    fn core(cols: u16, rows: u16) -> TermCore {
        TermCore::new(cols, rows, 100, palette())
    }

    #[test]
    fn printing_and_cursor_motion() {
        let mut term = core(12, 4);
        assert!(term.take_frame().full);
        term.feed(b"hello");
        assert_eq!(term.take_frame().rows, [0]);
        term.feed(b"\x1b[2;1H");
        assert_eq!(term.take_frame().rows, [0, 1]);
        assert_eq!(term.row(0)[0].c, 'h');
        assert_eq!(term.cursor().unwrap().row, 1);
    }

    #[test]
    fn full_screen_scroll_is_reused() {
        let mut term = core(12, 10);
        term.feed(b"\x1b[?25l");
        for i in 0..10 {
            term.feed(format!("L{i:02}").as_bytes());
            if i < 9 {
                term.feed(b"\r\n");
            }
        }
        term.take_frame();
        term.feed(b"\n");
        let frame = term.take_frame();
        assert_eq!(
            (frame.shift, frame.shift_top, frame.shift_bottom),
            (1, 0, 9)
        );
        assert_eq!(frame.rows, [9]);
    }

    #[test]
    fn scroll_region_is_reused() {
        let mut term = core(12, 12);
        term.feed(b"\x1b[?25l");
        for i in 1..=12 {
            term.feed(format!("\x1b[{i};1HR{i:02}").as_bytes());
        }
        term.feed(b"\x1b[2;10r\x1b[10;1H");
        term.take_frame();
        term.feed(b"\n");
        let frame = term.take_frame();
        assert_eq!(
            (frame.shift, frame.shift_top, frame.shift_bottom),
            (1, 1, 9)
        );
        assert_eq!(frame.rows, [9]);
    }

    #[test]
    fn history_scroll_finds_negative_shift() {
        let mut term = core(12, 10);
        term.feed(b"\x1b[?25l");
        for i in 0..20 {
            term.feed(format!("L{i:02}").as_bytes());
            if i < 19 {
                term.feed(b"\r\n");
            }
        }
        term.take_frame();
        assert!(term.history_len() >= 10);
        term.scroll(3);
        assert_eq!(term.display_offset(), 3);
        let frame = term.take_frame();
        assert_eq!(
            (frame.shift, frame.shift_top, frame.shift_bottom),
            (-3, 3, 10)
        );
        assert_eq!(frame.rows, [0, 1, 2]);
        term.scroll_to_bottom();
        assert_eq!(term.display_offset(), 0);
    }

    #[test]
    fn sync_block_defers_frame_and_expiry_releases_it() {
        let mut term = core(12, 4);
        term.take_frame();
        term.feed(b"\x1b[?2026hhello");
        assert!(term.in_sync_block());
        assert_eq!(term.take_frame(), Frame::default());
        term.feed(b"\x1b[?2026l");
        assert!(!term.in_sync_block());
        assert_eq!(term.take_frame().rows, [0]);

        term.feed(b"\x1b[?2026hworld");
        let deadline = term.sync_deadline().unwrap();
        while Instant::now() < deadline {
            std::hint::spin_loop();
        }
        term.expire_sync();
        assert!(!term.in_sync_block());
        assert_eq!(term.take_frame().rows, [0]);
    }

    #[test]
    fn colors_wide_and_combining() {
        let mut term = core(20, 4);
        term.feed(b"\x1b[31mA\x1b[38;5;196mB\x1b[38;2;1;2;3mC\x1b[48;2;4;5;6m\x1b[7mD");
        let cells = term.row(0);
        assert_eq!(cells[0].fg, [180, 20, 30]);
        assert_eq!(cells[1].fg, [255, 0, 0]);
        assert_eq!(cells[2].fg, [1, 2, 3]);
        assert_eq!((cells[3].fg, cells[3].bg), ([4, 5, 6], [1, 2, 3]));

        term.feed(b"\x1b]4;1;rgb:12/34/56\x07\x1b[0m\x1b[31mE");
        assert_eq!(term.row(0)[4].fg, [0x12, 0x34, 0x56]);
        term.feed("你e\u{301}".as_bytes());
        let cells = term.row(0);
        assert_eq!(cells[5].c, '你');
        assert!(cells[5].wide);
        assert_eq!(cells[6].col, 7);
        assert_eq!(cells[6].extra, ['\u{301}']);
    }

    #[test]
    fn default_color_overrides_dim_and_hidden() {
        let mut term = core(12, 2);
        term.feed(b"\x1b]10;rgb:c0/90/60\x07\x1b]11;rgb:10/20/30\x07A\x1b[2mB\x1b[8mC");
        let cells = term.row(0);
        assert_eq!(
            (cells[0].fg, cells[0].bg),
            ([0xc0, 0x90, 0x60], [0x10, 0x20, 0x30])
        );
        assert_eq!(cells[1].fg, [0x80, 0x60, 0x40]);
        assert_eq!(cells[2].fg, cells[2].bg);
    }

    #[test]
    fn modes_resize_reset_and_empty_shift() {
        let mut term = core(12, 4);
        term.feed(b"\x1b[>1u\x1b[?1h\x1b[?1000h\x1b[?1006h\x1b[?2004h\x1b[?1004h\x1b=");
        let modes = term.modes();
        assert!(modes.kitty.disambiguate && modes.app_cursor && modes.bracketed_paste);
        assert!(modes.app_keypad && modes.focus_events && modes.alternate_scroll);
        assert_eq!(modes.mouse, MouseMode::PressRelease);
        assert_eq!(modes.mouse_enc, MouseEncoding::Sgr);
        term.feed(b"\x1b[>31u");
        let kitty = term.modes().kitty;
        assert!(
            kitty.disambiguate
                && kitty.report_events
                && kitty.report_alternates
                && kitty.report_all_as_esc
                && kitty.report_text
        );
        term.feed(b"\x1b[?1049h");
        assert!(term.modes().alt_screen);
        assert!(!term.modes().kitty.disambiguate);
        term.resize(14, 5);
        assert_eq!(term.size(), (14, 5));
        assert!(term.take_frame().full);
        term.reset();
        assert!(term.take_frame().full);
        term.feed(b"\x1b[?25l");
        term.take_frame();
        term.feed(b"\x1b[2S");
        let frame = term.take_frame();
        assert_eq!(frame.shift, 0);
        assert!(frame.rows.is_empty());
        term.set_palette(palette());
        assert!(term.take_frame().full);
    }

    #[test]
    fn selection_by_cells_in_one_line_and_across_lines() {
        let mut term = core(20, 4);
        term.feed(b"hello world\r\nsecond line");
        term.select_start(0, 0, false, SelectKind::Cell);
        assert!(!term.has_selection());
        assert_eq!(term.selection_text(), None);
        term.select_update(0, 4, true);
        assert!(term.has_selection());
        assert_eq!(term.selection_text().as_deref(), Some("hello"));
        term.select_start(0, 6, false, SelectKind::Cell);
        term.select_update(1, 5, true);
        assert_eq!(term.selection_text().as_deref(), Some("world\nsecond"));

        let mut term = core(10, 4);
        term.feed(b"abcdefghijklmno");
        term.select_start(0, 8, false, SelectKind::Cell);
        term.select_update(1, 2, true);
        assert_eq!(term.selection_text().as_deref(), Some("ijklm"));
    }

    #[test]
    fn selection_by_word_line_and_block() {
        let mut term = core(20, 4);
        term.feed(b"foo (bar baz) qux\r\nline two\r\nthird");
        term.select_start(0, 6, false, SelectKind::Word);
        assert_eq!(term.selection_text().as_deref(), Some("bar"));
        term.select_start(0, 1, false, SelectKind::Word);
        assert_eq!(term.selection_text().as_deref(), Some("foo"));
        term.select_start(1, 2, false, SelectKind::Line);
        assert_eq!(term.selection_text().as_deref(), Some("line two\n"));
        term.select_update(2, 0, false);
        assert_eq!(term.selection_text().as_deref(), Some("line two\nthird\n"));

        let mut term = core(10, 4);
        term.feed(b"abcdef\r\nghijkl\r\nmnopqr");
        term.select_start(0, 1, false, SelectKind::Block);
        term.select_update(2, 3, true);
        assert_eq!(term.selection_text().as_deref(), Some("bcd\nhij\nnop"));
    }

    #[test]
    fn selection_uses_visible_coordinates_after_scroll() {
        let mut term = core(12, 4);
        for i in 0..10 {
            term.feed(format!("L{i:02}").as_bytes());
            if i < 9 {
                term.feed(b"\r\n");
            }
        }
        term.scroll(3);
        assert_eq!(term.row_text(0), "L03");
        term.select_start(0, 0, false, SelectKind::Cell);
        term.select_update(1, 2, true);
        assert_eq!(term.selection_text().as_deref(), Some("L03\nL04"));
        term.scroll(1);
        assert_eq!(term.row_text(0), "L02");
        assert_eq!(term.selection_text().as_deref(), Some("L03\nL04"));
    }

    #[test]
    fn select_all_takes_the_history_and_the_screen() {
        let mut term = core(12, 4);
        for i in 0..10 {
            term.feed(format!("L{i:02}").as_bytes());
            if i < 9 {
                term.feed(b"\r\n");
            }
        }
        term.select_all();
        let all: Vec<String> = (0..10).map(|i| format!("L{i:02}")).collect();
        assert_eq!(term.selection_text().as_deref(), Some(all.join("\n").as_str()));
    }

    #[test]
    fn clearing_selection_redraws_only_its_rows() {
        let mut term = core(12, 5);
        term.feed(b"\x1b[?25laa\r\nbb\r\ncc\r\ndd");
        term.take_frame();
        term.select_start(1, 0, false, SelectKind::Cell);
        term.select_update(2, 1, true);
        let frame = term.take_frame();
        assert_eq!((frame.shift, frame.rows.as_slice()), (0, &[1, 2][..]));
        term.select_clear();
        assert!(!term.has_selection());
        let frame = term.take_frame();
        assert_eq!((frame.shift, frame.rows.as_slice()), (0, &[1, 2][..]));
        assert!(term.take_frame().rows.is_empty());
    }

    #[test]
    fn selected_empty_cells_are_drawn_with_selection_colors() {
        let mut term = core(12, 2);
        term.feed(b"ab");
        term.select_start(0, 0, false, SelectKind::Cell);
        term.select_update(0, 5, true);
        let cells = term.row(0);
        assert_eq!(cells.len(), 6);
        assert_eq!((cells[0].fg, cells[0].bg), ([0x0C; 3], [0xF3; 3]));
        assert_eq!((cells[5].c, cells[5].bg), (' ', [0xF3; 3]));
        term.set_selection_colors([1, 2, 3], [4, 5, 6]);
        assert_eq!(
            (term.row(0)[4].fg, term.row(0)[4].bg),
            ([1, 2, 3], [4, 5, 6])
        );
        assert!(term.row(1).is_empty());
    }

    #[test]
    fn program_output_into_selected_line_drops_selection() {
        let mut term = core(12, 4);
        term.feed(b"hello\r\nworld");
        term.select_start(0, 0, false, SelectKind::Cell);
        term.select_update(0, 3, true);
        assert!(term.has_selection());
        term.feed(b"\x1b[2;1Hxx");
        assert!(term.has_selection());
        term.feed(b"\x1b[1;1Hxx");
        assert!(!term.has_selection());
        assert_eq!(term.selection_text(), None);

        let mut term = core(12, 4);
        term.feed(b"aa\r\nbb\r\ncc\r\ndd");
        term.select_start(2, 0, false, SelectKind::Cell);
        term.select_update(2, 1, true);
        term.feed(b"\r\nee");
        assert_eq!(term.row_text(1), "cc");
        assert_eq!(term.selection_text().as_deref(), Some("cc"));
    }

    #[test]
    fn explicit_and_text_links() {
        let mut term = core(60, 6);
        term.feed(b"\x1b]8;;https://a.example\x1b\\text\x1b]8;;\x1b\\ tail\r\n");
        let link = term.link_at(0, 2).unwrap();
        assert_eq!(link.url, "https://a.example");
        assert_eq!(link.spans, [(0, 0, 4)]);
        assert_eq!(term.link_at(0, 4), None);
        assert_eq!(term.link_at(0, 7), None);

        term.feed(b"see https://b.example/p?q=1, now\r\n");
        let link = term.link_at(1, 10).unwrap();
        assert_eq!(link.url, "https://b.example/p?q=1");
        assert_eq!(link.spans, [(1, 4, 27)]);
        assert_eq!(term.link_at(1, 1), None);
        assert_eq!(term.link_at(1, 27), None);
        assert_eq!(term.link_at(1, 29), None);

        term.feed(b"(https://a.example/x_(y)) and [mailto:me@a.example].\r\n");
        let link = term.link_at(2, 8).unwrap();
        assert_eq!(link.url, "https://a.example/x_(y)");
        assert_eq!(link.spans, [(2, 1, 24)]);
        assert_eq!(term.link_at(2, 0), None);
        assert_eq!(term.link_at(2, 24), None);
        let link = term.link_at(2, 35).unwrap();
        assert_eq!(link.url, "mailto:me@a.example");
        assert_eq!(term.link_at(9, 0), None);
    }

    #[test]
    fn text_link_continues_on_wrapped_line() {
        let mut term = core(16, 4);
        term.feed(b"go https://a.example/long/path ok");
        let first = term.link_at(0, 5).unwrap();
        let second = term.link_at(1, 3).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.url, "https://a.example/long/path");
        assert_eq!(first.spans, [(0, 3, 16), (1, 0, 14)]);
        assert_eq!(term.link_at(1, 15), None);
    }

    #[test]
    fn row_text_trims_trailing_blanks() {
        let mut term = core(12, 3);
        term.feed("a 你 b  \r\n".as_bytes());
        assert_eq!(term.row_text(0), "a 你 b");
        assert_eq!(term.row_text(1), "");
        assert_eq!(term.row_text(7), "");
    }

    #[test]
    fn frame_cost_200_by_53() {
        let mut term = TermCore::new(200, 53, 10_000, palette());
        let line = format!("{}\r\n", "x".repeat(200));
        for _ in 0..10_000 {
            term.feed(line.as_bytes());
        }
        term.take_frame();
        let mut micros = 0.0;
        for _ in 0..1_000 {
            term.feed(line.as_bytes());
            let start = Instant::now();
            term.take_frame();
            micros += start.elapsed().as_secs_f64() * 1_000_000.0;
        }
        eprintln!("take_frame average: {:.1} us", micros / 1_000.0);
    }
}
