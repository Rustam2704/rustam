//! Window-side terminal state and row-oriented frame changes.

use std::any::Any;
use std::cell::RefCell;
use std::hash::Hasher;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Instant;

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionRange, SelectionType};
use alacritty_terminal::term::cell::{Cell as TermCell, Flags};
use alacritty_terminal::term::color::{COUNT as COLOR_COUNT, Colors};
use alacritty_terminal::term::{Config, MIN_COLUMNS, MIN_SCREEN_LINES, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, NamedColor, Processor};
use rustam_keys::{KittyFlags, Modes, MouseEncoding, MouseMode};
use rustc_hash::FxHasher;

pub use alacritty_terminal::vte::ansi::CursorShape;

/// The cells a character takes on this core's grid, as the core counts them when it is printed (`Term::input`:
/// `c.width()` of `unicode-width`): `None` is not printed (a control character), 0 rides on the cell before it,
/// 2 is a wide character. Text the core does not hold (the input method's preview) is laid out by the same count.
pub fn char_width(c: char) -> Option<usize> {
    unicode_width::UnicodeWidthChar::width(c)
}

/// The colors the core draws its cells with, all of them: the window hands the one table in (`TermCore::new`,
/// `set_palette`), the core keeps no colors of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub fg: [u8; 3],
    pub bg: [u8; 3],
    pub cursor: [u8; 3],
    /// Text and background of selected cells (VTE's highlight colors).
    pub selection_fg: [u8; 3],
    pub selection_bg: [u8; 3],
    /// The tint of marked lines (`Screen::show_lines`).
    pub mark: [u8; 3],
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
    /// Drawn faint (SGR 2, the `DIM` flag): a program's hint rather than text, such as Claude Code's grey
    /// `Try "…"` suggestion in an empty input box.
    pub faint: bool,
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

struct FingerprintView {
    cursor: Option<Cursor>,
    caret: Option<(u16, u16)>,
    range: Option<SelectionRange>,
    mark: Option<SelectionRange>,
    plain_bg: bool,
}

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

/// The terminal crate's state and what the frames are compared with: everything `TermCore` guards.
struct Screen {
    term: Term<NoEvents>,
    parser: Processor,
    cols: u16,
    rows: u16,
    scrollback: usize,
    palette: Palette,
    shown: Vec<Fingerprint>,
    /// The program's colors (OSC 4/10/11/12 and their resets) the shown rows were drawn with: the fingerprints
    /// hold the cells' colors as the program named them, so a change of what a name means repaints everything.
    shown_colors: Colors,
    /// The window draws something of its own on the cursor's cell (`set_caret_drawn`).
    caret_drawn: bool,
    /// The window has the keyboard focus (`set_focused`): the window draws a block cursor hollow without it, so the
    /// cursor row's fingerprint holds it.
    focused: bool,
    full: bool,
}

impl Screen {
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
            shown_colors: Colors::default(),
            caret_drawn: false,
            focused: false,
            full: true,
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        let before = self.selected_text_if_any();
        self.parser.advance(&mut self.term, bytes);
        self.drop_selection_if_text_changed(before);
        self.drop_mark_out_of_history();
    }

    /// The core keeps the mark on its lines as they scroll, and when they go out of the top of a full history it
    /// keeps a mark of nothing: lines that left the history leave no mark behind.
    fn drop_mark_out_of_history(&mut self) {
        if self.term.mark.is_some() && self.mark_range().is_none() {
            self.term.mark = None;
        }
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
            self.drop_mark_out_of_history();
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

    fn set_wrapped(&mut self, lines: &[u16]) {
        let grid = self.term.grid_mut();
        let (rows, last) = (grid.screen_lines(), Column(grid.columns().saturating_sub(1)));
        for &line in lines.iter().filter(|&&l| usize::from(l) < rows) {
            grid[Line(i32::from(line))][last].flags.insert(Flags::WRAPLINE);
        }
    }

    /// A term built after a panic takes the place of the one that panicked: nothing of the picture is known to match
    /// it, so the next frame is full. The palette, the size asked for and the caret stay: they are the window's.
    fn rebuilt(&mut self, cols: u16, rows: u16, (term, parser): (Term<NoEvents>, Processor)) {
        (self.term, self.parser, self.cols, self.rows) = (term, parser, cols, rows);
        self.shown.clear();
        self.shown_colors = Colors::default();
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

    /// The window draws on the cursor's cell (the input method's preview, see `cursor_cell`): while it does, that
    /// cell is part of its row's fingerprint even when the program hides the cursor, so a move of the hidden cursor
    /// to another row repaints the row it left and the row it came to. The window draws the row at once and says so
    /// with `row_repainted`.
    pub fn set_caret_drawn(&mut self, drawn: bool) {
        self.caret_drawn = drawn;
    }

    /// The window got or lost the keyboard focus. The cursor's look depends on it (a block is drawn hollow without the
    /// focus), so it is part of the cursor row's fingerprint: the next frame draws the cursor row again, and a row the
    /// picture drew under the other focus never stands in for it after a shift.
    pub fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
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

    /// The cursor's colour: the program's (OSC 12) while it has set one, the table's after OSC 112 or before any.
    /// A change of it repaints the whole screen (`take_frame` compares the program's colors).
    pub fn cursor_color(&self) -> [u8; 3] {
        self.color_index(NamedColor::Cursor as usize)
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
            257 => self.palette.bg,
            // DimForeground: the text, dimmed as the `DIM` flag dims it (alacritty's foreground × 2/3).
            268 => dim(self.color_index(NamedColor::Foreground as usize)),
            258 => self.palette.cursor,
            259..=266 => dim(self.palette.ansi[index - 259]),
            _ => self.palette.fg,
        }
    }

    /// `marked`: the cell is on the lines of the mark (`show_lines`): its background is tinted, its text keeps its
    /// colours, so it does not read as a selection.
    fn cell<'a>(&self, col: u16, source: &'a TermCell, selected: bool, marked: bool) -> Option<CellView<'a>> {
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
            fg = dim(fg);
        }
        if flags.contains(Flags::HIDDEN) {
            fg = bg;
        }
        if selected {
            fg = self.palette.selection_fg;
            bg = self.palette.selection_bg;
        } else if marked {
            bg = mark_tint(bg, self.palette.mark);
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
            || marked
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
        let mark = self.mark_range();
        (0..self.cols)
            .filter_map(|col| {
                let source = &grid[line][Column(usize::from(col))];
                let selected = in_selection(range.as_ref(), line, col, source);
                let marked = in_selection(mark.as_ref(), line, col, source);
                self.cell(col, source, selected, marked).map(|cell| cell.owned())
            })
            .collect()
    }

    fn selection_range(&self) -> Option<SelectionRange> {
        self.term
            .selection
            .as_ref()
            .and_then(|selection| selection.to_range(&self.term))
    }

    fn mark_range(&self) -> Option<SelectionRange> {
        self.term
            .mark
            .as_ref()
            .and_then(|mark| mark.to_range(&self.term))
    }

    /// One fingerprint per visible row, from everything `row` and the picture draw it from: the cells as the core
    /// holds them (character, colors as the program named them, flags, combining marks), whether each is selected,
    /// and the cursor. What turns the cells into pixels and is not in them (the core's palette, the selection colors,
    /// the program's colors) repaints everything when it changes (`full`, `shown_colors`).
    fn fingerprints(&self) -> Vec<Fingerprint> {
        let view = self.fingerprint_view();
        (0..self.rows)
            .map(|row| self.fingerprint(&view, row))
            .collect()
    }

    /// What every row's fingerprint takes from outside the row's cells, found once per frame.
    fn fingerprint_view(&self) -> FingerprintView {
        FingerprintView {
            cursor: self.cursor(),
            // The cursor's cell whether the program shows the cursor or not, while the input method's preview
            // stands on it; without a preview a hidden cursor draws nothing, and a scroll keeps reusing the row
            // it leaves.
            caret: self.caret_drawn.then(|| self.cursor_cell()).flatten(),
            range: self.selection_range(),
            mark: self.mark_range(),
            plain_bg:self.term.colors()[NamedColor::Background].is_none(),
        }
    }

    fn fingerprint(&self, view: &FingerprintView, row: u16) -> Fingerprint {
        let line = Line(i32::from(row) - self.display_offset() as i32);
        let cols = Column(usize::from(self.cols));
        let mut hasher = FxHasher::default();
        let mut occupied = false;
        for (col, source) in self.term.grid()[line][..cols].iter().enumerate() {
            let col = col as u16;
            let selected = in_selection(view.range.as_ref(), line, col, source);
            let marked = in_selection(view.mark.as_ref(), line, col, source);
            let extra = source.zerowidth();
            hasher.write_u64(
                u64::from(source.c)
                    | u64::from(source.flags.bits()) << 21
                    | color_bits(source.fg) << 37,
            );
            hasher.write_u64(
                color_bits(source.bg)
                    | u64::from(selected) << 26
                    | u64::from(extra.is_some()) << 27
                    | u64::from(marked) << 28,
            );
            if let Some(extra) = extra {
                hasher.write_usize(extra.len());
                for &c in extra {
                    hasher.write_u32(u32::from(c));
                }
            }
            if !occupied {
                occupied = marked || self.occupies(col, source, selected, view.plain_bg);
            }
        }
        if let Some((_, col)) = view.caret.filter(|&(r, _)| r == row) {
            hasher.write_u32(1 << 16 | u32::from(col));
        }
        if let Some(c) = view.cursor.filter(|c| c.row == row) {
            hasher.write_u32(2 << 16 | u32::from(c.col));
            hasher.write_u8(c.shape as u8);
            hasher.write_u8(u8::from(c.wide));
            hasher.write_u8(u8::from(self.focused));
        }
        Fingerprint {
            hash: hasher.finish(),
            occupied,
        }
    }

    /// The window drew `row` again from the core as it is now, outside a frame (the input method's preview on the
    /// cursor's row): the picture's row is this row's fingerprint now, and the next frame compares with it.
    pub fn row_repainted(&mut self, row: u16) {
        if usize::from(row) < self.shown.len() {
            let view = self.fingerprint_view();
            self.shown[usize::from(row)] = self.fingerprint(&view, row);
        }
    }

    /// Whether `cell` draws the cell (it is not blank on the default background), deciding by the raw cell where
    /// it can and resolving the colors only for a blank cell on a background that may differ from the default.
    fn occupies(&self, col: u16, source: &TermCell, selected: bool, plain_bg: bool) -> bool {
        let flags = source.flags;
        if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            return false;
        }
        if selected
            || source.c != ' ' && source.c != '\t'
            || source.zerowidth().is_some_and(|extra| !extra.is_empty())
            || flags.intersects(Flags::ALL_UNDERLINES | Flags::STRIKEOUT)
        {
            return true;
        }
        if plain_bg
            && source.bg == Color::Named(NamedColor::Background)
            && !flags.contains(Flags::INVERSE)
        {
            return false;
        }
        self.cell(col, source, selected, false).is_some()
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

    /// The text of every row the terminal holds: the oldest row of the history first, the screen's last row last, and
    /// whether the row goes on in the next one (the program's line was longer than the terminal is wide: a soft wrap).
    /// A row that ends its line is without its trailing blanks (as `row_text`). Its index is what `show_lines` takes.
    pub fn all_lines(&self) -> Vec<(String, bool)> {
        let grid = self.term.grid();
        let (top, bottom) = (grid.topmost_line().0, grid.bottommost_line().0);
        let columns = usize::from(self.cols).min(grid.columns());
        (top..=bottom).map(|line| {
            let row = &grid[Line(line)];
            let mut text = String::new();
            for col in 0..columns {
                let cell = &row[Column(col)];
                if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                    continue;
                }
                text.push(cell.c);
                if let Some(extra) = cell.zerowidth() {
                    text.extend(extra);
                }
            }
            let wraps = columns > 0 && row[Column(grid.columns() - 1)].flags.contains(Flags::WRAPLINE);
            if !wraps {
                text.truncate(text.trim_end().len());
            }
            (text, wraps)
        }).collect()
    }

    /// Lines `first..=last` of `all_lines` are brought into the view, the first of them a quarter of the view down from
    /// its top (as near as the history allows), and marked whole (`Term::mark`, a tint under them: not a selection, so
    /// nothing copies it and the owner's own selection stays). The core keeps the mark on these lines as output scrolls
    /// them and drops it when they are erased or leave the history; the window drops it at the next input, a scroll by
    /// the owner or another mark (`clear_mark`). False when there is no such line.
    pub fn show_lines(&mut self, first: usize, last: usize) -> bool {
        let grid = self.term.grid();
        let history = grid.history_size();
        let total = history + grid.screen_lines();
        if self.rows == 0 || self.cols == 0 || first > last || last >= total {
            return false;
        }
        let row = usize::from(self.rows) / 4;
        let wanted = (history + row).saturating_sub(first).min(history);
        let now = self.display_offset();
        self.term.scroll_display(Scroll::Delta(wanted as i32 - now as i32));
        let at = |k: usize| Line(k as i32 - history as i32);
        let mut mark = Selection::new(SelectionType::Lines, Point::new(at(first), Column(0)), Side::Left);
        mark.update(Point::new(at(last), self.term.grid().last_column()), Side::Right);
        self.term.mark = Some(mark);
        true
    }

    /// The mark of `show_lines` goes. True when there was one.
    pub fn clear_mark(&mut self) -> bool {
        self.term.mark.take().is_some()
    }

    /// Whether lines are marked (`show_lines`) and still held.
    pub fn has_mark(&self) -> bool {
        self.mark_range().is_some()
    }

    /// The marked lines as indices of `all_lines` (first, last), where output has moved them to.
    pub fn marked_lines(&self) -> Option<(usize, usize)> {
        let range = self.mark_range()?;
        let history = self.term.grid().history_size() as i32;
        let at = |line: Line| usize::try_from(line.0 + history).unwrap_or(0);
        Some((at(range.start.line), at(range.end.line)))
    }

    pub fn has_selection(&self) -> bool {
        self.term
            .selection
            .as_ref()
            .is_some_and(|selection| !selection.is_empty())
    }

    /// The first and the last selected cell `(row, column)` of a selection that runs along the rows, both included,
    /// in reading order; the rows are counted from the top of the view as it is scrolled now. A word or a line
    /// selection gives the cells it grew to. `None` without a selection, for a block (it is not a run of the text),
    /// and when an end lies outside the view.
    pub fn selection_span(&self) -> Option<((u16, u16), (u16, u16))> {
        let range = self.term.selection.as_ref()?.to_range(&self.term)?;
        if range.is_block {
            return None;
        }
        let offset = i32::try_from(self.display_offset()).ok()?;
        let cell = |point: Point| {
            let row = u16::try_from(point.line.0.checked_add(offset)?).ok().filter(|row| *row < self.rows)?;
            Some((row, u16::try_from(point.column.0).ok()?))
        };
        Some((cell(range.start)?, cell(range.end)?))
    }

    /// The selection was made by whole rows (`SelectKind::Line`, a triple click).
    pub fn selection_by_rows(&self) -> bool {
        self.term.selection.as_ref().is_some_and(|selection| selection.ty == SelectionType::Lines && !selection.is_empty())
    }

    pub fn selection_text(&self) -> Option<String> {
        if !self.has_selection() {
            return None;
        }
        self.term
            .selection_to_string()
            .filter(|text| !text.is_empty())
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
            let faint = source.flags.contains(Flags::DIM);
            out.push(RowChar { c: source.c, col, width, faint });
            if let Some(extra) = source.zerowidth() {
                out.extend(extra.iter().map(|&c| RowChar { c, col, width: 0, faint }));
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

    /// The OSC 8 link the program put on a visible cell, whatever text it shows (an address found in the text is not one).
    pub fn explicit_link(&self, row: u16, col: u16) -> Option<Link> {
        if row >= self.rows || col >= self.cols {
            return None;
        }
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
        let colors = self.term.colors();
        if (0..COLOR_COUNT).any(|i| colors[i] != self.shown_colors[i]) {
            self.shown_colors = *colors;
            self.full = true;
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

/// The window's terminal core: every touch of the terminal crate's state (the parse of output, a read of the grid)
/// goes through one guard, `read` or `run`, as the session's core does (`rustam-session/src/core.rs`). A panic in it
/// rebuilds the term at once, empty and of the same size, and leaves its reason for the owner (`take_fault`); the call
/// that panicked gives an empty answer, the next one works on the new term.
pub struct TermCore {
    /// Inside a cell so that a read through `&self` (the picture reads the rows) can put a new term in place of the
    /// one that panicked under it.
    screen: RefCell<Screen>,
    /// The reason of the first panic the owner has not taken yet.
    fault: std::cell::Cell<Option<String>>,
    #[cfg(any(test, feature = "inject"))]
    inject: std::cell::Cell<Inject>,
}

/// Panics planted by a test where the terminal crate could panic (`TermCore::inject`).
#[cfg(any(test, feature = "inject"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Inject {
    #[default]
    None,
    /// The next parse of output.
    Feed,
    /// The next read of the grid.
    Read,
    /// The next parse, and the build of the term after it at the size it had.
    FeedAndBuild,
}

/// The text a panic was raised with.
fn panic_reason(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic without a message".into())
}

impl TermCore {
    pub fn new(cols: u16, rows: u16, scrollback: usize, palette: Palette) -> Self {
        Self {
            screen: RefCell::new(Screen::new(cols, rows, scrollback, palette)),
            fault: std::cell::Cell::new(None),
            #[cfg(any(test, feature = "inject"))]
            inject: std::cell::Cell::new(Inject::None),
        }
    }

    /// Plants a panic where the terminal crate could raise one, as a fault inside it would.
    #[cfg(any(test, feature = "inject"))]
    pub fn inject(&self, at: Inject) {
        self.inject.set(at);
    }

    #[cfg(any(test, feature = "inject"))]
    fn injected(&self, at: Inject) -> bool {
        let planted = self.inject.get();
        let hit = planted == at || at == Inject::Feed && planted == Inject::FeedAndBuild;
        if hit && planted != Inject::FeedAndBuild {
            self.inject.set(Inject::None);
        }
        hit
    }

    /// The reason of a panic inside the terminal crate since the last call; the term was rebuilt empty then.
    pub fn take_fault(&mut self) -> Option<String> {
        self.fault.get_mut().take()
    }

    /// A read of the term under the guard: a panic rebuilds it (`recover`) and this read gives the empty answer.
    fn read<R: Default>(&self, f: impl FnOnce(&Screen) -> R) -> R {
        let result = catch_unwind(AssertUnwindSafe(|| {
            let screen = self.screen.borrow();
            #[cfg(any(test, feature = "inject"))]
            if self.injected(Inject::Read) {
                panic!("injected read panic");
            }
            f(&screen)
        }));
        result.unwrap_or_else(|payload| {
            self.recover(payload.as_ref());
            R::default()
        })
    }

    /// A change of the term under the same guard.
    fn run<R: Default>(&mut self, f: impl FnOnce(&mut Screen) -> R) -> R {
        let screen = self.screen.get_mut();
        match catch_unwind(AssertUnwindSafe(|| f(screen))) {
            Ok(result) => result,
            Err(payload) => {
                self.recover(payload.as_ref());
                R::default()
            }
        }
    }

    /// A new term of the same size takes the place of the one that panicked. A size the term cannot be built at falls
    /// back to 80×24 until the window sets the next one; a term that cannot be built at all is a fault of the terminal
    /// crate itself, and the window ends with it (as the session does).
    fn recover(&self, payload: &(dyn Any + Send)) {
        let reason = panic_reason(payload);
        let first = self.fault.take();
        self.fault.set(first.or(Some(reason)));
        let mut screen = self.screen.borrow_mut();
        let (cols, rows, scrollback) = (screen.cols, screen.rows, screen.scrollback);
        #[cfg(any(test, feature = "inject"))]
        let fail = self.inject.replace(Inject::None) == Inject::FeedAndBuild;
        let built = catch_unwind(move || {
            #[cfg(any(test, feature = "inject"))]
            if fail {
                panic!("injected Term::new panic");
            }
            Screen::terminal(cols, rows, scrollback)
        });
        match built {
            Ok(built) => screen.rebuilt(cols, rows, built),
            Err(_) => screen.rebuilt(80, 24, Screen::terminal(80, 24, scrollback)),
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        #[cfg(any(test, feature = "inject"))]
        let inject = self.injected(Inject::Feed);
        self.run(|s| {
            #[cfg(any(test, feature = "inject"))]
            if inject {
                panic!("injected parse panic");
            }
            s.feed(bytes)
        });
    }
    pub fn sync_deadline(&self) -> Option<Instant> {
        self.read(Screen::sync_deadline)
    }
    pub fn in_sync_block(&self) -> bool {
        self.read(Screen::in_sync_block)
    }
    pub fn expire_sync(&mut self) {
        self.run(Screen::expire_sync);
    }
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.run(|s| s.resize(cols, rows));
    }
    pub fn reset(&mut self) {
        self.run(Screen::reset);
    }
    /// The visible row goes on in the next one (its last cell carries the wrap flag).
    pub fn wraps_into_next(&self, row: u16) -> bool {
        self.read(|s| row < s.rows && s.wraps(row))
    }
    /// The last cell of each of these rows of the shown screen wraps into the next row: what a session's snapshot
    /// stream cannot say (`Message::SnapshotWraps`). A row outside the screen is ignored.
    pub fn set_wrapped(&mut self, lines: &[u16]) {
        self.run(|s| s.set_wrapped(lines));
    }
    /// Not the term's: no guard.
    pub fn set_palette(&mut self, palette: Palette) {
        self.screen.get_mut().set_palette(palette);
    }
    /// Not the term's: no guard.
    pub fn size(&self) -> (u16, u16) {
        self.screen.borrow().size()
    }
    pub fn display_offset(&self) -> usize {
        self.read(Screen::display_offset)
    }
    pub fn history_len(&self) -> usize {
        self.read(Screen::history_len)
    }
    pub fn scroll(&mut self, lines: i32) {
        self.run(|s| s.scroll(lines));
    }
    pub fn scroll_to_bottom(&mut self) {
        self.run(Screen::scroll_to_bottom);
    }
    pub fn modes(&self) -> Modes {
        self.read(Screen::modes)
    }
    /// See `Screen::cursor_cell`.
    pub fn cursor_cell(&self) -> Option<(u16, u16)> {
        self.read(Screen::cursor_cell)
    }
    /// See `Screen::set_caret_drawn`; not the term's: no guard.
    pub fn set_caret_drawn(&mut self, drawn: bool) {
        self.screen.get_mut().set_caret_drawn(drawn);
    }
    /// See `Screen::set_focused`; not the term's: no guard.
    pub fn set_focused(&mut self, focused: bool) {
        self.screen.get_mut().set_focused(focused);
    }
    pub fn cursor(&self) -> Option<Cursor> {
        self.read(Screen::cursor)
    }
    /// See `Screen::cursor_color`.
    pub fn cursor_color(&self) -> [u8; 3] {
        self.read(Screen::cursor_color)
    }
    pub fn row(&self, row: u16) -> Vec<Cell> {
        self.read(|s| s.row(row))
    }
    /// See `Screen::row_repainted`.
    pub fn row_repainted(&mut self, row: u16) {
        self.run(|s| s.row_repainted(row));
    }
    /// See `Screen::select_start`.
    pub fn select_start(&mut self, row: u16, col: u16, right_half: bool, kind: SelectKind) {
        self.run(|s| s.select_start(row, col, right_half, kind));
    }
    pub fn select_update(&mut self, row: u16, col: u16, right_half: bool) {
        self.run(|s| s.select_update(row, col, right_half));
    }
    pub fn select_clear(&mut self) {
        self.run(Screen::select_clear);
    }
    /// See `Screen::select_all`.
    pub fn select_all(&mut self) {
        self.run(Screen::select_all);
    }
    pub fn has_selection(&self) -> bool {
        self.read(Screen::has_selection)
    }
    /// See `Screen::selection_span`.
    pub fn selection_span(&self) -> Option<((u16, u16), (u16, u16))> {
        self.read(Screen::selection_span)
    }
    /// See `Screen::selection_by_rows`.
    pub fn selection_by_rows(&self) -> bool {
        self.read(Screen::selection_by_rows)
    }
    pub fn selection_text(&self) -> Option<String> {
        self.read(Screen::selection_text)
    }
    /// See `Screen::row_text`.
    pub fn row_text(&self, row: u16) -> String {
        self.read(|s| s.row_text(row))
    }
    /// See `Screen::all_lines`.
    pub fn all_lines(&self) -> Vec<(String, bool)> {
        self.read(Screen::all_lines)
    }
    /// See `Screen::show_lines`.
    pub fn show_lines(&mut self, first: usize, last: usize) -> bool {
        self.run(|s| s.show_lines(first, last))
    }
    /// See `Screen::clear_mark`.
    pub fn clear_mark(&mut self) -> bool {
        self.run(Screen::clear_mark)
    }
    /// See `Screen::has_mark`.
    pub fn has_mark(&self) -> bool {
        self.read(Screen::has_mark)
    }
    /// See `Screen::marked_lines`.
    pub fn marked_lines(&self) -> Option<(usize, usize)> {
        self.read(Screen::marked_lines)
    }
    /// See `Screen::row_cells`.
    pub fn row_cells(&self, row: u16) -> Vec<RowChar> {
        self.read(|s| s.row_cells(row))
    }
    /// See `Screen::link_at`.
    pub fn link_at(&self, row: u16, col: u16) -> Option<Link> {
        self.read(|s| s.link_at(row, col))
    }
    /// See `Screen::explicit_link`.
    pub fn explicit_link(&self, row: u16, col: u16) -> Option<Link> {
        self.read(|s| s.explicit_link(row, col))
    }
    pub fn take_frame(&mut self) -> Frame {
        self.run(Screen::take_frame)
    }
}

/// A dimmed colour (SGR 2, the Dim* colors): each component × 2/3, as alacritty does.
fn dim(c: [u8; 3]) -> [u8; 3] {
    c.map(|v| (u16::from(v) * 2 / 3) as u8)
}

/// A cell's color as the program named it, in 26 bits: the kind in the top two, the value below.
fn color_bits(color: Color) -> u64 {
    match color {
        Color::Spec(rgb) => u64::from(rgb.r) << 16 | u64::from(rgb.g) << 8 | u64::from(rgb.b),
        Color::Indexed(index) => 1 << 24 | u64::from(index),
        Color::Named(named) => 2 << 24 | named as u64,
    }
}

/// The background of a marked cell (`Screen::show_lines`): its own background turned towards a steel blue, so the
/// marked lines stand out in any theme while their text keeps the program's colours (a selection repaints both).
fn mark_tint(bg: [u8; 3], mark: [u8; 3]) -> [u8; 3] {
    [0, 1, 2].map(|i| ((u16::from(bg[i]) * 9 + u16::from(mark[i]) * 7) / 16) as u8)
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
            selection_fg: [0x0C; 3],
            selection_bg: [0xF3; 3],
            mark: [64, 112, 168],
            ansi,
        }
    }

    fn core(cols: u16, rows: u16) -> TermCore {
        TermCore::new(cols, rows, 100, palette())
    }

    /// Every line the core holds, history first; `show_lines` scrolls a line of the history to a quarter of the view
    /// and selects its lines whole, and the selection stays on that text while more output scrolls it.
    #[test]
    fn all_lines_and_show_lines_reach_into_the_history() {
        let mut term = core(20, 8);
        for i in 0..40 {
            term.feed(format!("line {i}\r\n").as_bytes());
        }
        let lines = term.all_lines();
        assert_eq!(lines.len(), term.history_len() + 8);
        assert_eq!(lines[0], ("line 0".to_owned(), false));
        assert_eq!(lines[10], ("line 10".to_owned(), false));
        // A line longer than the terminal is wide goes on in the next row: the row says so.
        term.feed(b"abcdefghijklmnopqrstuvwxyz\r\n");
        let wrapped = term.all_lines();
        let at = wrapped.iter().position(|(text, _)| text.starts_with("abcdefghij")).expect("the long line");
        assert_eq!(wrapped[at], ("abcdefghijklmnopqrst".to_owned(), true));
        assert_eq!(wrapped[at + 1], ("uvwxyz".to_owned(), false));
        assert!(term.show_lines(10, 11));
        assert_eq!(term.row_text(2), "line 10", "a quarter of 8 rows down");
        assert!(term.has_mark());
        assert!(term.show_lines(0, 0), "the oldest line: the view stands at the top of the history");
        assert_eq!(term.row_text(0), "line 0");
        assert!(!term.show_lines(5, lines.len() + 3), "no such line");
    }

    /// The lines `show_lines` marks are tinted, not selected: nothing copies them, a selection the owner had stays, the
    /// mark rides on its lines as output scrolls them and goes when they leave the history or the window drops it.
    #[test]
    fn a_mark_is_not_a_selection_and_moves_with_its_lines() {
        let mut term = core(20, 8);
        for i in 0..40 {
            term.feed(format!("line {i}\r\n").as_bytes());
        }
        term.select_start(6, 0, false, SelectKind::Cell);
        term.select_update(6, 3, true);
        let owned = term.selection_text();
        assert!(owned.is_some());
        assert!(term.show_lines(10, 11));
        assert_eq!(term.selection_text(), owned, "the owner's selection is not taken");
        term.select_clear();
        assert!(!term.has_selection(), "the mark is no selection: Ctrl+C has nothing to copy");
        assert!(term.has_mark());
        let tinted = |term: &TermCore, row: u16| term.row(row).first().map(|c| c.bg);
        assert_eq!(tinted(&term, 2), Some(mark_tint(palette().bg, palette().mark)), "the marked line's background is tinted");
        assert_ne!(Some(mark_tint(palette().bg, palette().mark)), Some(palette().selection_bg));
        assert_ne!(tinted(&term, 1), Some(mark_tint(palette().bg, palette().mark)), "the line above is not marked");
        // Output scrolls the history under a view held up: the view and the mark stay on «line 10».
        term.feed(b"more\r\nand more\r\n");
        let row = (0..8).find(|&r| term.row_text(r) == "line 10").expect("line 10 still in the view");
        assert_eq!(tinted(&term, row), Some(mark_tint(palette().bg, palette().mark)), "the mark moved with its line");
        assert!(term.clear_mark());
        assert!(!term.has_mark() && !term.clear_mark());
        // Marked lines that leave the history take the mark with them.
        assert!(term.show_lines(0, 0));
        for i in 0..200 {
            term.feed(format!("flood {i}\r\n").as_bytes());
        }
        assert!(!term.has_mark(), "the line left the history: no mark is left");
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

    /// DimForeground (268) is the text dimmed, not the background; with the program's text colour it dims that.
    #[test]
    fn dim_foreground_is_the_text_dimmed() {
        let mut term = core(12, 2);
        let dim_fg = |t: &TermCore| t.screen.borrow().color(Color::Named(NamedColor::DimForeground));
        assert_eq!(dim_fg(&term), dim(palette().fg));
        assert_ne!(dim_fg(&term), palette().bg);
        term.feed(b"\x1b]10;rgb:c0/90/60\x07");
        assert_eq!(dim_fg(&term), [0x80, 0x60, 0x40]);
    }

    /// OSC 12 gives the cursor the program's colour, OSC 112 gives it back to the table.
    #[test]
    fn the_cursor_color_is_the_programs_until_reset() {
        let mut term = core(12, 2);
        assert_eq!(term.cursor_color(), palette().cursor);
        term.feed(b"\x1b]12;#ff0000\x07");
        assert_eq!(term.cursor_color(), [0xff, 0, 0]);
        term.feed(b"\x1b]112\x07");
        assert_eq!(term.cursor_color(), palette().cursor);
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
    fn selection_span_names_the_first_and_the_last_selected_cell() {
        let mut term = core(20, 4);
        term.feed(b"foo (bar baz) qux\r\nline two\r\nthird");
        assert_eq!(term.selection_span(), None);
        // by cells: a press on the right half of a cell leaves that cell out, a pointer on a left half too
        term.select_start(0, 0, false, SelectKind::Cell);
        assert_eq!(term.selection_span(), None, "a press alone selects nothing");
        term.select_update(0, 4, true);
        assert_eq!(term.selection_span(), Some(((0, 0), (0, 4))));
        term.select_start(0, 4, true, SelectKind::Cell);
        term.select_update(1, 3, false);
        assert_eq!(term.selection_span(), Some(((0, 5), (1, 2))));
        // dragged backwards: still in reading order
        term.select_start(1, 3, false, SelectKind::Cell);
        term.select_update(0, 5, false);
        assert_eq!(term.selection_span(), Some(((0, 5), (1, 2))));
        // a word and a line give the cells they grew to
        term.select_start(0, 6, false, SelectKind::Word);
        assert_eq!(term.selection_span(), Some(((0, 5), (0, 7))));
        term.select_start(1, 2, false, SelectKind::Line);
        assert_eq!(term.selection_span(), Some(((1, 0), (1, 19))));
        // a block is not a run of the text
        term.select_start(0, 1, false, SelectKind::Block);
        term.select_update(2, 3, true);
        assert!(term.has_selection());
        assert_eq!(term.selection_span(), None);
    }

    #[test]
    fn selection_span_is_counted_from_the_top_of_the_view() {
        let mut term = core(12, 4);
        for i in 0..10 {
            term.feed(format!("L{i:02}").as_bytes());
            if i < 9 {
                term.feed(b"\r\n");
            }
        }
        term.select_start(2, 0, false, SelectKind::Cell);
        term.select_update(3, 2, true);
        assert_eq!(term.selection_text().as_deref(), Some("L08\nL09"));
        assert_eq!(term.selection_span(), Some(((2, 0), (3, 2))));
        // the view moves one line into the history: the last selected row is below it now
        term.scroll(1);
        assert_eq!(term.selection_span(), None);
        term.scroll(-1);
        assert_eq!(term.selection_span(), Some(((2, 0), (3, 2))));
        // selected in the history and looked at from the bottom: above the view
        term.scroll(3);
        term.select_start(0, 0, false, SelectKind::Cell);
        term.select_update(0, 2, true);
        assert_eq!(term.selection_span(), Some(((0, 0), (0, 2))));
        term.scroll(-3);
        assert_eq!(term.selection_span(), None);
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
        // the selection's colors are the palette's, not the core's own
        term.set_palette(Palette { selection_fg: [1, 2, 3], selection_bg: [4, 5, 6], ..palette() });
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
    fn a_row_marked_wrapped_by_the_session_continues_into_the_next() {
        // Row 0 ends without the wrap flag (as a snapshot leaves it under a cursor waiting to wrap there); row 1 goes on.
        let mut term = core(16, 4);
        term.feed(b"go https://a.exa\x1b[2;1Hmple/x ok");
        assert_eq!(term.link_at(0, 5).unwrap().url, "https://a.exa", "without the flag the rows are apart");
        term.set_wrapped(&[0, 99]);
        let link = term.link_at(0, 5).unwrap();
        assert_eq!(link.url, "https://a.example/x");
        assert_eq!(link.spans, [(0, 3, 16), (1, 0, 6)]);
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

    #[test]
    fn a_changed_cell_or_its_color_repaints_only_its_row() {
        let mut term = core(12, 4);
        term.feed(b"ab\r\ncd");
        term.take_frame();
        // The cursor comes back to where it stood, so only the written cell differs.
        term.feed(b"\x1b[1;2HX\x1b[2;3H");
        let frame = term.take_frame();
        assert_eq!((frame.full, frame.shift, frame.rows.as_slice()), (false, 0, &[0][..]));
        term.feed(b"\x1b[1;2H\x1b[31mX\x1b[m\x1b[2;3H");
        assert_eq!(term.take_frame().rows, [0], "the same letter in another foreground");
        term.feed(b"\x1b[1;2H\x1b[31;48;2;1;2;3mX\x1b[m\x1b[2;3H");
        assert_eq!(term.take_frame().rows, [0], "the same letter on another background");
        term.feed(b"\x1b[1;2H\x1b[31;48;2;1;2;3;1mX\x1b[m\x1b[2;3H");
        assert_eq!(term.take_frame().rows, [0], "the same letter in bold");
        term.feed(b"\x1b[1;1Ha\xcc\x81\x1b[2;3H");
        assert_eq!(term.take_frame().rows, [0], "a combining mark on the cell");
        assert!(term.take_frame().rows.is_empty());
    }

    #[test]
    fn a_change_of_the_programs_colors_repaints_everything() {
        let mut term = core(12, 4);
        term.feed(b"\x1b[31mab\x1b[m\r\ncd");
        term.take_frame();
        for osc in [
            &b"\x1b]4;1;rgb:ff/00/00\x07"[..],
            b"\x1b]10;rgb:01/02/03\x07",
            b"\x1b]11;rgb:04/05/06\x07",
            b"\x1b]12;rgb:07/08/09\x07",
            b"\x1b]104;1\x07",
            b"\x1b]110\x07",
            b"\x1b]111\x07",
            b"\x1b]112\x07",
        ] {
            term.feed(osc);
            let frame = term.take_frame();
            assert!(frame.full, "{}", String::from_utf8_lossy(osc));
            assert!(!term.take_frame().full);
        }
        term.feed(b"\x1b]4;2;rgb:00/ff/00\x07");
        term.take_frame();
        term.feed(b"\x1b]104\x07");
        assert!(term.take_frame().full, "a reset of the whole table");
        term.set_palette(Palette { selection_fg: [1; 3], selection_bg: [2; 3], ..palette() });
        assert!(term.take_frame().full, "the selection's colors");
    }

    #[test]
    fn hiding_showing_and_moving_a_hidden_cursor_repaint_its_rows() {
        let mut term = core(12, 4);
        term.feed(b"ab\r\ncd");
        term.take_frame();
        term.feed(b"\x1b[?25l");
        assert_eq!(term.take_frame().rows, [1], "hidden");
        term.feed(b"\x1b[4;1H");
        assert!(term.take_frame().rows.is_empty(), "a hidden cursor draws nothing");
        // The preview of the input method stands on the hidden cursor's cell: when that cell goes to another row,
        // both rows are drawn again.
        term.set_caret_drawn(true);
        assert_eq!(term.take_frame().rows, [3], "the preview came, and no one drew it");
        term.feed(b"\x1b[3;5H");
        assert_eq!(term.take_frame().rows, [2, 3], "a hidden cursor under the preview moved");
        term.feed(b"\x1b[3;2H");
        assert_eq!(term.take_frame().rows, [2], "and moved along its row");
        term.set_caret_drawn(false);
        assert_eq!(term.take_frame().rows, [2], "the preview went");
        // The window draws the preview's row itself when the preview comes and goes.
        term.set_caret_drawn(true);
        term.row_repainted(2);
        assert!(term.take_frame().rows.is_empty(), "the drawn row is what the picture holds");
        term.feed(b"\x1b[4;2H");
        assert_eq!(term.take_frame().rows, [2, 3], "the row with the preview is left");
        term.set_caret_drawn(false);
        term.row_repainted(3);
        assert!(term.take_frame().rows.is_empty());
        term.feed(b"\x1b[?25h");
        assert_eq!(term.take_frame().rows, [3], "shown");
        assert!(term.take_frame().rows.is_empty());
    }

    /// A panic in the parse rebuilds the term empty at the same size and leaves its reason once; the next output
    /// lands in the new term, and the next frame is whole.
    #[test]
    fn a_panic_in_the_parse_rebuilds_the_term_and_says_why_once() {
        let mut term = core(12, 4);
        term.feed(b"\x1b[?1049h\x1b[?2004hold");
        term.take_frame();
        term.inject(Inject::Feed);
        term.feed(b"more");
        let reason = term.take_fault().expect("the fault is told");
        assert!(reason.contains("injected parse panic"), "{reason}");
        assert_eq!(term.take_fault(), None, "told once");
        assert_eq!((term.size(), term.row_text(0)), ((12, 4), String::new()), "empty, the same size");
        assert!(!term.modes().alt_screen && !term.modes().bracketed_paste, "the modes went with the term");
        assert!(term.take_frame().full);
        term.feed(b"new");
        assert_eq!(term.row_text(0), "new");
        assert_eq!(term.take_fault(), None);
    }

    /// A panic in a read of the grid through `&self` (the picture reads rows so) gives the empty answer and rebuilds
    /// the term under it; the reads after it see the new term.
    #[test]
    fn a_panic_in_a_read_gives_nothing_and_rebuilds_the_term() {
        let mut term = core(12, 4);
        term.feed(b"hello");
        term.select_start(0, 0, false, SelectKind::Cell);
        term.select_update(0, 3, true);
        term.inject(Inject::Read);
        assert_eq!(term.row(0), Vec::new());
        assert!(term.take_fault().unwrap().contains("injected read panic"));
        assert_eq!(term.row_text(0), "");
        assert!(!term.has_selection(), "the selection went with the term");
        assert!(term.take_frame().full);
    }

    /// The build of the new term panics too: it falls back to 80×24 (the session's rule); the window sets its size
    /// again afterwards.
    #[test]
    fn a_term_that_cannot_be_built_at_its_size_falls_back_to_80_by_24() {
        let mut term = core(12, 4);
        term.inject(Inject::FeedAndBuild);
        term.feed(b"x");
        assert!(term.take_fault().is_some());
        assert_eq!(term.size(), (80, 24));
        term.resize(12, 4);
        term.feed(b"ok");
        assert_eq!((term.size(), term.row_text(0).as_str()), ((12, 4), "ok"));
    }

    /// The status line of an agent: a full screen of text, one row rewritten in place per frame.
    #[test]
    fn frame_cost_one_changing_row_200_by_53() {
        let mut term = TermCore::new(200, 53, 10_000, palette());
        let line = format!("\x1b[32m{}\x1b[m {}\r\n", "y".repeat(100), "z".repeat(80));
        for _ in 0..200 {
            term.feed(line.as_bytes());
        }
        term.take_frame();
        let mut micros = 0.0;
        for i in 0..1_000 {
            term.feed(format!("\r{i:05}").as_bytes());
            let start = Instant::now();
            let frame = term.take_frame();
            micros += start.elapsed().as_secs_f64() * 1_000_000.0;
            assert_eq!(frame.rows.len(), 1);
        }
        eprintln!("take_frame one row average: {:.1} us", micros / 1_000.0);
    }
}
