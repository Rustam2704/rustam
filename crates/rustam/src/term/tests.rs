use std::time::Instant;

use rustam_proto::{Agents, Welcome};

use super::*;

fn pane() -> (Pane, Cx) {
    let mut p = Pane::new("t".into(), false, Stats::default()).unwrap();
    p.sink = Sink::Record(Vec::new());
    let m = p.glyphs.metrics();
    let mut cx = Cx::default();
    p.set_rect(Rect::new(0, 0, (m.cell_w * 20) as i32 + scrollbar::width(120), (m.cell_h * 5) as i32), 120, &mut cx);
    sent(&mut p).clear();
    (p, cx)
}

fn sent(p: &mut Pane) -> &mut Vec<Message> {
    match &mut p.sink {
        Sink::Record(v) => v,
        _ => unreachable!("tests record"),
    }
}

/// A new style: the node's core draws every row again with the palette of the moment, the picture kept from before is
/// dropped, and the connected session is told the colours (`Colors`, as the hello gave them).
#[test]
fn a_new_style_redraws_the_core_and_tells_the_session_the_colours() {
    let (mut p, mut cx) = pane();
    p.core.take_frame();
    assert!(!p.core.take_frame().full);
    rustam_style::set(rustam_style::Style::from_text("t", "[terminal]\nbackground = \"#FFF5F8\"\n").0);
    p.style_changed(&mut cx);
    assert!(p.core.take_frame().full, "every row is drawn again");
    let told: Vec<_> = sent(&mut p).iter().filter_map(|m| match m { Message::Colors(c) => Some(c.colors.clone()), _ => None }).collect();
    assert_eq!(told, vec![palette::hello_colors()], "one Colors message with the colours of now");
    assert_eq!(told[0]["background"], "#FFF5F8", "the colours of the new style, not of the built-in one");
    // a node that is not connected keeps its words to itself: nothing is queued for a session that is not there
    let (mut off, mut cx) = pane();
    off.sink = Sink::Off;
    off.style_changed(&mut cx);
    assert!(off.core.take_frame().full);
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

fn go_live(p: &mut Pane, cx: &mut Cx) {
    push(p, welcome());
    push(p, Message::SnapshotEnd);
    p.wake(cx);
    p.tick(Instant::now(), cx);
    assert_eq!(p.state, PaneState::Live);
}

fn key(c: char) -> InputEvent {
    InputEvent::Key {
        raw: 0,
        keysym: c as u32,
        unshifted: c as u32,
        base: c as u32,
        keypad: false,
        text: Some(c.to_string()),
        mods: Modifiers::default(),
        pressed: true,
        repeat: false,
    }
}

fn wheel(steps: f64) -> InputEvent {
    InputEvent::Wheel { x: 5.0, y: 5.0, horizontal_steps: 0.0, vertical_steps: steps, horizontal_pixels: 0.0, vertical_pixels: 0.0 }
}

fn inputs(p: &mut Pane) -> Vec<Vec<u8>> {
    sent(p)
        .iter()
        .filter_map(|m| match m {
            Message::Input(b) => Some(b.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn input_before_snapshot_end_waits_and_goes_in_order() {
    let (mut p, mut cx) = pane();
    push(&p, welcome());
    p.wake(&mut cx);
    assert_eq!(p.state, PaneState::Snapshot);
    p.event(key('a'), &mut cx);
    p.event(key('b'), &mut cx);
    assert!(inputs(&mut p).is_empty());
    push(&p, Message::Snapshot(b"hello".to_vec()));
    push(&p, Message::SnapshotEnd);
    p.wake(&mut cx);
    assert_eq!(p.state, PaneState::Live);
    assert_eq!(inputs(&mut p), vec![b"a".to_vec(), b"b".to_vec()]);
    p.event(key('c'), &mut cx);
    assert_eq!(inputs(&mut p), vec![b"a".to_vec(), b"b".to_vec(), b"c".to_vec()]);
}

#[test]
fn the_snapshot_wraps_mark_rows_of_the_snapshot_only() {
    let (mut p, mut cx) = pane();
    push(&p, welcome());
    p.wake(&mut cx);
    let (cols, _) = p.core.size();
    // a row that ends at the last column, the next row goes on without the wrap flag (what the stream leaves)
    let row = "a".repeat(usize::from(cols) - 10) + " https://x";
    push(&p, Message::Snapshot(format!("{row}\x1b[2;1H/y ok").into_bytes()));
    push(&p, Message::SnapshotWraps(rustam_proto::SnapshotWraps { lines: vec![0] }));
    push(&p, Message::SnapshotEnd);
    p.wake(&mut cx);
    assert_eq!(p.state, PaneState::Live);
    assert_eq!(p.core.link_at(0, cols - 3).map(|l| l.url).as_deref(), Some("https://x/y"), "row 0 wraps into row 1");
    // once live, the message changes nothing
    out(&mut p, &mut cx, b"\x1b[2J\x1b[H");
    out(&mut p, &mut cx, format!("{row}\x1b[2;1H/y ok").as_bytes());
    push(&p, Message::SnapshotWraps(rustam_proto::SnapshotWraps { lines: vec![0] }));
    p.wake(&mut cx);
    assert_eq!(p.core.link_at(0, cols - 3).map(|l| l.url).as_deref(), Some("https://x"));
}

#[test]
fn messages_move_the_state() {
    let (mut p, mut cx) = pane();
    push(&p, Message::Busy);
    p.wake(&mut cx);
    assert_eq!(p.state, PaneState::Busy);
    // Input is dropped, not queued, in a dead state.
    p.event(key('a'), &mut cx);
    assert!(p.queue.is_empty());

    let (mut p, mut cx) = pane();
    go_live(&mut p, &mut cx);
    push(&p, Message::ProgramState(ProgramState::Exited { code: Some(2), signal: None }));
    p.wake(&mut cx);
    assert!(matches!(p.state, PaneState::Ended(_)));
    // A rebuilt session core sends no snapshot: the ended screen stays ended, it does not wait for one.
    push(&p, Message::CoreReset);
    p.wake(&mut cx);
    assert!(matches!(p.state, PaneState::Ended(_)));
    p.inbox.borrow_mut().push_back((p.generation, ConnEvent::Closed("eof".into())));
    p.wake(&mut cx);
    assert!(matches!(p.state, PaneState::Ended(_)));
}

/// w10-broken (live rig after `exit` in a `sh` tab): the session said the program exited and that it is closing, and
/// closed its socket; before the node sorted those words out, the window laid itself out for the strip "Session
/// ended" and the node told the session its new grid. That write found the socket closed and was taken for a broken
/// connection: "Disconnected: Broken pipe (os error 32)" stood under the strip. The end is the session's to tell: the
/// node shows the end, says nothing of a disconnection, and writes nothing more to the socket.
#[test]
fn a_write_to_a_session_that_ended_and_closed_is_no_disconnection() {
    use std::io::Write;
    let event_loop = calloop::EventLoop::<'static, Win>::try_new().unwrap();
    let (mut p, mut cx) = pane();
    go_live(&mut p, &mut cx);
    let (client, mut session) = std::os::unix::net::UnixStream::pair().unwrap();
    let inbox = p.inbox.clone();
    let generation = p.generation;
    let conn = Conn::from_stream(&event_loop.handle(), client, move |event| inbox.borrow_mut().push_back((generation, event))).unwrap();
    p.sink = Sink::Conn(conn);
    let exited = ProgramState::Exited { code: Some(0), signal: None };
    for message in [Message::ProgramState(exited.clone()), Message::Closing] {
        session.write_all(&rustam_proto::frame::encode_frame(&message).unwrap()).unwrap();
        push(&p, message);
    }
    // Not a drop: a process forked by a test beside this one holds a copy of the descriptor until its exec.
    session.shutdown(std::net::Shutdown::Both).unwrap();
    let r = p.rect;
    p.set_rect(Rect::new(r.x0, r.y0, r.x1, r.y1 - 2 * p.glyphs.metrics().cell_h as i32), 120, &mut cx);
    assert!(p.sink.connected(), "the write found the socket closed and decided nothing");
    p.wake(&mut cx);
    assert_eq!(p.state, PaneState::Ended(exited));
    assert!(!p.sink.connected(), "after the session's last words nothing more is written to it");
    p.set_end_shown_outside(true);
    assert_eq!(status_text(&p.state, true), None, "no line under the strip \"Session ended\"");
}

/// The session rebuilds its core after a panic, sends `CoreReset` and a `winch`, and the program's redraw comes as
/// plain `Output`: no snapshot follows. The view empties its own core and stays live.
#[test]
fn after_a_core_reset_the_view_stays_live_input_goes_and_output_shows() {
    let (mut p, mut cx) = pane();
    push(&p, welcome());
    push(&p, Message::Snapshot(b"old screen".to_vec()));
    push(&p, Message::SnapshotEnd);
    p.wake(&mut cx);
    p.tick(Instant::now(), &mut cx);
    assert_eq!(p.state, PaneState::Live);
    assert_eq!(p.core.row_text(0), "old screen");
    push(&p, Message::CoreReset);
    p.wake(&mut cx);
    assert_eq!(p.state, PaneState::Live, "no snapshot comes after a reset");
    assert_eq!(status_text(&p.state, false), None, "no \"Loading…\" label");
    assert_eq!(p.core.row_text(0), "", "the view's core is emptied as the session's was");
    p.event(key('x'), &mut cx);
    assert_eq!(inputs(&mut p), vec![b"x".to_vec()], "typed input goes at once, it is not queued");
    assert!(p.queue.is_empty());
    p.tick(Instant::now(), &mut cx);
    let base = p.stats.frames();
    push(&p, Message::Output(b"redrawn".to_vec()));
    p.wake(&mut cx);
    assert_eq!(p.core.row_text(0), "redrawn");
    assert_eq!(p.stats.frames(), base + 1, "the redraw is painted");
}

#[test]
fn enter_starts_a_new_connection_and_old_events_are_ignored() {
    let (mut p, mut cx) = pane();
    push(&p, Message::Busy);
    p.wake(&mut cx);
    let old = p.generation;
    let enter = InputEvent::Key {
        raw: 28,
        keysym: KEY_ENTER,
        unshifted: KEY_ENTER,
        base: KEY_ENTER,
        keypad: false,
        text: None,
        mods: Modifiers::default(),
        pressed: true,
        repeat: false,
    };
    p.event(enter, &mut cx);
    assert_eq!(p.state, PaneState::Connecting);
    assert!(p.take);
    assert_eq!(p.generation, old + 1);
    p.inbox.borrow_mut().push_back((old, ConnEvent::Closed("stale".into())));
    p.wake(&mut cx);
    assert_eq!(p.state, PaneState::Connecting);
}

#[test]
fn shift_by_one_row_repaints_only_the_bottom_row() {
    let mut glyphs = glyphs_at(&Look::default(), 120, 1.0).unwrap();
    let m = glyphs.metrics();
    let stats = Stats::default();
    let mut core = TermCore::new(20, 5, 100, palette::palette());
    core.feed(b"\x1b[?25lL0\r\nL1\r\nL2\r\nL3\r\nL4");
    let mut image = Image::new(20, 5, m);
    let frame = core.take_frame();
    assert!(frame.full);
    image.apply(&core, &frame, &mut glyphs, true, &stats);
    let painted = stats.rows();
    core.feed(b"\r\nL5");
    let frame = core.take_frame();
    assert_eq!((frame.shift, frame.shift_top, frame.shift_bottom), (1, 0, 4));
    assert_eq!(frame.rows, [4]);
    let dirty = image.apply(&core, &frame, &mut glyphs, true, &stats);
    assert_eq!(stats.shifts(), 1);
    assert_eq!(stats.rows() - painted, 1);
    assert_eq!(dirty, vec![(0, 4), (4, 5)]);

    let mut fresh = TermCore::new(20, 5, 100, palette::palette());
    fresh.feed(b"\x1b[?25lL0\r\nL1\r\nL2\r\nL3\r\nL4\r\nL5");
    let mut reference = Image::new(20, 5, m);
    let frame = fresh.take_frame();
    reference.apply(&fresh, &frame, &mut glyphs, true, &Stats::default());
    assert!(image.in_order() == reference.in_order(), "shifted picture differs from a full repaint");
}

/// The picture is R, G, B, A (the canvas swaps red and blue as it copies it in): a red, a green and a blue
/// full block (drawn as exact rectangles) and a true-colour background hold their colours byte for byte. The default
/// background is black and hid a swap; these colours do not.
#[test]
fn the_picture_holds_terminal_colours_in_the_canvas_order() {
    let mut glyphs = glyphs_at(&Look::default(), 120, 1.0).unwrap();
    let m = glyphs.metrics();
    let mut core = TermCore::new(6, 1, 0, palette::palette());
    core.feed(b"\x1b[?25l\x1b[31m\xe2\x96\x88\x1b[32m\xe2\x96\x88\x1b[34m\xe2\x96\x88\x1b[0m\x1b[48;2;255;128;0m \x1b[0m");
    let mut image = Image::new(6, 1, m);
    let frame = core.take_frame();
    image.apply(&core, &frame, &mut glyphs, true, &Stats::default());
    let mid = |col: usize| {
        let at = ((m.cell_h as usize / 2) * image.width() as usize + col * m.cell_w as usize + m.cell_w as usize / 2) * 4;
        <[u8; 4]>::try_from(&image.in_order()[at..at + 4]).unwrap()
    };
    let rgba = |c: [u8; 3]| [c[0], c[1], c[2], 255];
    assert_eq!(mid(0), rgba(rustam_style::Role::ansi(1).rgb()), "red");
    assert_eq!(mid(1), rgba(rustam_style::Role::ansi(2).rgb()), "green");
    assert_eq!(mid(2), rgba(rustam_style::Role::ansi(4).rgb()), "blue");
    assert_eq!(mid(3), [255, 128, 0, 255], "orange background");
    assert_eq!(mid(5), rgba(rustam_style::Role::TermBackground.rgb()), "default background");
}

#[test]
fn two_wakes_give_one_frame_and_the_second_waits_for_the_tick() {
    let (mut p, mut cx) = pane();
    go_live(&mut p, &mut cx);
    let base = p.stats.frames();
    push(&p, Message::Output(b"a".to_vec()));
    p.wake(&mut cx);
    push(&p, Message::Output(b"b".to_vec()));
    p.wake(&mut cx);
    assert_eq!(p.stats.frames(), base + 1);
    assert!(cx.take_deadline().is_some());
    p.tick(Instant::now(), &mut cx);
    assert_eq!(p.stats.frames(), base + 2);
    p.tick(Instant::now(), &mut cx);
    assert_eq!(p.stats.frames(), base + 2);
}

#[test]
fn changed_rectangle_sends_resize_with_new_numbers() {
    let (mut p, mut cx) = pane();
    let m = p.glyphs.metrics();
    let bar = scrollbar::width(120);
    p.set_rect(Rect::new(0, 0, (m.cell_w * 30 + 3) as i32 + bar, (m.cell_h * 8 + 2) as i32), 120, &mut cx);
    assert_eq!(
        sent(&mut p).last(),
        Some(&Message::Resize(Resize { cols: 30, rows: 8, cell_w: m.cell_w as u16, cell_h: m.cell_h as u16 }))
    );
    assert_eq!(p.core.size(), (30, 8));
    let count = sent(&mut p).len();
    p.set_rect(Rect::new(0, 0, (m.cell_w * 30 + 5) as i32 + bar, (m.cell_h * 8 + 1) as i32), 120, &mut cx);
    assert_eq!(sent(&mut p).len(), count);
    p.set_rect(Rect::new(0, 0, 1, 1), 120, &mut cx);
    assert_eq!(p.core.size(), (2, 1));
}

#[test]
fn wheel_in_three_modes() {
    // History scroll.
    let (mut p, mut cx) = pane();
    go_live(&mut p, &mut cx);
    let lines: String = (0..30).map(|i| format!("line{i}\r\n")).collect();
    push(&p, Message::Output(lines.into_bytes()));
    p.wake(&mut cx);
    sent(&mut p).clear();
    p.event(wheel(-1.0), &mut cx);
    assert_eq!(p.core.display_offset(), 3);
    assert!(inputs(&mut p).is_empty());
    // A key brings the history back to the bottom.
    p.event(key('x'), &mut cx);
    assert_eq!(p.core.display_offset(), 0);
    assert_eq!(inputs(&mut p), vec![b"x".to_vec()]);

    // The program asked for the mouse.
    let (mut p, mut cx) = pane();
    go_live(&mut p, &mut cx);
    push(&p, Message::Output(b"\x1b[?1000h\x1b[?1006h".to_vec()));
    p.wake(&mut cx);
    p.event(wheel(1.0), &mut cx);
    let got = inputs(&mut p);
    assert_eq!(got.len(), 1);
    assert!(got[0].starts_with(b"\x1b[<65;"), "{:?}", String::from_utf8_lossy(&got[0]));

    // Alternate screen, no mouse: arrows.
    let (mut p, mut cx) = pane();
    go_live(&mut p, &mut cx);
    push(&p, Message::Output(b"\x1b[?1049h".to_vec()));
    p.wake(&mut cx);
    p.event(wheel(-1.0), &mut cx);
    assert_eq!(inputs(&mut p), vec![b"\x1b[A".to_vec()]);
}

#[test]
fn mouse_buttons_follow_the_program_and_shift() {
    let (mut p, mut cx) = pane();
    go_live(&mut p, &mut cx);
    let press = InputEvent::PointerButton { x: 5.0, y: 5.0, button: 0x110, pressed: true };
    p.event(press.clone(), &mut cx);
    assert!(inputs(&mut p).is_empty());
    push(&p, Message::Output(b"\x1b[?1000h\x1b[?1006h".to_vec()));
    p.wake(&mut cx);
    p.event(press.clone(), &mut cx);
    assert_eq!(inputs(&mut p).len(), 1);
    p.event(InputEvent::Modifiers(Modifiers { shift: true, ..Modifiers::default() }), &mut cx);
    p.event(press, &mut cx);
    assert_eq!(inputs(&mut p).len(), 1);
}

#[test]
fn focus_goes_to_the_session() {
    let (mut p, mut cx) = pane();
    go_live(&mut p, &mut cx);
    p.event(InputEvent::KeyboardFocus(true), &mut cx);
    p.event(InputEvent::KeyboardFocus(true), &mut cx);
    assert_eq!(sent(&mut p).as_slice(), [Message::Focus(Focus { focused: true })]);
}

#[test]
fn sync_block_asks_for_one_shot_timer() {
    let (mut p, mut cx) = pane();
    go_live(&mut p, &mut cx);
    push(&p, Message::Output(b"\x1b[?2026hpartial".to_vec()));
    p.wake(&mut cx);
    assert!(cx.take_timer().is_some());
}

/// Found live (18.11, replay of a real Claude Code answer): a frame taken inside an unclosed synchronized block is
/// empty, the pane armed itself anyway, no commit followed, the frame signal never came and painting stopped for good.
#[test]
fn a_block_closed_by_later_bytes_is_painted_without_any_tick() {
    let (mut p, mut cx) = pane();
    go_live(&mut p, &mut cx);
    p.tick(Instant::now(), &mut cx);
    let base = p.stats.frames();
    push(&p, Message::Output(b"\x1b[?2026hinside the block".to_vec()));
    p.wake(&mut cx);
    assert_eq!(p.stats.frames(), base, "no frame inside an unclosed block");
    assert!(p.armed.is_none(), "nothing was marked, so nothing waits for a frame signal");
    push(&p, Message::Output(b"\x1b[?2026l".to_vec()));
    p.wake(&mut cx);
    assert_eq!(p.stats.frames(), base + 1, "the closing bytes give the frame");
    assert!(p.armed.is_some());
}

#[test]
fn a_frame_that_changes_nothing_does_not_wait_for_a_frame_signal() {
    let (mut p, mut cx) = pane();
    go_live(&mut p, &mut cx);
    p.tick(Instant::now(), &mut cx);
    // a colour query changes no cell
    push(&p, Message::Output(b"\x1b[0m".to_vec()));
    p.wake(&mut cx);
    assert!(p.armed.is_none());
    push(&p, Message::Output(b"x".to_vec()));
    p.wake(&mut cx);
    assert!(p.armed.is_some(), "the next bytes are painted at once");
}

// ---- the behaviour of the old hub's terminal (see `behave`) ----

use crate::app::{Board, Pasted};

const BORDER: &str = "────────────────────────────────────────";

fn pane_sized(cols: u32, rows: u32) -> (Pane, Cx) {
    let mut p = Pane::new("t".into(), false, Stats::default()).unwrap();
    p.sink = Sink::Record(Vec::new());
    let m = p.glyphs.metrics();
    let mut cx = Cx::default();
    p.set_rect(Rect::new(0, 0, (m.cell_w * cols) as i32 + scrollbar::width(120), (m.cell_h * rows) as i32), 120, &mut cx);
    sent(&mut p).clear();
    go_live(&mut p, &mut cx);
    // the window's tab runs Claude Code: the node has its input box (the tests of a program that is not set it back)
    p.set_claude(true);
    (p, cx)
}

fn out(p: &mut Pane, cx: &mut Cx, bytes: &[u8]) {
    push(p, Message::Output(bytes.to_vec()));
    p.wake(cx);
}

/// Claude Code's screen: output, the input box with `❯ hello world`, the caret after the `d`.
fn box_screen(p: &mut Pane, cx: &mut Cx) {
    let text = format!("\x1b[2J\x1b[Houtput\r\nmore output\r\n{BORDER}\r\n\u{276F} hello world\r\n{BORDER}\r\n  bypass permissions on\x1b[4;14H");
    out(p, cx, text.as_bytes());
}

/// A point in the cell `(col, row)`, in its left or right half.
fn pt(p: &Pane, col: u32, row: u32, right: bool) -> (f64, f64) {
    let m = p.glyphs.metrics();
    let x = col * m.cell_w + if right { m.cell_w - 1 } else { 1 };
    (f64::from(x), f64::from(row * m.cell_h + 1))
}

fn press(p: &mut Pane, cx: &mut Cx, at: (f64, f64), button: u32, pressed: bool) {
    p.event(InputEvent::PointerButton { x: at.0, y: at.1, button, pressed }, cx);
}

/// From the left half of one cell `(col, row)` to the right half of another.
fn drag(p: &mut Pane, cx: &mut Cx, from: (u32, u32), to: (u32, u32)) {
    let (from, to) = (pt(p, from.0, from.1, false), pt(p, to.0, to.1, true));
    press(p, cx, from, 0x110, true);
    p.event(InputEvent::PointerMove { x: to.0, y: to.1 }, cx);
    press(p, cx, to, 0x110, false);
}

fn mods(ctrl: bool, shift: bool, alt: bool) -> Modifiers {
    Modifiers { ctrl, shift, alt, ..Modifiers::default() }
}

fn chord_event(keysym: u32, base: u32, m: Modifiers, text: Option<&str>) -> InputEvent {
    InputEvent::Key { raw: 0, keysym, unshifted: keysym, base, keypad: false, text: text.map(str::to_owned), mods: m, pressed: true, repeat: false }
}

fn letter(c: char, ctrl: bool, shift: bool, alt: bool) -> InputEvent {
    let keysym = if shift { c.to_ascii_uppercase() } else { c } as u32;
    chord_event(keysym, c as u32, mods(ctrl, shift, alt), None)
}

fn named(keysym: u32, ctrl: bool, shift: bool, alt: bool) -> InputEvent {
    chord_event(keysym, keysym, mods(ctrl, shift, alt), None)
}

const RETURN: u32 = 0xff0d;
const BACKSPACE: u32 = 0xff08;
const DELETE: u32 = 0xffff;

fn arrows(left: usize, dels: usize) -> Vec<u8> {
    let mut v = "\x1b[D".repeat(left).into_bytes();
    v.extend(std::iter::repeat_n(0x7f, dels));
    v
}

fn history(p: &mut Pane, cx: &mut Cx) {
    let lines: String = (0..30).map(|i| format!("line{i}\r\n")).collect();
    out(p, cx, lines.as_bytes());
}

#[test]
fn dragging_selects_and_the_release_puts_it_in_primary() {
    let (mut p, mut cx) = pane_sized(20, 5);
    out(&mut p, &mut cx, b"hello world");
    drag(&mut p, &mut cx, (0, 0), (4, 0));
    assert_eq!(p.core.selection_text().as_deref(), Some("hello"));
    assert_eq!(cx.take_copies(), vec![(Board::Primary, "hello".to_owned())]);
    assert!(inputs(&mut p).is_empty());
}

#[test]
fn a_click_without_a_drag_leaves_no_selection() {
    let (mut p, mut cx) = pane_sized(20, 5);
    out(&mut p, &mut cx, b"hello world");
    drag(&mut p, &mut cx, (0, 0), (4, 0));
    cx.take_copies();
    p.local.clicks = None;
    let at = pt(&p, 8, 0, false);
    press(&mut p, &mut cx, at, 0x110, true);
    press(&mut p, &mut cx, at, 0x110, false);
    assert!(!p.core.has_selection());
    assert!(cx.take_copies().is_empty());
}

#[test]
fn double_click_takes_a_word_and_triple_click_the_line() {
    let (mut p, mut cx) = pane_sized(20, 5);
    out(&mut p, &mut cx, b"hello world");
    let at = pt(&p, 2, 0, false);
    for _ in 0..2 {
        press(&mut p, &mut cx, at, 0x110, true);
        press(&mut p, &mut cx, at, 0x110, false);
    }
    assert_eq!(p.core.selection_text().as_deref(), Some("hello"));
    press(&mut p, &mut cx, at, 0x110, true);
    press(&mut p, &mut cx, at, 0x110, false);
    assert_eq!(p.core.selection_text().as_deref().map(str::trim_end), Some("hello world"));
    assert_eq!(cx.take_copies().last().map(|c| c.0), Some(Board::Primary));
}

#[test]
fn shift_click_extends_the_selection() {
    let (mut p, mut cx) = pane_sized(20, 5);
    out(&mut p, &mut cx, b"hello world");
    drag(&mut p, &mut cx, (0, 0), (1, 0));
    p.local.clicks = None;
    p.event(InputEvent::Modifiers(mods(false, true, false)), &mut cx);
    let at = pt(&p, 4, 0, true);
    press(&mut p, &mut cx, at, 0x110, true);
    press(&mut p, &mut cx, at, 0x110, false);
    assert_eq!(p.core.selection_text().as_deref(), Some("hello"));
}

#[test]
fn pointer_above_the_screen_scrolls_the_history_while_selecting() {
    let (mut p, mut cx) = pane_sized(20, 5);
    history(&mut p, &mut cx);
    let start = pt(&p, 0, 3, false);
    press(&mut p, &mut cx, start, 0x110, true);
    p.event(InputEvent::PointerMove { x: 5.0, y: -10.0 }, &mut cx);
    p.event(InputEvent::PointerMove { x: 5.0, y: -10.0 }, &mut cx);
    assert_eq!(p.core.display_offset(), 2);
    assert!(p.core.has_selection());
}

#[test]
fn the_mouse_of_the_program_wins_over_selecting_unless_shift_is_held() {
    let (mut p, mut cx) = pane_sized(20, 5);
    out(&mut p, &mut cx, b"hello world\x1b[?1000h\x1b[?1006h");
    drag(&mut p, &mut cx, (0, 0), (4, 0));
    assert!(!p.core.has_selection());
    assert!(!inputs(&mut p).is_empty());
    sent(&mut p).clear();
    p.event(InputEvent::Modifiers(mods(false, true, false)), &mut cx);
    p.local.clicks = None;
    drag(&mut p, &mut cx, (0, 0), (4, 0));
    assert_eq!(p.core.selection_text().as_deref(), Some("hello"));
    assert!(inputs(&mut p).is_empty());
}

#[test]
fn copy_chords_put_the_selection_on_the_clipboard() {
    let (mut p, mut cx) = pane_sized(20, 5);
    out(&mut p, &mut cx, b"hello world");
    drag(&mut p, &mut cx, (0, 0), (4, 0));
    cx.take_copies();
    // Ctrl+Shift+C copies and keeps the selection
    p.event(letter('c', true, true, false), &mut cx);
    assert_eq!(cx.take_copies(), vec![(Board::Clipboard, "hello".to_owned())]);
    assert!(p.core.has_selection());
    // Ctrl+C copies, clears, and the program sees nothing
    p.event(letter('c', true, false, false), &mut cx);
    assert_eq!(cx.take_copies(), vec![(Board::Clipboard, "hello".to_owned())]);
    assert!(!p.core.has_selection());
    assert!(inputs(&mut p).is_empty());
    // without a selection Ctrl+C is the interrupt
    p.event(letter('c', true, false, false), &mut cx);
    assert_eq!(inputs(&mut p), vec![vec![3u8]]);
}

#[test]
fn ctrl_v_asks_for_the_clipboard_and_the_answer_is_pasted() {
    let (mut p, mut cx) = pane_sized(20, 5);
    history(&mut p, &mut cx);
    p.core.scroll(4);
    p.event(letter('v', true, false, false), &mut cx);
    assert_eq!(cx.take_picture_pastes(), vec![Board::Clipboard], "a bare picture is read too");
    assert!(inputs(&mut p).is_empty());
    p.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Text("a\nb".into()) }, &mut cx);
    assert_eq!(p.core.display_offset(), 0, "direct text paste shows where it went");
    assert_eq!(inputs(&mut p), vec![b"a\rb".to_vec()]);
    out(&mut p, &mut cx, b"\x1b[?2004h");
    sent(&mut p).clear();
    p.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Text("hi".into()) }, &mut cx);
    assert_eq!(inputs(&mut p), vec![b"\x1b[200~hi\x1b[201~".to_vec()]);
}

/// The texts this node asked its session to paste.
fn paste_asks(p: &mut Pane) -> Vec<rustam_proto::Paste> {
    sent(p).iter().filter_map(|m| match m { Message::Paste(ask) => Some(ask.clone()), _ => None }).collect()
}

#[test]
fn pasted_files_become_quoted_paths_asked_of_the_session() {
    let files = || Pasted::Files(vec!["/tmp/a b.png".into(), "/tmp/c.txt".into()]);
    let (mut p, mut cx) = pane_sized(40, 6);
    // The view does not judge its own screen: with or without the box the session is asked, and decides.
    out(&mut p, &mut cx, b"just a shell $ ");
    p.event(InputEvent::Pasted { board: Board::Clipboard, content: files() }, &mut cx);
    box_screen(&mut p, &mut cx);
    p.event(InputEvent::Pasted { board: Board::Clipboard, content: files() }, &mut cx);
    let text = "'/tmp/a b.png' /tmp/c.txt ".to_string();
    assert_eq!(paste_asks(&mut p), vec![rustam_proto::Paste { id: 1, text: text.clone(), wait: false, terminal: false }, rustam_proto::Paste { id: 2, text, wait: false, terminal: false }]);
    assert!(inputs(&mut p).is_empty(), "the view writes no paste to the program itself");
    // the view waits for the session's answer before moving to the box
    history(&mut p, &mut cx);
    box_screen(&mut p, &mut cx);
    p.core.scroll(4);
    sent(&mut p).clear();
    p.event(InputEvent::Pasted { board: Board::Clipboard, content: files() }, &mut cx);
    assert_eq!(paste_asks(&mut p).len(), 1);
    assert_eq!(p.core.display_offset(), 4);
    // the session's answer is taken in without a change of the node's state
    let before = p.state().clone();
    push(&p, Message::Pasted(rustam_proto::Pasted { id: 3, refused: Some(rustam_inputbox::NOT_AT_INPUT.into()) }));
    p.wake(&mut cx);
    assert_eq!(*p.state(), before);
    assert_eq!(p.core.display_offset(), 4, "a refused paste stays at the history being read");
    assert_eq!(p.take_asks(), [Ask::Toast(rustam_inputbox::NOT_AT_INPUT)], "the refusal is told in the toast, as the original");
    push(&p, Message::Pasted(rustam_proto::Pasted { id: 3, refused: None }));
    p.wake(&mut cx);
    assert_eq!(p.core.display_offset(), 0, "an accepted paste shows the input box");
}

#[test]
fn a_paste_of_another_client_shows_the_bottom_too() {
    let (mut p, mut cx) = pane_sized(40, 6);
    history(&mut p, &mut cx);
    p.core.scroll(4);
    let before = p.state().clone();
    push(&p, Message::TextPasted);
    p.wake(&mut cx);
    assert_eq!(*p.state(), before);
    assert_eq!(p.core.display_offset(), 0, "`rustam-ctl paste` shows the input box as the window's own paste");
}

#[test]
fn a_node_that_is_not_live_asks_nothing() {
    let (mut p, mut cx) = pane();
    p.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Files(vec!["/tmp/a".into()]) }, &mut cx);
    assert!(paste_asks(&mut p).is_empty());
    assert!(inputs(&mut p).is_empty());
    assert_eq!(p.take_asks(), [Ask::Toast(rustam_inputbox::NOT_AT_INPUT)]);
}

#[test]
fn a_pasted_picture_is_the_windows_to_save_and_its_file_goes_in_as_a_paste_of_its_path() {
    let (mut p, mut cx) = pane_sized(40, 5);
    // The picture itself goes to the window (it saves it); the program gets nothing yet, not Ctrl+V.
    let picture = Pasted::Picture { mime: "image/png".into(), bytes: b"\x89PNG".to_vec() };
    p.event(InputEvent::Pasted { board: Board::Clipboard, content: picture }, &mut cx);
    assert_eq!(p.take_asks(), [Ask::Picture { mime: "image/png".into(), bytes: b"\x89PNG".to_vec() }]);
    // A picture of a type the window cannot read: a toast, nothing for the program; an empty board: nothing at all.
    p.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Image }, &mut cx);
    assert_eq!(p.take_asks(), [Ask::Toast("Could not read the image: its type is not supported")]);
    p.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Empty }, &mut cx);
    assert!(p.take_asks().is_empty() && inputs(&mut p).is_empty());
    // The saved file: its path as a normal paste, quoted for a shell when it has to be, in brackets when the program asked,
    // with a blank after it as pasted files have (the next typed letter does not stick to the path).
    p.paste_picture_file(std::path::Path::new("/c/paste/1.png"), &mut cx);
    out(&mut p, &mut cx, b"\x1b[?2004h");
    p.paste_picture_file(std::path::Path::new("/c/my paste/2.png"), &mut cx);
    assert_eq!(inputs(&mut p), vec![b"/c/paste/1.png ".to_vec(), b"\x1b[200~'/c/my paste/2.png' \x1b[201~".to_vec()]);
}

#[test]
fn a_click_on_the_typed_line_of_the_box_sends_arrows() {
    let (mut p, mut cx) = pane_sized(40, 6);
    box_screen(&mut p, &mut cx);
    let at = pt(&p, 5, 3, false);
    press(&mut p, &mut cx, at, 0x110, true);
    press(&mut p, &mut cx, at, 0x110, false);
    assert_eq!(inputs(&mut p), vec![arrows(8, 0)]);
    // a click outside the box sends nothing
    sent(&mut p).clear();
    p.local.clicks = None;
    let at = pt(&p, 3, 0, false);
    press(&mut p, &mut cx, at, 0x110, true);
    press(&mut p, &mut cx, at, 0x110, false);
    assert!(inputs(&mut p).is_empty());
}

#[test]
fn backspace_with_a_selection_in_the_box_deletes_it_with_arrows_and_del() {
    let (mut p, mut cx) = pane_sized(40, 6);
    box_screen(&mut p, &mut cx);
    drag(&mut p, &mut cx, (5, 3), (9, 3));
    assert_eq!(p.core.selection_text().as_deref(), Some("lo wo"));
    p.event(named(BACKSPACE, false, false, false), &mut cx);
    assert_eq!(inputs(&mut p), vec![arrows(3, 5)]);
    assert!(!p.core.has_selection());
}

/// Owner 6.12: a mouse selection in the box and Ctrl+Backspace sent Ctrl+W (the word before the caret) and left the
/// selection standing. Ctrl+Backspace and Ctrl+Delete remove the selection as the plain keys do.
#[test]
fn ctrl_backspace_and_ctrl_delete_with_a_selection_in_the_box_delete_it() {
    for keysym in [BACKSPACE, DELETE] {
        let (mut p, mut cx) = pane_sized(40, 6);
        box_screen(&mut p, &mut cx);
        drag(&mut p, &mut cx, (5, 3), (9, 3));
        p.event(named(keysym, true, false, false), &mut cx);
        assert_eq!(inputs(&mut p), vec![arrows(3, 5)], "{keysym:#x}");
        assert!(!p.core.has_selection());
    }
}

/// Ctrl+Backspace on the draft highlighted by Ctrl+Shift+A removes it as Backspace does, not a word of it.
#[test]
fn ctrl_backspace_on_the_highlighted_real_draft_removes_it_whole() {
    let (mut p, mut cx) = claude_draft();
    p.event(letter('a', true, true, false), &mut cx);
    p.event(named(BACKSPACE, true, false, false), &mut cx);
    assert_eq!(inputs(&mut p), vec![arrows(0, 172)]);
}

/// With nothing selected Ctrl+Backspace is still the word before the caret, Ctrl+Shift+Backspace with a selection still
/// the font's reset.
#[test]
fn ctrl_backspace_without_a_selection_is_still_ctrl_w() {
    let (mut p, mut cx) = pane_sized(40, 6);
    box_screen(&mut p, &mut cx);
    p.event(named(BACKSPACE, true, false, false), &mut cx);
    assert_eq!(inputs(&mut p), vec![vec![0x17u8]]);
    sent(&mut p).clear();
    drag(&mut p, &mut cx, (5, 3), (9, 3));
    p.event(named(BACKSPACE, true, true, false), &mut cx);
    assert!(inputs(&mut p).is_empty());
    assert!(p.core.has_selection());
}

#[test]
fn a_printable_key_replaces_the_selection_in_the_box() {
    let (mut p, mut cx) = pane_sized(40, 6);
    box_screen(&mut p, &mut cx);
    drag(&mut p, &mut cx, (5, 3), (9, 3));
    p.event(key('x'), &mut cx);
    assert_eq!(inputs(&mut p), vec![arrows(3, 5), b"x".to_vec()]);
}

/// Claude Code 2.1.322's own bytes (recorded from the program 27.11, 100×30, `CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1`
/// as rustam's sessions run it): a draft of three typed lines, the third wrapped, the caret at its end. Row 5 the
/// rule, 6 `❯ hello world foo bar baz`, 7 `  second line with words`, 8 `  the quick … is full` (94 characters),
/// 9 `  and wraps to the next one here`, 10 the rule: 172 characters of the draft. The expected keys of the tests on
/// it were sent to the program itself the same day and removed exactly the selected text.
fn claude_draft() -> (Pane, Cx) {
    let (mut p, mut cx) = pane_sized(100, 30);
    out(&mut p, &mut cx, include_bytes!("claude_draft_2_1_322.bin"));
    assert_eq!(p.core.row_text(6), "\u{276F}\u{a0}hello world foo bar baz");
    assert_eq!(p.core.row_text(9), "  and wraps to the next one here");
    assert_eq!(p.core.cursor_cell(), Some((9, 32)));
    sent(&mut p).clear();
    (p, cx)
}

/// B2: the typed text of Claude Code's own screen is read whole, with the caret at its end; a node not marked as the
/// window's Claude Code tab reads it too (the caller knows the program).
#[test]
fn the_typed_text_of_claude_codes_box_is_read_from_its_own_screen() {
    let (mut p, _) = claude_draft();
    p.set_claude(false);
    let typed = p.typed_in_box().expect("the draft of the recording");
    assert!(typed.starts_with("hello world foo bar baz\nsecond line with words\n") && typed.ends_with("and wraps to the next one here"), "{typed:?}");
}

/// Critic 1.12 (B2): Claude Code 2.1.322 recorded in a pty. Its empty box shows the faint `Try "…"` suggestion with the
/// caret before it: no typed text, so Send goes. Typed `alpha bravo`, then Home: the caret stands at the start of the
/// typed text, which is still typed text, so Send is refused rather than glued to it.
#[test]
fn claude_codes_suggestion_is_no_typed_text_and_a_draft_with_the_caret_at_its_start_is() {
    let (mut p, mut cx) = pane_sized(100, 30);
    out(&mut p, &mut cx, include_bytes!("claude_empty_2_1_322.bin"));
    assert!(p.core.row_text(6).starts_with("\u{276F}\u{a0}Try \"create a util"), "{:?}", p.core.row_text(6));
    assert_eq!(p.core.cursor_cell(), Some((6, 2)), "the caret before the suggestion");
    assert_eq!(p.typed_in_box(), None);

    let (mut p, mut cx) = pane_sized(100, 30);
    out(&mut p, &mut cx, include_bytes!("claude_home_2_1_322.bin"));
    assert_eq!(p.core.row_text(6), "\u{276F}\u{a0}alpha bravo");
    assert_eq!(p.core.cursor_cell(), Some((6, 2)), "Home took the caret to the start of the typed text");
    assert_eq!(p.typed_in_box().as_deref(), Some("alpha bravo"));
}

/// Owner 27.11: a selection in the input box that the old lookup by text did not find (begun on the ❯ mark, on a
/// row's indent, past the end of a row, the whole draft) left Backspace, Delete and a typed character to the caret.
#[test]
fn a_selection_begun_on_the_prompt_mark_is_deleted_whole() {
    let (mut p, mut cx) = claude_draft();
    drag(&mut p, &mut cx, (0, 6), (12, 6));
    assert_eq!(p.core.selection_text().as_deref(), Some("\u{276F}\u{a0}hello world"));
    p.event(named(BACKSPACE, false, false, false), &mut cx);
    // the end of "world" is 161 characters before the caret; "hello world" is 11
    assert_eq!(inputs(&mut p), vec![arrows(161, 11)]);
    assert!(!p.core.has_selection());
}

#[test]
fn a_selection_dragged_back_from_past_the_end_of_the_row_is_deleted_by_delete() {
    let (mut p, mut cx) = claude_draft();
    drag(&mut p, &mut cx, (40, 6), (8, 6));
    assert_eq!(p.core.selection_text().as_deref(), Some("orld foo bar baz"));
    p.event(named(DELETE, false, false, false), &mut cx);
    assert_eq!(inputs(&mut p), vec![arrows(149, 16)]);
    assert!(!p.core.has_selection());
}

#[test]
fn the_whole_draft_selected_from_the_mark_to_under_its_last_row_is_deleted_whole() {
    let (mut p, mut cx) = claude_draft();
    drag(&mut p, &mut cx, (0, 6), (60, 11));
    p.event(named(BACKSPACE, false, false, false), &mut cx);
    assert_eq!(inputs(&mut p), vec![arrows(0, 172)]);
}

#[test]
fn a_typed_character_replaces_a_selection_begun_on_a_rows_indent() {
    let (mut p, mut cx) = claude_draft();
    drag(&mut p, &mut cx, (0, 7), (7, 7));
    assert_eq!(p.core.selection_text().as_deref(), Some("  second"));
    p.event(key('x'), &mut cx);
    assert_eq!(inputs(&mut p), vec![arrows(142, 6), b"x".to_vec()]);
}

#[test]
fn a_selection_across_a_wrap_takes_the_blank_the_wrap_swallowed() {
    let (mut p, mut cx) = claude_draft();
    drag(&mut p, &mut cx, (90, 8), (5, 9));
    assert_eq!(p.core.selection_text().as_deref(), Some("s full\n  and "));
    p.event(named(BACKSPACE, false, false, false), &mut cx);
    // "s full", the blank between "full" and "and", "and "
    assert_eq!(inputs(&mut p), vec![arrows(26, 11)]);
}

#[test]
fn a_triple_click_on_a_row_of_the_draft_and_backspace_delete_that_row() {
    let (mut p, mut cx) = claude_draft();
    let at = pt(&p, 10, 7, false);
    for _ in 0..3 {
        press(&mut p, &mut cx, at, 0x110, true);
        press(&mut p, &mut cx, at, 0x110, false);
    }
    assert_eq!(p.core.selection_text().as_deref(), Some("  second line with words\n"));
    sent(&mut p).clear();
    p.event(named(BACKSPACE, false, false, false), &mut cx);
    // the row's 22 characters and the row break after it (owner 27.11: no empty row is left); the wrapped line
    // (94 + 1 + 30) lies between that break and the caret
    assert_eq!(inputs(&mut p), vec![arrows(125, 23)]);
}

#[test]
fn text_from_the_input_method_replaces_a_selection_in_the_box() {
    let (mut p, mut cx) = claude_draft();
    drag(&mut p, &mut cx, (8, 6), (12, 6));
    assert_eq!(p.core.selection_text().as_deref(), Some("world"));
    p.event(InputEvent::Commit("мир".to_owned()), &mut cx);
    assert_eq!(inputs(&mut p), vec![arrows(161, 5), "мир".as_bytes().to_vec()]);
    assert!(!p.core.has_selection());
}

/// Claude Code 2.1.322's own bytes (recorded 01.12 like `claude_draft`): `first line here`, Shift+Enter,
/// `second line with words`, Shift+Enter, `third one` — rows 9-11, the caret after `one` (row 11, column 11).
fn claude_three_lines() -> (Pane, Cx) {
    let (mut p, mut cx) = pane_sized(100, 30);
    out(&mut p, &mut cx, include_bytes!("claude_three_lines_2_1_322.bin"));
    assert_eq!(p.core.row_text(10), "  second line with words");
    assert_eq!(p.core.cursor_cell(), Some((11, 11)));
    sent(&mut p).clear();
    (p, cx)
}

/// A plain click without a drag: press and release on one cell.
fn click(p: &mut Pane, cx: &mut Cx, col: u32, row: u32) -> Vec<Vec<u8>> {
    sent(p).clear();
    p.local.clicks = None;
    let at = pt(p, col, row, false);
    press(p, cx, at, 0x110, true);
    press(p, cx, at, 0x110, false);
    inputs(p)
}

fn rights(n: usize) -> Vec<u8> {
    "\x1b[C".repeat(n).into_bytes()
}

/// Owner 01.12: a click on the typed text of the box puts Claude Code's caret on the clicked character. The keys were
/// sent to the program itself (01.12, a bare pty): `#` typed after them stood where the click was — `seco#nd`.
#[test]
fn a_click_on_the_middle_line_of_a_real_draft_carries_the_caret_across_the_line_breaks() {
    let (mut p, mut cx) = claude_three_lines();
    // on the n of "second": "third one", its break, "nd line with words", the break = 28 Left
    assert_eq!(click(&mut p, &mut cx, 6, 10), vec![arrows(28, 0)]);
    // past the end of the first row: to the end of "first line here"
    assert_eq!(click(&mut p, &mut cx, 50, 9), vec![arrows(33, 0)]);
    // on the ❯ mark: to the start of the draft (48 characters)
    assert_eq!(click(&mut p, &mut cx, 0, 9), vec![arrows(48, 0)]);
    // on the caret's own place or past the end of the last row: nothing to move
    assert!(click(&mut p, &mut cx, 11, 11).is_empty());
    assert!(click(&mut p, &mut cx, 60, 11).is_empty());
    // the rules, the status line and the output above are not the draft
    for (col, row) in [(6, 8), (6, 12), (6, 13), (6, 2)] {
        assert!(click(&mut p, &mut cx, col, row).is_empty(), "cell {col},{row}");
    }
}

/// The same with a word wrap: Claude Code wrapped a 136-character line at the blank before `seventeen` (100 columns),
/// so the wrap counts one key. Sent to the program 01.12: `se#venteen`, `two #three`, `se%venteen` as clicked.
#[test]
fn a_click_on_a_real_wrapped_line_counts_the_blank_the_wrap_swallowed() {
    let (mut p, mut cx) = pane_sized(100, 30);
    out(&mut p, &mut cx, include_bytes!("claude_wrapped_2_1_322.bin"));
    assert_eq!(p.core.row_text(8), "  seventeen eighteen nineteen twenty");
    assert_eq!(p.core.cursor_cell(), Some((9, 6)));
    assert_eq!(click(&mut p, &mut cx, 4, 8), vec![arrows(37, 0)]);
    assert_eq!(click(&mut p, &mut cx, 10, 7), vec![arrows(128, 0)]);
    // from there (the program moved its caret) forward across the wrap: Right only
    out(&mut p, &mut cx, b"\x1b[8;11H");
    assert_eq!(click(&mut p, &mut cx, 4, 8), vec![rights(91)]);
}

/// Owner 05.12: in a session rustam started, a draft that begins with a number (`2. Звуковой режим …`, pasted or
/// typed: Claude Code draws both alike) took no click or tap. Claude Code 2.1.322 started with `--name sky-panel-8`, as
/// rustam starts it, carries the name in the rule over the box (`──── sky-panel-8 ─`): the rule was not seen as one, so
/// the numbered draft was taken for a menu's option. Sent to the program 05.12: `Звуко#вой`, `наушники#` as clicked.
#[test]
fn a_numbered_draft_under_a_rule_with_the_sessions_name_takes_a_click_and_a_tap() {
    let (mut p, mut cx) = pane_sized(100, 30);
    out(&mut p, &mut cx, include_bytes!("claude_paste_2_1_322.bin"));
    assert!(p.core.row_text(5).ends_with(" sky-panel-8 \u{2500}"), "{:?}", p.core.row_text(5));
    assert!(p.core.row_text(6).starts_with("\u{276F}\u{a0}2. Звуковой режим"));
    assert_eq!(p.core.cursor_cell(), Some((7, 53)));
    assert!(p.typed_in_box().is_some_and(|t| t.starts_with("2. Звуковой")), "the draft is typed text, not a menu");
    assert_eq!(click(&mut p, &mut cx, 10, 6), vec![arrows(138, 0)]);
    assert_eq!(click(&mut p, &mut cx, 10, 7), vec![arrows(43, 0)]);
    // a finger's tap is the same click
    sent(&mut p).clear();
    p.local.clicks = None;
    let at = pt(&p, 10, 7, false);
    p.event(finger(0, TouchPhase::Down, at, 1000), &mut cx);
    p.event(finger(0, TouchPhase::Up, at, 1100), &mut cx);
    assert_eq!(inputs(&mut p), vec![arrows(43, 0)]);

    // three numbered lines pasted at once
    let (mut p, mut cx) = pane_sized(100, 30);
    out(&mut p, &mut cx, include_bytes!("claude_paste_lines_2_1_322.bin"));
    assert_eq!(p.core.row_text(8), "  4. Нужно чтобы звуковой");
    assert_eq!(p.core.cursor_cell(), Some((8, 25)));
    assert_eq!(click(&mut p, &mut cx, 10, 6), vec![arrows(103, 0)]);
    assert_eq!(click(&mut p, &mut cx, 10, 8), vec![arrows(15, 0)]);
}

/// A long paste is shown as one placeholder, and Claude Code's caret steps over it in one press (checked on 2.1.322,
/// 05.12). `ab`, a paste of 30 lines, `cd`: row 6 `❯ ab[Pasted text #1 +29 lines]cd`, the caret after `d`. Four Left
/// presses sent to the program put `#` before `b` (`a#b[Pasted …]cd`); a click inside the placeholder goes before it.
#[test]
fn a_paste_placeholder_is_one_step_of_the_caret() {
    let (mut p, mut cx) = pane_sized(100, 30);
    out(&mut p, &mut cx, include_bytes!("claude_paste_placeholder_2_1_322.bin"));
    assert_eq!(p.core.row_text(6), "\u{276F}\u{a0}ab[Pasted text #1 +29 lines]cd");
    assert_eq!(p.core.cursor_cell(), Some((6, 32)));
    assert_eq!(click(&mut p, &mut cx, 3, 6), vec![arrows(4, 0)], "on b");
    assert_eq!(click(&mut p, &mut cx, 30, 6), vec![arrows(2, 0)], "on c");
    assert_eq!(click(&mut p, &mut cx, 12, 6), vec![arrows(3, 0)], "inside the placeholder: before it");
}

/// A real hand trembles between the press and the release: a move of a pixel or two within the click's slop is still
/// a click — the caret goes there and no selection is left behind (a left selection would take the next typed
/// character's place: the clicked letter was replaced instead of the caret standing before it).
#[test]
fn a_click_with_a_trembling_pointer_moves_the_caret_and_leaves_no_selection() {
    let (mut p, mut cx) = claude_three_lines();
    let m = p.glyphs.metrics();
    let x = f64::from(6 * m.cell_w + m.cell_w / 2) - 1.0;
    let y = f64::from(10 * m.cell_h + 1);
    press(&mut p, &mut cx, (x, y), 0x110, true);
    p.event(InputEvent::PointerMove { x: x + 2.0, y: y + 1.0 }, &mut cx);
    press(&mut p, &mut cx, (x + 2.0, y + 1.0), 0x110, false);
    assert!(!p.core.has_selection(), "{:?}", p.core.selection_text());
    // the typed character goes in as it is: no Delete of a selected letter before it
    p.event(key('#'), &mut cx);
    assert_eq!(inputs(&mut p), vec![arrows(28, 0), b"#".to_vec()]);
}

#[test]
fn a_selection_begun_in_the_output_above_the_box_leaves_the_draft_alone() {
    let (mut p, mut cx) = claude_draft();
    drag(&mut p, &mut cx, (0, 2), (12, 6));
    p.event(named(BACKSPACE, false, false, false), &mut cx);
    assert_eq!(inputs(&mut p), vec![vec![0x7fu8]]);
    // RU-122(1): the key went to the program as usual, and the selection goes, as any terminal drops it on typing
    assert!(!p.core.has_selection(), "the highlight does not stay after the key");
}

/// A key the program gets ends a selection anywhere on screen; a modifier alone (Shift for a Shift+click) does not.
#[test]
fn a_key_for_the_program_drops_the_selection_and_a_modifier_does_not() {
    let (mut p, mut cx) = pane_sized(20, 5);
    out(&mut p, &mut cx, b"hello world");
    drag(&mut p, &mut cx, (0, 0), (4, 0));
    p.event(named(0xffe1, false, true, false), &mut cx); // Shift_L
    assert!(p.core.has_selection());
    p.event(key('x'), &mut cx);
    assert_eq!(inputs(&mut p), vec![b"x".to_vec()]);
    assert!(!p.core.has_selection());
}

#[test]
fn backspace_with_a_selection_outside_the_box_is_a_plain_backspace() {
    let (mut p, mut cx) = pane_sized(40, 6);
    box_screen(&mut p, &mut cx);
    drag(&mut p, &mut cx, (0, 0), (5, 0));
    p.event(named(BACKSPACE, false, false, false), &mut cx);
    assert_eq!(inputs(&mut p), vec![vec![0x7fu8]]);
}

#[test]
fn ctrl_shift_a_highlights_the_box_and_ctrl_c_copies_its_text() {
    let (mut p, mut cx) = pane_sized(40, 6);
    box_screen(&mut p, &mut cx);
    p.event(letter('a', true, true, false), &mut cx);
    let highlighted = |p: &Pane| p.local.box_sel.as_ref().map(|s| (s.first, s.last));
    assert_eq!(highlighted(&p), Some((3, 3)));
    assert!(!p.core.has_selection(), "a layer over the box, not a selection of its text");
    assert!(inputs(&mut p).is_empty());
    p.event(letter('c', true, false, false), &mut cx);
    assert_eq!(cx.take_copies(), vec![(Board::Clipboard, "hello world".to_owned())]);
    assert_eq!(highlighted(&p), None);
    assert!(inputs(&mut p).is_empty());
    // a key that neither removes nor types dismisses it and goes on
    p.event(letter('a', true, true, false), &mut cx);
    p.event(named(0xff51, false, false, false), &mut cx); // Left
    assert_eq!(highlighted(&p), None);
    assert_eq!(inputs(&mut p), vec![b"\x1b[D".to_vec()]);
    // new output dismisses it too
    p.event(letter('a', true, true, false), &mut cx);
    out(&mut p, &mut cx, b"\x1b[4;14Hz");
    assert_eq!(highlighted(&p), None);
}

/// RU-122(2): idle Claude Code still writes (recorded 01.12 on 2.1.322: a mark on its status line comes and goes, the
/// box is drawn again with the same text). That output took the highlight away, and Backspace a moment after
/// Ctrl+Shift+A went to the program as one plain DEL instead of removing the draft.
#[test]
fn output_that_leaves_the_box_as_it_was_keeps_the_highlight_for_backspace() {
    let (mut p, mut cx) = pane_sized(40, 6);
    box_screen(&mut p, &mut cx);
    p.event(letter('a', true, true, false), &mut cx);
    // a spinner on the status line, then the box drawn again with the same text, the caret back in place
    out(&mut p, &mut cx, "\x1b[?25l\x1b[6;30H\u{25d0}\x1b[4;14H\x1b[?25h".as_bytes());
    out(&mut p, &mut cx, "\x1b[?25l\x1b[4;1H\u{276F} hello world\x1b[K\x1b[4;14H\x1b[?25h".as_bytes());
    assert!(p.local.box_sel.is_some(), "the draft is the same: the highlight stays");
    p.event(named(BACKSPACE, false, false, false), &mut cx);
    let sent = inputs(&mut p);
    assert_eq!(sent.len(), 1);
    assert_ne!(sent[0], vec![0x7fu8], "the draft is removed, not one character");
    assert!(p.local.box_sel.is_none());
    // output that moves the box (a new line of output scrolls the screen) takes the highlight away
    box_screen(&mut p, &mut cx);
    p.event(letter('a', true, true, false), &mut cx);
    assert!(p.local.box_sel.is_some());
    out(&mut p, &mut cx, b"\x1b[6;1H\r\nnew output");
    assert!(p.local.box_sel.is_none());
}

/// Owner 27.11: the highlighted draft is edited as a text field with all its text selected — Backspace and Delete
/// remove it, a typed character and what Ctrl+V brings take its place. Before, the key only took the highlight away.
#[test]
fn the_highlighted_draft_is_removed_by_backspace_and_replaced_by_typing_and_by_ctrl_v() {
    let (mut p, mut cx) = pane_sized(40, 6);
    box_screen(&mut p, &mut cx);
    // "hello world", the caret at its end: one DEL a character (no Ctrl+K/Ctrl+U, whose text Ctrl+Y brings back)
    let all = arrows(0, 11);
    p.event(letter('a', true, true, false), &mut cx);
    p.event(named(BACKSPACE, false, false, false), &mut cx);
    assert_eq!(inputs(&mut p), vec![all.clone()], "Backspace: the whole draft, and the key itself is not sent after it");
    assert!(p.local.box_sel.is_none());
    p.event(letter('a', true, true, false), &mut cx);
    p.event(key('x'), &mut cx);
    assert_eq!(inputs(&mut p)[1..], [all.clone(), b"x".to_vec()], "a typed character lands in the emptied box");
    // Ctrl+V: the highlight waits for the board; an empty board changes nothing, a text takes the draft's place
    p.event(letter('a', true, true, false), &mut cx);
    p.event(letter('v', true, false, false), &mut cx);
    assert_eq!(cx.take_picture_pastes(), vec![Board::Clipboard]);
    assert!(p.local.box_sel.is_some() && inputs(&mut p).len() == 3, "nothing is removed before the board answers");
    p.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Empty }, &mut cx);
    assert!(p.local.box_sel.is_some() && inputs(&mut p).len() == 3, "an empty board removes nothing");
    p.event(letter('v', true, false, false), &mut cx);
    p.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Text("new".into()) }, &mut cx);
    assert_eq!(inputs(&mut p)[3..], [all, b"new".to_vec()]);
    assert!(p.local.box_sel.is_none());
}

/// RU-127(1): the paste replaces the draft that was highlighted when Ctrl+V was pressed, whatever comes before the board
/// answers. Output that moves the box takes the highlight away; the paste then went after the draft.
#[test]
fn ctrl_v_decides_at_its_press_that_the_paste_replaces_the_highlighted_draft() {
    let (mut p, mut cx) = pane_sized(40, 6);
    box_screen(&mut p, &mut cx);
    p.event(letter('a', true, true, false), &mut cx);
    p.event(letter('v', true, false, false), &mut cx);
    assert_eq!(cx.take_picture_pastes(), vec![Board::Clipboard]);
    // a line of output scrolls the box up a row, the caret goes back to the draft's end: the highlight is gone
    out(&mut p, &mut cx, b"\x1b[6;1H\r\nnew output\x1b[3;14H");
    assert!(p.local.box_sel.is_none(), "the box moved: no highlight");
    assert_eq!(p.core.row_text(2), "\u{276F} hello world");
    p.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Text("new".into()) }, &mut cx);
    assert_eq!(inputs(&mut p), vec![arrows(0, 11), b"new".to_vec()], "the draft goes, the paste takes its place");
    sent(&mut p).clear();
    // the decision is used once: a paste asked with nothing highlighted goes after the draft
    out(&mut p, &mut cx, b"\x1b[3;1H\x1b[2K\xe2\x9d\xaf hello world\x1b[3;14H");
    p.event(letter('v', true, false, false), &mut cx);
    p.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Text("more".into()) }, &mut cx);
    assert_eq!(inputs(&mut p), vec![b"more".to_vec()]);
    sent(&mut p).clear();
    // a draft the box no longer holds (the program changed it meanwhile) is not removed
    p.event(letter('a', true, true, false), &mut cx);
    p.event(letter('v', true, false, false), &mut cx);
    out(&mut p, &mut cx, b"\x1b[3;1H\x1b[2K\xe2\x9d\xaf other text\x1b[3;13H");
    p.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Text("x".into()) }, &mut cx);
    assert_eq!(inputs(&mut p), vec![b"x".to_vec()]);
    sent(&mut p).clear();
    // a key that empties the highlighted draft before the board answers: the paste goes after it, nothing more is removed
    out(&mut p, &mut cx, b"\x1b[3;1H\x1b[2K\xe2\x9d\xaf hello world\x1b[3;14H");
    p.event(letter('a', true, true, false), &mut cx);
    p.event(letter('v', true, false, false), &mut cx);
    p.event(named(BACKSPACE, false, false, false), &mut cx);
    p.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Text("y".into()) }, &mut cx);
    assert_eq!(inputs(&mut p), vec![arrows(0, 11), b"y".to_vec()]);
}

/// RU-127(6): a picture pasted over the highlighted draft that the window could not save pastes nothing, so it removes
/// nothing; the draft goes only with a picture whose file was saved.
#[test]
fn a_picture_that_was_not_saved_replaces_nothing() {
    let (mut p, mut cx) = pane_sized(40, 6);
    box_screen(&mut p, &mut cx);
    let picture = || Pasted::Picture { mime: "image/png".into(), bytes: b"\x89PNG".to_vec() };
    p.event(letter('a', true, true, false), &mut cx);
    p.event(letter('v', true, false, false), &mut cx);
    p.event(InputEvent::Pasted { board: Board::Clipboard, content: picture() }, &mut cx);
    assert!(matches!(p.take_asks()[..], [Ask::Picture { .. }]));
    assert!(inputs(&mut p).is_empty(), "nothing before the file is saved");
    p.picture_not_saved();
    assert!(inputs(&mut p).is_empty(), "the save failed: nothing removed");
    // the next picture, saved: its path takes the draft's place
    p.event(letter('a', true, true, false), &mut cx);
    p.event(letter('v', true, false, false), &mut cx);
    p.event(InputEvent::Pasted { board: Board::Clipboard, content: picture() }, &mut cx);
    p.paste_picture_file(std::path::Path::new("/c/paste/1.png"), &mut cx);
    assert_eq!(inputs(&mut p), vec![arrows(0, 11), b"/c/paste/1.png ".to_vec()]);
}

/// RU-127(3): the keys of a compose sequence stay with the window's compose state (`wl::keys::Composing`), so the
/// highlight stands until the key that ends the sequence; that key comes with the composed character as its text (its
/// keysym is the last key's) and takes the draft's place as any typed character does.
#[test]
fn a_composed_character_replaces_the_highlighted_draft() {
    let (mut p, mut cx) = pane_sized(40, 6);
    box_screen(&mut p, &mut cx);
    p.event(letter('a', true, true, false), &mut cx);
    p.event(chord_event(u32::from('e'), u32::from('e'), mods(false, false, false), Some("é")), &mut cx);
    assert_eq!(inputs(&mut p), vec![arrows(0, 11), "é".as_bytes().to_vec()]);
}

/// RU-127(5): Ctrl+Shift+A selects all of the draft as the one selection: a mouse selection made before goes, so none
/// is left standing over the emptied box after Backspace.
#[test]
fn ctrl_shift_a_takes_the_place_of_a_mouse_selection() {
    let (mut p, mut cx) = pane_sized(40, 6);
    box_screen(&mut p, &mut cx);
    drag(&mut p, &mut cx, (5, 3), (9, 3));
    assert!(p.core.has_selection());
    sent(&mut p).clear();
    p.event(letter('a', true, true, false), &mut cx);
    assert!(!p.core.has_selection(), "the highlight is the selection now");
    p.event(named(BACKSPACE, false, false, false), &mut cx);
    assert_eq!(inputs(&mut p), vec![arrows(0, 11)], "the whole draft, once");
    assert!(!p.core.has_selection() && p.local.box_sel.is_none());
}

/// Owner 27.11: Ctrl+V with a mouse selection in the draft replaces it. A middle-click paste does not: the selection
/// is what it carries.
#[test]
fn ctrl_v_replaces_a_mouse_selection_in_the_draft_and_a_middle_click_paste_does_not() {
    let (mut p, mut cx) = pane_sized(40, 6);
    box_screen(&mut p, &mut cx);
    drag(&mut p, &mut cx, (5, 3), (9, 3)); // "lo wo"
    sent(&mut p).clear();
    // Ctrl+V asks the board; a middle-click paste answered before it does not take what Ctrl+V was asked to replace
    p.event(letter('v', true, false, false), &mut cx);
    p.event(InputEvent::Pasted { board: Board::Primary, content: Pasted::Text("mid".into()) }, &mut cx);
    assert_eq!(inputs(&mut p), vec![b"mid".to_vec()]);
    assert!(p.core.has_selection());
    p.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Text("Z".into()) }, &mut cx);
    assert_eq!(inputs(&mut p)[1..], [format!("{}{}", "\x1b[D".repeat(3), "\x7f".repeat(5)).into_bytes(), b"Z".to_vec()]);
    assert!(!p.core.has_selection());
}

/// The old hub draws the Ctrl+Shift+A highlight as #F3F3F3 at 28 % over the box's rows, the text keeping its colours
/// (`terminal.rs:154`); rustam selected the rows, which paints them #F3F3F3 opaque with dark text. The rows are marked
/// when the highlight comes and when it goes, and nothing outside them changes.
#[test]
fn ctrl_shift_a_lays_the_old_hubs_translucent_layer_over_the_box_rows() {
    let Ok(mut fonts) = crate::fonts::Fonts::new(Some("DejaVu Sans")) else { eprintln!("skipped: no fonts"); return };
    let (mut p, mut cx) = pane_sized(40, 6);
    box_screen(&mut p, &mut cx);
    let (w, h) = (p.rect.width() as usize, p.rect.height() as usize);
    let paint = |p: &mut Pane, fonts: &mut crate::fonts::Fonts| {
        let mut d = vec![0u8; w * h * 4];
        let mut canvas = Canvas::new(crate::app::Target { data: &mut d, w: w as u32, h: h as u32 }, fonts, 120);
        p.draw(&mut canvas, &[p.rect]);
        d
    };
    let px = |d: &[u8], x: usize, y: usize| {
        let i = (y * w + x) * 4;
        crate::app::canvas_px([d[i], d[i + 1], d[i + 2], d[i + 3]])
    };
    let ch = p.image.cell_h as usize;
    // a blank cell at the right end of the box row and one of the row above it
    let (x, in_box, above) = (p.image.width() as usize - 2, 3 * ch + ch / 2, 2 * ch + ch / 2);
    let before = paint(&mut p, &mut fonts);
    cx.take_marks(Rect::new(0, 0, 4000, 4000));
    p.event(letter('a', true, true, false), &mut cx);
    let row = p.box_rect(3, 3);
    assert_eq!(cx.take_marks(Rect::new(0, 0, 4000, 4000)), vec![row], "the box row is drawn again");
    let lit = paint(&mut p, &mut fonts);
    let bg = rustam_style::Role::TermBackground.rgb();
    let a = u16::from(rustam_style::Role::TermHighlight.rgba()[3]);
    let laid = |c: u8| ((u16::from(rustam_style::Role::TermHighlight.rgba()[0]) * a + u16::from(c) * (255 - a) + 127) / 255) as u8;
    assert_eq!(px(&before, x, in_box)[..3], bg, "black before");
    assert_eq!(px(&lit, x, in_box)[..3], [laid(bg[0]), laid(bg[1]), laid(bg[2])], "#F3F3F3 at 28 % over black");
    assert_eq!(px(&lit, x, above), px(&before, x, above), "the row above is untouched");
    // the letters keep their own colour under the layer: no cell of the box is painted as a selection
    // (left of the caret: the block caret at column 13 is #F3F3F3 itself)
    let caret_x = 13 * p.image.cell_w as usize;
    assert!((0..caret_x).all(|x| px(&lit, x, in_box)[..3] != rustam_style::Role::TermSelection.rgb()), "no opaque selection colour");
    p.event(key('x'), &mut cx);
    assert!(cx.take_marks(Rect::new(0, 0, 4000, 4000)).contains(&row), "the row is drawn again when it goes");
    assert_eq!(paint(&mut p, &mut fonts), before);
}

/// RU-130(1): a program that is not Claude Code, with a screen like its box (a `❯` prompt over a `─` rule), gets no keys
/// of the box: Ctrl+Shift+A is Ctrl+A, a click is a click, Backspace with a selection there is a plain Backspace.
#[test]
fn a_program_that_is_not_claude_code_gets_no_keys_of_the_box() {
    let (mut p, mut cx) = pane_sized(40, 6);
    p.set_claude(false);
    box_screen(&mut p, &mut cx);
    p.event(letter('a', true, true, false), &mut cx);
    assert!(p.local.box_sel.is_none(), "no highlight: the screen only looks like the box");
    p.event(named(BACKSPACE, false, false, false), &mut cx);
    assert_eq!(inputs(&mut p), vec![vec![1u8], vec![0x7fu8]], "Ctrl+A, then Backspace as it is: no Ctrl+K/Ctrl+U");
    assert!(click(&mut p, &mut cx, 5, 3).is_empty(), "a click sends no arrows");
    p.local.clicks = None;
    drag(&mut p, &mut cx, (5, 3), (9, 3));
    p.event(named(BACKSPACE, false, false, false), &mut cx);
    assert_eq!(inputs(&mut p), vec![vec![0x7fu8]], "no arrows and DEL for the selection");
    // the window learns that the tab runs Claude Code: the box is its
    p.set_claude(true);
    p.event(letter('a', true, true, false), &mut cx);
    assert!(p.local.box_sel.is_some());
}

/// RU-130(4): Ctrl+Shift+A and Backspace on Claude Code's real draft (172 characters, the caret at its end) remove it
/// with DEL, not with Ctrl+K/Ctrl+U: 2.1.322 put what those removed in its kill ring and Ctrl+Y brought it back
/// (recorded 01.12). The DELs were sent to the program the same day: the box was empty and Ctrl+Y brought nothing.
#[test]
fn the_highlighted_real_draft_goes_by_del_which_ctrl_y_cannot_bring_back() {
    let (mut p, mut cx) = claude_draft();
    p.event(letter('a', true, true, false), &mut cx);
    p.event(named(BACKSPACE, false, false, false), &mut cx);
    assert_eq!(inputs(&mut p), vec![arrows(0, 172)]);
}

#[test]
fn ctrl_shift_a_without_a_box_sends_ctrl_a() {
    let (mut p, mut cx) = pane_sized(20, 5);
    out(&mut p, &mut cx, b"$ ");
    p.event(letter('a', true, true, false), &mut cx);
    assert_eq!(inputs(&mut p), vec![vec![1u8]]);
}

/// RU-130 (2), the limit as it stands: a draft taller than the screen. Claude Code 2.1.322 redraws a frame taller than
/// the screen as `rustam-term/tests/tall_reply.rs` pins on its recorded bytes: home, each screen row erased, the whole
/// frame printed from the top row, so its first rows scroll out into the history, on top of the copy an earlier drawing
/// left there (no ESC[3J). The screen then holds the box's lower rows and its bottom rule, without the ❯ row and
/// without the top rule: no box is found and Ctrl+Shift+A goes to the program as Ctrl+A. The rows above are in the
/// core, but as one copy per drawing, and nothing in the terminal tells the current drawing's rows from an older one's:
/// which copy is the draft rests on how the program draws a tall box, which no recording shows yet.
#[test]
fn a_draft_taller_than_the_screen_has_its_top_only_in_the_history_once_per_drawing() {
    let (mut p, mut cx) = pane_sized(40, 6);
    let lines = ["second", "third", "fourth", "fifth", "sixth"].map(|w| format!("  {w} line of the draft"));
    let frame = [vec![BORDER.to_string(), "\u{276F}\u{a0}first line of the draft".into()], lines.to_vec(), vec![BORDER.into(), "  ? for shortcuts".into()]].concat();
    let redraw = format!("\x1b[H{}\x1b[H{}", "\x1b[2K\x1b[1B".repeat(6), frame.join("\r\n"));
    out(&mut p, &mut cx, redraw.as_bytes());
    let screen: Vec<String> = (0..6).map(|r| p.core.row_text(r)).collect();
    assert_eq!(screen[0], "  third line of the draft", "{screen:?}");
    assert_eq!(screen[4], BORDER, "the bottom rule is on the screen, the ❯ row and the top rule are not: {screen:?}");
    p.event(letter('a', true, true, false), &mut cx);
    assert_eq!(inputs(&mut p), vec![vec![1u8]], "no box on the screen: Ctrl+A goes to the program");
    assert!(p.local.box_sel.is_none(), "nothing highlighted");
    let tops = |p: &Pane| p.core.all_lines().iter().filter(|(l, _)| l.contains("first line of the draft")).count();
    assert_eq!(tops(&p), 1, "the history holds the box's top");
    // The next redraw of the same frame (a resize: a side panel opened) leaves a second copy above the first one's.
    out(&mut p, &mut cx, redraw.as_bytes());
    assert_eq!(tops(&p), 2, "one copy of the top per drawing");
    assert_eq!((0..6).map(|r| p.core.row_text(r)).collect::<Vec<_>>(), screen, "the screen is the same");
}

/// RU-130 (2), recorded 02.12 from Claude Code 2.1.322 in a bare pty at 100×30 (`claude_tall_edit_2_1_322.bin`):
/// 34 lines typed with Shift+Enter (`L01 line of the tall draft` … `L34 …`), `X` at the end, Up 33 times to the first
/// line, `Y` and `Z` typed there, Down, `W`. Claude Code draws only what is on the screen: each new line scrolls one row
/// of the box into the history (one copy of the top, no redraw from the top row), and an edit of a row that has left
/// the screen sends no text at all — `Y` is `ESC[1C`, the caret's move, and nothing else. The caret itself stops at the
/// screen's first row (`ESC[1A` from row 0 moves nothing) while the program's caret goes on up. So the history keeps
/// the box's top as it was when it scrolled out: the terminal holds no copy of the draft as it is, and the caret's row
/// says nothing about where the program's caret is. The highlight and the keys that remove the draft need both, which
/// is why no box is taken from the history and Ctrl+Shift+A still goes to the program as Ctrl+A here.
#[test]
fn a_draft_edited_above_the_screen_is_not_redrawn_there() {
    const RECORDING: &[u8] = include_bytes!("claude_tall_edit_2_1_322.bin");
    // where the output after `Y` (the step after the last Up) begins
    const AT_Y: usize = 22548;
    let (mut p, mut cx) = pane_sized(100, 30);
    out(&mut p, &mut cx, &RECORDING[..AT_Y]);
    assert_eq!(p.core.cursor_cell(), Some((0, 28)), "33 Up: the caret stops at the screen's first row");
    let tops = |p: &Pane| p.core.all_lines().iter().filter(|(l, _)| l.contains("L01 line of the tall draft")).count();
    assert_eq!(tops(&p), 1, "one copy of the box's top, in the history");
    assert!(p.core.all_lines().iter().any(|(l, _)| l.starts_with("\u{276F}\u{a0}L01 line of the tall draft")));
    let typed = &RECORDING[AT_Y..AT_Y + 16];
    assert_eq!(typed, b"\x1b[?25l\x1b[1C\x1b[?25h", "`Y` on the first line: the caret moves, nothing is written");
    out(&mut p, &mut cx, &RECORDING[AT_Y..]);
    let lines: Vec<String> = p.core.all_lines().into_iter().map(|(l, _)| l).collect();
    assert!(lines.iter().all(|l| !l.contains("draftY") && !l.contains("draftW")), "the edits above the screen are nowhere");
    assert!(lines.iter().any(|l| l.contains("L34 line of the tall draftX")), "the edit on the screen is drawn");
    assert_eq!(p.core.cursor_cell(), Some((1, 29)));
    p.event(letter('a', true, true, false), &mut cx);
    assert_eq!(inputs(&mut p), vec![vec![1u8]], "no box on the screen: Ctrl+A goes to the program");
}

/// Claude Code 2.1.322's own bytes (recorded 02.12 like `claude_draft`): `first line here`, Shift+Enter, `second line
/// with words`, Shift+Enter, `third one`, Up, Left 3 times — the caret after `second` (row 7, column 8), in the middle
/// of the draft.
fn claude_mid_caret() -> (Pane, Cx) {
    let (mut p, mut cx) = pane_sized(100, 30);
    out(&mut p, &mut cx, include_bytes!("claude_mid_caret_2_1_322.bin"));
    assert_eq!(p.core.row_text(7), "  second line with words");
    assert_eq!(p.core.cursor_cell(), Some((7, 8)));
    sent(&mut p).clear();
    (p, cx)
}

/// RU-122(6): with the caret in the middle of a real draft, Ctrl+Shift+A and Backspace go to the draft's end first (26
/// Right: ` line with words`, the break, `third one`) and remove all of its 48 characters; Backspace on a selection of
/// `line with` goes to the selection's end (10 Right) and removes its 9. Both were sent to the program 02.12 after the
/// same keys, then `#`: the box held `#` alone, and `second # words`.
#[test]
fn the_keys_of_a_real_draft_with_the_caret_in_its_middle() {
    let rights = |n: usize| "\x1b[C".repeat(n).into_bytes();
    let dels = |n: usize| vec![0x7fu8; n];
    let (mut p, mut cx) = claude_mid_caret();
    p.event(letter('a', true, true, false), &mut cx);
    p.event(named(BACKSPACE, false, false, false), &mut cx);
    assert_eq!(inputs(&mut p), vec![[rights(26), dels(48)].concat()]);
    let (mut p, mut cx) = claude_mid_caret();
    drag(&mut p, &mut cx, (9, 7), (17, 7));
    assert_eq!(p.core.selection_text().as_deref(), Some("line with"));
    sent(&mut p).clear();
    p.event(named(BACKSPACE, false, false, false), &mut cx);
    assert_eq!(inputs(&mut p), vec![[rights(10), dels(9)].concat()]);
}

#[test]
fn special_chords_send_their_bytes() {
    let (mut p, mut cx) = pane_sized(20, 5);
    p.event(named(RETURN, false, true, false), &mut cx);
    p.event(named(RETURN, true, false, false), &mut cx);
    p.event(letter('z', true, false, false), &mut cx);
    p.event(named(BACKSPACE, true, false, false), &mut cx);
    p.event(named(DELETE, true, false, false), &mut cx);
    assert_eq!(
        inputs(&mut p),
        vec![b"\x1b\r".to_vec(), b"\x1b[13;5u".to_vec(), vec![0x1f], vec![0x17], b"\x1b[3;5~".to_vec()]
    );
}

#[test]
fn every_other_ctrl_z_chord_sends_nothing() {
    let (mut p, mut cx) = pane_sized(20, 5);
    p.event(letter('z', true, true, false), &mut cx);
    p.event(letter('z', true, false, true), &mut cx);
    p.event(letter('z', true, true, true), &mut cx);
    assert!(inputs(&mut p).is_empty());
}

#[test]
fn a_chord_on_a_russian_layout_still_matches() {
    let (mut p, mut cx) = pane_sized(20, 5);
    // Ctrl+Z on the Cyrillic layout: the keysym is Cyrillic_ya, the physical key is Latin z
    p.event(chord_event(0x06d1, u32::from('z'), mods(true, false, false), None), &mut cx);
    assert_eq!(inputs(&mut p), vec![vec![0x1fu8]]);
}

#[test]
fn the_release_of_a_taken_chord_does_not_reach_the_program() {
    let (mut p, mut cx) = pane_sized(20, 5);
    out(&mut p, &mut cx, b"\x1b[>31u");
    sent(&mut p).clear();
    p.event(named(RETURN, false, true, false), &mut cx);
    let mut release = named(RETURN, false, true, false);
    if let InputEvent::Key { pressed, .. } = &mut release {
        *pressed = false;
    }
    p.event(release, &mut cx);
    assert_eq!(inputs(&mut p), vec![b"\x1b\r".to_vec()]);
}

#[test]
fn history_chords_scroll_the_view() {
    let (mut p, mut cx) = pane_sized(20, 5);
    history(&mut p, &mut cx);
    p.event(named(0xff52, true, true, false), &mut cx);
    assert_eq!(p.core.display_offset(), 1);
    p.event(letter('j', true, true, false), &mut cx);
    assert_eq!(p.core.display_offset(), 0);
    p.event(letter('k', true, true, false), &mut cx);
    p.event(named(0xff55, true, true, false), &mut cx);
    assert_eq!(p.core.display_offset(), 6);
    p.event(named(0xff56, true, true, false), &mut cx);
    assert_eq!(p.core.display_offset(), 1);
    p.event(named(0xff50, true, true, false), &mut cx);
    assert_eq!(p.core.display_offset(), p.core.history_len());
    p.event(named(0xff57, true, true, false), &mut cx);
    assert_eq!(p.core.display_offset(), 0);
    // Shift+Page Up / Page Down without Ctrl, as VTE scrolled in the old hub.
    p.event(named(0xff55, false, true, false), &mut cx);
    assert_eq!(p.core.display_offset(), 5, "Shift+Page Up scrolls one page back");
    p.event(named(0xff56, false, true, false), &mut cx);
    assert_eq!(p.core.display_offset(), 0, "Shift+Page Down scrolls it forward again");
    // Shift+Home / Shift+End, as VTE.
    p.event(named(0xff50, false, true, false), &mut cx);
    assert_eq!(p.core.display_offset(), p.core.history_len(), "Shift+Home goes to the top");
    p.event(named(0xff57, false, true, false), &mut cx);
    assert_eq!(p.core.display_offset(), 0, "Shift+End goes to the bottom");
    assert!(inputs(&mut p).is_empty());
}

#[test]
fn shift_scroll_keys_are_the_programs_on_the_alternate_screen() {
    let (mut p, mut cx) = pane_sized(20, 5);
    history(&mut p, &mut cx);
    out(&mut p, &mut cx, b"\x1b[?1049h");
    sent(&mut p).clear();
    p.event(named(0xff55, false, true, false), &mut cx);
    p.event(named(0xff50, false, true, false), &mut cx);
    assert_eq!(inputs(&mut p).len(), 2, "both keys went to the program");
    sent(&mut p).clear();
    // Ctrl+Shift still scrolls the view (the old hub's own keys, not VTE's).
    p.event(named(0xff52, true, true, false), &mut cx);
    assert!(inputs(&mut p).is_empty());
}

#[test]
fn ctrl_shift_o_opens_the_selection_and_with_alt_asks_for_its_menu() {
    use super::open::{Job, PathText};
    let (mut p, mut cx) = pane_sized(20, 5);
    out(&mut p, &mut cx, b"/tmp/a.rs rest");
    drag(&mut p, &mut cx, (0, 0), (8, 0));
    p.event(letter('o', true, true, false), &mut cx);
    p.event(letter('o', true, true, true), &mut cx);
    let jobs = std::mem::take(&mut p.local.jobs);
    assert_eq!(jobs[0], Job::Open(PathText::plain("/tmp/a.rs".into())));
    assert!(matches!(&jobs[1], Job::Menu { texts, .. } if *texts == [PathText::plain("/tmp/a.rs".into())]), "{jobs:?}");
    assert_eq!(jobs.len(), 2);
}

/// Owner 29.11: a selection over a path Claude Code wrapped carries the indent of its second row; open-path joins the
/// lines as they are, so the indent goes before the text is handed over.
#[test]
fn ctrl_shift_o_on_a_selection_over_a_wrapped_path_hands_its_lines_without_their_indent() {
    let (mut p, mut cx) = pane_sized(24, 5);
    out(&mut p, &mut cx, b"at /w/work/2026-11\r\n  -16-hinge/a.html ok");
    drag(&mut p, &mut cx, (3, 0), (10, 1));
    assert_eq!(p.core.selection_text().as_deref(), Some("/w/work/2026-11\n  -16-hinge"));
    p.event(letter('o', true, true, false), &mut cx);
    assert_eq!(p.local.jobs, [super::open::Job::Open(super::open::PathText::plain("/w/work/2026-11\n-16-hinge".into()))]);
}

/// RU-132: an OSC 8 link opens its address as it is, before any reading of its text, whatever the text shows (also the
/// address itself); a `file://` link opens the path it names; an address written in the text is a word.
#[test]
fn ctrl_click_opens_an_osc8_link_as_it_is_and_a_path_word_with_its_readings() {
    use super::open::Job;
    use rustam_openpath::Target;
    let (mut p, mut cx) = pane_sized(60, 5);
    out(&mut p, &mut cx, b"\x1b]8;;https://example.org/\x1b\\click me\x1b]8;;\x1b\\ see /tmp/a.rs: ok\r\nhttps://example.org/x end \x1b]8;;https://e.org/q?a=1\x1b\\https://e.org/q?a=1\x1b]8;;\x1b\\\r\n\x1b]8;;file:///tmp/%D0%BF%20b\x1b\\name\x1b]8;;\x1b\\");
    p.event(InputEvent::Modifiers(mods(true, false, false)), &mut cx);
    for (col, row) in [(2, 0), (16, 0), (3, 1), (30, 1), (1, 2)] {
        p.local.clicks = None;
        let at = pt(&p, col, row, false);
        press(&mut p, &mut cx, at, 0x110, true);
        press(&mut p, &mut cx, at, 0x110, false);
    }
    let jobs = std::mem::take(&mut p.local.jobs);
    let target = |path: &str| Job::OpenTarget(Target { path: path.into(), line: None });
    assert_eq!(jobs[0], target("https://example.org/"));
    assert!(matches!(&jobs[1], Job::Open(t) if t.text == "/tmp/a.rs:"), "{:?}", jobs[1]);
    assert!(matches!(&jobs[2], Job::Open(t) if t.text == "https://example.org/x" && t.glued.is_empty() && t.spaced.is_empty()), "{:?}", jobs[2]);
    assert_eq!(jobs[3], target("https://e.org/q?a=1"), "a link whose text is its address is still a link");
    assert_eq!(jobs[4], target("/tmp/п b"));
    assert_eq!(jobs.len(), 5);
    assert!(!p.core.has_selection());
    assert!(inputs(&mut p).is_empty());
}

#[test]
fn the_middle_button_opens_the_menu_for_the_word_under_it() {
    let (mut p, mut cx) = pane_sized(20, 5);
    out(&mut p, &mut cx, b"hello world");
    let at = pt(&p, 7, 0, false);
    press(&mut p, &mut cx, at, 0x112, true);
    press(&mut p, &mut cx, at, 0x112, false);
    assert!(matches!(p.local.jobs.as_slice(), [super::open::Job::Menu { texts, .. }] if texts[0].text == "world"), "{:?}", p.local.jobs);
    assert!(inputs(&mut p).is_empty());
}

/// RU-132: Claude Code breaks a web address longer than its width at the right edge and goes on after an indent: the
/// bytes of its answer as Claude Code 2.1.322 drew it in a 100-column terminal (a row filled to the edge, then two
/// blanks). A Ctrl+click on either row reads the whole address first; an address that ends before the edge is its own.
#[test]
fn a_web_address_claude_code_broke_at_the_edge_is_read_whole_from_either_row() {
    use super::open::Job;
    let (mut p, mut cx) = pane_sized(100, 8);
    let first = "https://example.org/research/2026/terminal-links/a-very-long-address-that-claude-code-wraps-by-its";
    let rest = "elf/index.html?first=one&second=two&third=three#section-four";
    out(&mut p, &mut cx, format!("\u{25cf} {first}\r\x1b[2C\x1b[1B{rest}\r\n\r\n\u{25cf} see https://e.org/a\r\n  next").as_bytes());
    assert!(!p.core.wraps_into_next(0), "the program broke the row, not the terminal");
    p.event(InputEvent::Modifiers(mods(true, false, false)), &mut cx);
    let whole = format!("{first}{rest}");
    for (col, row, word) in [(10, 0, first), (5, 1, rest)] {
        p.local.clicks = None;
        let at = pt(&p, col, row, false);
        press(&mut p, &mut cx, at, 0x110, true);
        press(&mut p, &mut cx, at, 0x110, false);
        let jobs = std::mem::take(&mut p.local.jobs);
        assert!(matches!(&jobs[..], [Job::Open(t)] if t.text == word && t.glued.first() == Some(&whole)), "{jobs:?}");
    }
    let at = pt(&p, 8, 3, false);
    press(&mut p, &mut cx, at, 0x110, true);
    press(&mut p, &mut cx, at, 0x110, false);
    let jobs = std::mem::take(&mut p.local.jobs);
    assert!(matches!(&jobs[..], [Job::Open(t)] if t.text == "https://e.org/a" && t.glued.is_empty()), "a row short of the edge: {jobs:?}");
}

/// An address that only happens to end at the right edge keeps to itself when what the next row begins with cannot go
/// on an address: a capitalised word (the next sentence), a deeper indent (an item of a list), a character no address
/// is written with. A piece of address characters under the address's start is glued, from either row.
#[test]
fn an_address_that_ends_at_the_edge_takes_the_next_row_only_when_it_may_go_on() {
    use super::open::Job;
    let (mut p, mut cx) = pane_sized(40, 14);
    let address = "https://example.org/path/to/the/pages1"; // 38 columns after "● ": to the edge
    let next = ["  Then the next sentence", "      deeper/item", "  ещё/дальше", "  rest/of?x=1 and more"];
    let bytes: String = next.iter().map(|n| format!("\u{25cf} {address}\r\n{n}\r\n\r\n")).collect();
    out(&mut p, &mut cx, bytes.as_bytes());
    p.event(InputEvent::Modifiers(mods(true, false, false)), &mut cx);
    let mut read = |col: u32, row: u32| {
        p.local.clicks = None;
        let at = pt(&p, col, row, false);
        press(&mut p, &mut cx, at, 0x110, true);
        press(&mut p, &mut cx, at, 0x110, false);
        match std::mem::take(&mut p.local.jobs).as_slice() {
            [Job::Open(t)] => t.glued.clone(),
            jobs => panic!("{jobs:?}"),
        }
    };
    for row in [0, 3, 6] {
        assert!(read(10, row).is_empty(), "row {row}: the address alone");
    }
    let whole = format!("{address}rest/of?x=1");
    assert_eq!(read(10, 9).first(), Some(&whole));
    assert_eq!(read(4, 10).first(), Some(&whole), "from the row that goes on too");
    assert!(!read(4, 1).contains(&format!("{address}Then")), "nor from the next sentence");
}

/// C1: an address a program broke by hand at the right edge reads whole from every one of its rows, by one rule both
/// ways: from the first column with the rest two columns in (as Claude Code goes on), over three rows, and after a
/// wide character at the start of the row.
#[test]
fn an_address_broken_by_a_program_reads_whole_from_every_row_both_ways() {
    use super::open::Job;
    let (mut p, mut cx) = pane_sized(40, 16);
    // each to the edge: 40 columns from the first, 38 after the indent, 37 after "界 " (the wide character takes two)
    let two = format!("https://example.org/hard/{}", "h".repeat(15));
    let three = [format!("https://example.org/three/{}", "t".repeat(14)), format!("middle/{}", "m".repeat(31)), "tail?a=1".to_string()];
    let wide = format!("https://example.org/wide/{}", "w".repeat(12));
    assert_eq!((two.len(), three[0].len(), three[1].len(), wide.len()), (40, 40, 38, 37));
    let bytes = format!(
        "{two}\r\n  rest/index.html?a=1\r\n\r\n{}\r\n  {}\r\n  {}\r\n\r\n\u{754c} {wide}\r\n  more/x?y=2\r\n\r\n\u{754c} {wide}\r\n      deeper/item\r\n",
        three[0], three[1], three[2]
    );
    out(&mut p, &mut cx, bytes.as_bytes());
    p.event(InputEvent::Modifiers(mods(true, false, false)), &mut cx);
    let mut read = |col: u32, row: u32| {
        p.local.clicks = None;
        let at = pt(&p, col, row, false);
        press(&mut p, &mut cx, at, 0x110, true);
        press(&mut p, &mut cx, at, 0x110, false);
        match std::mem::take(&mut p.local.jobs).as_slice() {
            [Job::Open(t)] => t.glued.first().cloned().unwrap_or_default(),
            jobs => panic!("{jobs:?}"),
        }
    };
    let whole = format!("{two}rest/index.html?a=1");
    assert_eq!(read(10, 0), whole, "from the row the address begins on");
    assert_eq!(read(6, 1), whole, "from the row that goes on");
    let whole = three.concat();
    for row in [3, 4, 5] {
        assert_eq!(read(6, row), whole, "three rows, row {row}");
    }
    let whole = format!("{wide}more/x?y=2");
    assert_eq!(read(10, 7), whole, "after a wide character, from the first row");
    assert_eq!(read(4, 8), whole, "after a wide character, from the row that goes on");
    assert_eq!(read(10, 10), "", "a deeper indent is not the address's");
    assert_eq!(read(8, 11), "", "nor from the deeper row");
}

use rustam_tree::Cursor;

fn move_to(p: &mut Pane, cx: &mut Cx, col: u32, row: u32) {
    let at = pt(p, col, row, false);
    p.event(InputEvent::PointerMove { x: at.0, y: at.1 }, cx);
}

/// Ctrl held over a word asks the worker once whether it names something; a move within the word asks nothing, a move
/// to another word asks again with a higher number. The answer of the last ask underlines the word and makes the
/// pointer the hand; an older answer is late; Ctrl let go takes both away.
#[test]
fn ctrl_over_a_word_asks_once_and_the_last_answer_underlines_it() {
    use super::open::{Answer, Job};
    let (mut p, mut cx) = pane_sized(40, 5);
    out(&mut p, &mut cx, b"see /tmp/a.rs and more");
    move_to(&mut p, &mut cx, 5, 0);
    assert!(p.local.jobs.is_empty() && p.local.hover.is_none(), "no Ctrl, nothing asked");
    p.event(InputEvent::Modifiers(mods(true, false, false)), &mut cx);
    let serial = match std::mem::take(&mut p.local.jobs).as_slice() {
        [Job::Hover { serial, texts }] if texts[0].text == "/tmp/a.rs" => *serial,
        jobs => panic!("Ctrl down over a resting pointer asks: {jobs:?}"),
    };
    move_to(&mut p, &mut cx, 11, 0);
    assert!(p.local.jobs.is_empty(), "the same word: {:?}", p.local.jobs);
    move_to(&mut p, &mut cx, 15, 0);
    let newer = match std::mem::take(&mut p.local.jobs).as_slice() {
        [Job::Hover { serial, texts }] if texts[0].text == "and" => *serial,
        jobs => panic!("{jobs:?}"),
    };
    assert!(newer > serial);
    p.opened(Answer::Hover { serial, found: true });
    assert!(p.local.hover.as_ref().is_some_and(|h| !h.found), "an older answer is late");
    assert_eq!(p.pointer_shape(), Cursor::Text);
    p.opened(Answer::Hover { serial: newer, found: true });
    assert_eq!(p.pointer_shape(), Cursor::Hand);
    assert_eq!(p.local.hover.as_ref().map(|h| h.spans.clone()), Some(vec![(0, 14, 17)]));
    p.event(InputEvent::Modifiers(mods(false, false, false)), &mut cx);
    assert!(p.local.hover.is_none());
    assert_eq!(p.pointer_shape(), Cursor::Text);
    assert!(p.local.jobs.is_empty());
}

/// An OSC 8 link under Ctrl is a link at once: no job, its cells underlined. The mark goes when the pointer leaves,
/// when a button goes down and when output puts another text under the pointer — without asking again.
#[test]
fn an_osc8_link_under_ctrl_needs_no_job_and_leaving_a_press_or_new_output_drop_the_mark() {
    use super::open::{Answer, Job};
    let (mut p, mut cx) = pane_sized(40, 5);
    out(&mut p, &mut cx, b"\x1b]8;;https://example.org/\x1b\\click me\x1b]8;;\x1b\\ /tmp/a.rs");
    p.event(InputEvent::Modifiers(mods(true, false, false)), &mut cx);
    move_to(&mut p, &mut cx, 6, 0);
    assert!(p.local.jobs.is_empty(), "{:?}", p.local.jobs);
    assert!(p.local.hover.as_ref().is_some_and(|h| h.found && h.spans == [(0, 0, 8)]), "{:?}", p.local.hover);
    assert_eq!(p.pointer_shape(), Cursor::Hand);
    p.event(InputEvent::PointerLeave, &mut cx);
    assert!(p.local.hover.is_none());
    let word = |p: &mut Pane, cx: &mut Cx| {
        move_to(p, cx, 11, 0);
        let serial = match std::mem::take(&mut p.local.jobs).as_slice() {
            [Job::Hover { serial, .. }] => *serial,
            jobs => panic!("{jobs:?}"),
        };
        p.opened(Answer::Hover { serial, found: true });
        assert!(p.local.hover.as_ref().is_some_and(|h| h.found && h.spans == [(0, 9, 18)]), "{:?}", p.local.hover);
    };
    word(&mut p, &mut cx);
    let at = pt(&p, 11, 0, false);
    press(&mut p, &mut cx, at, 0x110, true);
    assert!(p.local.hover.is_none(), "a press");
    press(&mut p, &mut cx, at, 0x110, false);
    p.local.jobs.clear();
    p.local.clicks = None;
    move_to(&mut p, &mut cx, 0, 1);
    p.local.jobs.clear();
    word(&mut p, &mut cx);
    out(&mut p, &mut cx, b"\r\x1b[2Kother words here");
    assert!(p.local.hover.is_none(), "output changed the text under it");
    assert!(p.local.jobs.is_empty(), "output asks nothing: {:?}", p.local.jobs);
    assert_eq!(p.pointer_shape(), Cursor::Text);
}

/// A word the terminal wrapped is marked on both of its rows.
#[test]
fn the_mark_of_a_wrapped_word_covers_its_cells_on_both_rows() {
    use super::open::{Answer, Job};
    let (mut p, mut cx) = pane_sized(10, 4);
    out(&mut p, &mut cx, b"ab /tmp/abcdefgh.rs");
    p.event(InputEvent::Modifiers(mods(true, false, false)), &mut cx);
    move_to(&mut p, &mut cx, 2, 1);
    let serial = match std::mem::take(&mut p.local.jobs).as_slice() {
        [Job::Hover { serial, texts }] if texts[0].text == "/tmp/abcdefgh.rs" => *serial,
        jobs => panic!("{jobs:?}"),
    };
    p.opened(Answer::Hover { serial, found: true });
    assert_eq!(p.local.hover.as_ref().map(|h| h.spans.clone()), Some(vec![(0, 3, 10), (1, 0, 9)]));
}

// ---- input method and dropped files ----

fn whole() -> Rect {
    Rect::new(0, 0, 100_000, 100_000)
}

fn focus(p: &mut Pane, cx: &mut Cx, on: bool) {
    p.event(InputEvent::KeyboardFocus(on), cx);
}

fn preedit(text: &str) -> InputEvent {
    InputEvent::Preedit { text: text.into(), cursor: None }
}

#[test]
fn a_committed_text_goes_to_the_program_as_typing() {
    let (mut p, mut cx) = pane_sized(20, 5);
    focus(&mut p, &mut cx, true);
    out(&mut p, &mut cx, b"\x1b[?2004h");
    p.event(InputEvent::Commit("привет".into()), &mut cx);
    assert_eq!(inputs(&mut p), vec!["привет".as_bytes().to_vec()], "UTF-8 bytes, no bracketed-paste marks");
    sent(&mut p).clear();
    p.event(InputEvent::Commit(String::new()), &mut cx);
    assert!(inputs(&mut p).is_empty());
}

#[test]
fn a_preedit_sends_nothing_and_marks_the_cursor_row_and_an_empty_one_removes_it() {
    let (mut p, mut cx) = pane_sized(20, 5);
    focus(&mut p, &mut cx, true);
    out(&mut p, &mut cx, b"ab\r\ncd");
    cx.take_marks(whole());
    let row = Rect::new(0, i32::try_from(p.image.cell_h).unwrap(), p.image.width() as i32, 2 * p.image.cell_h as i32);
    sent(&mut p).clear();
    p.event(preedit("ни"), &mut cx);
    assert!(sent(&mut p).is_empty(), "the preview is not the program's");
    assert_eq!(p.image.preedit.as_ref().map(|e| e.text.as_str()), Some("ни"));
    assert_eq!(cx.take_marks(whole()), vec![row], "exactly the cursor row is drawn again");
    assert_eq!(p.core.row(1).iter().map(|c| c.c).take(2).collect::<String>(), "cd", "the core is untouched");
    // the same preview again changes nothing; a key is not the program's while it stands
    p.event(preedit("ни"), &mut cx);
    assert!(cx.take_marks(whole()).is_empty());
    p.event(key('x'), &mut cx);
    assert!(sent(&mut p).is_empty());
    p.event(preedit(""), &mut cx);
    assert!(p.image.preedit.is_none());
    assert_eq!(cx.take_marks(whole()), vec![row]);
    p.event(key('x'), &mut cx);
    assert_eq!(inputs(&mut p), vec![b"x".to_vec()]);
}

#[test]
fn the_preview_is_painted_underlined_over_the_row_from_the_cursor_cell() {
    let (mut p, mut cx) = pane_sized(20, 5);
    focus(&mut p, &mut cx, true);
    let (cw, ch) = (p.image.cell_w as usize, p.image.cell_h as usize);
    let before = p.image.in_order()[..p.image.width() as usize * ch * 4].to_vec();
    p.event(preedit("W"), &mut cx);
    let after = p.image.in_order()[..p.image.width() as usize * ch * 4].to_vec();
    assert_ne!(after, before, "the cell of the cursor now shows the letter");
    let stride = p.image.width() as usize * 4;
    let underline_row = (0..ch).any(|y| (0..cw).all(|x| after[y * stride + x * 4..y * stride + x * 4 + 3] != [0, 0, 0]));
    assert!(underline_row, "a full-width line of text colour is drawn in the first cell");
    p.event(preedit(""), &mut cx);
    assert_eq!(p.image.in_order()[..p.image.width() as usize * ch * 4], before, "the row is as it was");
}

#[test]
fn the_preview_follows_a_hidden_cursor_to_another_row() {
    let (mut p, mut cx) = pane_sized(20, 5);
    focus(&mut p, &mut cx, true);
    out(&mut p, &mut cx, b"\x1b[?25l");
    p.tick(Instant::now(), &mut cx);
    let rb = p.image.width() as usize * p.image.cell_h as usize * 4;
    let blank = p.image.in_order()[..rb].to_vec();
    p.event(preedit("W"), &mut cx);
    assert_ne!(p.image.in_order()[..rb], blank[..], "the preview stands on the hidden cursor's row");
    out(&mut p, &mut cx, b"\x1b[3;1H");
    p.tick(Instant::now(), &mut cx);
    assert_eq!(p.image.in_order()[..rb], blank[..], "the row the cursor left is drawn without the preview");
    assert_ne!(p.image.in_order()[2 * rb..3 * rb], blank[..], "the preview stands on the row it came to");
}

#[test]
fn the_input_method_is_asked_for_only_in_focus_and_live() {
    let (mut p, mut cx) = pane_sized(20, 5);
    assert_eq!(cx.take_ime(), None, "no focus yet: nothing is asked");
    focus(&mut p, &mut cx, true);
    let (cw, ch) = (p.image.cell_w as i32, p.image.cell_h as i32);
    assert_eq!(cx.take_ime(), Some(Some(ImeArea { rect: Rect::new(0, 0, cw, ch) })));
    out(&mut p, &mut cx, b"abc");
    assert_eq!(cx.take_ime(), Some(Some(ImeArea { rect: Rect::new(3 * cw, 0, 4 * cw, ch) })), "the cursor moved");
    out(&mut p, &mut cx, b"d");
    cx.take_ime();
    p.event(mods_event(), &mut cx);
    assert_eq!(cx.take_ime(), None, "the same answer is not repeated");
    p.event(preedit("ни"), &mut cx);
    focus(&mut p, &mut cx, false);
    assert_eq!(cx.take_ime(), Some(None), "the focus went");
    assert!(p.image.preedit.is_none(), "and the preview with it");
    // not live: a pane that is still connecting asks for nothing
    let (mut q, mut qx) = pane();
    focus(&mut q, &mut qx, true);
    assert_eq!(qx.take_ime(), None);
    // the answer is in points: at scale 2 a cell is half as wide as its pixels
    let (mut s, mut sx) = pane_sized(20, 5);
    let m = s.glyphs.metrics();
    s.set_rect(Rect::new(0, 0, (m.cell_w * 20) as i32, (m.cell_h * 5) as i32), 240, &mut sx);
    focus(&mut s, &mut sx, true);
    let m = s.glyphs.metrics();
    assert_eq!(sx.take_ime(), Some(Some(ImeArea { rect: Rect::new(0, 0, m.cell_w as i32 / 2, m.cell_h as i32 / 2) })));
}

fn mods_event() -> InputEvent {
    InputEvent::Modifiers(Modifiers::default())
}

#[test]
fn dropped_files_are_quoted_paths_asked_of_the_session_and_nothing_otherwise() {
    let files = || Pasted::Files(vec!["/tmp/a b.png".into(), "/tmp/c.txt".into()]);
    let (mut p, mut cx) = pane_sized(40, 6);
    box_screen(&mut p, &mut cx);
    p.event(InputEvent::Dropped { x: 5.0, y: 5.0, content: files() }, &mut cx);
    assert_eq!(paste_asks(&mut p).iter().map(|a| a.text.as_str()).collect::<Vec<_>>(), ["'/tmp/a b.png' /tmp/c.txt "]);
    assert!(inputs(&mut p).is_empty());
    sent(&mut p).clear();
    p.event(InputEvent::Dropped { x: 5.0, y: 5.0, content: Pasted::Empty }, &mut cx);
    p.event(InputEvent::Dropped { x: 5.0, y: 5.0, content: Pasted::Text("x".into()) }, &mut cx);
    assert!(inputs(&mut p).is_empty());
    assert!(paste_asks(&mut p).is_empty());
}

#[test]
fn a_drop_is_accepted_only_over_the_rectangle_of_the_node() {
    let (mut p, mut cx) = pane_sized(20, 5);
    // the whole node takes a drop, its scrollbar too
    let (w, h) = (f64::from(p.rect.width()), f64::from(p.image.height()));
    assert!(p.accepts_drop(1.0, 1.0));
    assert!(p.accepts_drop(w - 1.0, h - 1.0));
    assert!(!p.accepts_drop(w + 1.0, 1.0));
    assert!(!p.accepts_drop(1.0, h + 1.0));
    assert!(!p.accepts_drop(-1.0, 1.0));
    let m = p.glyphs.metrics();
    p.set_rect(Rect::new(100, 50, 100 + (m.cell_w * 20) as i32, 50 + (m.cell_h * 5) as i32), 240, &mut cx);
    assert!(!p.accepts_drop(10.0, 10.0), "points are scaled to the pixels of the rectangle");
    assert!(p.accepts_drop(60.0, 30.0));
}

// ---- font scale, the text that waits for the input box, redo ----

const KEY_PLUS: u32 = b'+' as u32;
const KEY_EQUAL: u32 = b'=' as u32;
const KEY_MINUS: u32 = b'-' as u32;
const KEY_UNDERSCORE: u32 = b'_' as u32;
const KEY_KP_ADD: u32 = 0xffab;
const KEY_KP_SUBTRACT: u32 = 0xffad;

fn resizes(p: &mut Pane) -> Vec<Resize> {
    sent(p)
        .iter()
        .filter_map(|m| match m {
            Message::Resize(r) => Some(r.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn every_font_chord_changes_the_cell_and_sends_resize_with_the_new_columns() {
    for (up, keysym) in [(true, KEY_PLUS), (true, KEY_EQUAL), (true, KEY_KP_ADD), (false, KEY_MINUS), (false, KEY_UNDERSCORE), (false, KEY_KP_SUBTRACT)] {
        let (mut p, mut cx) = pane();
        let before = p.glyphs.metrics();
        let cols_before = p.core.size().0;
        p.event(named(keysym, true, true, false), &mut cx);
        let after = p.glyphs.metrics();
        assert!((p.font_scale - if up { 1.2 } else { 1.0 / 1.2 }).abs() < 1e-9, "{keysym:#x}");
        assert_eq!(after.cell_w > before.cell_w, up, "{keysym:#x}");
        let sent_sizes = resizes(&mut p);
        let last = sent_sizes.last().expect("a Resize goes to the session");
        assert_eq!((u32::from(last.cell_w), u32::from(last.cell_h)), (after.cell_w, after.cell_h));
        assert_eq!(u32::from(last.cols), (p.rect.width() - scrollbar::width(120)) as u32 / after.cell_w);
        assert_eq!(last.cols < cols_before, up, "{keysym:#x}: the same width holds fewer or more bigger or smaller cells");
        assert_eq!(p.core.size().0, last.cols);
    }
}

#[test]
fn font_scale_steps_by_1_2_stays_in_the_limits_and_resets() {
    let (mut p, mut cx) = pane();
    let base = p.glyphs.metrics();
    for _ in 0..3 {
        p.event(named(KEY_PLUS, true, true, false), &mut cx);
    }
    assert!((p.font_scale - 1.2f64.powi(3)).abs() < 1e-9);
    for _ in 0..40 {
        p.event(named(KEY_PLUS, true, true, false), &mut cx);
    }
    assert_eq!(p.font_scale, 4.0);
    let count = sent(&mut p).len();
    p.event(named(KEY_PLUS, true, true, false), &mut cx);
    assert_eq!(sent(&mut p).len(), count, "at the limit nothing changes and nothing is sent");
    for _ in 0..60 {
        p.event(named(KEY_MINUS, true, true, false), &mut cx);
    }
    assert_eq!(p.font_scale, 0.25);
    p.event(named(BACKSPACE, true, true, false), &mut cx);
    assert_eq!(p.font_scale, 1.0);
    assert_eq!(p.glyphs.metrics().cell_w, base.cell_w);
    assert_eq!(resizes(&mut p).last().map(|r| u32::from(r.cell_w)), Some(base.cell_w));
    // other chords of the same keys stay with the program
    let before = p.font_scale;
    p.event(named(KEY_PLUS, true, false, false), &mut cx);
    p.event(named(KEY_PLUS, true, true, true), &mut cx);
    assert_eq!(p.font_scale, before);
}

#[test]
fn the_end_of_a_synchronized_block_is_the_nodes_one_term() {
    // Texts for the input box wait in the session (`rustam-session/src/paste.rs` has the tests of the wait).
    let (mut p, mut cx) = pane_sized(40, 6);
    box_screen(&mut p, &mut cx);
    let _ = cx.take_timer();
    out(&mut p, &mut cx, b"\x1b[?2026h");
    let sync = p.core.sync_deadline().expect("a block is open");
    assert_eq!(cx.take_timer(), Some(sync));
    p.timer(sync - std::time::Duration::from_millis(1), &mut cx);
    assert!(p.core.in_sync_block());
    assert_eq!(cx.take_timer(), Some(sync), "the block's term is asked for again");
    std::thread::sleep(sync.saturating_duration_since(Instant::now()) + std::time::Duration::from_millis(5));
    p.timer(Instant::now(), &mut cx);
    assert!(!p.core.in_sync_block());
    assert_eq!(cx.take_timer(), None);
    assert!(inputs(&mut p).is_empty());
}

#[test]
fn ctrl_shift_z_sends_the_redo_key_only_when_the_node_has_the_plugin() {
    let (mut p, mut cx) = pane_sized(40, 6);
    p.event(letter('z', true, true, false), &mut cx);
    assert!(inputs(&mut p).is_empty(), "without the plugin the chord stays silent");
    p.set_redo(true);
    p.event(letter('z', true, true, false), &mut cx);
    assert_eq!(inputs(&mut p), vec!["\u{E01A}".as_bytes().to_vec()]);
    // plain Ctrl+Z stays the undo, Ctrl+Alt+Shift+Z stays silent
    sent(&mut p).clear();
    p.event(letter('z', true, false, false), &mut cx);
    p.event(letter('z', true, true, true), &mut cx);
    assert_eq!(inputs(&mut p), vec![b"\x1f".to_vec()]);
}

// ---- the finger ----

use crate::wl::input::TouchPhase;
use std::time::Duration;

fn finger(id: i32, phase: TouchPhase, at: (f64, f64), ms: u32) -> InputEvent {
    InputEvent::Touch { id, phase, x: at.0, y: at.1, time_ms: ms }
}

fn cell_h(p: &Pane) -> f64 {
    f64::from(p.glyphs.metrics().cell_h)
}

/// Three hundred lines of history under a screen of five rows.
fn long_history(p: &mut Pane, cx: &mut Cx) {
    let lines: String = (0..300).map(|i| format!("line{i}\r\n")).collect();
    out(p, cx, lines.as_bytes());
    sent(p).clear();
}

/// A quick flick down: five moves of two cells, 16 ms apart, lifted at 80 ms. Returns the lift time.
fn flick(p: &mut Pane, cx: &mut Cx) -> Instant {
    let h = cell_h(p);
    p.event(finger(0, TouchPhase::Down, (5.0, 0.0), 0), cx);
    for i in 1..=5u32 {
        p.event(finger(0, TouchPhase::Move, (5.0, 2.0 * h * f64::from(i)), 16 * i), cx);
    }
    let lifted = Instant::now();
    p.event(finger(0, TouchPhase::Up, (5.0, 10.0 * h), 80), cx);
    lifted
}

#[test]
fn a_finger_moving_three_cells_scrolls_three_lines_and_the_rest_adds_up() {
    let (mut p, mut cx) = pane_sized(20, 5);
    history(&mut p, &mut cx);
    let h = cell_h(&p);
    p.event(finger(0, TouchPhase::Down, (5.0, 0.0), 0), &mut cx);
    p.event(finger(0, TouchPhase::Move, (5.0, 3.5 * h), 16), &mut cx);
    assert_eq!(p.core.display_offset(), 3, "finger down = older lines");
    p.event(finger(0, TouchPhase::Move, (5.0, 4.25 * h), 32), &mut cx);
    assert_eq!(p.core.display_offset(), 4, "the half line left over and the new three quarters make one more");
    p.event(finger(0, TouchPhase::Move, (5.0, 2.25 * h), 48), &mut cx);
    assert_eq!(p.core.display_offset(), 3, "back up: -1.75 lines make one, -0.75 stays");
    p.event(finger(0, TouchPhase::Move, (5.0, 1.75 * h), 64), &mut cx);
    assert_eq!(p.core.display_offset(), 2, "-0.75 and -0.5 make one more");
    assert!(inputs(&mut p).is_empty());
}

#[test]
fn a_move_under_the_threshold_is_not_a_scroll() {
    let (mut p, mut cx) = pane_sized(20, 5);
    history(&mut p, &mut cx);
    p.event(finger(0, TouchPhase::Down, (5.0, 20.0), 0), &mut cx);
    p.event(finger(0, TouchPhase::Move, (5.0, 20.0 + 7.5), 16), &mut cx);
    assert_eq!(p.core.display_offset(), 0);
    // far in x counts as well as far in y
    p.event(finger(0, TouchPhase::Move, (5.0 + 9.0, 20.0), 32), &mut cx);
    p.event(finger(0, TouchPhase::Move, (5.0 + 9.0, 20.0 + 2.0 * cell_h(&p)), 48), &mut cx);
    assert_eq!(p.core.display_offset(), 2);
}

#[test]
fn a_short_touch_in_the_input_box_is_a_click() {
    let (mut p, mut cx) = pane_sized(40, 6);
    box_screen(&mut p, &mut cx);
    let at = pt(&p, 5, 3, false);
    p.event(finger(0, TouchPhase::Down, at, 1000), &mut cx);
    p.event(finger(0, TouchPhase::Up, at, 1120), &mut cx);
    assert_eq!(inputs(&mut p), vec![arrows(8, 0)], "the bytes of a click of the mouse");
    assert!(!p.core.has_selection());

    // held modifiers of the keyboard do not make it a Ctrl+click (a new node: two clicks in a row would be a double)
    let (mut p, mut cx) = pane_sized(40, 6);
    box_screen(&mut p, &mut cx);
    p.event(InputEvent::Modifiers(mods(true, false, false)), &mut cx);
    p.event(finger(0, TouchPhase::Down, at, 3000), &mut cx);
    p.event(finger(0, TouchPhase::Up, at, 3100), &mut cx);
    assert_eq!(inputs(&mut p), vec![arrows(8, 0)]);
    assert!(p.mods.ctrl, "and they are back after it");

    // a touch that lasts half a second is no click
    sent(&mut p).clear();
    p.event(InputEvent::Modifiers(Modifiers::default()), &mut cx);
    p.local.clicks = None;
    p.event(finger(0, TouchPhase::Down, at, 5000), &mut cx);
    p.event(finger(0, TouchPhase::Up, at, 5500), &mut cx);
    assert!(inputs(&mut p).is_empty());
}

#[test]
fn a_flick_glides_with_a_shrinking_step_and_stops() {
    let (mut p, mut cx) = pane_sized(20, 5);
    long_history(&mut p, &mut cx);
    let before = p.core.display_offset();
    let lifted = flick(&mut p, &mut cx);
    let at_lift = p.core.display_offset();
    assert!(at_lift > before, "the finger itself scrolled");
    assert!(p.touch.fling.is_some());
    assert!(cx.take_deadline().is_some(), "the lift asks for the first tick");

    let mut offsets = vec![at_lift];
    for i in 1..=125u64 {
        p.tick(lifted + Duration::from_millis(16 * i), &mut cx);
        offsets.push(p.core.display_offset());
    }
    let sum = |from: usize, to: usize| offsets[to] - offsets[from];
    let (a, b, c) = (sum(0, 16), sum(16, 32), sum(32, 48));
    assert!(a > b && b > c && c > 0, "steps shrink: {a} {b} {c}");
    assert!(offsets.windows(2).all(|w| w[1] >= w[0]), "it never turns back");
    assert!(p.touch.fling.is_none(), "after two seconds it is over");
    let end = *offsets.last().unwrap();
    cx.take_deadline();
    p.tick(lifted + Duration::from_secs(3), &mut cx);
    assert_eq!(p.core.display_offset(), end);
    assert!(cx.take_deadline().is_none(), "no more ticks are asked for");
}

#[test]
fn the_glide_asks_for_its_tick_while_it_runs() {
    let (mut p, mut cx) = pane_sized(20, 5);
    long_history(&mut p, &mut cx);
    let lifted = flick(&mut p, &mut cx);
    cx.take_deadline();
    let now = lifted + Duration::from_millis(16);
    p.tick(now, &mut cx);
    assert!(cx.take_deadline().is_some());
    // with nothing marked and no glide there is no tick: frame_step arms only for a marked frame
    let (mut q, mut cq) = pane_sized(20, 5);
    q.tick(now, &mut cq);
    cq.take_deadline();
    q.tick(now, &mut cq);
    assert!(cq.take_deadline().is_none());
}

/// The node holds its frame ticks itself (`Pane::tick_due`): the glide's next line while it runs, and nothing once
/// input stopped it between two ticks, so a window that reads the set takes no tick for it.
#[test]
fn a_glide_stopped_between_ticks_holds_no_tick() {
    let (mut p, mut cx) = pane_sized(20, 5);
    long_history(&mut p, &mut cx);
    let lifted = flick(&mut p, &mut cx);
    let now = lifted + Duration::from_millis(16);
    p.tick(now, &mut cx);
    let asked = cx.take_deadline();
    assert!(p.tick_due().is_some() && p.tick_due() == asked, "the node holds the tick it asked for: {:?} {asked:?}", p.tick_due());
    p.stop_fling();
    assert_eq!(p.tick_due(), p.armed, "the stopped glide holds no tick");
    p.tick(now + Duration::from_millis(16), &mut cx);
    assert_eq!(p.tick_due(), None, "nothing more to tick");
}

/// The glide alone on the window's clock: no other animation commits, so a tick comes only at the time the glide
/// asked for (a tick that marks nothing gives no frame signal). It must still run to its end — the same lines as a
/// glide ticked every millisecond — with at most one tick per line and one for the end. Before, a tick that made no
/// whole line asked for "now": on the window the glide stopped there; ticked at the asked time it never got further.
#[test]
fn the_glide_alone_reaches_its_end_with_a_tick_per_line() {
    let (mut p, mut cx) = pane_sized(20, 5);
    long_history(&mut p, &mut cx);
    flick(&mut p, &mut cx);
    let at_lift = p.core.display_offset();
    // The window's clock: a tick that marked something is committed and the next tick waits for that commit's frame
    // signal (16 ms later); a tick that marked nothing makes no commit, and the next one comes at its asked time only.
    let bounds = Rect::new(0, 0, 4000, 4000);
    let (mut ticks, mut by_time, mut frame_at) = (0u32, 0u32, None::<Instant>);
    cx.take_marks(bounds);
    while let Some(asked) = cx.take_deadline() {
        let at = frame_at.map_or(asked, |f| f.max(asked));
        if frame_at.is_none_or(|f| asked > f) {
            by_time += 1;
        }
        ticks += 1;
        if ticks > 10_000 {
            break;
        }
        cx.set_now(at);
        p.tick(at, &mut cx);
        let committed = !cx.take_marks(bounds).is_empty();
        frame_at = committed.then(|| at + Duration::from_millis(16));
        if !committed && let Some(next) = cx.take_deadline() {
            assert!(next > at, "a tick that changed nothing asks for a later one, never for now");
            cx.request_tick_at(next);
        }
    }
    assert!(p.touch.fling.is_none(), "the glide ended");
    let lines = (p.core.display_offset() - at_lift) as u32;

    let (mut q, mut cq) = pane_sized(20, 5);
    long_history(&mut q, &mut cq);
    let lifted_q = flick(&mut q, &mut cq);
    let q_lift = q.core.display_offset();
    for ms in 1..=3000u64 {
        q.tick(lifted_q + Duration::from_millis(ms), &mut cq);
    }
    assert!(q.touch.fling.is_none());
    assert_eq!(q_lift, at_lift);
    // the dense glide ends at the first millisecond past the end, where the speed is under 0.02 points per ms
    let dense = (q.core.display_offset() - q_lift) as u32;
    assert!(lines.abs_diff(dense) <= 1, "the same glide as one ticked every millisecond: {lines} vs {dense}");
    assert!(lines > 3, "the flick glides: {lines}");
    assert!(by_time <= lines + 1, "{by_time} ticks by time for {lines} lines");
    assert!(ticks <= 2 * lines + 1, "the rest are one per frame signal of a commit: {ticks} for {lines} lines");
}

#[test]
fn the_top_of_the_history_ends_the_glide_and_the_ticks() {
    let (mut p, mut cx) = pane_sized(20, 5);
    history(&mut p, &mut cx);
    let lifted = flick(&mut p, &mut cx);
    let top = p.core.history_len();
    let mut t = 0;
    while p.touch.fling.is_some() && t < 200 {
        t += 1;
        p.tick(lifted + Duration::from_millis(16 * t), &mut cx);
    }
    assert!(p.touch.fling.is_none());
    assert_eq!(p.core.display_offset(), top, "stopped at the oldest line");
    assert!(t < 125, "it ended by the edge, not by the clock: {t}");
    cx.take_deadline();
    p.tick(lifted + Duration::from_millis(16 * (t + 1)), &mut cx);
    p.tick(lifted + Duration::from_millis(16 * (t + 2)), &mut cx);
    cx.take_deadline();
    p.tick(lifted + Duration::from_millis(16 * (t + 3)), &mut cx);
    assert!(cx.take_deadline().is_none());
}

#[test]
fn new_input_stops_the_glide() {
    let (mut p, mut cx) = pane_sized(20, 5);
    long_history(&mut p, &mut cx);
    let lifted = flick(&mut p, &mut cx);
    p.event(finger(0, TouchPhase::Down, (5.0, 10.0), 200), &mut cx);
    assert!(p.touch.fling.is_none(), "a new touch");
    let at = p.core.display_offset();
    p.tick(lifted + Duration::from_millis(300), &mut cx);
    assert_eq!(p.core.display_offset(), at);
    p.event(finger(0, TouchPhase::Cancel, (5.0, 10.0), 210), &mut cx);

    let lifted = flick(&mut p, &mut cx);
    assert!(p.touch.fling.is_some());
    p.event(wheel(0.0), &mut cx);
    assert!(p.touch.fling.is_none(), "the wheel");
    p.tick(lifted + Duration::from_millis(300), &mut cx);

    let lifted = flick(&mut p, &mut cx);
    assert!(p.touch.fling.is_some());
    p.event(key('x'), &mut cx);
    assert!(p.touch.fling.is_none(), "a key");
    assert_eq!(p.core.display_offset(), 0);
    p.tick(lifted + Duration::from_millis(300), &mut cx);
    assert_eq!(p.core.display_offset(), 0);
}

#[test]
fn with_the_program_mouse_on_the_steps_go_to_the_program() {
    let (mut p, mut cx) = pane_sized(20, 5);
    history(&mut p, &mut cx);
    out(&mut p, &mut cx, b"\x1b[?1000h\x1b[?1006h");
    sent(&mut p).clear();
    let h = cell_h(&p);
    p.event(finger(0, TouchPhase::Down, (5.0, 0.0), 0), &mut cx);
    p.event(finger(0, TouchPhase::Move, (5.0, 3.2 * h), 16), &mut cx);
    let got = inputs(&mut p);
    assert_eq!(got.len(), 3, "one step per line");
    assert!(got.iter().all(|g| g.starts_with(b"\x1b[<64;")), "finger down = wheel up");
    assert_eq!(p.core.display_offset(), 0, "the history is not touched");
}

#[test]
fn the_alternate_screen_gets_arrows_from_the_finger() {
    let (mut p, mut cx) = pane_sized(20, 5);
    out(&mut p, &mut cx, b"\x1b[?1049h");
    sent(&mut p).clear();
    let h = cell_h(&p);
    p.event(finger(0, TouchPhase::Down, (5.0, 4.0 * h), 0), &mut cx);
    p.event(finger(0, TouchPhase::Move, (5.0, 2.0 * h), 16), &mut cx);
    assert_eq!(inputs(&mut p), vec![b"\x1b[B".to_vec(), b"\x1b[B".to_vec()]);
}

#[test]
fn cancel_sends_nothing_and_a_second_finger_does_not_scroll_while_the_first_does() {
    let (mut p, mut cx) = pane_sized(40, 6);
    box_screen(&mut p, &mut cx);
    let at = pt(&p, 5, 3, false);
    p.event(finger(0, TouchPhase::Down, at, 0), &mut cx);
    p.event(finger(0, TouchPhase::Cancel, at, 20), &mut cx);
    p.event(finger(0, TouchPhase::Up, at, 40), &mut cx);
    assert!(inputs(&mut p).is_empty());
    assert!(p.touch.fling.is_none());

    // two fingers moving: the one that began scrolls, the other does nothing
    let (mut p, mut cx) = pane_sized(20, 5);
    history(&mut p, &mut cx);
    let h = cell_h(&p);
    p.event(finger(0, TouchPhase::Down, (5.0, 0.0), 0), &mut cx);
    p.event(finger(1, TouchPhase::Down, (9.0, 0.0), 2), &mut cx);
    p.event(finger(0, TouchPhase::Move, (5.0, 3.0 * h), 16), &mut cx);
    assert_eq!(p.core.display_offset(), 3);
    p.event(finger(1, TouchPhase::Move, (9.0, 5.0 * h), 18), &mut cx);
    assert_eq!(p.core.display_offset(), 3, "the second finger does not scroll too");
    p.event(finger(1, TouchPhase::Up, (9.0, 5.0 * h), 20), &mut cx);
    assert!(p.touch.fling.is_none(), "its lift starts nothing");
    p.event(finger(0, TouchPhase::Move, (5.0, 4.0 * h), 22), &mut cx);
    assert_eq!(p.core.display_offset(), 4, "the first finger still scrolls");
}

/// A finger standing still (the thumb holding the tablet) takes nothing from another one, by its id: the other's tap
/// clicks and asks for the keyboard, the other's drag scrolls; the standing finger's own lift, late, is no click.
#[test]
fn a_finger_standing_still_does_not_mute_another_one() {
    let (mut p, mut cx) = pane_sized(20, 5);
    history(&mut p, &mut cx);
    let h = cell_h(&p);
    p.event(finger(7, TouchPhase::Down, (2.0, 2.0), 0), &mut cx);
    p.event(finger(8, TouchPhase::Down, (60.0, 2.0 * h), 100), &mut cx);
    p.event(finger(8, TouchPhase::Up, (60.0, 2.0 * h), 180), &mut cx);
    assert!(p.local.clicks.is_some(), "the second finger's tap is a click");
    assert!(p.take_tapped(), "and the window's sign for the keyboard");
    assert!(!p.take_tapped(), "taken once");
    p.event(finger(9, TouchPhase::Down, (60.0, 0.0), 300), &mut cx);
    p.event(finger(9, TouchPhase::Move, (60.0, 3.0 * h), 316), &mut cx);
    assert_eq!(p.core.display_offset(), 3, "a third finger scrolls past the standing one");
    p.event(finger(9, TouchPhase::Up, (60.0, 3.0 * h), 500), &mut cx);
    // the standing finger's long touch was given up when another came down: no menu under the hand that works
    p.timer(cx.now() + Duration::from_secs(1), &mut cx);
    assert!(p.take_asks().is_empty() && !p.core.has_selection());
    p.local.clicks = None;
    p.event(finger(7, TouchPhase::Up, (2.0, 2.0), 2000), &mut cx);
    assert!(p.local.clicks.is_none() && !p.take_tapped(), "the thumb's late lift is no click");
}

/// A touch that comes down while the glide still visibly moves only stops it: its lift is no click and asks for no
/// keyboard. In the tail of the decay (slower than `kinetic`'s threshold) a tap is an ordinary one.
#[test]
fn a_tap_that_stops_a_moving_glide_is_no_click_but_one_in_its_tail_is() {
    let (mut p, mut cx) = pane_sized(20, 5);
    long_history(&mut p, &mut cx);
    flick(&mut p, &mut cx);
    assert!(p.touch.fling.is_some_and(|f| f.moving_at(cx.now())));
    p.local.clicks = None;
    p.event(finger(0, TouchPhase::Down, (5.0, 10.0), 100), &mut cx);
    assert!(p.touch.fling.is_none(), "stopped");
    p.event(finger(0, TouchPhase::Up, (5.0, 10.0), 160), &mut cx);
    assert!(p.local.clicks.is_none(), "no click");
    assert!(!p.take_tapped(), "no keyboard");

    flick(&mut p, &mut cx);
    let fling = p.touch.fling.expect("a glide");
    cx.set_now(fling.done_at() - Duration::from_millis(5));
    assert!(!fling.moving_at(cx.now()), "the tail");
    p.event(finger(0, TouchPhase::Down, (5.0, 10.0), 3000), &mut cx);
    p.event(finger(0, TouchPhase::Up, (5.0, 10.0), 3060), &mut cx);
    assert!(p.local.clicks.is_some(), "a click");
    assert!(p.take_tapped());
}

/// The finger that holds a selection and stands past the bottom (or the top) edge of the view scrolls the history on
/// by the frame while it stands there, without events of its own — by the distance it is out — and the selection runs
/// to the edge row; back inside, the steps end; at the end of the history they end too.
#[test]
fn a_selecting_finger_past_the_edge_scrolls_the_history_by_the_frame() {
    let (mut p, mut cx) = pane_sized(20, 5);
    long_history(&mut p, &mut cx);
    p.scroll_view(20);
    let h = cell_h(&p);
    let t0 = cx.now();
    p.event(finger(0, TouchPhase::Down, pt(&p, 1, 1, false), 0), &mut cx);
    p.timer(t0 + LONG_PRESS, &mut cx);
    assert!(p.core.has_selection(), "the word under the finger");
    // two cells below the view: the first step at once, two lines
    let below = (5.0, 5.0 * h + 2.0 * h - 1.0);
    p.event(finger(0, TouchPhase::Move, below, 600), &mut cx);
    assert_eq!(p.core.display_offset(), 18, "two lines towards the newer ones");
    let due = p.touch_due().expect("the next step");
    p.timer(due - Duration::from_millis(1), &mut cx);
    assert_eq!(p.core.display_offset(), 18, "not before its time");
    p.timer(due, &mut cx);
    assert_eq!(p.core.display_offset(), 16, "a frame later, standing still: two more");
    let text = p.core.selection_text().unwrap();
    assert!(text.starts_with("line277\n") && text.ends_with("\nline284"), "from the held word to the edge row: {text:?}");
    for _ in 0..20 {
        let Some(due) = p.touch_due() else { break };
        p.timer(due, &mut cx);
    }
    assert_eq!(p.core.display_offset(), 0, "down to the end of the history");
    assert_eq!(p.touch_due(), None, "and no step after it");
    // above the top: towards older lines; back inside: no step
    p.event(finger(0, TouchPhase::Move, (5.0, -h / 2.0), 900), &mut cx);
    assert!(p.core.display_offset() == 0 && p.touch_due().is_some(), "half a line out: the rest waits for the next step");
    let due = p.touch_due().unwrap();
    p.timer(due, &mut cx);
    assert_eq!(p.core.display_offset(), 1);
    p.event(finger(0, TouchPhase::Move, (5.0, 2.0 * h), 950), &mut cx);
    assert_eq!(p.touch_due(), None, "inside: no step");
    p.event(finger(0, TouchPhase::Up, (5.0, 2.0 * h), 1000), &mut cx);
    assert!(p.touch_due().is_none() && p.core.has_selection(), "the lift keeps the selection");
}

/// One changed row is copied into the canvas alone: the node marks the picture rows it painted, the window draws only
/// what was marked, and the copy is cut by that clip. The rest of the canvas keeps what it held (a frame buffer of the
/// compositor already shows it), and the bytes counted for `--stats` are one row's.
#[test]
fn one_changed_row_copies_only_its_pixels() {
    let Ok(mut fonts) = crate::fonts::Fonts::new(Some("DejaVu Sans")) else { eprintln!("skipped: no fonts"); return };
    let (mut p, mut cx) = pane_sized(20, 5);
    out(&mut p, &mut cx, b"\x1b[?25lL0\r\nL1\r\nL2\r\nL3\r\nL4\x1b[1;1H");
    let bounds = Rect::new(0, 0, p.rect.x1, p.rect.y1);
    let (fw, fh) = (bounds.x1 as u32, bounds.y1 as u32);
    let mut frame = vec![0u8; fw as usize * fh as usize * 4];
    let marks = cx.take_marks(bounds);
    p.draw(&mut Canvas::new(crate::app::Target { data: &mut frame, w: fw, h: fh }, &mut fonts, 120), &marks);
    let base = p.stats.copied();
    // the canvas is painted over with a colour the terminal never draws: what the next pass copies shows through
    let stamp = [1u8, 2, 3, 4];
    frame.as_chunks_mut::<4>().0.fill(stamp);
    // the frame signal of the first pass lets the next frame through
    p.tick(Instant::now(), &mut cx);
    out(&mut p, &mut cx, b"X");
    let marks = cx.take_marks(bounds);
    p.draw(&mut Canvas::new(crate::app::Target { data: &mut frame, w: fw, h: fh }, &mut fonts, 120), &marks);
    let (w, ch) = (p.image.width() as usize, p.image.cell_h as usize);
    assert_eq!(p.stats.copied() - base, (w * ch * 4) as u64, "the bytes of one picture row of cells");
    let stride = fw as usize;
    let data = &frame;
    for y in 0..p.image.height() as usize {
        let row: Vec<&[u8]> = (0..w).map(|x| &data[(y * stride + x) * 4..(y * stride + x) * 4 + 4]).collect();
        let stamped = row.iter().all(|px| *px == stamp);
        assert_eq!(stamped, y >= ch, "pixel row {y}: only the first row of cells is copied");
    }
}

/// The window draws straight into the buffer it commits (d117 K3): every pixel the terminal marks is painted, also
/// where the picture of cells does not reach (the pane is not a whole number of cells wide and high) and after a shift.
#[test]
fn the_terminal_paints_every_pixel_it_marks_whatever_lay_under_it() {
    let Ok(mut fonts) = crate::fonts::Fonts::new(Some("DejaVu Sans")) else { eprintln!("skipped: no fonts"); return };
    let mut p = Pane::new("t".into(), false, Stats::default()).unwrap();
    p.sink = Sink::Record(Vec::new());
    let m = p.glyphs.metrics();
    let mut cx = Cx::default();
    let size = crate::app::Size { w: m.cell_w * 20 + scrollbar::width(120) as u32 + 7, h: m.cell_h * 5 + 5 };
    let bounds = Rect::full(size);
    let mut picture = vec![0u8; size.w as usize * size.h as usize * 4];
    let mut pass = |p: &mut Pane, cx: &mut Cx, what: &str, whole: bool| {
        let marks = cx.take_marks(bounds);
        let damage = if whole { vec![bounds] } else { marks };
        assert!(!damage.is_empty(), "{what}: something is marked");
        crate::app::draw_over_stamps(&mut picture, size, &damage, what, |t| p.draw(&mut Canvas::new(t, &mut fonts, 120), &damage));
    };
    p.set_rect(bounds, 120, &mut cx);
    pass(&mut p, &mut cx, "before the session answers", true);
    sent(&mut p).clear();
    go_live(&mut p, &mut cx);
    pass(&mut p, &mut cx, "live", true);
    out(&mut p, &mut cx, b"\x1b[?25lL0\r\nL1\r\nL2\r\nL3\r\nL4 \x1b[41mred\x1b[0m");
    pass(&mut p, &mut cx, "five rows", false);
    p.tick(Instant::now(), &mut cx);
    out(&mut p, &mut cx, b"\r\nL5\r\nL6");
    assert_eq!(p.stats.shifts(), 1, "the picture's ring is turned");
    pass(&mut p, &mut cx, "a shift", false);
}

/// After a shift the picture's ring of rows is turned: the canvas gets both runs, each at its own rows, and shows the
/// screen in order (rows of the second run copied at the top would show the oldest rows below the newest).
#[test]
fn a_shifted_picture_reaches_the_canvas_in_screen_order() {
    let Ok(mut fonts) = crate::fonts::Fonts::new(Some("DejaVu Sans")) else { eprintln!("skipped: no fonts"); return };
    let (mut p, mut cx) = pane_sized(20, 5);
    out(&mut p, &mut cx, b"\x1b[?25lL0\r\nL1\r\nL2\r\nL3\r\nL4");
    let bounds = Rect::new(0, 0, p.rect.x1, p.rect.y1);
    let (fw, fh) = (bounds.x1 as u32, bounds.y1 as u32);
    let mut frame = vec![0u8; fw as usize * fh as usize * 4];
    let marks = cx.take_marks(bounds);
    p.draw(&mut Canvas::new(crate::app::Target { data: &mut frame, w: fw, h: fh }, &mut fonts, 120), &marks);
    p.tick(Instant::now(), &mut cx);
    out(&mut p, &mut cx, b"\r\nL5\r\nL6");
    assert_eq!(p.stats.shifts(), 1);
    assert!(!p.image.parts()[1].1.is_empty(), "the ring is turned: the picture comes in two runs");
    let marks = cx.take_marks(bounds);
    p.draw(&mut Canvas::new(crate::app::Target { data: &mut frame, w: fw, h: fh }, &mut fonts, 120), &marks);
    // the picture is R, G, B, A; the canvas holds it with red and blue swapped (B, G, R, A)
    let picture: Vec<u8> = p.image.in_order().as_chunks::<4>().0.iter().flat_map(|q| [q[2], q[1], q[0], q[3]]).collect();
    let (w, stride) = (p.image.width() as usize * 4, fw as usize * 4);
    let data = &frame;
    for y in 0..p.image.height() as usize {
        assert!(data[y * stride..y * stride + w] == picture[y * w..(y + 1) * w], "pixel row {y} is the picture's");
    }
}

/// A second connection as the test stands in for the socket: welcome, the session's screen, the end of the snapshot.
fn snapshot_again(p: &mut Pane, cx: &mut Cx, screen: &[u8]) {
    p.sink = Sink::Record(Vec::new());
    push(p, welcome());
    push(p, Message::Snapshot(screen.to_vec()));
    push(p, Message::SnapshotEnd);
    p.wake(cx);
}

/// The core panics in the parse of the session's output: only this node empties its picture and what was marked on
/// it and connects again; the snapshot of the new connection shows the session's screen, and a key typed meanwhile
/// goes after it. The neighbour node goes on as it was.
#[test]
fn a_panic_in_the_parse_reconnects_this_node_only_and_the_snapshot_brings_the_screen_back() {
    let (mut other, mut other_cx) = pane();
    go_live(&mut other, &mut other_cx);
    out(&mut other, &mut other_cx, b"neighbour");
    let (mut p, mut cx) = pane();
    go_live(&mut p, &mut cx);
    out(&mut p, &mut cx, b"old screen");
    drag(&mut p, &mut cx, (0, 0), (2, 0));
    assert!(p.core.has_selection() && p.painted);
    let old = p.generation;
    p.core.inject(rustam_term::Inject::Feed);
    out(&mut p, &mut cx, b"more");
    assert_eq!(p.state, PaneState::Connecting, "the node connects again");
    assert_eq!((p.generation, p.take), (old + 1, true), "a new connection that takes back the view it held");
    assert!(!p.painted, "the picture is emptied: the label shows until the snapshot");
    let blank = Image::new(p.image.cols, p.image.rows, p.glyphs.metrics());
    assert!(p.image.in_order() == blank.in_order());
    assert!(!p.core.has_selection() && p.local.clicks.is_none());
    assert_eq!(p.core.row_text(0), "");
    // The dropped connection's events are not this one's; a key waits for the snapshot.
    p.inbox.borrow_mut().push_back((old, ConnEvent::Message(Message::Output(b"stale".to_vec()))));
    p.event(key('k'), &mut cx);
    p.wake(&mut cx);
    assert_eq!(p.queue.len(), 1);
    snapshot_again(&mut p, &mut cx, b"session screen");
    assert_eq!(p.state, PaneState::Live);
    assert_eq!(p.core.row_text(0), "session screen");
    assert_eq!(inputs(&mut p), vec![b"k".to_vec()], "the key typed while reconnecting goes");
    assert!(p.painted, "the snapshot is painted");
    assert_eq!((&other.state, other.core.row_text(0).as_str()), (&PaneState::Live, "neighbour"));
    assert!(other.painted && other.core.take_fault().is_none());
}

/// A panic in a read of the grid (the cursor's cell when the focus changes) is met the same way.
#[test]
fn a_panic_in_a_read_of_the_grid_reconnects_the_node_the_same_way() {
    let (mut p, mut cx) = pane();
    go_live(&mut p, &mut cx);
    out(&mut p, &mut cx, b"old screen");
    p.core.inject(rustam_term::Inject::Read);
    p.event(InputEvent::KeyboardFocus(true), &mut cx);
    assert_eq!(p.state, PaneState::Connecting);
    assert!(!p.painted);
    p.event(key('k'), &mut cx);
    snapshot_again(&mut p, &mut cx, b"session screen");
    assert_eq!((&p.state, p.core.row_text(0).as_str()), (&PaneState::Live, "session screen"));
    assert_eq!(inputs(&mut p), vec![b"k".to_vec()]);
}

/// The new core could not be built at the node's grid and fell back to 80×24: the node sets its own grid again.
#[test]
fn a_core_rebuilt_at_80_by_24_gets_the_nodes_grid_back() {
    let (mut p, mut cx) = pane();
    go_live(&mut p, &mut cx);
    let grid = p.core.size();
    assert_ne!(grid, (80, 24));
    p.core.inject(rustam_term::Inject::FeedAndBuild);
    out(&mut p, &mut cx, b"x");
    assert_eq!(p.state, PaneState::Connecting);
    assert_eq!((p.core.size(), (p.image.cols, p.image.rows)), (grid, grid));
}

fn picture(p: &Pane) -> Vec<u8> { p.image.parts().iter().flat_map(|(_, part)| part.iter().copied()).collect() }

/// o-speed (owner 25.11, item 6): a session chosen again shows its last screen from the first frame. The node that
/// went left its picture and its font; the new node of the session takes both, and while the session does not answer
/// at all (no `Welcome`, no snapshot) the picture stands with no label over it and the keys typed wait for the
/// connection. A picture drawn for another grid is not taken: the node starts empty, as before.
#[test]
fn a_session_chosen_again_shows_its_last_screen_while_it_has_not_answered() {
    let (mut p, mut cx) = pane_sized(20, 5);
    out(&mut p, &mut cx, b"last screen");
    p.tick(Instant::now(), &mut cx);
    let (rect, shown) = (p.rect, picture(&p));
    let left = p.leave();
    assert!(left.font.is_some() && left.screen.is_some(), "a live node leaves its font and its picture");
    let mut again = Pane::with_leftovers("t".into(), false, Stats::default(), Look::default(), left).unwrap();
    again.sink = Sink::Record(Vec::new());
    again.set_rect(rect, 120, &mut cx);
    again.wake(&mut cx);
    assert_eq!(again.state, PaneState::Connecting, "nothing came from the session");
    assert!(again.painted && picture(&again) == shown, "the last screen is the node's picture");
    again.event(key('x'), &mut cx);
    assert!(inputs(&mut again).is_empty() && again.queue.len() == 1, "the key waits for the connection");
    // The same node put on the shelf and taken for another grid starts empty.
    let mut shelf = Shelf::default();
    shelf.put("t", again.leave());
    let left = shelf.take("t");
    assert!(left.screen.is_some() && shelf.take("t").screen.is_none(), "the picture leaves the shelf with its node");
    let mut other = Pane::with_leftovers("t".into(), false, Stats::default(), Look::default(), left).unwrap();
    other.sink = Sink::Record(Vec::new());
    other.set_rect(Rect::new(0, 0, rect.x1 + 3 * other.glyphs.metrics().cell_w as i32, rect.y1), 120, &mut cx);
    assert!(!other.painted, "a picture of another grid is not shown");
}

/// o-speed (owner 25.11, item 6): the snapshot — the screen and the whole history — is parsed by a worker, not in the
/// window's thread: after the window took every piece its own core is still empty; the worker's core comes back in a
/// later wake, takes the node's grid, the output that came after the snapshot follows it in order, and the key typed
/// while it loaded goes once the node is live.
#[test]
fn the_snapshot_is_parsed_off_the_window_thread_and_what_followed_it_comes_after() {
    let event_loop = calloop::EventLoop::<'static, Win>::try_new().unwrap();
    let (mut p, mut cx) = pane();
    // The loop without a placement: the node does not connect (no socket in a test), it only loads.
    p.handle = Some(event_loop.handle());
    let lines: Vec<String> = (0..3000).map(|n| format!("line {n}")).collect();
    push(&p, welcome());
    push(&p, Message::Snapshot(lines.join("\r\n").into_bytes()));
    p.wake(&mut cx);
    assert_eq!(p.state, PaneState::Snapshot);
    assert!(p.loading.is_some() && p.core.history_len() == 0, "the window's thread parsed nothing");
    p.event(key('x'), &mut cx);
    push(&p, Message::SnapshotEnd);
    push(&p, Message::Output(b"!".to_vec()));
    let until = Instant::now() + std::time::Duration::from_secs(20);
    while p.state != PaneState::Live && Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(5));
        p.wake(&mut cx);
    }
    assert_eq!(p.state, PaneState::Live, "the worker's core came back");
    assert!(p.loading.is_none());
    assert_eq!(p.core.size(), (p.image.cols, p.image.rows), "the core has the node's grid");
    assert!(p.core.history_len() > 2000, "the history is in the node's core: {}", p.core.history_len());
    assert_eq!(p.core.row_text(p.image.rows - 1), "line 2999!", "the output after the snapshot follows it");
    assert_eq!(inputs(&mut p), vec![b"x".to_vec()], "the key typed while loading went once live");
}
