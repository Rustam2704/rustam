//! A Claude Code reply taller than the screen, recorded raw from the pty of a live rustam session (w9-tall, 26.11;
//! `work/2026-11-26-night2/data/w9-tall`): "Print the numbers 1 to 400, one per line" streamed at 74x21
//! (`narrow-part1-74x21.bin`); then the Reports panel narrowed the terminal to 31x21 and Claude Code redrew itself
//! (`narrow-part2-31x21.bin`). The same prompt at 107x43 with no resize: `wide-107x43.bin`.
//!
//! The history then shows a block of the reply twice (384… after 392). These tests pin down where that comes from:
//! Claude Code's redraw after a resize homes the cursor, erases the 21 rows of the screen and prints a frame of 25
//! rows starting at line 384 — the first 4 rows of it scroll out on top of lines that are already in the history.
//! An independent terminal (tmux 3.8, `briefs/w9-tall/tmux-ref.sh`) given the same bytes shows the same repeat.

use rustam_term::{Palette, TermCore};

const BEFORE: &[u8] = include_bytes!("data/narrow-part1-74x21.bin");
const REDRAW: &[u8] = include_bytes!("data/narrow-part2-31x21.bin");
const WIDE: &[u8] = include_bytes!("data/wide-107x43.bin");

fn core(cols: u16, rows: u16) -> TermCore {
    let palette = Palette { fg: [255; 3], bg: [0; 3], cursor: [255; 3], selection_fg: [0; 3], selection_bg: [255; 3], mark: [64, 112, 168], ansi: [[0; 3]; 16] };
    TermCore::new(cols, rows, 10_000, palette)
}

/// Every line of the terminal, history first, then the screen.
fn all_lines(term: &mut TermCore) -> Vec<String> {
    let rows = term.size().1;
    let history = term.history_len();
    let mut lines = Vec::new();
    for back in (1..=history).rev() {
        term.scroll_to_bottom();
        term.scroll(i32::try_from(back).unwrap());
        lines.push(term.row_text(0));
    }
    term.scroll_to_bottom();
    lines.extend((0..rows).map(|row| term.row_text(row)));
    lines
}

/// The numbers of the reply in the order they stand in the terminal, from the reply's bullet (`● 1`) on.
/// The banner's folder `…/live-w6/p1` reflowed to 31 columns leaves a row "1" above it.
fn numbers(lines: &[String]) -> Vec<u32> {
    lines
        .iter()
        .skip_while(|line| !line.starts_with('\u{25CF}'))
        .filter_map(|line| line.trim().trim_start_matches('\u{25CF}').trim().parse().ok())
        .collect()
}

fn replay(cols_after: u16) -> Vec<u32> {
    let mut term = core(74, 21);
    term.feed(BEFORE);
    term.resize(cols_after, 21);
    term.feed(REDRAW);
    numbers(&all_lines(&mut term))
}

fn run(from: u32, to: u32) -> Vec<u32> {
    (from..=to).collect()
}

#[test]
fn a_tall_reply_streamed_without_a_resize_leaves_every_line_once() {
    let mut wide = core(107, 43);
    wide.feed(WIDE);
    assert_eq!(numbers(&all_lines(&mut wide)), run(1, 400), "107x43, no resize");
    let mut narrow = core(74, 21);
    narrow.feed(BEFORE);
    assert_eq!(numbers(&all_lines(&mut narrow)), run(1, 400), "74x21, up to the resize");
}

#[test]
fn claude_codes_redraw_after_a_resize_prints_more_rows_than_the_screen_has_from_its_top_line() {
    // Home, then `ESC[2K` on each of the 21 rows, then home again and the frame from line 384.
    let home = b"\x1b[H";
    let last_home = REDRAW.windows(home.len()).rposition(|w| w == home).unwrap();
    let frame = &REDRAW[last_home..];
    assert!(frame.starts_with(b"\x1b[H\x1b[3G384\r\r\n"), "the frame starts with line 384 at the top row");
    assert_eq!(frame.iter().filter(|&&b| b == b'\n').count(), 24, "25 rows on a 21-row screen: 4 scroll out");
    let erased = REDRAW[..last_home].windows(4).filter(|w| w == b"\x1b[2K").count();
    assert_eq!(erased, 21, "only the screen is erased, not the history (no ESC[3J)");
    assert!(!REDRAW.windows(4).any(|w| w == b"\x1b[3J"));
}

#[test]
fn the_redraw_repeats_lines_384_to_387_even_when_the_width_does_not_change() {
    // The old screen holds 388…400 and the footer; 384…387 are already in the history. The redraw's first 4 rows
    // (384…387) scroll out on top of them. tmux, given the same bytes at 74x21, has exactly this sequence.
    let expected: Vec<u32> = run(1, 387).into_iter().chain(run(384, 400)).collect();
    assert_eq!(replay(74), expected);
}

#[test]
fn at_31_columns_the_reflow_adds_the_rows_it_pushes_out_before_the_redraw() {
    // Narrowing to 31 columns wraps the footer's 74-wide rows, which pushes 388…392 out of the screen first
    // (alacritty's reflow; the vendored crate's `grid/resize.rs` is unchanged); then the redraw adds 384…400.
    // This is the picture of the live runs (w6live7 and w9tall1 shots 1-3: 379…392, then 384…). tmux, which
    // reflows differently (its history also gains blank rows), pushes two rows more: repeat 384…394.
    let expected: Vec<u32> = run(1, 392).into_iter().chain(run(384, 400)).collect();
    assert_eq!(replay(31), expected);
}
