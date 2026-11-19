//! Limits of the vendored `alacritty_terminal` (see `vendor/alacritty_terminal/PATCH.md`), checked through the
//! window's core: a program must not be able to crash the window or grow its memory without bound.

use alacritty_terminal::grid::Row;
use alacritty_terminal::term::cell::Cell as TermCell;
use rustam_term::{Palette, TermCore};

fn core(cols: u16, rows: u16) -> TermCore {
    let palette = Palette { fg: [0xF3; 3], bg: [0x0C; 3], cursor: [0xF3; 3], selection_fg: [0x0C; 3], selection_bg: [0xF3; 3], ansi: [[0x80; 3]; 16] };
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

#[test]
fn a_core_created_at_zero_size_does_not_panic() {
    let mut core = core(0, 0);
    assert_eq!(core.size(), (2, 1));
    core.feed(b"ab");
    core.take_frame();
    core.reset();
    core.take_frame();
}
