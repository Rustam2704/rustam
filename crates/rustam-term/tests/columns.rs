//! The columns of a row's characters come from the core's cells (A2-05): the one table of widths is the core's.

use rustam_term::{Palette, RowChar, TermCore};

fn core(cols: u16, rows: u16) -> TermCore {
    let palette = Palette { fg: [255; 3], bg: [0; 3], cursor: [255; 3], selection_fg: [0; 3], selection_bg: [255; 3], mark: [64, 112, 168], ansi: [[0; 3]; 16] };
    TermCore::new(cols, rows, 100, palette)
}

fn places(term: &TermCore, row: u16) -> Vec<(char, u16, u16)> {
    term.row_cells(row).into_iter().map(|RowChar { c, col, width, .. }| (c, col, width)).collect()
}

#[test]
fn a_faint_character_is_told_from_one_in_the_normal_colour() {
    let mut term = core(30, 2);
    // Claude Code's empty input box: the mark, then its suggestion in SGR 2
    term.feed("\u{276F}\u{a0}\x1b[2mTry\x1b[22m ok\u{301}".as_bytes());
    let faint: Vec<(char, bool)> = term.row_cells(0).into_iter().map(|c| (c.c, c.faint)).collect();
    assert_eq!(
        faint,
        vec![
            ('\u{276F}', false),
            ('\u{a0}', false),
            ('T', true),
            ('r', true),
            ('y', true),
            (' ', false),
            ('o', false),
            ('k', false),
            ('\u{301}', false),
        ]
    );
}

#[test]
fn a_wide_character_takes_two_columns_and_the_next_one_starts_after_them() {
    let mut term = core(20, 3);
    term.feed("\u{2705} /tmp \u{2B50}x".as_bytes());
    assert_eq!(
        places(&term, 0),
        vec![
            ('\u{2705}', 0, 2),
            (' ', 2, 1),
            ('/', 3, 1),
            ('t', 4, 1),
            ('m', 5, 1),
            ('p', 6, 1),
            (' ', 7, 1),
            ('\u{2B50}', 8, 2),
            ('x', 10, 1),
        ]
    );
}

#[test]
fn a_combining_mark_rides_on_its_letter_and_trailing_blanks_are_dropped() {
    let mut term = core(10, 2);
    term.feed("e\u{301}\u{4F60}a   ".as_bytes());
    assert_eq!(places(&term, 0), vec![('e', 0, 1), ('\u{301}', 0, 0), ('\u{4F60}', 1, 2), ('a', 3, 1)]);
    let text: String = places(&term, 0).iter().map(|&(c, ..)| c).collect();
    assert_eq!(text, term.row_text(0), "the same characters as the row's text");
    assert!(term.row_cells(1).is_empty());
    assert!(term.row_cells(5).is_empty(), "a row past the screen has none");
}

#[test]
fn a_wide_character_that_does_not_fit_moves_to_the_next_row() {
    let mut term = core(5, 3);
    term.feed("abcd\u{4F60}".as_bytes());
    assert_eq!(places(&term, 0), vec![('a', 0, 1), ('b', 1, 1), ('c', 2, 1), ('d', 3, 1)]);
    assert_eq!(places(&term, 1), vec![('\u{4F60}', 0, 2)]);
}
