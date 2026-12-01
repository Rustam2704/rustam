//! Terminal core -> byte stream. Feeding the result to an EMPTY core of the same size reproduces
//! history, screen, cursors and every mode of the source core. Only ordinary control sequences the
//! core itself understands are used.
//!
//! Order: primary screen with history, kitty keyboard stacks, (alternate screen), scrolling region,
//! saved cursor, tab stops, palette, title, cursor style, modes, cursor.
use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::{Cursor, Dimensions, Grid};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags, Hyperlink};
use alacritty_terminal::term::color::COUNT;
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::{CharsetIndex, Color, CursorShape, KeyboardModes, StandardCharset};
use std::fmt::{self, Write as _};

/// Upper bound of one snapshot piece.
const CHUNK: usize = 256 * 1024;
/// A piece is cut when it comes this close to the bound (a single cell never needs more).
const CHUNK_MARGIN: usize = 16 * 1024;
const PEN_FLAGS: Flags = Flags::INVERSE
    .union(Flags::BOLD)
    .union(Flags::ITALIC)
    .union(Flags::DIM)
    .union(Flags::HIDDEN)
    .union(Flags::STRIKEOUT)
    .union(Flags::ALL_UNDERLINES);
const SPACERS: Flags = Flags::WIDE_CHAR_SPACER.union(Flags::LEADING_WIDE_CHAR_SPACER);
const ASCII: [StandardCharset; 4] = [StandardCharset::Ascii; 4];

/// Text attributes the receiver currently draws with (what a cursor "template" holds).
#[derive(Clone, PartialEq)]
struct Pen {
    fg: Color,
    bg: Color,
    flags: Flags,
    underline: Option<Color>,
    link: Option<Hyperlink>,
}

impl Pen {
    fn of(cell: &Cell) -> Self {
        Self {
            fg: cell.fg,
            bg: cell.bg,
            flags: cell.flags & PEN_FLAGS,
            underline: cell.underline_color(),
            link: if cell.extra.is_some() { cell.hyperlink() } else { None },
        }
    }
    fn plain() -> Self { Self::of(&Cell::default()) }
}

struct Out {
    chunks: Vec<Vec<u8>>,
    buf: Vec<u8>,
    pen: Pen,
    charsets: [StandardCharset; 4],
}

impl Out {
    fn put(&mut self, bytes: &[u8]) { self.buf.extend_from_slice(bytes); }
    fn w(&mut self, args: fmt::Arguments) {
        let mut s = String::new();
        let _ = s.write_fmt(args);
        self.buf.extend_from_slice(s.as_bytes());
    }
    fn tick(&mut self) {
        if self.buf.len() >= CHUNK - CHUNK_MARGIN { self.chunks.push(std::mem::take(&mut self.buf)); }
    }
    fn set_pen(&mut self, target: &Pen) {
        if *target == self.pen { return; }
        let p = &self.pen;
        if (target.fg, target.bg, target.flags, target.underline) != (p.fg, p.bg, p.flags, p.underline) {
            let mut s = String::from("\x1b[0");
            for (flag, code) in [(Flags::BOLD, "1"), (Flags::DIM, "2"), (Flags::ITALIC, "3"), (Flags::UNDERLINE, "4"),
                (Flags::DOUBLE_UNDERLINE, "4:2"), (Flags::UNDERCURL, "4:3"), (Flags::DOTTED_UNDERLINE, "4:4"),
                (Flags::DASHED_UNDERLINE, "4:5"), (Flags::INVERSE, "7"), (Flags::HIDDEN, "8"), (Flags::STRIKEOUT, "9")] {
                if target.flags.contains(flag) { s.push(';'); s.push_str(code); }
            }
            color_param(&mut s, target.fg, 30);
            color_param(&mut s, target.bg, 40);
            match target.underline {
                Some(Color::Spec(c)) => { let _ = write!(s, ";58;2;{};{};{}", c.r, c.g, c.b); }
                Some(Color::Indexed(i)) => { let _ = write!(s, ";58;5;{i}"); }
                _ => (),
            }
            s.push('m');
            self.put(s.as_bytes());
        }
        if target.link != self.pen.link {
            match &target.link {
                Some(link) => self.w(format_args!("\x1b]8;id={};{}\x1b\\", link.id(), link.uri())),
                None => self.put(b"\x1b]8;;\x1b\\"),
            }
        }
        self.pen = target.clone();
    }
    fn set_charsets(&mut self, target: &[StandardCharset; 4]) {
        for (i, (&want, intro)) in target.iter().zip(['(', ')', '*', '+']).enumerate() {
            if self.charsets[i] != want {
                let final_byte = if want == StandardCharset::Ascii { 'B' } else { '0' };
                self.w(format_args!("\x1b{intro}{final_byte}"));
                self.charsets[i] = want;
            }
        }
    }
    fn push_levels(&mut self, levels: &[KeyboardModes]) {
        for level in levels { self.w(format_args!("\x1b[>{}u", level.bits())); }
    }
}

/// Appends the colour parameter for foreground (`base` 30) or background (`base` 40).
fn color_param(s: &mut String, color: Color, base: u32) {
    let ext = base + 8;
    match color {
        Color::Named(n) => {
            let i = n as usize;
            match i {
                0..=7 => { let _ = write!(s, ";{}", base + i as u32); }
                8..=15 => { let _ = write!(s, ";{}", base + 60 + i as u32 - 8); }
                // The default colours are what SGR 0 already set.
                _ => (),
            }
        }
        Color::Spec(c) => { let _ = write!(s, ";{ext};2;{};{};{}", c.r, c.g, c.b); }
        Color::Indexed(i) => { let _ = write!(s, ";{ext};5;{i}"); }
    }
}

/// Writes one cell (and its zero-width characters) at the receiver's cursor, which is at `col`.
/// `keep_pending`: a tab in the last column leaves the wrap pending, as the character before it did. That needs
/// the receiver's saved cursor slot, so the caller passes it only while that slot is free to be overwritten.
fn put_cell(o: &mut Out, cell: &Cell, col: usize, cols: usize, keep_pending: bool) {
    o.set_pen(&Pen::of(cell));
    if cell.c == '\t' {
        // The core stores a tab as a character in the cell where it started. Put a blank in, then
        // let a real tab mark it, then come back to the next cell.
        o.put(b" ");
        if col + 1 == cols && keep_pending {
            // The blank left a wrap pending and the column jump clears it: save the cursor in that state and
            // restore it after the tab, so the next character wraps and marks this cell as wrapped.
            o.w(format_args!("\x1b7\x1b[{}G\t\x1b8", col + 1));
            return;
        }
        o.w(format_args!("\x1b[{}G\t", col + 1));
        if col + 1 < cols { o.w(format_args!("\x1b[{}G", col + 2)); }
        return;
    }
    let mut utf8 = [0u8; 4];
    let c = if cell.c.is_control() { ' ' } else { cell.c };
    o.put(c.encode_utf8(&mut utf8).as_bytes());
    for z in cell.zerowidth().unwrap_or(&[]) { o.put(z.encode_utf8(&mut utf8).as_bytes()); }
}

/// History (if `history`) and screen of `grid`, oldest row first. The receiver's cursor must be at the
/// top left of an empty screen with default attributes.
fn rows(o: &mut Out, grid: &Grid<Cell>, history: bool) {
    let cols = grid.columns();
    if cols == 0 { return; }
    let top = if history { -(grid.history_size() as i32) } else { 0 };
    let bottom = grid.screen_lines() as i32 - 1;
    let blank = Cell::default();
    let plain = Pen::plain();
    let mut prev_wrapped = false;
    let mut prev_leading_spacer = false;
    for line in top..=bottom {
        let row = &grid[Line(line)];
        let mut last = (0..cols).rev().find(|&c| row[Column(c)] != blank);
        // A row that continues a wrapped one must exist for the receiver to set the wrap flag.
        if last.is_none() && prev_wrapped { last = Some(0); }
        let wrapped = row[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
        if let Some(last) = last {
            if prev_wrapped && !prev_leading_spacer && (o.pen != plain || Pen::of(&row[Column(0)]) != plain) {
                // The receiver makes this row when its first character wraps, and a new row is born with the
                // background of the pen that writes that character. Wrap with a blank in the plain pen; the
                // first cell is written over it.
                o.set_pen(&plain);
                o.put(b" \x1b[1G");
            }
            for col in 0..=last {
                let cell = &row[Column(col)];
                if cell.flags.intersects(SPACERS) { continue; }
                put_cell(o, cell, col, cols, wrapped);
                o.tick();
            }
        }
        if line < bottom && !wrapped {
            // New rows are born with the pen's background: leave the pen plain before scrolling.
            o.set_pen(&plain);
            o.put(b"\r\n");
        }
        o.tick();
        prev_wrapped = wrapped;
        // A wide character that did not fit leaves a spacer, not a pending wrap: only a wide character wraps there.
        prev_leading_spacer = row[Column(cols - 1)].flags.contains(Flags::LEADING_WIDE_CHAR_SPACER);
    }
}

/// The receiver's cursor waits to wrap at the end of `line`, whose last cell wraps into the next row in the source:
/// make the flag. A character written now wraps (the flag is set on the last cell) and the saved cursor brings the
/// waiting cursor back; the first cell of the next row, which that character overwrote, is written again. Needs the
/// receiver's saved cursor slot free and a row below (a wrap on the last row would scroll).
fn keep_wrap_flag(o: &mut Out, grid: &Grid<Cell>, line: Line) {
    let Some(last) = grid.columns().checked_sub(1) else { return };
    if !grid[line][Column(last)].flags.contains(Flags::WRAPLINE) || line.0 + 1 >= grid.screen_lines() as i32 { return; }
    let first = &grid[Line(line.0 + 1)][Column(0)];
    let saved = o.pen.clone();
    o.put(b"\x1b7 ");
    o.w(format_args!("\x1b[{};1H", line.0 + 2));
    put_cell(o, first, 0, grid.columns(), false);
    o.put(b"\x1b8");
    // The restored cursor brings its attributes back.
    o.pen = saved;
}

/// Puts the receiver's cursor, attributes and character sets into the state of `cur`.
/// `line_offset` is the scrolling region top while origin mode is on, else 0.
///
/// `wrap_in_stream`: the row's wrap flag is made by the stream itself, not told afterwards by
/// `Message::SnapshotWraps` (which names rows of the shown screen only): for the cursor of the primary screen while
/// the alternate one is shown.
fn place_cursor(o: &mut Out, cur: &Cursor<Cell>, grid: &Grid<Cell>, line_offset: i32, saved_slot_free: bool,
    wrap_in_stream: bool) {
    let (line, col) = (cur.point.line.0, cur.point.column.0);
    o.w(format_args!("\x1b[{};{}H", line - line_offset + 1, col + 1));
    if cur.input_needs_wrap {
        // The only way to get "wrap pending" is to write the last cell of the row again.
        let row = &grid[cur.point.line];
        let mut start = col;
        if row[Column(col)].flags.contains(Flags::WIDE_CHAR_SPACER) && col > 0 {
            start -= 1;
            o.w(format_args!("\x1b[{}G", start + 1));
        }
        o.set_charsets(&ASCII);
        put_cell(o, &row[Column(start)], start, grid.columns(), saved_slot_free);
        if wrap_in_stream { keep_wrap_flag(o, grid, cur.point.line); }
    }
    o.set_pen(&Pen::of(&cur.template));
    o.set_charsets(&[
        cur.charsets[CharsetIndex::G0], cur.charsets[CharsetIndex::G1],
        cur.charsets[CharsetIndex::G2], cur.charsets[CharsetIndex::G3],
    ]);
}

fn kitty_bits(mode: TermMode) -> u8 {
    [(TermMode::DISAMBIGUATE_ESC_CODES, 1), (TermMode::REPORT_EVENT_TYPES, 2), (TermMode::REPORT_ALTERNATE_KEYS, 4),
        (TermMode::REPORT_ALL_KEYS_AS_ESC, 8), (TermMode::REPORT_ASSOCIATED_TEXT, 16)]
        .into_iter().filter(|(flag, _)| mode.contains(*flag)).fold(0, |acc, (_, bit)| acc | bit)
}

fn modes(o: &mut Out, mode: TermMode) {
    let defaults = TermMode::default();
    // (flag, private mode number). Mouse protocols and encodings exclude each other in the core,
    // and only one of each group is ever set.
    for (flag, number) in [(TermMode::SHOW_CURSOR, 25), (TermMode::APP_CURSOR, 1), (TermMode::LINE_WRAP, 7),
        (TermMode::MOUSE_REPORT_CLICK, 1000), (TermMode::MOUSE_DRAG, 1002), (TermMode::MOUSE_MOTION, 1003),
        (TermMode::FOCUS_IN_OUT, 1004), (TermMode::UTF8_MOUSE, 1005), (TermMode::SGR_MOUSE, 1006),
        (TermMode::ALTERNATE_SCROLL, 1007), (TermMode::URGENCY_HINTS, 1042), (TermMode::BRACKETED_PASTE, 2004)] {
        if mode.contains(flag) {
            o.w(format_args!("\x1b[?{number}h"));
        } else if defaults.contains(flag) {
            o.w(format_args!("\x1b[?{number}l"));
        }
    }
    if mode.contains(TermMode::APP_KEYPAD) { o.put(b"\x1b="); }
    if mode.contains(TermMode::INSERT) { o.put(b"\x1b[4h"); }
    if mode.contains(TermMode::LINE_FEED_NEW_LINE) { o.put(b"\x1b[20h"); }
    // Origin mode homes the cursor; the final cursor placement follows.
    if mode.contains(TermMode::ORIGIN) { o.put(b"\x1b[?6h"); }
}

pub fn snapshot<T: EventListener>(term: &Term<T>) -> Vec<Vec<u8>> {
    let mut o = Out { chunks: Vec::new(), buf: Vec::new(), pen: Pen::plain(), charsets: ASCII };
    let mode = *term.mode();
    let alt = mode.contains(TermMode::ALT_SCREEN);
    let (active_stack, inactive_stack) = term.keyboard_mode_stacks();
    let (primary, primary_stack, alt_stack) = if alt {
        (term.inactive_grid(), inactive_stack, active_stack)
    } else {
        (term.grid(), active_stack, inactive_stack)
    };

    // 1. Known starting state: primary screen, home, plain attributes.
    o.put(b"\x1b[0m\x1b[H");

    // 2. Primary screen with history.
    rows(&mut o, primary, true);

    // 3. Keyboard stacks. The stack of the screen that is not shown is filled by visiting it.
    if !alt && !alt_stack.is_empty() {
        o.put(b"\x1b[?1049h");
        o.push_levels(alt_stack);
        o.put(b"\x1b[?1049l");
    }
    o.push_levels(primary_stack);

    // 4. Alternate screen. Entering it copies the primary cursor and saved cursor, so the primary
    //    cursor is placed first.
    let active: &Grid<Cell> = if alt {
        place_cursor(&mut o, &primary.cursor, primary, 0, true, true);
        o.put(b"\x1b[?1049h");
        o.push_levels(alt_stack);
        o.set_charsets(&ASCII);
        o.put(b"\x1b[H");
        let plain = Pen::plain();
        o.set_pen(&plain);
        rows(&mut o, term.grid(), true);
        term.grid()
    } else {
        primary
    };

    // 5. Scrolling region (homes the cursor), saved cursor of the shown screen.
    let region = term.scroll_region();
    if region.start.0 != 0 || region.end.0 != active.screen_lines() as i32 {
        o.w(format_args!("\x1b[{};{}r", region.start.0 + 1, region.end.0));
    }
    place_cursor(&mut o, &active.saved_cursor, active, 0, true, false);
    o.put(b"\x1b7");

    // 6. Tab stops.
    let tabs = term.tab_stops();
    if tabs.iter().enumerate().any(|(i, &set)| set != (i % 8 == 0)) {
        o.put(b"\x1b[3g");
        for (i, _) in tabs.iter().enumerate().filter(|(_, set)| **set) {
            o.w(format_args!("\x1b[{}G\x1bH", i + 1));
        }
    }

    // 7. Palette, dynamic colours, title, cursor style.
    let colors = term.colors();
    for i in 0..COUNT {
        let Some(c) = colors[i] else { continue };
        let value = format!("rgb:{:02x}/{:02x}/{:02x}", c.r, c.g, c.b);
        match i {
            0..=255 => o.w(format_args!("\x1b]4;{i};{value}\x1b\\")),
            256 => o.w(format_args!("\x1b]10;{value}\x1b\\")),
            257 => o.w(format_args!("\x1b]11;{value}\x1b\\")),
            258 => o.w(format_args!("\x1b]12;{value}\x1b\\")),
            _ => (),
        }
    }
    // Saved titles, oldest first: each is made the title and pushed. An unset title can only sit below the set
    // ones (it is the title before the first was ever set), so the receiver's title is still unset for it.
    for saved in term.title_stack() {
        if let Some(saved) = saved { o.w(format_args!("\x1b]2;{saved}\x1b\\")); }
        o.put(b"\x1b[22t");
    }
    if let Some(title) = term.title() { o.w(format_args!("\x1b]2;{title}\x1b\\")); }
    let style = term.cursor_style();
    let shape = match style.shape {
        CursorShape::Underline => 3,
        CursorShape::Beam => 5,
        CursorShape::Block | CursorShape::HollowBlock | CursorShape::Hidden => 1,
    };
    o.w(format_args!("\x1b[{} q", if style.blinking { shape } else { shape + 1 }));

    // 8. Modes, then the keyboard flags that a bare `CSI = u` may have set apart from the stack.
    modes(&mut o, mode);
    let top = active_stack_top(term);
    if kitty_bits(mode) != top { o.w(format_args!("\x1b[={};1u", kitty_bits(mode))); }

    // 9. The cursor itself, last: origin mode and the region make positions relative.
    let offset = if mode.contains(TermMode::ORIGIN) { region.start.0 } else { 0 };
    place_cursor(&mut o, &active.cursor, active, offset, false, false);
    o.put(match term.active_charset() {
        CharsetIndex::G0 => b"\x0f".as_slice(),
        CharsetIndex::G1 => b"\x0e",
        CharsetIndex::G2 => b"\x1bn",
        CharsetIndex::G3 => b"\x1bo",
    });

    if !o.buf.is_empty() { o.chunks.push(std::mem::take(&mut o.buf)); }
    o.chunks
}

/// Rows of the shown screen whose wrap flag the stream of `snapshot` loses: a cursor (the saved one, then the cursor
/// itself) waiting to wrap at the end of a row that wraps is made by writing that row's last cell again, and a written
/// cell has no wrap flag. The receiver sets the flag on the last cell of these rows after the stream
/// (`Message::SnapshotWraps`); a receiver that does not know the message keeps the flag lost, as before.
pub fn lost_wraps<T: EventListener>(term: &Term<T>) -> Vec<u16> {
    let grid = term.grid();
    let Some(last) = grid.columns().checked_sub(1) else { return Vec::new() };
    let mut lines = Vec::new();
    for cur in [&grid.saved_cursor, &grid.cursor] {
        let line = cur.point.line;
        if cur.input_needs_wrap && grid[line][Column(last)].flags.contains(Flags::WRAPLINE)
            && let Ok(line) = u16::try_from(line.0) && !lines.contains(&line)
        {
            lines.push(line);
        }
    }
    lines
}

/// The visible screen only (the alternate one while it is shown), no history: a stream that an EMPTY core of
/// the same size turns into the same rows, colours and attributes. No modes, titles or cursor: it is what the
/// card of an ended session draws. Pieces are joined; the stream is valid UTF-8 (cells are written as characters,
/// everything else is ASCII).
pub fn screen_snapshot<T: EventListener>(term: &Term<T>) -> Vec<u8> {
    let mut o = Out { chunks: Vec::new(), buf: Vec::new(), pen: Pen::plain(), charsets: ASCII };
    o.put(b"\x1b[0m\x1b[H");
    rows(&mut o, term.grid(), false);
    o.set_pen(&Pen::plain());
    o.chunks.push(std::mem::take(&mut o.buf));
    o.chunks.concat()
}

fn active_stack_top<T>(term: &Term<T>) -> u8 {
    term.keyboard_mode_stacks().0.last().map_or(0, |level| level.bits())
}
