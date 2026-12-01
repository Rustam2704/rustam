//! Equality checks for the snapshot: a source core is filled from a stream, its snapshot is parsed by an
//! empty core of the same size, and `assert_same` compares the two.
use crate::snapshot::{lost_wraps, snapshot};
use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::{Dimensions, Grid};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::color::COUNT;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::Processor;
use std::time::Instant;

struct Size(usize, usize);
impl Dimensions for Size {
    fn total_lines(&self) -> usize { self.1 }
    fn screen_lines(&self) -> usize { self.1 }
    fn columns(&self) -> usize { self.0 }
}

struct Rig {
    term: Term<VoidListener>,
    parser: Processor,
    size: (usize, usize, usize),
}

fn rig(cols: usize, rows: usize, history: usize) -> Rig {
    let config = Config { kitty_keyboard: true, scrolling_history: history,
        osc52: alacritty_terminal::term::Osc52::CopyPaste, ..Config::default() };
    Rig { term: Term::new(config, &Size(cols, rows), VoidListener), parser: Processor::new(), size: (cols, rows, history) }
}

impl Rig {
    fn feed(&mut self, bytes: &[u8]) { self.parser.advance(&mut self.term, bytes); }
    fn empty_twin(&self) -> Rig { rig(self.size.0, self.size.1, self.size.2) }
}

fn same_grid(name: &str, a: &Grid<Cell>, b: &Grid<Cell>) {
    assert_eq!((a.columns(), a.screen_lines()), (b.columns(), b.screen_lines()), "{name}: size");
    assert_eq!(a.history_size(), b.history_size(), "{name}: history rows");
    for line in -(a.history_size() as i32)..a.screen_lines() as i32 {
        for col in 0..a.columns() {
            let (x, y) = (&a[Line(line)][Column(col)], &b[Line(line)][Column(col)]);
            assert!(x == y, "{name}: cell line {line} col {col}\n src={x:?}\n dst={y:?}");
        }
    }
    assert_eq!(a.cursor, b.cursor, "{name}: cursor");
    assert_eq!(a.saved_cursor, b.saved_cursor, "{name}: saved cursor");
}

/// Source and receiver agree on everything the snapshot is meant to carry.
fn assert_same(name: &str, src: &Term<VoidListener>, dst: &Term<VoidListener>) {
    assert_eq!((src.columns(), src.screen_lines()), (dst.columns(), dst.screen_lines()), "{name}: size");
    assert_eq!(src.mode(), dst.mode(), "{name}: modes");
    same_grid(&format!("{name}/shown screen"), src.grid(), dst.grid());
    if src.mode().contains(TermMode::ALT_SCREEN) {
        same_grid(&format!("{name}/hidden primary screen"), src.inactive_grid(), dst.inactive_grid());
    }
    assert_eq!(src.keyboard_mode_stacks(), dst.keyboard_mode_stacks(), "{name}: keyboard stacks");
    assert_eq!(src.scroll_region(), dst.scroll_region(), "{name}: scroll region");
    assert_eq!(src.tab_stops(), dst.tab_stops(), "{name}: tab stops");
    assert_eq!(src.title(), dst.title(), "{name}: title");
    assert_eq!(src.title_stack(), dst.title_stack(), "{name}: title stack");
    for i in 0..COUNT {
        assert_eq!(src.colors()[i], dst.colors()[i], "{name}: colour {i}");
    }
    assert_eq!(src.cursor_style(), dst.cursor_style(), "{name}: cursor style");
    assert_eq!(src.active_charset(), dst.active_charset(), "{name}: active charset");
}

/// Snapshot of `src` parsed by an empty twin; compared; the twin is returned.
fn roundtrip(name: &str, src: &Rig) -> Rig {
    let mut dst = src.empty_twin();
    let pieces = snapshot(&src.term);
    for piece in &pieces {
        assert!(piece.len() <= 256 * 1024, "{name}: piece of {} bytes", piece.len());
        dst.feed(piece);
    }
    // What the window does with `Message::SnapshotWraps` (`rustam_term::TermCore::set_wrapped`).
    let last = Column(dst.term.columns() - 1);
    for line in lost_wraps(&src.term) {
        dst.term.grid_mut()[Line(i32::from(line))][last].flags.insert(Flags::WRAPLINE);
    }
    assert_same(name, &src.term, &dst.term);
    dst
}

/// The same bytes after the snapshot go to both cores; equality must survive.
fn tail_check(name: &str, src: &mut Rig, dst: &mut Rig, tail: &[u8]) {
    src.feed(tail);
    dst.feed(tail);
    assert_same(&format!("{name} + tail"), &src.term, &dst.term);
}

/// 200 more lines and a change of modes.
fn tail() -> Vec<u8> {
    let mut s = String::from("\x1b[0m\x1b[?25h\x1b[?1h\x1b[?2004l\x1b[?1002h\x1b[?1006h\x1b[?1004h\x1b[5 q");
    for i in 0..200 {
        s.push_str(&format!("\x1b[3{}mхвост {i} \x1b[1mtail line with some text 漢字 {i}\x1b[0m\r\n", i % 8));
    }
    s.push_str("\x1b[2;3H\x1b[K\x1b[?25l\x1b]2;tail title\x07\x1b[?1000h");
    s.into_bytes()
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 8) as usize
    }
}

fn colored_lines(lines: usize, per_line: usize) -> String {
    let words = ["alpha", "бета", "гамма", "delta", "漢字", "かな", "x", "ёлка", "mixed漢a"];
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    let mut s = String::new();
    for i in 0..lines {
        let n = if i % 5 == 0 { per_line * 4 } else { per_line };
        for _ in 0..n {
            match r.next() % 4 {
                0 => s.push_str("\x1b[0m"),
                1 => s.push_str(&format!("\x1b[3{}m", r.next() % 8)),
                2 => s.push_str(&format!("\x1b[38;5;{}m\x1b[4{}m", r.next() % 256, r.next() % 8)),
                _ => s.push_str(&format!("\x1b[1;38;2;{};{};{}m", r.next() % 256, r.next() % 256, r.next() % 256)),
            }
            s.push_str(words[r.next() % words.len()]);
            s.push(' ');
        }
        if i % 11 == 0 { s.push_str(&"a".repeat(79)); s.push('漢'); s.push_str("тут"); }
        if i % 13 == 0 { s.push_str("e\u{301}x\u{200d}y"); }
        if i % 17 == 0 { s.push_str("a\tb\tc"); }
        s.push_str("\x1b[0m\r\n");
    }
    s
}

fn count(grid: &Grid<Cell>, f: impl Fn(&Cell) -> bool) -> usize {
    let mut n = 0;
    for line in -(grid.history_size() as i32)..grid.screen_lines() as i32 {
        for col in 0..grid.columns() { if f(&grid[Line(line)][Column(col)]) { n += 1; } }
    }
    n
}

#[test]
fn long_colored_history_with_wraps_wide_and_cyrillic() {
    let mut src = rig(80, 24, 1000);
    src.feed(colored_lines(10_000, 8).as_bytes());
    assert_eq!(src.term.grid().history_size(), 1000, "history must be full");
    // The stream really contains what the test claims to cover.
    let g = src.term.grid();
    assert!(count(g, |c| c.flags.contains(Flags::WRAPLINE)) > 100);
    assert!(count(g, |c| c.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)) > 10);
    assert!(count(g, |c| c.flags.contains(Flags::WIDE_CHAR)) > 100);
    assert!(count(g, |c| c.c == '\t') > 10);
    assert!(count(g, |c| c.zerowidth().is_some_and(|z| !z.is_empty())) > 10);
    let mut dst = roundtrip("long history", &src);
    tail_check("long history", &mut src, &mut dst, &tail());
}

#[test]
fn screen_with_boxes_colors_underlines_links_and_state() {
    let mut s = String::from("\x1b[2J\x1b[H");
    s.push_str("\x1b]2;заголовок окна\x07\x1b]4;1;rgb:ff/00/00\x1b\\\x1b]4;200;#102030\x07\x1b]10;#112233\x07\x1b]11;#445566\x07\x1b]12;#778899\x07");
    s.push_str("\x1b[3g\x1b[9G\x1bH\x1b[33G\x1bH\x1b[1G");
    s.push_str("\x1b(0lqqqqqqqqqqqqqqqqqqqqk\x1b(B\r\n");
    for i in 0..6 {
        s.push_str(&format!("\x1b(0x\x1b(B\x1b[38;5;{}m\x1b[48;5;{}m 256 colours {i} \x1b[0m\x1b(0x\x1b(B\r\n", 16 + i * 30, 232 + i));
    }
    s.push_str("\x1b[38;2;250;10;20m\x1b[48;2;1;2;3mtruecolor\x1b[0m \x1b[91mbright\x1b[102mbg\x1b[0m\r\n");
    for (n, name) in ["single", "double", "curly", "dotted", "dashed"].iter().enumerate() {
        let kind = [1, 2, 3, 4, 5][n];
        s.push_str(&format!("\x1b[4:{kind}m{name}\x1b[58;2;9;8;7m coloured\x1b[58;5;99m idx\x1b[59m\x1b[24m \r\n"));
    }
    s.push_str("\x1b[1mbold\x1b[2mdim\x1b[22m\x1b[3mital\x1b[23m\x1b[7minv\x1b[27m\x1b[8mhid\x1b[28m\x1b[9mstrike\x1b[0m\r\n");
    s.push_str("\x1b]8;id=lnk1;http://example.org/a;b=c\x1b\\link with id\x1b]8;;\x1b\\ plain \x1b]8;;http://noid.example\x1b\\no id\x1b]8;;\x1b\\\r\n");
    s.push_str("\x1b[44m\x1b[K blue row \x1b[0m\r\n\x1b[41m\x1b[3Cred\x1b[0m\r\n");
    s.push_str("wide: 漢字漢字 and combining: e\u{301}\u{302} zwj: a\u{200d}b\r\n");
    s.push_str("\x1b[5;20r\x1b[7;7H\x1b[1;4;38;5;77mpen\x1b7\x1b[10;12Hmoved\x1b[5 q\x1b[?12h");
    let mut src = rig(40, 20, 100);
    src.feed(s.as_bytes());
    let g = src.term.grid();
    assert!(count(g, |c| c.hyperlink().is_some()) > 10);
    assert!(count(g, |c| c.underline_color().is_some()) > 5);
    for flag in [Flags::UNDERLINE, Flags::DOUBLE_UNDERLINE, Flags::UNDERCURL, Flags::DOTTED_UNDERLINE, Flags::DASHED_UNDERLINE,
        Flags::DIM, Flags::BOLD, Flags::ITALIC, Flags::INVERSE, Flags::HIDDEN, Flags::STRIKEOUT] {
        assert!(count(g, |c| c.flags.contains(flag)) > 0, "{flag:?} not in the stream");
    }
    let mut dst = roundtrip("boxes", &src);
    tail_check("boxes", &mut src, &mut dst, &tail());
}

#[test]
fn modes_origin_insert_linefeed_nowrap_and_pending_wrap() {
    let mut src = rig(30, 12, 50);
    let mut s = String::new();
    for i in 0..40 { s.push_str(&format!("line {i}\r\n")); }
    s.push_str("\x1b[3;9r\x1b[?6h\x1b[2;4H\x1b[4h\x1b[20h\x1b[?7l\x1b=\x1b[?1h\x1b[?25l\x1b[?1049h");
    s.push_str("\x1b[0;0H\x1b[1;31malt text\x1b[?1049l");
    s.push_str("\x1b[?6l\x1b[12;1H\x1b[1;32mgreen text that fills the last row up to column 30!");
    s.push_str("\x1b[?7h");
    src.feed(s.as_bytes());
    let mut dst = roundtrip("modes", &src);
    tail_check("modes", &mut src, &mut dst, &tail());
    // Origin mode on at the end, cursor inside the region, pending wrap on a wide char.
    let mut src = rig(30, 12, 50);
    src.feed(b"\x1b[4;10r\x1b[?6h\x1b[3;1Hxyz\x1b[?7h\x1b[3;29H\xe6\xbc\xa2\xe5\xad\x97");
    let mut dst = roundtrip("origin", &src);
    tail_check("origin", &mut src, &mut dst, &tail());
}

#[test]
fn a_cursor_waiting_to_wrap_at_the_end_of_a_wrapped_row_keeps_the_wrap_flag() {
    // The cursor is saved while it waits to wrap at the end of row 1, the text goes on into row 2 (row 1 now wraps),
    // and the cursor comes back: it waits to wrap at the end of a row that wraps. Also the saved cursor, the same way.
    for (name, bytes) in [
        ("cursor", "\x1b[2;1Habcdefghij\x1b7klm\x1b8".as_bytes()),
        ("saved cursor", "\x1b[2;1Habcdefghij\x1b7klm\x1b[5;3H".as_bytes()),
    ] {
        let mut src = rig(10, 6, 20);
        src.feed(bytes);
        assert!(src.term.grid()[Line(1)][Column(9)].flags.contains(Flags::WRAPLINE), "{name}: the setup wraps row 1");
        assert_eq!(lost_wraps(&src.term), vec![1], "{name}");
        // Without the message the flag is lost: the receiver's row 1 ends there.
        let mut bare = src.empty_twin();
        for piece in snapshot(&src.term) { bare.feed(&piece); }
        assert!(!bare.term.grid()[Line(1)][Column(9)].flags.contains(Flags::WRAPLINE), "{name}: the stream alone loses it");
        let mut dst = roundtrip(name, &src);
        tail_check(name, &mut src, &mut dst, b"xyz\r\n");
    }
    // Nothing to tell for an ordinary screen.
    let mut src = rig(10, 6, 20);
    src.feed(b"abcdefghijklm");
    assert!(lost_wraps(&src.term).is_empty());
}

#[test]
fn alternate_screen_over_history_with_hidden_cursor_mouse_and_paste() {
    let mut src = rig(80, 24, 1000);
    src.feed(colored_lines(300, 6).as_bytes());
    src.feed(b"\x1b7\x1b[5;5H\x1b[?1049h\x1b[2J\x1b[H\x1b[44;37mALT SCREEN\x1b[0m\r\n");
    src.feed("\x1b[10;10Hтекст \x1b[1mbold\x1b[0m\x1b7\x1b[20;1Hlast\x1b[?25l\x1b[?1000h\x1b[?1006h\x1b[?2004h\x1b[?1004h".as_bytes());
    assert!(src.term.mode().contains(TermMode::ALT_SCREEN));
    let mut dst = roundtrip("alt screen", &src);
    tail_check("alt screen", &mut src, &mut dst, &tail());
    // Leaving the alternate screen afterwards brings the primary screen back identically.
    tail_check("alt screen left", &mut src, &mut dst, b"\x1b[?1049l\x1b[0mback on primary\r\n");
    assert!(!src.term.mode().contains(TermMode::ALT_SCREEN));
}

#[test]
fn keyboard_stacks_of_both_screens() {
    let mut src = rig(80, 24, 100);
    src.feed(b"hello\r\n\x1b[>1u\x1b[>5u\x1b[>31u\x1b[?1049h\x1b[>0u\x1b[>9u");
    let (active, hidden) = src.term.keyboard_mode_stacks();
    assert_eq!((active.len(), hidden.len()), (2, 3));
    let mut dst = roundtrip("stacks (alt shown)", &src);
    tail_check("stacks (alt shown)", &mut src, &mut dst, b"\x1b[>3u\x1b[<2u\x1b[?1049l\x1b[<1u");
    // Back on the primary screen the alternate stack, with its zero level, is the hidden one.
    let mut src = rig(80, 24, 100);
    src.feed(b"\x1b[>1u\x1b[>5u\x1b[>31u\x1b[?1049h\x1b[>0u\x1b[>9u\x1b[?1049l");
    assert_eq!(src.term.keyboard_mode_stacks().1.len(), 2);
    let mut dst = roundtrip("stacks (primary shown)", &src);
    tail_check("stacks (primary shown)", &mut src, &mut dst, b"\x1b[?1049h\x1b[>7u\x1b[<1u");
    // Flags set with `CSI = u` do not touch the stack.
    let mut src = rig(80, 24, 100);
    src.feed(b"\x1b[>1u\x1b[=26;1u");
    roundtrip("stacks (bare set)", &src);
}

#[test]
fn wrapped_continuation_row_with_coloured_first_cell_and_empty_tail() {
    // A 10-column row filled to the end, then a coloured cell that wraps; the rest of the new row stays default.
    // The first variant is on the screen, the second pushed up into history.
    for (name, text) in [("char", "\x1b[44mb\x1b[0m"), ("blank", "\x1b[44m \x1b[0m"), ("pen-carried", "\x1b[41maaaaaaaaaa\x1b[44mb\x1b[0m")] {
        for lines_after in [0, 12] {
            let mut src = rig(10, 5, 50);
            // Enough rows above that the receiver's screen is full, and scrolls, when it reaches the wrap.
            // The wrap in the source happens inside the screen (no scrolling, the new row stays plain).
            src.feed(b"1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7\r\n\x1b[2;1H");
            if name == "pen-carried" { src.feed(b"\x1b[0m"); } else { src.feed(b"aaaaaaaaaa"); }
            src.feed(text.as_bytes());
            if lines_after > 0 { src.feed(b"\x1b[5;1H"); }
            for i in 0..lines_after { src.feed(format!("\r\nl{i}").as_bytes()); }
            let g = src.term.grid();
            assert!(count(g, |c| c.flags.contains(Flags::WRAPLINE)) >= 1, "{name}: the stream wraps");
            let mut dst = roundtrip(&format!("coloured continuation {name} +{lines_after}"), &src);
            tail_check("coloured continuation", &mut src, &mut dst, &tail());
        }
    }
}

#[test]
fn tab_in_the_last_column_of_a_wrapped_row() {
    // "x" in the last column leaves a wrap pending; the cursor is saved there, the cell is blanked and given a tab,
    // and the restored cursor wraps on the next character: the tab cell carries the wrap flag.
    for lines_after in [0, 12] {
        let mut src = rig(10, 5, 50);
        src.feed(b"abcdefghix\x1b7\x1b[10G\x1b[X\t\x1b8y\x1b[2;3H\x1b7");
        for i in 0..lines_after { src.feed(format!("\r\nl{i}").as_bytes()); }
        let g = src.term.grid();
        assert!(count(g, |c| c.c == '\t' && c.flags.contains(Flags::WRAPLINE)) == 1, "the stream makes a wrapped tab");
        let mut dst = roundtrip(&format!("tab in last column +{lines_after}"), &src);
        tail_check("tab in last column", &mut src, &mut dst, &tail());
    }
}

#[test]
fn small_screens_with_random_wraps_colours_and_tabs() {
    let pieces = ["a", "b", " ", "\t", "\r\n", "\r", "\x1b[44m", "\x1b[41m", "\x1b[0m", "\x1b[1;32m", "\x1b[K",
        "\x1b[3G", "\x1b[7G", "\x1b[8G", "\x1b[A", "\x1b[2;1H", "\x1b[?7l", "\x1b[?7h"];
    let mut r = Rng(0xDEAD_BEEF_1234_5678);
    for case in 0..3000 {
        let mut src = rig(8, 4, 20);
        let mut text = String::new();
        for _ in 0..(10 + r.next() % 60) { text.push_str(pieces[r.next() % pieces.len()]); }
        src.feed(text.as_bytes());
        let mut dst = src.empty_twin();
        for piece in snapshot(&src.term) { dst.feed(&piece); }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| assert_same("random", &src.term, &dst.term)));
        assert!(result.is_ok(), "case {case}: {text:?}");
    }
}

/// RU-27 through the public parser: a full keyboard-mode stack drops its own bottom entry, with the title stack
/// empty (the term's own unit test of `push_keyboard_mode` sits beside the title-stack test in `term/mod.rs`).
#[test]
fn a_full_keyboard_mode_stack_does_not_touch_the_title_stack() {
    let mut src = rig(20, 5, 10);
    src.feed(b"\x1b[>8u");
    for _ in 0..4096 { src.feed(b"\x1b[>2u"); }
    let (active, _) = src.term.keyboard_mode_stacks();
    assert_eq!(active.len(), 4096);
    assert!(active.iter().all(|m| m.bits() == 2), "the first push (8) was the bottom and went");
    assert!(src.term.title_stack().is_empty());
}

#[test]
fn title_stack_and_hidden_alternate_screen_are_carried() {
    // Titles pushed with CSI 22 t: the first while no title is set, then two set ones.
    let mut src = rig(20, 5, 10);
    src.feed(b"\x1b[22t\x1b]2;one\x07\x1b[22t\x1b]2;two\x07\x1b[22t\x1b]2;three\x07");
    assert_eq!(src.term.title_stack().len(), 3);
    let mut dst = roundtrip("title stack", &src);
    tail_check("title stack popped", &mut src, &mut dst, b"\x1b[23t");
    assert_eq!(src.term.title(), Some("two"));
    tail_check("title stack popped to the unset title", &mut src, &mut dst, b"\x1b[23t\x1b[23t");
    // The alternate screen holds drawn content while the primary one is shown: entering it again clears it,
    // so what a view sees is the same either way.
    let mut src = rig(20, 5, 10);
    src.feed(b"primary\x1b[?1049h\x1b[2;3Halt text\x1b[1;31mred\x1b[0m\x1b[?1049l\x1b[3;1Hmore");
    assert!(!src.term.mode().contains(TermMode::ALT_SCREEN));
    let mut dst = roundtrip("hidden alt content", &src);
    tail_check("hidden alt entered again", &mut src, &mut dst, b"\x1b[?1049h\x1b[Hnew\x1b[?1049l");
    // And the other way round: alternate shown, the primary one with its own state hidden.
    let mut src = rig(20, 5, 10);
    src.feed(b"\x1b]2;main\x07\x1b[22tprimary\r\nrow\x1b[?1049h\x1b[2;3Halt\x1b[22t\x1b]2;alt\x07");
    let mut dst = roundtrip("alt shown, titles", &src);
    tail_check("alt left", &mut src, &mut dst, b"\x1b[?1049l\x1b[23t");
}

#[test]
#[should_panic(expected = "cell line")]
fn assert_same_notices_a_different_cell() {
    let mut src = rig(20, 5, 10);
    src.feed(b"abc\r\ndef");
    let mut dst = roundtrip("mutation", &src);
    dst.feed(b"\x1b[1;1HX");
    assert_same("mutation", &src.term, &dst.term);
}

#[test]
#[should_panic(expected = "modes")]
fn assert_same_notices_a_different_mode() {
    let mut src = rig(20, 5, 10);
    src.feed(b"abc");
    let mut dst = roundtrip("mutation", &src);
    dst.feed(b"\x1b[?2004h");
    assert_same("mutation", &src.term, &dst.term);
}

/// A recording of a real program's output, kept with the crate (`tests/data/<name>.bin`). A missing file fails the test.
fn recording(name: &str) -> Vec<u8> {
    let path = format!("{}/tests/data/{name}.bin", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("recording {path}: {e}"))
}

/// First position at or after `from` right after the end of a synchronized-output block.
fn cut_after(bytes: &[u8], from: usize) -> usize {
    const END: &[u8] = b"\x1b[?2026l";
    bytes[from..].windows(END.len()).position(|w| w == END).map_or(bytes.len(), |p| from + p + END.len())
}

fn check_recording(dir: &str) {
    let bytes = recording(dir);
    let cuts = [cut_after(&bytes, bytes.len() / 3), cut_after(&bytes, bytes.len() * 2 / 3), bytes.len()];
    let mut src = rig(138, 53, 10_000);
    let mut at = 0;
    let mut previous: Option<Rig> = None;
    for (n, &cut) in cuts.iter().enumerate() {
        // The receiver made at the previous point has been fed the bytes since: still equal.
        if let Some(mut old) = previous.take() {
            old.feed(&bytes[at..cut]);
            src.feed(&bytes[at..cut]);
            assert_same(&format!("{dir} point {n}, receiver kept from point {}", n - 1), &src.term, &old.term);
        } else {
            src.feed(&bytes[at..cut]);
        }
        at = cut;
        let twin = roundtrip(&format!("{dir} point {n}"), &src);
        let size: usize = snapshot(&src.term).iter().map(Vec::len).sum();
        eprintln!("{dir} point {n}: stream byte {cut}, history {} rows, alt screen {}, snapshot {size} bytes",
            src.term.grid().history_size(), src.term.mode().contains(TermMode::ALT_SCREEN));
        previous = Some(twin);
    }
}

#[test]
#[should_panic(expected = "tests/data/rec-absent.bin")]
fn a_missing_recording_fails_the_test() { check_recording("rec-absent"); }

#[test]
fn recording_claude_code_inline() { check_recording("rec-cc-inline"); }

#[test]
fn recording_claude_code_full() { check_recording("rec-cc-full"); }

#[test]
#[ignore = "timing: run in release with --ignored --nocapture"]
fn measure_full_history_138_columns() {
    let mut src = rig(138, 53, 10_000);
    let mut r = Rng(42);
    let mut s = String::new();
    for i in 0..10_053 {
        for part in 0..13 {
            s.push_str(&format!("\x1b[38;5;{}m", r.next() % 256));
            if part % 4 == 0 { s.push_str("\x1b[1m"); }
            s.push_str(&format!("w{i:05}{part:02} "));
        }
        s.push_str("\x1b[0m\r\n");
    }
    src.feed(s.as_bytes());
    assert_eq!(src.term.grid().history_size(), 10_000);
    let start = Instant::now();
    let pieces = snapshot(&src.term);
    let build = start.elapsed();
    let bytes: usize = pieces.iter().map(Vec::len).sum();
    let mut dst = src.empty_twin();
    let start = Instant::now();
    for piece in &pieces { dst.feed(piece); }
    let parse = start.elapsed();
    assert_same("measure", &src.term, &dst.term);
    eprintln!("MEASURE build {:.1} ms, parse {:.1} ms, {} bytes in {} pieces, history {} rows",
        build.as_secs_f64() * 1e3, parse.as_secs_f64() * 1e3, bytes, pieces.len(), src.term.grid().history_size());
}

/// The visible rows of `a` and `b` (no history) hold the same cells.
fn same_screen(name: &str, a: &Grid<Cell>, b: &Grid<Cell>) {
    assert_eq!((a.columns(), a.screen_lines()), (b.columns(), b.screen_lines()), "{name}: size");
    for line in 0..a.screen_lines() as i32 {
        for col in 0..a.columns() {
            let (x, y) = (&a[Line(line)][Column(col)], &b[Line(line)][Column(col)]);
            assert!(x == y, "{name}: cell line {line} col {col}\n src={x:?}\n dst={y:?}");
        }
    }
}

#[test]
fn the_screen_stream_gives_the_same_rows_and_colours_without_history() {
    let mut src = rig(30, 8, 100);
    src.feed(colored_lines(60, 3).as_bytes());
    src.feed("\x1b[2J\x1b[H\x1b[31mred \x1b[1;48;2;1;2;3mbold on rgb\x1b[0m\r\n\x1b[38;5;99mидея 漢字 e\u{301}\x1b[0m\r\n\x1b[4:3mcurly\x1b[0m end".as_bytes());
    assert!(src.term.grid().history_size() > 0, "the source must have history");
    let stream = crate::snapshot::screen_snapshot(&src.term);
    assert!(std::str::from_utf8(&stream).is_ok(), "the stream is text");
    assert!(stream.windows(2).any(|w| w == b"\x1b["), "the stream carries escapes");
    let mut dst = src.empty_twin();
    dst.feed(&stream);
    assert_eq!(dst.term.grid().history_size(), 0, "the screen stream holds no history");
    same_screen("screen", src.term.grid(), dst.term.grid());
}

#[test]
fn the_screen_stream_of_the_alternate_screen_is_the_alternate_screen() {
    let mut src = rig(20, 5, 10);
    src.feed(b"primary text\x1b[?1049h\x1b[2J\x1b[H\x1b[32malt text\x1b[0m\r\nsecond");
    assert!(src.term.mode().contains(TermMode::ALT_SCREEN));
    let mut dst = src.empty_twin();
    dst.feed(&crate::snapshot::screen_snapshot(&src.term));
    same_screen("alt", src.term.grid(), dst.term.grid());
    assert!(!dst.term.mode().contains(TermMode::ALT_SCREEN), "the receiver shows its one screen");
}

#[test]
fn the_cursors_pending_wrap_survives_the_snapshot_whatever_mode_it_ends_in() {
    // The cursor itself is rebuilt with the wrap pending (`Cursor::input_needs_wrap` is compared by `assert_same`).
    for (name, bytes) in [
        ("pending", "\x1b[2;1Habcdefghij".as_bytes()),
        ("pending then wrap off", "\x1b[2;1Habcdefghij\x1b[?7l".as_bytes()),
        ("pending wide then wrap off", "\x1b[2;1Habcdefgh\u{6f22}\x1b[?7l".as_bytes()),
        ("saved pending then wrap off", "\x1b[2;1Habcdefghij\x1b7\x1b[?7l\x1b[5;3H".as_bytes()),
    ] {
        let mut src = rig(10, 6, 20);
        src.feed(bytes);
        assert!(src.term.grid().cursor.input_needs_wrap || src.term.grid().saved_cursor.input_needs_wrap, "{name}: setup");
        let mut dst = roundtrip(name, &src);
        tail_check(name, &mut src, &mut dst, b"\x1b[?7hxyz\r\n");
    }
}

#[test]
fn the_primary_screen_under_the_alternate_one_keeps_the_wrap_flag_of_its_waiting_cursor() {
    // The primary cursor waits to wrap at the end of row 1, which wraps; the alternate screen is shown. The row below
    // starts with a wide character, a coloured cell and a tab in turn: writing the flag must not change it.
    for (name, below) in [("plain", "klm"), ("wide", "\u{6f22}lm"), ("coloured", "\x1b[1;31mk\x1b[0mlm"), ("tab", "\tlm")] {
        let setup = format!("\x1b[2;1Habcdefghij\x1b7{below}\x1b8\x1b[?1049h\x1b[2Jalt");
        let mut src = rig(10, 6, 20);
        src.feed(setup.as_bytes());
        assert!(src.term.mode().contains(TermMode::ALT_SCREEN), "{name}");
        let primary = src.term.inactive_grid();
        assert!(primary.cursor.input_needs_wrap && primary[Line(1)][Column(9)].flags.contains(Flags::WRAPLINE), "{name}: setup");
        let mut dst = roundtrip(name, &src);
        tail_check(name, &mut src, &mut dst, b"\x1b[?1049lxyz\r\n");
    }
    // On the last row nothing can wrap without scrolling: no flag is made, the rest still matches.
    let mut src = rig(10, 6, 20);
    src.feed(b"\x1b[6;1Habcdefghij\x1b[?1049h\x1b[2Jalt");
    let mut dst = roundtrip("last row", &src);
    tail_check("last row", &mut src, &mut dst, b"\x1b[?1049lxyz\r\n");
}
