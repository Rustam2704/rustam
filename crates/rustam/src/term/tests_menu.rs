//! The terminal's context menu (right button, long touch) and the message of an empty input box: what the node asks
//! of the window (`Ask`) and what the items run. The window's side is tested in `ui/menu.rs`.

use std::time::{Duration, Instant};

use rustam_proto::{Agents, Welcome};

use super::*;
use super::open::{Answer, Job, PathText};
use crate::app::Board;
use rustam_openpath::Target;
use rustam_tree::RectPx;
use crate::wl::input::TouchPhase;

const RIGHT: u32 = 0x111;
const BORDER: &str = "────────────────────────────────────────";

fn live(cols: u32, rows: u32) -> (Pane, Cx) {
    let mut p = Pane::new("t".into(), false, Stats::default()).unwrap();
    p.sink = Sink::Record(Vec::new());
    let m = p.glyphs.metrics();
    let mut cx = Cx::default();
    p.set_rect(Rect::new(0, 0, (m.cell_w * cols) as i32 + scrollbar::width(120), (m.cell_h * rows) as i32), 120, &mut cx);
    let welcome = Welcome { proto: rustam_proto::PROTO, id: None, program_pid: None, program_name: None, cwd: None, title: None, state: None, claude_session_id: None, agents: Agents::default(), stream_status: None, activity: None, cols: None, rows: None, build: None, claude: None };
    for m in [Message::Welcome(welcome), Message::SnapshotEnd] {
        p.inbox.borrow_mut().push_back((p.generation, ConnEvent::Message(m)));
    }
    p.wake(&mut cx);
    p.tick(Instant::now(), &mut cx);
    assert_eq!(p.state, PaneState::Live);
    sent(&mut p).clear();
    (p, cx)
}

fn sent(p: &mut Pane) -> &mut Vec<Message> {
    match &mut p.sink {
        Sink::Record(v) => v,
        _ => unreachable!("tests record"),
    }
}

fn inputs(p: &mut Pane) -> usize {
    sent(p).iter().filter(|m| matches!(m, Message::Input(_))).count()
}

fn out(p: &mut Pane, cx: &mut Cx, bytes: &[u8]) {
    p.inbox.borrow_mut().push_back((p.generation, ConnEvent::Message(Message::Output(bytes.to_vec()))));
    p.wake(cx);
}

/// A point in the left part of the cell `(col, row)`, in points of the window.
fn pt(p: &Pane, col: u32, row: u32) -> (f64, f64) {
    let m = p.glyphs.metrics();
    (f64::from(col * m.cell_w + 1), f64::from(row * m.cell_h + 1))
}

/// A button at the cell `(col, row)`.
fn button(p: &mut Pane, cx: &mut Cx, cell: (u32, u32), button: u32, pressed: bool) {
    let at = pt(p, cell.0, cell.1);
    p.event(InputEvent::PointerButton { x: at.0, y: at.1, button, pressed }, cx);
}

fn right(p: &mut Pane, cx: &mut Cx, cell: (u32, u32)) {
    button(p, cx, cell, RIGHT, true);
    button(p, cx, cell, RIGHT, false);
}

/// The one menu the node asked for: its point and its items as (label, works).
type Items = Vec<(&'static str, MenuAct, bool)>;

/// The menu as the window shows it after the worker's answer: the menu the press opened at once (Copy, Paste, Select
/// all) and the path's items its answer added (`Ask::MenuMore`, for the same point), the path's first.
fn menu(p: &mut Pane) -> ((i32, i32), Items) {
    let asks = p.take_asks();
    let (at, base) = match asks.first() {
        Some(Ask::Menu { at, items, .. }) => (*at, items.clone()),
        other => panic!("not a menu: {other:?}"),
    };
    assert_eq!(labels(&base)[1..], [("Paste", true), ("Select all", true)], "the menu at once has no path's items");
    let more = match &asks[1..] {
        [] => Vec::new(),
        [Ask::MenuMore { at: more_at, items }] if *more_at == at => items.clone(),
        other => panic!("{other:?}"),
    };
    (at, more.into_iter().chain(base).collect())
}

fn labels(items: &[(&'static str, MenuAct, bool)]) -> Vec<(&'static str, bool)> {
    items.iter().map(|(l, _, w)| (*l, *w)).collect()
}

fn jobs(p: &mut Pane) -> Vec<Job> {
    std::mem::take(&mut p.local.jobs)
}

fn target(path: &str) -> Target {
    Target { path: path.to_owned(), line: None }
}

/// The menu the node asked its worker to resolve for: the texts it gave, after the worker's answer `found` came back
/// (its path's items join the menu opened at once).
fn answer_menu(p: &mut Pane, found: Option<Target>) -> Vec<PathText> {
    let Some(Job::Menu { at, serial, texts }) = jobs(p).pop() else { panic!("no menu job") };
    p.opened(Answer::Menu { at, serial, target: found });
    texts
}

#[test]
fn the_right_button_on_a_path_word_offers_open_reveal_and_copy_of_what_it_resolved_to() {
    let (mut p, mut cx) = live(30, 4);
    out(&mut p, &mut cx, b"see /tmp/a.rs now");
    let at = pt(&p, 6, 0);
    right(&mut p, &mut cx, (6, 0));
    let texts = answer_menu(&mut p, Some(target("/tmp/a.rs")));
    assert_eq!(texts.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(), ["/tmp/a.rs"]);
    let (point, items) = menu(&mut p);
    assert_eq!(point, (at.0 as i32, at.1 as i32), "at the press (device pixels at scale 1)");
    assert_eq!(
        labels(&items),
        [("Open", true), ("Show in file manager", true), ("Copy path", true), ("Copy", false), ("Paste", true), ("Select all", true)]
    );
    p.menu_act(MenuAct::Open, &mut cx);
    p.menu_act(MenuAct::ShowLocation, &mut cx);
    assert_eq!(jobs(&mut p), [Job::OpenTarget(target("/tmp/a.rs")), Job::RevealTarget(target("/tmp/a.rs"))]);
    p.menu_act(MenuAct::CopyPath, &mut cx);
    assert_eq!(cx.take_copies(), [(Board::Clipboard, "/tmp/a.rs".to_owned())], "the window's own clipboard");
    assert_eq!(inputs(&mut p), 0, "nothing went to the program");
}

/// RU-132: the items act on the path as it was resolved — a name with a blank is not read again and cut.
#[test]
fn the_items_get_the_resolved_path_as_it_is_and_a_late_answer_opens_no_menu() {
    let (mut p, mut cx) = live(30, 4);
    out(&mut p, &mut cx, b"cat /w/my notes.txt");
    right(&mut p, &mut cx, (6, 0));
    let texts = answer_menu(&mut p, Some(target("/w/my notes.txt")));
    assert_eq!(texts[0].spaced, ["cat /w/my notes.txt", "cat /w/my", "/w/my notes.txt"]);
    menu(&mut p);
    p.menu_act(MenuAct::ShowLocation, &mut cx);
    assert_eq!(jobs(&mut p), [Job::RevealTarget(target("/w/my notes.txt"))]);
    // two presses, two menus at once: only the answer to the second adds the path's items
    right(&mut p, &mut cx, (6, 0));
    let first = jobs(&mut p).pop();
    right(&mut p, &mut cx, (6, 0));
    assert_eq!(p.take_asks().len(), 2, "each press opens its menu at once");
    let Some(Job::Menu { at, serial, .. }) = first else { panic!("no menu job") };
    p.opened(Answer::Menu { at, serial, target: Some(target("/w/old.txt")) });
    assert!(p.take_asks().is_empty(), "the first menu's answer is late: it adds nothing");
    answer_menu(&mut p, Some(target("/w/my notes.txt")));
    assert!(matches!(p.take_asks().as_slice(), [Ask::MenuMore { .. }]));
    p.menu_act(MenuAct::CopyPath, &mut cx);
    assert_eq!(cx.take_copies().last().map(|(_, text)| text.as_str()), Some("/w/my notes.txt"), "the last menu's path, not the late one's");
}

#[test]
fn a_web_address_gives_open_and_copy_link_and_an_osc8_file_link_gives_its_path_whatever_its_host() {
    let (mut p, mut cx) = live(40, 4);
    out(&mut p, &mut cx, b"https://example.org/x\r\n\x1b]8;;file://box/tmp/a%20b.txt\x1b\\a b.txt\x1b]8;;\x1b\\\r\n\x1b]8;;https://e.org/\x1b\\site\x1b]8;;\x1b\\");
    right(&mut p, &mut cx, (3, 0));
    answer_menu(&mut p, Some(target("https://example.org/x")));
    assert_eq!(labels(&menu(&mut p).1)[..2], [("Open", true), ("Copy link", true)], "no file manager for an address");
    right(&mut p, &mut cx, (1, 1));
    let texts = answer_menu(&mut p, Some(target("/tmp/a b.txt")));
    assert_eq!(texts, [PathText::plain("/tmp/a b.txt".into())], "the link's path, whole");
    assert_eq!(menu(&mut p).1[1].0, "Show in file manager");
    // a link to the web: its address, not the text it shows
    right(&mut p, &mut cx, (1, 2));
    assert_eq!(answer_menu(&mut p, None), [PathText::plain("https://e.org/".into())]);
}

#[test]
fn with_a_selection_the_menu_resolves_it_after_the_text_under_the_pointer() {
    let (mut p, mut cx) = live(30, 4);
    out(&mut p, &mut cx, b"  my notes  \r\n");
    p.core.select_start(0, 0, false, rustam_term::SelectKind::Line);
    assert!(p.core.has_selection());
    right(&mut p, &mut cx, (20, 2));
    assert_eq!(answer_menu(&mut p, Some(target("/w/my notes"))), [PathText::plain("my notes".into())], "trimmed");
    let items = menu(&mut p).1;
    assert_eq!(labels(&items)[3..], [("Copy", true), ("Paste", true), ("Select all", true)]);
    p.menu_act(MenuAct::ShowLocation, &mut cx);
    assert_eq!(jobs(&mut p), [Job::RevealTarget(target("/w/my notes"))]);
    // no text and no selection: the menu opens at once, without the path's items
    p.core.select_clear();
    right(&mut p, &mut cx, (20, 2));
    let items = menu(&mut p).1;
    assert_eq!(labels(&items), [("Copy", false), ("Paste", true), ("Select all", true)]);
    p.menu_act(MenuAct::ShowLocation, &mut cx);
    assert!(jobs(&mut p).is_empty(), "the target of the earlier menu is not kept");
    // nothing resolved: no path's items either
    out(&mut p, &mut cx, b"word");
    right(&mut p, &mut cx, (3, 1));
    answer_menu(&mut p, None);
    assert_eq!(labels(&menu(&mut p).1), [("Copy", false), ("Paste", true), ("Select all", true)]);
}

#[test]
fn a_program_with_the_mouse_never_gets_the_right_button_the_menu_opens_with_or_without_shift() {
    let (mut p, mut cx) = live(30, 4);
    out(&mut p, &mut cx, b"\x1b[?1000h\x1b[?1006h");
    // the left button is the program's (the rule stays)
    button(&mut p, &mut cx, (2, 1), 0x110, true);
    assert_eq!(inputs(&mut p), 1);
    sent(&mut p).clear();
    right(&mut p, &mut cx, (2, 1));
    assert_eq!(inputs(&mut p), 0, "no report of the right button");
    menu(&mut p);
    p.event(InputEvent::Modifiers(crate::wl::input::Modifiers { shift: true, ..Default::default() }), &mut cx);
    right(&mut p, &mut cx, (2, 1));
    assert_eq!(inputs(&mut p), 0);
    menu(&mut p);
}

#[test]
fn the_other_items_run_the_nodes_own_actions() {
    let (mut p, mut cx) = live(30, 4);
    out(&mut p, &mut cx, b"/tmp/a.rs rest\r\nline two");
    p.core.select_start(0, 0, false, rustam_term::SelectKind::Cell);
    p.core.select_update(0, 8, true);
    p.menu_act(MenuAct::Copy, &mut cx);
    assert_eq!(cx.take_copies(), [(Board::Clipboard, "/tmp/a.rs".to_owned())], "as Ctrl+Shift+C");
    p.menu_act(MenuAct::Paste, &mut cx);
    assert_eq!(cx.take_picture_pastes(), [Board::Clipboard], "as Ctrl+Shift+V");
    p.menu_act(MenuAct::SelectAll, &mut cx);
    assert_eq!(p.core.selection_text().as_deref(), Some("/tmp/a.rs rest\nline two\n\n"), "the whole terminal, empty rows too");
}

fn finger(phase: TouchPhase, at: (f64, f64), time_ms: u32) -> InputEvent {
    InputEvent::Touch { id: 0, phase, x: at.0, y: at.1, time_ms }
}

/// A long touch on a blank cell opens the terminal's menu at once, at the point, as the right button there; its lift is
/// no click and no scroll.
#[test]
fn a_long_touch_on_a_blank_cell_opens_the_menu_and_its_lift_is_no_click() {
    let (mut p, mut cx) = live(40, 6);
    out(&mut p, &mut cx, b"see /tmp/a.rs now");
    let at = pt(&p, 30, 0);
    p.event(finger(TouchPhase::Down, at, 1000), &mut cx);
    let due = cx.take_timer().expect("the one-shot time is asked for");
    assert_eq!(due, cx.now() + LONG_PRESS, "counted from the time of the pass the finger went down in");
    p.timer(due - Duration::from_millis(1), &mut cx);
    assert!(p.take_asks().is_empty(), "not yet");
    assert_eq!(cx.take_timer(), Some(due), "and asked for again");
    p.timer(due, &mut cx);
    assert!(!p.core.has_selection(), "nothing to select there");
    let asks = p.take_asks();
    assert!(matches!(asks.as_slice(), [Ask::Menu { at: point, over: None, finger: true, .. }] if *point == (at.0 as i32, at.1 as i32)), "{asks:?}");
    assert!(cx.take_timer().is_none(), "the time is spent");
    p.event(finger(TouchPhase::Move, (at.0 + 30.0, at.1 + 30.0), 1600), &mut cx);
    p.event(finger(TouchPhase::Up, (at.0 + 30.0, at.1 + 30.0), 1700), &mut cx);
    assert_eq!(inputs(&mut p), 0, "neither a click nor a scroll");
    assert!(p.touch.fling.is_none() && p.core.display_offset() == 0 && p.take_asks().is_empty() && !p.take_tapped());
}

/// A long touch on a word selects the word by the one entry "select by words at the point" (the click count stays
/// clean: the next click is a single one), even when the program has the mouse; the finger that goes on carries the
/// selection by words; its lift opens the menu over the selection (anchored at the middle of its top edge, `over` its
/// box), with the path's items of the word it held, and gives the selection to PRIMARY.
#[test]
fn a_long_touch_on_a_word_selects_it_the_drag_extends_by_words_and_the_lift_opens_the_menu_over_it() {
    let (mut p, mut cx) = live(40, 6);
    out(&mut p, &mut cx, b"see /tmp/a.rs now\r\nand more words here\x1b[?1000h");
    sent(&mut p).clear();
    let m = p.glyphs.metrics();
    let at = pt(&p, 6, 0);
    p.event(finger(TouchPhase::Down, at, 1000), &mut cx);
    let due = cx.take_timer().unwrap();
    p.timer(due, &mut cx);
    assert!(p.take_asks().is_empty(), "no menu while the finger holds");
    assert_eq!(p.core.selection_text().as_deref(), Some("/tmp/a.rs"), "the word under the finger");
    assert!(p.local.clicks.is_none(), "no click was counted");
    assert_eq!(inputs(&mut p), 0, "the program with the mouse got nothing");
    // the finger moves on into the next line's second word: the selection grows by whole words
    let to = pt(&p, 5, 1);
    p.event(finger(TouchPhase::Move, to, 1600), &mut cx);
    assert_eq!(p.core.selection_text().as_deref(), Some("/tmp/a.rs now\nand more"));
    p.event(finger(TouchPhase::Up, to, 1700), &mut cx);
    assert_eq!(inputs(&mut p), 0, "the lift is no click");
    assert!(!p.take_tapped(), "and does not ask for the keyboard");
    assert_eq!(cx.take_copies(), vec![(Board::Primary, "/tmp/a.rs now\nand more".to_string())]);
    let asks = p.take_asks();
    let Some(Ask::Menu { at: point, over: Some(over), items, finger: true }) = asks.first() else { panic!("{asks:?}") };
    let (w, h) = (m.cell_w as i32, m.cell_h as i32);
    assert_eq!(*over, RectPx { x: 0, y: 0, w: 40 * w, h: 2 * h }, "two rows: the box of the whole rows");
    assert_eq!(*point, (20 * w, 0), "the middle of its top edge");
    assert_eq!(items[0], ("Copy", MenuAct::Copy, true));
    assert_eq!(answer_menu(&mut p, None)[0].text, "/tmp/a.rs", "the path's items are of the word the finger held");
    // one word on one row: its own box
    let (mut p, mut cx) = live(40, 6);
    out(&mut p, &mut cx, b"see /tmp/a.rs now");
    p.event(finger(TouchPhase::Down, pt(&p, 15, 0), 3000), &mut cx);
    let due = cx.take_timer().unwrap();
    p.timer(due, &mut cx);
    p.event(finger(TouchPhase::Up, pt(&p, 15, 0), 3600), &mut cx);
    let asks = p.take_asks();
    assert!(matches!(asks.first(), Some(Ask::Menu { over: Some(r), .. }) if *r == RectPx { x: 14 * w, y: 0, w: 3 * w, h }), "{asks:?}");
    // the next click there is a single one: a click leaves no selection
    button(&mut p, &mut cx, (15, 0), 0x110, true);
    button(&mut p, &mut cx, (15, 0), 0x110, false);
    assert!(!p.core.has_selection(), "one click, not the third of a triple");
}

#[test]
fn a_finger_that_moves_or_lifts_before_the_time_asks_for_no_menu() {
    let (mut p, mut cx) = live(40, 6);
    let at = pt(&p, 6, 0);
    p.event(finger(TouchPhase::Down, at, 1000), &mut cx);
    let due = cx.take_timer().unwrap();
    p.event(finger(TouchPhase::Move, (at.0, at.1 + 20.0), 1100), &mut cx);
    p.timer(due + Duration::from_millis(1), &mut cx);
    assert!(p.take_asks().is_empty() && p.touch_due().is_none());
    p.event(finger(TouchPhase::Up, (at.0, at.1 + 20.0), 1200), &mut cx);
    p.event(finger(TouchPhase::Down, at, 2000), &mut cx);
    p.event(finger(TouchPhase::Up, at, 2100), &mut cx);
    assert!(p.touch_due().is_none());
    p.timer(Instant::now() + Duration::from_secs(5), &mut cx);
    assert!(p.take_asks().is_empty());
}

#[test]
fn the_long_touch_and_a_sync_block_share_the_nodes_one_request() {
    let (mut p, mut cx) = live(40, 6);
    p.event(finger(TouchPhase::Down, pt(&p, 1, 1), 1000), &mut cx);
    let touch = cx.take_timer().unwrap();
    // a synchronized-output block opens later: the request still names the earlier time of the two
    out(&mut p, &mut cx, b"\x1b[?2026h");
    assert_eq!(cx.take_timer(), Some(touch.min(p.core.sync_deadline().unwrap())));
}

#[test]
fn ctrl_shift_a_on_an_empty_input_box_asks_for_the_message() {
    let (mut p, mut cx) = live(40, 6);
    let screen = format!("\x1b[2J\x1b[Houtput\r\n{BORDER}\r\n\u{276F} \r\n{BORDER}\r\n");
    out(&mut p, &mut cx, screen.as_bytes());
    let key = InputEvent::Key {
        raw: 0,
        keysym: u32::from('A'),
        unshifted: u32::from('a'),
        base: u32::from('a'),
        keypad: false,
        text: None,
        mods: crate::wl::input::Modifiers { ctrl: true, shift: true, ..Default::default() },
        pressed: true,
        repeat: false,
    };
    p.set_claude(true); // the tab runs Claude Code: the box is its
    p.event(key, &mut cx);
    assert_eq!(p.take_asks(), [Ask::Toast("The input box is empty")]);
    assert_eq!(inputs(&mut p), 0);
}
