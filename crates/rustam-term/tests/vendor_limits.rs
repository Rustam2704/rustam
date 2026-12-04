//! Limits of the vendored `alacritty_terminal` (see `vendor/alacritty_terminal/PATCH.md`), checked through the
//! window's core: a program must not be able to crash the window or grow its memory without bound.

use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::{Dimensions, Row};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell as TermCell, Flags};
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
use rustam_term::{Palette, TermCore};

fn core(cols: u16, rows: u16) -> TermCore {
    let palette = Palette { fg: [0xF3; 3], bg: [0x0C; 3], cursor: [0xF3; 3], selection_fg: [0x0C; 3], selection_bg: [0xF3; 3], mark: [64, 112, 168], ansi: [[0x80; 3]; 16] };
    TermCore::new(cols, rows, 100, palette)
}

/// Depth of the kitty keyboard mode stack in the core's limit (`KEYBOARD_MODE_STACK_MAX_DEPTH`).
const KEYBOARD_STACK_MAX: usize = 4096;

fn push_disambiguate(core: &mut TermCore, times: usize) {
    core.feed("\x1b[>1u".repeat(times).as_bytes());
}

/// Pops `n` levels; the flag that stays tells whether anything is left under them.
fn pop(core: &mut TermCore, n: usize) {
    core.feed(format!("\x1b[<{n}u").as_bytes());
}

fn assert_stack_depth_is_the_limit(core: &mut TermCore) {
    assert!(core.modes().kitty.disambiguate);
    pop(core, KEYBOARD_STACK_MAX - 1);
    assert!(core.modes().kitty.disambiguate, "fewer than {KEYBOARD_STACK_MAX} levels were kept");
    pop(core, 1);
    assert!(!core.modes().kitty.disambiguate, "more than {KEYBOARD_STACK_MAX} levels were kept");
}

#[test]
fn five_thousand_keyboard_mode_pushes_keep_the_stack_at_its_limit() {
    // 0.26.0 evicted from the title stack here: with no titles pushed, the 4097th push panicked.
    let mut core = core(80, 24);
    push_disambiguate(&mut core, 5000);
    assert_stack_depth_is_the_limit(&mut core);
}

#[test]
fn keyboard_mode_pushes_over_the_limit_stay_bounded_with_titles_pushed() {
    // With titles pushed, 0.26.0 did not panic: it dropped a title per push and let the keyboard stack grow.
    let mut core = core(80, 24);
    core.feed("\x1b]2;title\x07\x1b[22;0t".repeat(20).as_bytes());
    push_disambiguate(&mut core, KEYBOARD_STACK_MAX + 10);
    assert_stack_depth_is_the_limit(&mut core);
}

#[test]
fn ten_thousand_zero_width_marks_on_one_cell_stay_within_the_cell_limit() {
    let mut core = core(80, 24);
    let mut text = String::from("a");
    text.extend(std::iter::repeat_n('\u{301}', 10_000));
    core.feed(text.as_bytes());
    let row = core.row(0);
    let cell = row.iter().find(|c| c.col == 0).expect("the cell with the letter");
    assert_eq!(cell.c, 'a');
    assert_eq!(cell.extra.len(), 9, "zero-width marks kept on one cell");
    core.take_frame();
}

#[test]
fn a_resize_to_zero_does_not_panic_and_the_core_keeps_working() {
    let mut core = core(80, 24);
    core.feed(b"before");
    core.resize(0, 0);
    assert_eq!(core.size(), (2, 1), "the grid is clamped to the core's minimum");
    core.feed(b"while empty\r\n");
    core.take_frame();
    core.resize(0, 24);
    core.feed(b"no columns");
    core.take_frame();
    core.resize(80, 0);
    core.feed(b"no rows");
    core.take_frame();
    core.resize(80, 24);
    core.feed(b"\x1b[2J\x1b[Hafter");
    core.take_frame();
    assert!(core.row_text(0).starts_with("after"));
}

#[test]
fn a_row_of_no_columns_is_an_empty_row() {
    // 0.26.0 wrote one cell into a Vec with no capacity here (undefined behaviour in a release build).
    let row = Row::<TermCell>::new(0);
    assert_eq!(row.len(), 0);
    assert_eq!(Row::<TermCell>::new(3).len(), 3);
}

/// A bare core of the vendored crate (flags of the cells are not visible through `TermCore`).
fn bare(cols: usize, rows: usize, bytes: &[u8]) -> Term<VoidListener> {
    struct Size(usize, usize);
    impl Dimensions for Size {
        fn total_lines(&self) -> usize { self.1 }
        fn screen_lines(&self) -> usize { self.1 }
        fn columns(&self) -> usize { self.0 }
    }
    let mut term = Term::new(Config::default(), &Size(cols, rows), VoidListener);
    feed(&mut term, bytes);
    term
}

fn feed(term: &mut Term<VoidListener>, bytes: &[u8]) {
    let mut parser: Processor<StdSyncHandler> = Processor::new();
    parser.advance(term, bytes);
}

fn flags_of(term: &Term<VoidListener>, line: i32) -> Vec<(char, Flags)> {
    let row = &term.grid()[Line(line)];
    (0..term.columns()).map(|c| (row[Column(c)].c, row[Column(c)].flags & (Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER))).collect()
}

#[test]
fn ech_from_the_right_half_of_a_wide_character_erases_it_whole() {
    // "日本" takes columns 0..4; the cursor on the spacer of 日 (column 1), erase one cell.
    let term = bare(6, 2, "日本\x1b[2G\x1b[X".as_bytes());
    let cells = flags_of(&term, 0);
    assert_eq!(cells[0], (' ', Flags::empty()), "the left half went with the right one");
    assert_eq!(cells[1], (' ', Flags::empty()));
    assert_eq!(cells[2], ('本', Flags::WIDE_CHAR), "the next character stays");
}

#[test]
fn ech_ending_on_the_left_half_of_a_wide_character_erases_its_spacer_too() {
    // The cursor on 日 (column 0), erase three cells: 日 and the left half of 本.
    let term = bare(6, 2, "日本x\x1b[1G\x1b[3X".as_bytes());
    let cells = flags_of(&term, 0);
    for (col, cell) in cells.iter().enumerate().take(4) {
        assert_eq!(*cell, (' ', Flags::empty()), "column {col}: no spacer is left without its character");
    }
    assert_eq!(cells[4], ('x', Flags::empty()));
}

#[test]
fn ech_of_a_wrapped_wide_character_removes_the_leading_spacer_above() {
    // Three columns: "ab" then 日 does not fit, so column 2 gets a leading spacer and 日 goes to the next row.
    let mut term = bare(3, 3, "ab日".as_bytes());
    assert!(term.grid()[Line(0)][Column(2)].flags.contains(Flags::LEADING_WIDE_CHAR_SPACER), "the setup wraps");
    feed(&mut term, b"\x1b[2;1H\x1b[X");
    assert!(!term.grid()[Line(0)][Column(2)].flags.contains(Flags::LEADING_WIDE_CHAR_SPACER));
    assert_eq!(flags_of(&term, 1)[0], (' ', Flags::empty()));
    assert_eq!(flags_of(&term, 1)[1], (' ', Flags::empty()));
}

#[test]
fn ech_inside_plain_text_is_unchanged() {
    let term = bare(6, 1, b"abcdef\x1b[2G\x1b[2X");
    let text: String = flags_of(&term, 0).iter().map(|c| c.0).collect();
    assert_eq!(text, "a  def");
}

#[test]
fn a_core_created_at_zero_size_does_not_panic() {
    let mut core = core(0, 0);
    assert_eq!(core.size(), (2, 1));
    core.feed(b"ab");
    core.take_frame();
    core.reset();
    core.take_frame();
}
