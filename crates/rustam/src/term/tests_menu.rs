//! The terminal's context menu (right button, long touch) and the message of an empty input box: what the node asks
//! of the window (`Ask`) and what the items run. The window's side is tested in `ui/menu.rs`.

use std::time::{Duration, Instant};

use rustam_proto::{Agents, Welcome};

use super::*;
use crate::app::Board;
use crate::wl::input::TouchPhase;

const RIGHT: u32 = 0x111;
const BORDER: &str = "────────────────────────────────────────";

fn live(cols: u32, rows: u32) -> (Pane, Cx) {
    let mut p = Pane::new("t".into(), false, Stats::default()).unwrap();
    p.sink = Sink::Record(Vec::new());
    let m = p.glyphs.metrics();
    let mut cx = Cx::default();
    p.set_rect(Rect::new(0, 0, (m.cell_w * cols) as i32 + scrollbar::width(120), (m.cell_h * rows) as i32), 120, &mut cx);
    let welcome = Welcome { proto: rustam_proto::PROTO, id: None, program_pid: None, program_name: None, cwd: None, title: None, state: None, claude_session_id: None, agents: Agents::default(), stream_status: None, activity: None, cols: None, rows: None, build: None };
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

fn menu(p: &mut Pane) -> ((i32, i32), Items) {
    let asks = p.take_asks();
    assert_eq!(asks.len(), 1, "{asks:?}");
    match asks.into_iter().next() {
        Some(Ask::Menu { at, items }) => (at, items),
        other => panic!("not a menu: {other:?}"),
    }
}

fn labels(items: &[(&'static str, MenuAct, bool)]) -> Vec<(&'static str, bool)> {
    items.iter().map(|(l, _, w)| (*l, *w)).collect()
}

fn launched(p: &mut Pane) -> Vec<(String, Vec<String>)> {
    std::mem::take(&mut p.local.launched)
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|a| (*a).to_owned()).collect()
}

#[test]
fn the_right_button_on_a_path_word_offers_show_location_and_open_with_that_word() {
    let (mut p, mut cx) = live(30, 4);
    out(&mut p, &mut cx, b"see /tmp/a.rs now");
    let at = pt(&p, 6, 0);
    right(&mut p, &mut cx, (6, 0));
    let (point, items) = menu(&mut p);
    assert_eq!(point, (at.0 as i32, at.1 as i32), "at the press (device pixels at scale 1)");
    assert_eq!(
        labels(&items),
        [("Show location", true), ("Open", true), ("Copy", false), ("Paste", true), ("Open selection…", false), ("Select all", true)]
    );
    p.menu_act(MenuAct::Open, &mut cx);
    p.menu_act(MenuAct::ShowLocation, &mut cx);
    assert_eq!(launched(&mut p), [(open_path().to_owned(), args(&["/tmp/a.rs"])), (open_path().to_owned(), args(&["--reveal", "/tmp/a.rs"]))]);
    assert_eq!(inputs(&mut p), 0, "nothing went to the program");
}

#[test]
fn a_web_address_is_no_target_and_an_osc8_file_link_gives_its_path_whatever_its_host() {
    let (mut p, mut cx) = live(40, 4);
    out(&mut p, &mut cx, b"https://example.org/x\r\n\x1b]8;;file://box/tmp/a%20b.txt\x1b\\a b.txt\x1b]8;;\x1b\\\r\n\x1b]8;;https://e.org/\x1b\\site\x1b]8;;\x1b\\");
    right(&mut p, &mut cx, (3, 0));
    assert_eq!(menu(&mut p).1[0].0, "Copy", "an address of the web: no target");
    right(&mut p, &mut cx, (1, 1));
    assert_eq!(menu(&mut p).1[1].0, "Open");
    p.menu_act(MenuAct::Open, &mut cx);
    assert_eq!(launched(&mut p), [(open_path().to_owned(), args(&["/tmp/a b.txt"]))]);
    // a link to the web is not a file: no target, and its text is not taken as a word either
    right(&mut p, &mut cx, (1, 2));
    assert_eq!(menu(&mut p).1[0].0, "Copy");
}

#[test]
fn with_a_selection_and_no_target_show_location_takes_the_selected_text() {
    let (mut p, mut cx) = live(30, 4);
    out(&mut p, &mut cx, b"  my notes  \r\n");
    p.core.select_start(0, 0, false, rustam_term::SelectKind::Line);
    assert!(p.core.has_selection());
    right(&mut p, &mut cx, (20, 2));
    let items = menu(&mut p).1;
    assert_eq!(
        labels(&items),
        [("Show location", true), ("Copy", true), ("Paste", true), ("Open selection…", true), ("Select all", true)]
    );
    p.menu_act(MenuAct::ShowLocation, &mut cx);
    assert_eq!(launched(&mut p), [(open_path().to_owned(), args(&["--reveal", "my notes"]))], "trimmed");
    // no target and no selection: the four items, Copy and Open selection… off
    p.core.select_clear();
    right(&mut p, &mut cx, (20, 2));
    let items = menu(&mut p).1;
    assert_eq!(labels(&items), [("Copy", false), ("Paste", true), ("Open selection…", false), ("Select all", true)]);
    p.menu_act(MenuAct::ShowLocation, &mut cx);
    assert!(launched(&mut p).is_empty(), "the target of the earlier menu is not kept");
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
    p.menu_act(MenuAct::OpenSelection, &mut cx);
    assert_eq!(launched(&mut p), [(open_path().to_owned(), args(&["--menu", "/tmp/a.rs"]))], "as Ctrl+Shift+Alt+O");
    p.menu_act(MenuAct::Paste, &mut cx);
    assert_eq!(cx.take_picture_pastes(), [Board::Clipboard], "as Ctrl+Shift+V");
    p.menu_act(MenuAct::SelectAll, &mut cx);
    assert_eq!(p.core.selection_text().as_deref(), Some("/tmp/a.rs rest\nline two\n\n"), "the whole terminal, empty rows too");
}

fn finger(phase: TouchPhase, at: (f64, f64), time_ms: u32) -> InputEvent {
    InputEvent::Touch { id: 0, phase, x: at.0, y: at.1, time_ms }
}

#[test]
fn a_long_touch_opens_the_menu_and_its_lift_is_no_click() {
    let (mut p, mut cx) = live(40, 6);
    out(&mut p, &mut cx, b"see /tmp/a.rs now");
    let at = pt(&p, 6, 0);
    p.event(finger(TouchPhase::Down, at, 1000), &mut cx);
    let due = cx.take_timer().expect("the one-shot time is asked for");
    assert_eq!(due, cx.now() + LONG_PRESS, "counted from the time of the pass the finger went down in");
    p.timer(due - Duration::from_millis(1), &mut cx);
    assert!(p.take_asks().is_empty(), "not yet");
    assert_eq!(cx.take_timer(), Some(due), "and asked for again");
    p.timer(due, &mut cx);
    let (point, items) = menu(&mut p);
    assert_eq!(point, (at.0 as i32, at.1 as i32));
    assert_eq!(items[1].0, "Open", "the same menu as the right button there");
    assert!(cx.take_timer().is_none(), "the time is spent");
    p.event(finger(TouchPhase::Move, (at.0 + 30.0, at.1 + 30.0), 1600), &mut cx);
    p.event(finger(TouchPhase::Up, (at.0 + 30.0, at.1 + 30.0), 1700), &mut cx);
    assert_eq!(inputs(&mut p), 0, "neither a click nor a scroll");
    assert!(p.touch.fling.is_none() && p.core.display_offset() == 0 && p.take_asks().is_empty());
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
