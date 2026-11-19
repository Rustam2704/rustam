//! The scrollbar of the node, the view on output and on typing, bold text, the bell, the pointer while typing
//! (`terminal.rs:38-48`, `:232-240` of the old hub).

use std::time::Instant;

use rustam_proto::{Agents, Welcome};

use super::*;

const LEFT: u32 = 0x110;

fn sent(p: &mut Pane) -> &mut Vec<Message> {
    match &mut p.sink {
        Sink::Record(v) => v,
        _ => unreachable!("tests record"),
    }
}

fn whole() -> Rect {
    Rect::new(0, 0, 100_000, 100_000)
}

/// A live node of `cols` × `rows` cells, `gap` px to spare between the cells and the scrollbar.
fn live(cols: u32, rows: u32, gap: i32) -> (Pane, Cx) {
    let mut p = Pane::new("t".into(), false, Stats::default()).unwrap();
    p.sink = Sink::Record(Vec::new());
    let m = p.glyphs.metrics();
    let mut cx = Cx::default();
    let w = (m.cell_w * cols) as i32 + gap + scrollbar::width(120);
    p.set_rect(Rect::new(0, 0, w, (m.cell_h * rows) as i32), 120, &mut cx);
    let welcome = Welcome {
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
        cols: None,
        rows: None,
    };
    for m in [Message::Welcome(welcome), Message::SnapshotEnd] {
        p.inbox.borrow_mut().push_back((p.generation, ConnEvent::Message(m)));
    }
    p.wake(&mut cx);
    p.tick(Instant::now(), &mut cx);
    assert_eq!(p.state, PaneState::Live);
    sent(&mut p).clear();
    (p, Cx::default())
}

/// Output from the session, its frame taken and the frame signal come.
fn out(p: &mut Pane, cx: &mut Cx, bytes: &[u8]) {
    p.inbox.borrow_mut().push_back((p.generation, ConnEvent::Message(Message::Output(bytes.to_vec()))));
    p.wake(cx);
    p.tick(Instant::now(), cx);
}

fn settle(p: &mut Pane, cx: &mut Cx) {
    p.tick(Instant::now(), cx);
}

fn history(p: &mut Pane, cx: &mut Cx) {
    let lines: String = (0..30).map(|i| format!("line{i}\r\n")).collect();
    out(p, cx, lines.as_bytes());
}

fn key_event(keysym: u32, ctrl: bool, shift: bool, text: Option<&str>) -> InputEvent {
    InputEvent::Key {
        raw: 0,
        keysym,
        unshifted: keysym,
        base: keysym,
        keypad: false,
        text: text.map(str::to_owned),
        mods: Modifiers { ctrl, shift, ..Modifiers::default() },
        pressed: true,
        repeat: false,
    }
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
fn the_columns_are_counted_without_the_scrollbar_and_the_cells_stay_beside_it() {
    let (mut p, mut cx) = live(20, 5, 0);
    let strip = scrollbar::strip(p.rect, 120);
    assert_eq!(strip.width(), scrollbar::width(120));
    assert_eq!(strip.width(), 15, "1 px line, 3 px gap, 8 px slider, 3 px gap");
    assert_eq!(p.core.size().0, 20);
    assert_eq!(p.rect.x0 + p.image.width() as i32, strip.x0, "the cells end where the bar begins");
    // one pixel less and a column goes: the bar keeps its width
    p.set_rect(Rect::new(0, 0, p.rect.x1 - 1, p.rect.y1), 120, &mut cx);
    assert_eq!(p.core.size().0, 19);
    assert!(p.rect.x0 + p.image.width() as i32 <= scrollbar::strip(p.rect, 120).x0);
    // at scale 2 the bar is twice as wide
    assert_eq!(scrollbar::width(240), 30);
}

#[test]
fn the_bar_follows_the_history_and_the_view_of_the_core() {
    let (mut p, mut cx) = live(20, 5, 0);
    assert_eq!(p.bar, scrollbar::View { history: 0, offset: 0, rows: 5, alt: false, hot: false });
    let strip = scrollbar::strip(p.rect, 120);
    let lane = (strip.y0 + 3, strip.y1 - 3);
    assert_eq!(scrollbar::thumb(strip, p.bar, 120).map(|t| (t.y0, t.y1)), Some(lane), "no history: the whole lane");
    history(&mut p, &mut cx);
    let n = p.core.history_len();
    assert!(n > 0);
    assert_eq!((p.bar.history, p.bar.offset), (n, 0));
    let thumb = scrollbar::thumb(strip, p.bar, 120).unwrap();
    let len = ((lane.1 - lane.0) as usize * 5 / (n + 5)).max(8) as i32;
    assert_eq!((thumb.y0, thumb.y1), (lane.1 - len, lane.1), "at the bottom, screen / (history + screen) long");
    p.scroll_view(3);
    settle(&mut p, &mut cx);
    assert_eq!(p.bar.offset, 3);
    // the alternate screen has no history: an empty trough
    out(&mut p, &mut cx, b"\x1b[?1049h");
    assert!(p.bar.alt);
    assert_eq!(scrollbar::thumb(strip, p.bar, 120), None);
}

#[test]
fn dragging_the_slider_over_half_its_travel_shows_half_the_history_and_a_press_on_the_trough_pages() {
    let (mut p, mut cx) = live(20, 5, 0);
    history(&mut p, &mut cx);
    let n = p.core.history_len();
    let strip = scrollbar::strip(p.rect, 120);
    let thumb = scrollbar::thumb(strip, p.bar, 120).unwrap();
    let travel = (strip.y1 - 3 - (strip.y0 + 3)) - thumb.height();
    let (x, y) = (f64::from(thumb.x0 + 2), f64::from(thumb.y0 + 2));
    p.event(InputEvent::PointerButton { x, y, button: LEFT, pressed: true }, &mut cx);
    assert!(p.bar.hot, "the dragged slider is highlighted");
    let to = y - f64::from(travel) / 2.0;
    p.event(InputEvent::PointerMove { x, y: to }, &mut cx);
    p.event(InputEvent::PointerButton { x, y: to, button: LEFT, pressed: false }, &mut cx);
    settle(&mut p, &mut cx);
    assert_eq!(p.core.display_offset(), n / 2, "half the travel up is half the history");
    assert_eq!(p.bar.offset, n / 2);
    assert!(!p.core.has_selection(), "the bar does not select");
    assert!(sent(&mut p).is_empty(), "nor reports to the program");
    // the middle button on the trough above the slider pages up, Shift+left below it pages down (GTK with
    // `gtk-primary-button-warps-slider` on; a plain left press warps, see the test after this one)
    let thumb = scrollbar::thumb(strip, p.bar, 120).unwrap();
    let above = f64::from(thumb.y0 - 1);
    p.event(InputEvent::PointerButton { x, y: above, button: MIDDLE, pressed: true }, &mut cx);
    p.event(InputEvent::PointerButton { x, y: above, button: MIDDLE, pressed: false }, &mut cx);
    settle(&mut p, &mut cx);
    assert_eq!(p.core.display_offset(), (n / 2 + 5).min(n), "one screen towards older lines");
    let thumb = scrollbar::thumb(strip, p.bar, 120).unwrap();
    let below = f64::from(thumb.y1 + 1);
    p.event(InputEvent::Modifiers(Modifiers { shift: true, ..Modifiers::default() }), &mut cx);
    p.event(InputEvent::PointerButton { x, y: below, button: LEFT, pressed: true }, &mut cx);
    p.event(InputEvent::PointerButton { x, y: below, button: LEFT, pressed: false }, &mut cx);
    p.event(InputEvent::Modifiers(Modifiers::default()), &mut cx);
    settle(&mut p, &mut cx);
    assert_eq!(p.core.display_offset(), (n / 2 + 5).min(n) - 5);
    assert!(sent(&mut p).is_empty());
}

const MIDDLE: u32 = 0x112;

#[test]
fn a_left_press_on_the_trough_warps_the_slider_there_and_a_move_drags_it_on() {
    let (mut p, mut cx) = live(20, 5, 0);
    history(&mut p, &mut cx);
    let n = p.core.history_len();
    let strip = scrollbar::strip(p.rect, 120);
    let thumb = scrollbar::thumb(strip, p.bar, 120).unwrap();
    let (lane_top, lane_bottom) = (strip.y0 + 3, strip.y1 - 3);
    let travel = (lane_bottom - lane_top) - thumb.height();
    // the view stands at the bottom; a press at the middle of the lane brings the slider's middle there: half the history
    let x = f64::from(thumb.x0 + 2);
    let middle = f64::from(lane_top) + f64::from(lane_bottom - lane_top) / 2.0;
    p.event(InputEvent::PointerButton { x, y: middle, button: LEFT, pressed: true }, &mut cx);
    settle(&mut p, &mut cx);
    assert_eq!(p.core.display_offset(), n - (n as f64 / 2.0).round() as usize);
    let warped = scrollbar::thumb(strip, p.bar, 120).unwrap();
    assert!((f64::from(warped.y0 + warped.y1) / 2.0 - middle).abs() <= 1.0, "the slider's middle is under the press: {warped:?}");
    assert!(p.bar.hot, "the warped slider is held like a dragged one");
    // the button is still down: moving to the top of the lane drags the slider to the oldest line
    p.event(InputEvent::PointerMove { x, y: middle - f64::from(travel) }, &mut cx);
    settle(&mut p, &mut cx);
    assert_eq!(p.core.display_offset(), n);
    p.event(InputEvent::PointerButton { x, y: middle - f64::from(travel), button: LEFT, pressed: false }, &mut cx);
    // after the release a move drags nothing
    p.event(InputEvent::PointerMove { x, y: f64::from(lane_bottom) }, &mut cx);
    settle(&mut p, &mut cx);
    assert_eq!(p.core.display_offset(), n);
    // a press near the bottom end holds the slider inside the lane: the newest lines
    p.event(InputEvent::PointerButton { x, y: f64::from(lane_bottom - 1), button: LEFT, pressed: true }, &mut cx);
    p.event(InputEvent::PointerButton { x, y: f64::from(lane_bottom - 1), button: LEFT, pressed: false }, &mut cx);
    settle(&mut p, &mut cx);
    assert_eq!(p.core.display_offset(), 0);
    // the right button on the trough does nothing
    p.event(InputEvent::PointerButton { x, y: middle, button: 0x111, pressed: true }, &mut cx);
    p.event(InputEvent::PointerButton { x, y: middle, button: 0x111, pressed: false }, &mut cx);
    settle(&mut p, &mut cx);
    assert_eq!(p.core.display_offset(), 0);
    assert!(!p.core.has_selection() && sent(&mut p).is_empty(), "the bar neither selects nor reports to the program");
}

#[test]
fn only_a_change_of_the_history_or_the_view_marks_the_bar_and_only_the_bar() {
    let (mut p, mut cx) = live(20, 5, 2);
    let strip = scrollbar::strip(p.rect, 120);
    cx.take_marks(whole());
    out(&mut p, &mut cx, b"ab");
    let marks = cx.take_marks(whole());
    assert!(!marks.is_empty(), "the cells are drawn");
    assert!(marks.iter().all(|r| r.intersect(strip).empty()), "output without new history leaves the bar: {marks:?}");
    out(&mut p, &mut cx, b"\r\n\r\n\r\n\r\n\r\nend");
    assert_eq!(p.bar.history, p.core.history_len());
    assert!(p.bar.history > 0);
    let marks = cx.take_marks(whole());
    assert!(marks.contains(&strip), "the grown history marks the bar: {marks:?}");
    assert!(marks.iter().filter(|r| **r != strip).all(|r| r.x1 <= p.image.width() as i32), "and the cells, nothing else");
}

#[test]
fn output_keeps_a_scrolled_view_and_typing_brings_it_back_down() {
    let (mut p, mut cx) = live(20, 5, 0);
    history(&mut p, &mut cx);
    p.scroll_view(3);
    settle(&mut p, &mut cx);
    let top = p.core.row_text(0);
    out(&mut p, &mut cx, b"more\r\neven more\r\n");
    assert!(p.core.display_offset() >= 3, "scroll_on_output false: the view is not sent to the bottom");
    assert_eq!(p.core.row_text(0), top, "the lines on screen stay where they were");
    p.event(key_event(u32::from('x'), false, false, Some("x")), &mut cx);
    assert_eq!(p.core.display_offset(), 0, "scroll_on_keystroke true: typing goes back to the bottom");
    assert_eq!(inputs(&mut p), vec![b"x".to_vec()]);
}

#[test]
fn bold_text_keeps_its_colour() {
    let (mut p, mut cx) = live(20, 5, 0);
    out(&mut p, &mut cx, b"\x1b[1;31mR\x1b[0m\x1b[1mD\x1b[0m\x1b[31mr");
    let row = p.core.row(0);
    assert!(row[0].bold && row[1].bold && !row[2].bold);
    assert_eq!(row[0].fg, palette::ANSI[1], "bold red stays red, not bright red");
    assert_eq!(row[2].fg, palette::ANSI[1]);
    assert_eq!(row[1].fg, palette::FG, "bold in the default colour stays the default colour");
}

#[test]
fn the_bell_does_nothing() {
    let (mut p, mut cx) = live(20, 5, 0);
    out(&mut p, &mut cx, b"x");
    let before = p.image.data.clone();
    cx = Cx::default();
    p.inbox.borrow_mut().push_back((p.generation, ConnEvent::Message(Message::Output(b"\x07".to_vec()))));
    p.wake(&mut cx);
    assert!(cx.take_marks(whole()).is_empty(), "no flash");
    assert_eq!(cx.take_deadline(), None);
    assert_eq!(cx.take_timer(), None);
    assert!(cx.take_copies().is_empty() && cx.take_pastes().is_empty());
    assert_eq!(cx.take_hide_pointer(), None);
    assert!(!cx.take_quit());
    assert!(sent(&mut p).is_empty());
    assert!(p.local.launched.is_empty(), "no sound player, no helper");
    assert_eq!(p.state, PaneState::Live);
    assert!(p.image.data == before);
}

#[test]
fn typing_asks_to_hide_the_pointer_over_the_cells_and_modifiers_and_chords_do_not() {
    let (mut p, mut cx) = live(20, 5, 0);
    let cells = Rect::new(p.rect.x0, p.rect.y0, scrollbar::strip(p.rect, 120).x0, p.rect.y1);
    p.event(key_event(u32::from('a'), false, false, Some("a")), &mut cx);
    assert_eq!(cx.take_hide_pointer(), Some(cells));
    p.event(key_event(0xffe3, false, false, None), &mut cx);
    assert_eq!(cx.take_hide_pointer(), None, "Control alone");
    p.event(key_event(0xffe1, false, false, None), &mut cx);
    assert_eq!(cx.take_hide_pointer(), None, "Shift alone");
    p.event(key_event(0xff52, true, true, None), &mut cx);
    assert_eq!(cx.take_hide_pointer(), None, "a chord of the hub (Ctrl+Shift+Up) is not typing");
    p.event(InputEvent::Commit("ж".into()), &mut cx);
    assert_eq!(cx.take_hide_pointer(), Some(cells), "text of the input method is typing");
    // moving the pointer asks nothing of the node: the window shows the pointer on any move by itself
    p.event(InputEvent::PointerMove { x: 3.0, y: 3.0 }, &mut cx);
    assert_eq!(cx.take_hide_pointer(), None);
}

#[test]
fn moves_and_presses_on_the_bar_are_not_the_programs() {
    let (mut p, mut cx) = live(20, 5, 0);
    out(&mut p, &mut cx, b"\x1b[?1000h\x1b[?1003h");
    let strip = scrollbar::strip(p.rect, 120);
    let (x, y) = (f64::from(strip.x0 + 5), 10.0);
    p.event(InputEvent::PointerMove { x, y }, &mut cx);
    p.event(InputEvent::PointerButton { x, y, button: LEFT, pressed: true }, &mut cx);
    p.event(InputEvent::PointerButton { x, y, button: LEFT, pressed: false }, &mut cx);
    assert!(inputs(&mut p).is_empty());
    // over the cells the program has its mouse
    p.event(InputEvent::PointerMove { x: 3.0, y: 3.0 }, &mut cx);
    assert!(!inputs(&mut p).is_empty());
}
