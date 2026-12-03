//! Input that waits for the snapshot, Enter while connecting, the core's columns under the pointer, the picture of a
//! new grid (A2-04, A2-22, A2-05/A2-17, A2-12).

use std::time::Instant;

use rustam_proto::{Agents, Welcome};

use super::*;
use super::open::{Job, PathText};
use crate::app::Pasted;

const BORDER: &str = "────────────────────────────────────────";
const BTN_LEFT: u32 = 0x110;

fn pane(cols: u32, rows: u32) -> (Pane, Cx) {
    let mut p = Pane::new("t".into(), false, Stats::default()).unwrap();
    p.sink = Sink::Record(Vec::new());
    let m = p.glyphs.metrics();
    let mut cx = Cx::default();
    p.set_rect(Rect::new(0, 0, (m.cell_w * cols) as i32 + scrollbar::width(120), (m.cell_h * rows) as i32), 120, &mut cx);
    sent(&mut p).clear();
    (p, cx)
}

fn sent(p: &mut Pane) -> &mut Vec<Message> {
    match &mut p.sink {
        Sink::Record(v) => v,
        _ => unreachable!("tests record"),
    }
}

fn push(p: &Pane, m: Message) {
    p.inbox.borrow_mut().push_back((p.generation, ConnEvent::Message(m)));
}

fn welcome() -> Message {
    Message::Welcome(Welcome {
        proto: rustam_proto::PROTO,
        id: None,
        program_pid: None,
        program_name: None,
        cwd: None,
        title: None,
        state: None,
        claude_session_id: None,
        agents: Agents::default(),
        stream_status: None,
        activity: None, cols: None,
        rows: None,
        build: None,
        claude: None,
    })
}

fn inputs(p: &mut Pane) -> Vec<Vec<u8>> {
    sent(p).iter().filter_map(|m| if let Message::Input(b) = m { Some(b.clone()) } else { None }).collect()
}

fn live(cols: u32, rows: u32) -> (Pane, Cx) {
    let (mut p, mut cx) = pane(cols, rows);
    push(&p, welcome());
    push(&p, Message::SnapshotEnd);
    p.wake(&mut cx);
    p.tick(Instant::now(), &mut cx);
    assert_eq!(p.state, PaneState::Live);
    (p, cx)
}

fn out(p: &mut Pane, cx: &mut Cx, bytes: &[u8]) {
    push(p, Message::Output(bytes.to_vec()));
    p.wake(cx);
}

fn named(keysym: u32, raw: u32) -> InputEvent {
    InputEvent::Key {
        raw,
        keysym,
        unshifted: keysym,
        base: keysym,
        keypad: false,
        text: None,
        mods: Modifiers::default(),
        pressed: true,
        repeat: false,
    }
}

/// A plain click (or a Ctrl+click with Ctrl held) in the left half of the cell `(col, row)`.
fn click(p: &mut Pane, cx: &mut Cx, col: u32, row: u32) {
    let m = p.glyphs.metrics();
    let (x, y) = (f64::from(col * m.cell_w + 1), f64::from(row * m.cell_h + 1));
    p.local.clicks = None;
    p.event(InputEvent::PointerButton { x, y, button: BTN_LEFT, pressed: true }, cx);
    p.event(InputEvent::PointerButton { x, y, button: BTN_LEFT, pressed: false }, cx);
}

/// A2-04: a paste and a key made before the snapshot ended are encoded by the modes the snapshot set, not by the
/// empty core's: the two lines go in brackets (one paste, not two typed lines) and the arrow in the application form.
#[test]
fn input_made_before_the_snapshot_end_is_encoded_by_the_snapshots_modes() {
    let (mut p, mut cx) = pane(20, 5);
    push(&p, welcome());
    p.wake(&mut cx);
    assert_eq!(p.state, PaneState::Snapshot);
    p.pasted(Pasted::Text("a\nb".into()), false, &mut cx);
    p.event(named(0xff52, 103), &mut cx); // Up
    assert!(inputs(&mut p).is_empty(), "nothing goes before the snapshot ends");
    push(&p, Message::Snapshot(b"\x1b[?2004h\x1b[?1h".to_vec()));
    push(&p, Message::SnapshotEnd);
    p.wake(&mut cx);
    assert_eq!(p.state, PaneState::Live);
    assert_eq!(inputs(&mut p), vec![b"\x1b[200~a\nb\x1b[201~".to_vec(), b"\x1bOA".to_vec()]);
}

/// A2-04: the queue keeps the order of the bytes that do not depend on the modes and of the keys that do.
#[test]
fn waiting_input_keeps_its_order_across_kinds() {
    let (mut p, mut cx) = pane(20, 5);
    p.event(InputEvent::Commit("x".into()), &mut cx);
    p.pasted(Pasted::Text("y".into()), false, &mut cx);
    push(&p, welcome());
    push(&p, Message::Snapshot(b"hello".to_vec()));
    push(&p, Message::SnapshotEnd);
    p.wake(&mut cx);
    assert_eq!(inputs(&mut p), vec![b"x".to_vec(), b"y".to_vec()]);
}

/// A2-22: Enter on "Connecting…" connects again (nothing else could leave a silent session), and the input typed
/// before it is not lost: it was never sent and goes over the new connection.
#[test]
fn enter_while_connecting_connects_again_and_keeps_what_was_typed() {
    let (mut p, mut cx) = pane(20, 5);
    p.event(InputEvent::Commit("x".into()), &mut cx);
    let old = p.generation;
    p.event(named(KEY_ENTER, 28), &mut cx);
    assert_eq!(p.generation, old + 1, "a new connection");
    assert_eq!(p.state, PaneState::Connecting);
    assert_eq!(p.queue, vec![Pending::Bytes(b"x".to_vec())], "Enter itself is not typed");
    // the same in "Loading…"
    push(&p, welcome());
    p.wake(&mut cx);
    assert_eq!(p.state, PaneState::Snapshot);
    p.event(named(KEY_ENTER, 28), &mut cx);
    assert_eq!(p.generation, old + 2);
    assert_eq!(p.state, PaneState::Connecting);
}

/// A2-05: the core puts ✅ in two cells; the word under a Ctrl+click is found by the core's columns. By a table that
/// gives ✅ one cell, the `x` in column 8 would be the blank after the word.
#[test]
fn ctrl_click_after_a_wide_character_takes_the_word_under_the_pointer() {
    let (mut p, mut cx) = live(30, 5);
    out(&mut p, &mut cx, "\u{2705} /tmp/x y".as_bytes());
    assert_eq!(p.core.row_cells(0)[2].col, 3, "the core's column of `/`");
    p.event(InputEvent::Modifiers(Modifiers { ctrl: true, ..Modifiers::default() }), &mut cx);
    click(&mut p, &mut cx, 8, 0);
    assert_eq!(opened(&mut p).map(|t| t.text).as_deref(), Some("/tmp/x"), "the `x` in column 8");
    click(&mut p, &mut cx, 2, 0);
    assert_eq!(opened(&mut p), None, "the blank in column 2 is no word");
}

/// The one text a Ctrl+click gave the worker to open since the last call, if any.
fn opened(p: &mut Pane) -> Option<PathText> {
    match std::mem::take(&mut p.local.jobs).as_slice() {
        [] => None,
        [Job::Open(text)] => Some(text.clone()),
        other => panic!("not one text to open: {other:?}"),
    }
}

fn own(list: &[&str]) -> Vec<String> {
    list.iter().map(|a| (*a).to_owned()).collect()
}

/// RU-132: a path in Cyrillic is one word, a name with a blank is offered as the run of words, a wide character beside
/// a glued piece does not shift it, and the first and the last row of the screen glue as the others.
#[test]
fn cyrillic_and_blanks_and_wide_characters_and_the_screens_edges() {
    let (mut p, mut cx) = live(24, 4);
    out(&mut p, &mut cx, "/w/отчёт 2026\r\nсм. ~/Документы/план.md\r\n\u{2705} /w/日本\r\n  語/a.txt".as_bytes());
    p.event(InputEvent::Modifiers(Modifiers { ctrl: true, ..Modifiers::default() }), &mut cx);
    // the first row of the screen: no row above it, a name with a blank as the run of its words
    click(&mut p, &mut cx, 3, 0);
    let first = opened(&mut p).unwrap();
    assert_eq!((first.text.as_str(), first.spaced.clone()), ("/w/отчёт", own(&["/w/отчёт 2026"])));
    click(&mut p, &mut cx, 10, 1);
    assert_eq!(opened(&mut p).map(|t| t.text).as_deref(), Some("~/Документы/план.md"), "the whole Cyrillic path");
    // `日本` stands in four cells; the piece on the last row of the screen glues to it from either side
    click(&mut p, &mut cx, 5, 2);
    let wide = opened(&mut p).unwrap();
    assert_eq!((wide.text.as_str(), wide.glued.clone()), ("/w/日本", own(&["/w/日本語/a.txt"])));
    click(&mut p, &mut cx, 4, 3);
    let last = opened(&mut p).unwrap();
    assert_eq!((last.text.as_str(), last.glued.clone()), ("語/a.txt", own(&["/w/日本語/a.txt"])));
}

/// A path that wraps over two rows opens whole from a click on either row, as VTE matched it on the wrapped line.
#[test]
fn ctrl_click_on_a_wrapped_path_takes_the_whole_path() {
    let (mut p, mut cx) = live(20, 5);
    let (cols, _) = p.core.size();
    let path = "/tmp/".to_owned() + &"d".repeat(usize::from(cols) + 2) + "/f.rs";
    out(&mut p, &mut cx, format!("see {path} ok\r\nnext /tmp/b").as_bytes());
    assert!(p.core.wraps_into_next(0) && !p.core.wraps_into_next(1), "the setup wraps row 0 only");
    p.event(InputEvent::Modifiers(Modifiers { ctrl: true, ..Modifiers::default() }), &mut cx);
    click(&mut p, &mut cx, 6, 0);
    let whole = opened(&mut p).unwrap();
    assert_eq!((whole.text.as_str(), whole.glued.len()), (path.as_str(), 0), "a click on the first row");
    click(&mut p, &mut cx, 1, 1);
    assert_eq!(opened(&mut p), Some(whole), "a click on the second row");
    click(&mut p, &mut cx, 7, 2);
    assert_eq!(opened(&mut p).map(|t| t.text).as_deref(), Some("/tmp/b"), "a row that does not wrap is its own");
}

/// Owner 29.11: Claude Code wrapped a path itself — `…/work/2026-11`, a new row, an indent, `-16-tablet-hinge/…html.` —
/// and a Ctrl+click gave open-path the piece of one row ("Nothing to open"). The pieces of both rows are now offered
/// to open-path glued, from a click on either row; it answers which reading exists.
#[test]
fn ctrl_click_on_a_path_the_program_wrapped_itself_offers_it_glued_over_the_rows() {
    let (mut p, mut cx) = live(40, 6);
    out(&mut p, &mut cx, "\u{25cf} Done: /w/setup/work/2026-11\r\n  -16-hinge/reply-3.html. Open it in\r\n  the browser.\r\n\r\nsee /tmp/a".as_bytes());
    assert!(!p.core.wraps_into_next(0), "the program broke the row, not the terminal");
    p.event(InputEvent::Modifiers(Modifiers { ctrl: true, ..Modifiers::default() }), &mut cx);
    let asked = |p: &mut Pane, word: &str, glued: &[&str]| {
        let text = opened(p).unwrap();
        assert_eq!((text.text.as_str(), text.glued), (word, own(glued)));
    };
    let whole = "/w/setup/work/2026-11-16-hinge/reply-3.html.";
    click(&mut p, &mut cx, 12, 0);
    asked(&mut p, "/w/setup/work/2026-11", &[whole]);
    click(&mut p, &mut cx, 5, 1);
    asked(&mut p, "-16-hinge/reply-3.html.", &[whole]);
    // a word in the middle of a row has no neighbour; one that ends its row is offered with the next row's first word,
    // and the word alone is tried after the readings that name no file
    click(&mut p, &mut cx, 27, 1);
    asked(&mut p, "Open", &[]);
    click(&mut p, &mut cx, 34, 1);
    asked(&mut p, "in", &["inthe"]);
    // an empty row ends it: the last word of the text and the first of the next paragraph are not neighbours
    click(&mut p, &mut cx, 7, 2);
    asked(&mut p, "browser.", &[]);
    click(&mut p, &mut cx, 1, 4);
    asked(&mut p, "see", &[]);
}

/// A path over three rows is glued whole first.
#[test]
fn the_glued_readings_are_offered_longest_first() {
    let (mut p, mut cx) = live(12, 6);
    out(&mut p, &mut cx, b"at src/aaaa\r\n  bbbbbbbb\r\n  cc/d.rs ok");
    p.event(InputEvent::Modifiers(Modifiers { ctrl: true, ..Modifiers::default() }), &mut cx);
    click(&mut p, &mut cx, 4, 1);
    assert_eq!(opened(&mut p).unwrap().glued, own(&["src/aaaabbbbbbbbcc/d.rs", "src/aaaabbbbbbbb", "bbbbbbbbcc/d.rs"]));
}

/// The critic's cases (29.11): open-path reads an address or a path out of the middle of a text, so a word is never
/// offered glued to an address of the web, and every question names the word under the pointer (`--near`).
#[test]
fn a_word_beside_a_web_address_is_opened_alone_and_the_other_buttons_ask_the_same_question() {
    let (mut p, mut cx) = live(30, 6);
    out(&mut p, &mut cx, b"see /etc/hosts\r\nhttps://e.org/a\r\nREADME.md is\r\n\r\nat /w/2026-11\r\n  -16/a.rs");
    p.event(InputEvent::Modifiers(Modifiers { ctrl: true, ..Modifiers::default() }), &mut cx);
    let alone = |p: &mut Pane, word: &str| {
        let text = opened(p).unwrap();
        assert_eq!((text.text.as_str(), text.glued.len()), (word, 0));
    };
    click(&mut p, &mut cx, 6, 0);
    alone(&mut p, "/etc/hosts");
    click(&mut p, &mut cx, 3, 2);
    alone(&mut p, "README.md");
    click(&mut p, &mut cx, 3, 1);
    alone(&mut p, "https://e.org/a");
    p.event(InputEvent::Modifiers(Modifiers::default()), &mut cx);
    // the middle button and the right one: the same word with its readings, for the menu
    let m = p.glyphs.metrics();
    let (x, y) = (f64::from(6 * m.cell_w + 1), f64::from(4 * m.cell_h + 1));
    p.event(InputEvent::PointerMove { x, y }, &mut cx);
    for button in [0x112, 0x111] {
        p.event(InputEvent::PointerButton { x, y, button, pressed: true }, &mut cx);
        p.event(InputEvent::PointerButton { x, y, button, pressed: false }, &mut cx);
        let jobs = std::mem::take(&mut p.local.jobs);
        let [Job::Menu { texts, .. }] = jobs.as_slice() else { panic!("{jobs:?}") };
        assert_eq!((texts[0].text.as_str(), texts[0].glued.clone()), ("/w/2026-11", own(&["/w/2026-11-16/a.rs"])));
    }
}

/// A2-05: a click in the input box after a wide character sends the right number of arrows. The caret is on the
/// second row; the click on `h` of the first row is 2 characters into the draft (✅ and the blank), the caret 13.
#[test]
fn a_click_after_a_wide_character_in_the_box_sends_the_right_arrows() {
    let (mut p, mut cx) = live(40, 8);
    let screen = format!(
        "\x1b[2J\x1b[Houtput\r\nmore output\r\n{BORDER}\r\n\u{276F} \u{2705} hello\r\n  world\r\n{BORDER}\r\n  bypass permissions on\x1b[5;8H"
    );
    out(&mut p, &mut cx, screen.as_bytes());
    sent(&mut p).clear();
    p.set_claude(true); // the tab runs Claude Code: the box is its
    click(&mut p, &mut cx, 5, 3);
    assert_eq!(inputs(&mut p), vec!["\x1b[D".repeat(11).into_bytes()]);
}

/// A2-12: a new grid is painted at once even while a frame waits for its frame signal: the node never shows only
/// its background for a frame.
#[test]
fn a_new_grid_is_painted_at_once_while_the_frame_is_armed() {
    let (mut p, mut cx) = live(20, 5);
    out(&mut p, &mut cx, b"hello");
    assert!(p.armed.is_some() && p.painted, "a frame was taken and waits for its tick");
    let m = p.glyphs.metrics();
    let bigger = Rect::new(0, 0, (m.cell_w * 30) as i32 + scrollbar::width(120), (m.cell_h * 6) as i32);
    p.set_rect(bigger, 120, &mut cx);
    assert_eq!(p.core.size(), (30, 6));
    assert!(p.painted, "the new grid's picture holds the cells, not only the background");
    assert_eq!(p.core.row_text(0), "hello");
}

/// A held Ctrl+Backspace (or Ctrl+Delete) removes a word at every repeat, as in other editors: a press and two repeats
/// are three word deletions, each its own write for the program.
#[test]
fn a_held_ctrl_backspace_and_ctrl_delete_repeat() {
    for (keysym, text, one) in [(0xff08_u32, "\u{8}", b"\x17".to_vec()), (0xffff, "\u{7f}", b"\x1b[3;5~".to_vec())] {
        let (mut p, mut cx) = live(20, 5);
        p.set_claude(true);
        let mut key = named(keysym, 14);
        if let InputEvent::Key { mods, text: text_of, .. } = &mut key {
            mods.ctrl = true;
            *text_of = Some(text.into());
        }
        p.event(key.clone(), &mut cx);
        for _ in 0..2 {
            if let InputEvent::Key { repeat, .. } = &mut key {
                *repeat = true;
            }
            p.event(key.clone(), &mut cx);
        }
        assert_eq!(inputs(&mut p), vec![one.clone(), one.clone(), one], "keysym {keysym:#x}");
    }
}
