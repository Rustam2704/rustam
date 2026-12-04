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
        activity: None, cols: None,
        rows: None,
        build: None,
        claude: None,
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
    let len = ((lane.1 - lane.0) as usize * 5 / (n + 5)).max(32) as i32;
    assert_eq!((thumb.y0, thumb.y1), (lane.1 - len, lane.1), "at the bottom, screen / (history + screen) long");
    p.scroll_view(3);
    settle(&mut p, &mut cx);
    assert_eq!(p.bar.offset, 3);
    // the alternate screen has no history: the slider fills the lane, as VTE's (the strip is never an empty trough)
    out(&mut p, &mut cx, b"\x1b[?1049h");
    assert!(p.bar.alt);
    assert_eq!(scrollbar::thumb(strip, p.bar, 120).map(|t| (t.y0, t.y1)), Some(lane));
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
    let slider = |p: &Pane| scrollbar::thumb(strip, p.bar, 120).unwrap();
    // the whole lane before, its bottom now: the old place holds the new one
    let old = scrollbar::thumb(strip, scrollbar::View { history: 0, ..p.bar }, 120).unwrap();
    assert_eq!(old.intersect(slider(&p)), slider(&p));
    assert!(marks.contains(&old), "the grown history marks the slider's old and new place: {marks:?}");
    let bar_marks = |marks: &[Rect]| marks.iter().filter(|r| !r.intersect(strip).empty()).copied().collect::<Vec<_>>();
    assert_eq!(bar_marks(&marks).len(), 1, "and nothing else of the bar: {marks:?}");
    assert!(marks.iter().filter(|r| r.intersect(strip).empty()).all(|r| r.x1 <= p.image.width() as i32), "and the cells");
}

#[test]
fn moving_the_slider_marks_only_its_old_and_its_new_place() {
    let (mut p, mut cx) = live(20, 5, 2);
    let strip = scrollbar::strip(p.rect, 120);
    history(&mut p, &mut cx);
    let n = p.core.history_len();
    let slider = |p: &Pane| scrollbar::thumb(strip, p.bar, 120).unwrap();
    let bar_marks = |cx: &mut Cx| cx.take_marks(whole()).into_iter().filter(|r| !r.intersect(strip).empty()).collect::<Vec<_>>();
    bar_marks(&mut cx);
    // a short scroll: the two places overlap, one rectangle over both
    let old = slider(&p);
    p.scroll_view(3);
    settle(&mut p, &mut cx);
    let new = slider(&p);
    assert_ne!(old, new);
    assert!(old.intersect(new).area() > 0, "{old:?} {new:?}");
    assert_eq!(bar_marks(&mut cx), vec![Rect::new(old.x0, old.y0.min(new.y0), old.x1, old.y1.max(new.y1))]);
    // to the oldest line: two places far apart, each alone, the trough between them left as it is
    let old = new;
    p.scroll_view(n as i32);
    settle(&mut p, &mut cx);
    let new = slider(&p);
    assert!(new.y1 < old.y0, "{old:?} {new:?}");
    let mut got = bar_marks(&mut cx);
    got.sort_by_key(|r| r.y0);
    assert_eq!(got, vec![new, old]);
    // the pointer onto the slider and off it: only the slider, for its colour
    let mid = f64::from(new.y0 + new.y1) / 2.0;
    p.pointer = (f64::from(new.x0 + 1), mid);
    p.bar_motion(&mut cx);
    assert!(p.bar.hot);
    assert_eq!(bar_marks(&mut cx), vec![new]);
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
    assert_eq!(row[0].fg, rustam_style::Role::ansi(1).rgb(), "bold red stays red, not bright red");
    assert_eq!(row[2].fg, rustam_style::Role::ansi(1).rgb());
    assert_eq!(row[1].fg, rustam_style::Role::TermText.rgb(), "bold in the default colour stays the default colour");
}

#[test]
fn the_bell_does_nothing() {
    let (mut p, mut cx) = live(20, 5, 0);
    out(&mut p, &mut cx, b"x");
    let before = p.image.in_order();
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
    assert!(p.local.jobs.is_empty(), "no sound player, no helper");
    assert_eq!(p.state, PaneState::Live);
    assert!(p.image.in_order() == before);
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

use crate::app::Board;
use rustam_tree::Cursor;

#[test]
fn the_pointer_is_the_text_bar_the_arrow_while_the_program_has_the_mouse_and_over_the_bar_and_a_hand_on_a_link() {
    let (mut p, mut cx) = live(20, 5, 0);
    p.event(InputEvent::PointerEnter { x: 3.0, y: 3.0 }, &mut cx);
    assert_eq!(cx.take_cursor(), Some(Cursor::Text), "VTE's default cursor: the text bar");
    // the program turns mouse tracking on under a resting pointer: VTE's "mousing" cursor, the arrow, at once
    out(&mut p, &mut cx, b"\x1b[?1000h");
    assert_eq!(cx.take_cursor(), Some(Cursor::Arrow));
    out(&mut p, &mut cx, b"x");
    assert_eq!(cx.take_cursor(), None, "no change, nothing said");
    p.event(InputEvent::PointerMove { x: 4.0, y: 3.0 }, &mut cx);
    assert_eq!(cx.take_cursor(), Some(Cursor::Arrow), "a move names it again after the window's text bar");
    out(&mut p, &mut cx, b"\x1b[?1000l");
    assert_eq!(cx.take_cursor(), Some(Cursor::Text));
    // the scrollbar is not VTE: the arrow
    let strip = scrollbar::strip(p.rect, 120);
    p.event(InputEvent::PointerMove { x: f64::from(strip.x0 + 5), y: 10.0 }, &mut cx);
    assert_eq!(cx.take_cursor(), Some(Cursor::Arrow));
    // an OSC 8 link under the pointer: the hand, with or without the program's mouse
    out(&mut p, &mut cx, b"\x1b[H\x1b]8;;https://example.org/\x1b\\link\x1b]8;;\x1b\\");
    p.event(InputEvent::PointerMove { x: 3.0, y: 3.0 }, &mut cx);
    assert_eq!(cx.take_cursor(), Some(Cursor::Hand));
    // gone from the node, it names nothing whatever the program does
    p.event(InputEvent::PointerLeave, &mut cx);
    out(&mut p, &mut cx, b"\x1b[H\x1b[2J\x1b[?1000h");
    assert_eq!(cx.take_cursor(), None);
}

#[test]
fn the_pointer_leaving_lets_go_of_the_slider_and_of_a_selection_drag_which_stays_and_goes_to_primary() {
    let (mut p, mut cx) = live(20, 5, 0);
    history(&mut p, &mut cx);
    let n = p.core.history_len();
    let strip = scrollbar::strip(p.rect, 120);
    let thumb = scrollbar::thumb(strip, p.bar, 120).unwrap();
    let (x, y) = (f64::from(thumb.x0 + 2), f64::from(thumb.y0 + 2));
    p.event(InputEvent::PointerButton { x, y, button: LEFT, pressed: true }, &mut cx);
    p.event(InputEvent::PointerLeave, &mut cx);
    assert!(p.bar_drag.is_none() && p.bar_pressed.is_none() && !p.bar.hot, "the slider is let go");
    p.event(InputEvent::PointerEnter { x, y: 0.0 }, &mut cx);
    settle(&mut p, &mut cx);
    assert_eq!(p.core.display_offset(), 0, "a move after the leave drags nothing");
    assert!(n > 0);
    // a selection dragged over the cells, then the pointer leaves with the button down
    let cw = f64::from(p.image.cell_w);
    p.event(InputEvent::PointerButton { x: 1.0, y: 3.0, button: LEFT, pressed: true }, &mut cx);
    p.event(InputEvent::PointerMove { x: cw * 4.5, y: 3.0 }, &mut cx);
    cx.take_copies();
    p.event(InputEvent::PointerLeave, &mut cx);
    let copies = cx.take_copies();
    assert_eq!(copies.len(), 1, "given to PRIMARY as at a release: {copies:?}");
    assert_eq!(copies[0].0, Board::Primary);
    let selected = p.core.selection_text();
    assert_eq!(selected.as_deref(), Some(copies[0].1.as_str()), "the selection stays");
    p.event(InputEvent::PointerEnter { x: cw * 9.5, y: 3.0 }, &mut cx);
    assert_eq!(p.core.selection_text(), selected, "and a move after the leave does not drag it on");
    assert!(inputs(&mut p).is_empty(), "no click of the input box either");
}

#[test]
fn a_held_trough_pages_again_after_750_ms_and_every_250_ms_until_the_release() {
    let (mut p, _) = live(20, 5, 0);
    let t0 = Instant::now();
    let mut cx = Cx::new(t0);
    history(&mut p, &mut cx);
    history(&mut p, &mut cx);
    let strip = scrollbar::strip(p.rect, 120);
    let thumb = scrollbar::thumb(strip, p.bar, 120).unwrap();
    let (x, above) = (f64::from(thumb.x0 + 2), f64::from(thumb.y0 - 1));
    cx.take_timer();
    p.event(InputEvent::PointerButton { x, y: above, button: MIDDLE, pressed: true }, &mut cx);
    assert_eq!(p.core.display_offset(), 5, "a screen at the press");
    let ms = |n| t0 + std::time::Duration::from_millis(n);
    assert_eq!(cx.take_timer(), Some(ms(750)), "GTK: TIMEOUT_INITIAL 500, then the 250 ms timer's first run");
    p.timer(ms(600), &mut cx);
    assert_eq!(p.core.display_offset(), 5, "not yet");
    assert_eq!(cx.take_timer(), Some(ms(750)));
    p.timer(ms(750), &mut cx);
    assert_eq!(p.core.display_offset(), 10);
    assert_eq!(cx.take_timer(), Some(ms(1000)));
    p.timer(ms(1000), &mut cx);
    assert_eq!(p.core.display_offset(), 15, "the direction stays the press's, older lines");
    assert_eq!(p.due(), Some(ms(1250)), "the node's term, as its host reads it");
    p.event(InputEvent::PointerButton { x, y: above, button: MIDDLE, pressed: false }, &mut cx);
    assert_eq!(p.due(), None, "the release drops the term");
    cx.take_timer();
    p.timer(ms(1250), &mut cx);
    assert_eq!(p.core.display_offset(), 15, "released: no more pages");
    assert_eq!(cx.take_timer(), None, "and no term asked for");
    // the pointer leaving ends the paging as the release does
    let thumb = scrollbar::thumb(strip, p.bar, 120).unwrap();
    let below = f64::from(thumb.y1 + 1);
    p.event(InputEvent::PointerButton { x, y: below, button: MIDDLE, pressed: true }, &mut cx);
    assert_eq!(p.core.display_offset(), 10);
    p.event(InputEvent::PointerLeave, &mut cx);
    cx.take_timer();
    p.timer(ms(2000), &mut cx);
    assert_eq!(p.core.display_offset(), 10);
    assert_eq!(cx.take_timer(), None);
}
