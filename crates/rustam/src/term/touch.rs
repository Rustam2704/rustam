//! The fingers on the terminal. Each finger is its own gesture, by its id: a short touch is a click of the left button
//! (and the window's sign to give the terminal the keyboard, `take_tapped`); a finger that leaves the slop scrolls the
//! history (or, when the program has the mouse or the alternate screen, sends it the steps of the wheel) — one finger
//! at a time, the first that began — and its lift starts a glide that runs on the frame clock (`Pane::tick`); a finger
//! that stands for half a second on text selects the word there, its drag carries the selection by words (past the
//! top or the bottom edge the history scrolls on by the frame while it stands there), and its lift opens the
//! terminal's menu over the selection; on a blank cell it opens the menu at once, as before. A finger standing still
//! (the thumb that holds the tablet) takes nothing from another one. The speed and the glide are `kinetic`'s; this file
//! owns only the fingers' state and the translation to lines.
//! A touch that comes down while a glide still visibly moves (`Fling::moving_at`) only stops it: its lift is no click.
//! The touch-down itself takes nothing: the window gives the terminal the keyboard on a tap only, so a scroll leaves
//! the keyboard in the field that has it (an answer of Questions, the draft).

use std::time::{Duration, Instant};

use rustam_tree::RectPx;

use super::behave::BTN_LEFT;
use super::input::{WheelPlan, wheel_plan};
use super::Pane;
use crate::app::{Board, Cx};
use crate::kinetic::{Fling, Tracker};
use crate::wl::input::TouchPhase;

/// A finger that moved further than this (logical points) from where it came down is scrolling, not clicking.
const SCROLL_SLOP: f64 = 8.0;
/// A touch that ends sooner than this (ms), without scrolling, is a click.
const TAP_MS: u32 = 500;
/// A finger that stands this long without leaving the slop holds: on text it selects the word, on a blank cell it asks
/// for the context menu (the original's `long_press`, `context.rs:24`); on the rows of the lists (`ui/touch.rs`), the
/// row's menu.
pub const LONG_PRESS: Duration = Duration::from_millis(500);
/// The time between two steps of the scroll while the selecting finger stands above or below the view: one frame of
/// 60 Hz, as the reader's drag past its edge (`ui/reader/select.rs`, `EDGE_STEP`, after GTK's text view).
const EDGE_STEP: Duration = Duration::from_millis(16);

/// What a finger does, decided once on its way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gesture {
    /// Within the slop, waiting: its lift is a tap, its long touch a hold.
    Pending,
    /// It left the slop first: it moves the view (or gives the program the wheel).
    Scroll,
    /// It holds the selection it made: its moves carry the selection's end, its lift opens the menu over it.
    Select,
    /// The rest of its life does nothing: it left the slop while another finger scrolled or selected, its long touch
    /// opened the menu, or another finger's selection was going when it held.
    Idle,
}

struct Finger {
    id: i32,
    /// Where it came down, in points of the window, and the compositor's time then.
    down: (f64, f64),
    down_ms: u32,
    /// The vertical position (points) up to which the movement is already turned into lines.
    last_y: f64,
    gesture: Gesture,
    /// When the long touch is due (the loop's clock); `None` once the finger left the slop or held.
    long_due: Option<Instant>,
    /// It came down while a glide still moved: it stopped the view, and its lift is no click.
    stopped: bool,
    tracker: Tracker,
}

/// What the node keeps of touch between events.
#[derive(Default)]
pub(super) struct Touch {
    /// The fingers down on the terminal, in the order they came down.
    fingers: Vec<Finger>,
    /// The glide after a lift; the node asks for a tick for as long as it runs.
    pub(super) fling: Option<Fling>,
    /// The distance of the glide already turned into lines, in device pixels.
    applied_px: f64,
    /// Movement that has not made a whole line yet (device pixels, towards older lines positive).
    rest_px: f64,
    /// Where the scrolling finger stands, in device pixels: the point of the mouse reports.
    at: (f64, f64),
    /// The selecting finger stands above or below the view: its device point and when the view scrolls on next.
    edge: Option<((f64, f64), Instant)>,
    /// The scroll past the edge that has not made a whole line yet (device pixels, towards older lines positive).
    edge_rest: f64,
    /// The last call's event was a tap (`take_tapped`).
    tapped: bool,
}

impl Touch {
    /// Add a movement; the whole lines in it come out, the rest stays.
    fn take_lines(&mut self, delta_px: f64, cell_h: u32) -> i32 {
        self.rest_px += delta_px;
        let h = f64::from(cell_h.max(1));
        let lines = (self.rest_px / h).trunc();
        self.rest_px -= lines * h;
        lines as i32
    }
    fn finger(&mut self, id: i32) -> Option<&mut Finger> {
        self.fingers.iter_mut().find(|f| f.id == id)
    }
    /// Another finger than `id` scrolls or selects: one view, one selection.
    fn busy_but(&self, id: i32) -> bool {
        self.fingers.iter().any(|f| f.id != id && matches!(f.gesture, Gesture::Scroll | Gesture::Select))
    }
}

impl Pane {
    /// Any other input ends a glide: the finger's own, the wheel, a key, a button.
    pub(super) fn stop_fling(&mut self) {
        self.touch.fling = None;
    }
    /// The next tick of the running glide (the one `fling_step` asks for), `None` without a glide.
    pub(super) fn glide_due(&self) -> Option<Instant> {
        self.touch.fling.as_ref().map(|fling| self.next_glide_tick(fling))
    }

    /// The event just given to the node was a finger's tap (the click went to the program): the window gives the
    /// terminal the keyboard, as for a press of the button inside it. A touch-down, a scroll, a hold and a touch that
    /// stopped a glide do not move the keyboard. Taken once.
    pub fn take_tapped(&mut self) -> bool {
        std::mem::take(&mut self.touch.tapped)
    }

    /// How far the view is scrolled back into the history (lines): for a window's test.
    #[cfg(test)]
    pub fn view_offset(&self) -> usize {
        self.core.display_offset()
    }

    pub(super) fn touch_event(&mut self, id: i32, phase: TouchPhase, x: f64, y: f64, time_ms: u32, cx: &mut Cx) {
        self.touch.tapped = false;
        match phase {
            TouchPhase::Down => {
                if self.touch.finger(id).is_some() {
                    return;
                }
                let stopped = self.touch.fling.is_some_and(|fling| fling.moving_at(cx.now()));
                self.stop_fling();
                // A new finger is the one acting: the long touch the others still wait for is theirs no more (a thumb
                // resting on the screen does not open a menu under the hand that works).
                for other in &mut self.touch.fingers {
                    other.long_due = None;
                }
                let mut tracker = Tracker::new();
                tracker.push(time_ms, y);
                let long_due = Some(cx.now() + LONG_PRESS);
                self.touch.fingers.push(Finger { id, down: (x, y), down_ms: time_ms, last_y: y, gesture: Gesture::Pending, long_due, stopped, tracker });
                self.request_timer(cx);
            }
            TouchPhase::Move => self.finger_move(id, (x, y), time_ms, cx),
            TouchPhase::Up => {
                let Some(at) = self.touch.fingers.iter().position(|f| f.id == id) else { return };
                let finger = self.touch.fingers.remove(at);
                match finger.gesture {
                    Gesture::Scroll => {
                        let now = cx.now();
                        self.touch.fling = Fling::start(finger.tracker.velocity(time_ms), now);
                        if let Some(fling) = self.touch.fling {
                            cx.request_tick_at(self.next_glide_tick(&fling));
                        }
                    }
                    Gesture::Select => self.selection_lift((x, y), finger.down, cx),
                    Gesture::Pending if !finger.stopped && time_ms.wrapping_sub(finger.down_ms) < TAP_MS => {
                        self.tap(finger.down, cx);
                        self.touch.tapped = true;
                    }
                    Gesture::Pending | Gesture::Idle => {}
                }
            }
            TouchPhase::Cancel => {
                let Some(at) = self.touch.fingers.iter().position(|f| f.id == id) else { return };
                // a cancelled selecting finger leaves its selection as it is, without the menu
                if self.touch.fingers.remove(at).gesture == Gesture::Select {
                    self.touch.edge = None;
                }
                if !self.touch.fingers.iter().any(|f| f.gesture == Gesture::Scroll) {
                    self.touch.rest_px = 0.0;
                }
            }
        }
    }

    fn finger_move(&mut self, id: i32, (x, y): (f64, f64), time_ms: u32, cx: &mut Cx) {
        let busy = self.touch.busy_but(id);
        let Some(finger) = self.touch.finger(id) else { return };
        finger.tracker.push(time_ms, y);
        let mut began = false;
        if finger.gesture == Gesture::Pending && (x - finger.down.0).hypot(y - finger.down.1) > SCROLL_SLOP {
            finger.long_due = None;
            finger.gesture = if busy { Gesture::Idle } else { Gesture::Scroll };
            began = finger.gesture == Gesture::Scroll;
        }
        match finger.gesture {
            Gesture::Scroll => {
                let moved = y - finger.last_y;
                finger.last_y = y;
                if began {
                    self.touch.rest_px = 0.0;
                    self.touch.applied_px = 0.0;
                }
                let at = self.device(x, y);
                self.touch.at = at;
                let delta_px = self.device(0.0, moved).1;
                let lines = self.touch.take_lines(delta_px, self.image.cell_h);
                self.finger_lines(lines, cx);
            }
            Gesture::Select => {
                let at = self.device(x, y);
                self.finger_select(at, cx.now());
                self.request_timer(cx);
            }
            Gesture::Pending | Gesture::Idle => {}
        }
    }

    /// The time of the long touch a finger waits for, or of the next step past the edge.
    pub(super) fn touch_due(&self) -> Option<Instant> {
        let edge = self.touch.edge.map(|(_, due)| due);
        self.touch.fingers.iter().filter_map(|f| f.long_due).chain(edge).min()
    }

    /// The node's timer. The selecting finger that stands past the edge scrolls the view one step further. A finger
    /// whose long touch is due holds, at the point where it came down: on text the word there is selected and the
    /// finger goes on carrying it; on a blank cell (or while another finger's selection goes) the context menu opens
    /// there, as the right button would. Each time is one-shot and the finger's own.
    pub(super) fn touch_timer(&mut self, now: Instant) {
        if let Some((at, due)) = self.touch.edge
            && due <= now
        {
            self.finger_select(at, now);
        }
        while let Some(k) = self.touch.fingers.iter().position(|f| f.long_due.is_some_and(|due| due <= now)) {
            let busy = self.touch.busy_but(self.touch.fingers[k].id);
            let finger = &mut self.touch.fingers[k];
            finger.long_due = None;
            let down = finger.down;
            self.pointer = self.device(down.0, down.1);
            let selected = !busy && self.select_word_at(self.pointer);
            self.touch.fingers[k].gesture = if selected { Gesture::Select } else { Gesture::Idle };
            if !selected && !busy {
                self.context_menu_placed(None, true);
            }
        }
    }

    /// The selecting finger is at the device point `at` (moved there, or standing there when the next step past the
    /// edge came): the selection's end goes there. Above or below the view, the view scrolls by the distance the finger
    /// is out (in whole lines, the rest kept for the next step) and the next step is due a frame later, for as long as
    /// the history goes on that way; back inside there is no step.
    fn finger_select(&mut self, at: (f64, f64), now: Instant) {
        let top = f64::from(self.rect.y0);
        let bottom = top + f64::from(self.image.height());
        let out = if at.1 < top { at.1 - top } else if at.1 >= bottom { at.1 - bottom + 1.0 } else { 0.0 };
        let mut more = out != 0.0;
        if more {
            // above the view (out < 0) the view goes towards older lines (positive)
            self.touch.edge_rest -= out;
            let h = f64::from(self.image.cell_h.max(1));
            let lines = (self.touch.edge_rest / h).trunc();
            self.touch.edge_rest -= lines * h;
            if lines != 0.0 {
                let before = self.core.display_offset();
                self.scroll_view(lines as i32);
                more = self.core.display_offset() != before;
            }
        } else {
            self.touch.edge_rest = 0.0;
        }
        self.touch.edge = more.then_some((at, now + EDGE_STEP));
        if !more {
            self.touch.edge_rest = 0.0;
        }
        self.select_end_at(at);
    }

    /// The selecting finger lifted at `at` (points): the selection goes to the primary selection, as a drag of the
    /// mouse does, and the terminal's menu opens over it, pointing at it (Copy, Paste, Select all and the path's items
    /// of the word the finger held, `down`). A selection whose end went past the screen has no box on it: the menu then
    /// stands at the lift.
    fn selection_lift(&mut self, at: (f64, f64), down: (f64, f64), cx: &mut Cx) {
        self.touch.edge = None;
        self.touch.edge_rest = 0.0;
        if let Some(text) = self.core.selection_text() {
            cx.copy(Board::Primary, text);
        }
        let over = self.selection_box();
        let point = if over.is_some() { down } else { at };
        self.pointer = self.device(point.0, point.1);
        self.context_menu_placed(over, true);
    }

    /// The selection's box on screen (device pixels of the window) and the middle of its top edge, where the menu over
    /// it is anchored; `None` without a selection or when an end of it is off the screen.
    fn selection_box(&self) -> Option<((i32, i32), RectPx)> {
        let ((r0, c0), (r1, c1)) = self.core.selection_span()?;
        let (cw, ch) = (self.image.cell_w as i32, self.image.cell_h as i32);
        let (from, to) = if r0 == r1 { (i32::from(c0), i32::from(c1) + 1) } else { (0, i32::from(self.image.cols)) };
        let (x, y) = (self.rect.x0 + from * cw, self.rect.y0 + i32::from(r0) * ch);
        let rect = RectPx { x, y, w: (to - from) * cw, h: (i32::from(r1) - i32::from(r0) + 1) * ch };
        Some(((rect.x + rect.w / 2, rect.y), rect))
    }

    /// A short touch: the press and the release of the left button, no modifiers, at the point of the touch.
    fn tap(&mut self, at: (f64, f64), cx: &mut Cx) {
        let held = std::mem::take(&mut self.mods);
        self.pointer = self.device(at.0, at.1);
        self.button_event(at.0, at.1, BTN_LEFT, true, cx);
        self.button_event(at.0, at.1, BTN_LEFT, false, cx);
        self.mods = held;
    }

    /// Move the view by `lines` (positive = towards older lines), or give the program the same number of wheel
    /// steps when it has the mouse or the alternate screen. `false`: the history ended before the lines did.
    fn finger_lines(&mut self, lines: i32, cx: &mut Cx) -> bool {
        if lines == 0 {
            return true;
        }
        let modes = self.core.modes();
        match wheel_plan(&modes, self.mods.shift, -lines) {
            WheelPlan::History(_) => {
                let before = self.core.display_offset();
                self.scroll_view(lines);
                self.core.display_offset().abs_diff(before) >= lines.unsigned_abs() as usize
            }
            plan => {
                self.report_plan(plan, &modes, self.touch.at, cx);
                true
            }
        }
    }

    /// When the glide's next tick is due: the moment the next whole line has come (the inverse of the glide's offset),
    /// or its end if it stops before that line. A tick between lines would move nothing, mark nothing and commit
    /// nothing, so it is never asked for: a glide takes at most one tick per line and one for its end.
    fn next_glide_tick(&self, fling: &Fling) -> Instant {
        let end = fling.done_at();
        let points_per_px = 1.0 / self.device(0.0, 1.0).1;
        if !points_per_px.is_finite() {
            return end;
        }
        // movement towards older lines is positive, as the glide's offset; the rest already counts towards the line
        let line = f64::from(self.image.cell_h.max(1)) * fling.total().signum();
        let next_px = self.touch.applied_px + line - self.touch.rest_px;
        fling.reach(next_px * points_per_px).map_or(end, |at| at.min(end))
    }

    /// One frame of the glide: the distance by `now`, less what was applied, in lines. Asks for the next tick while
    /// the glide runs and the history has not ended.
    pub(super) fn fling_step(&mut self, now: Instant, cx: &mut Cx) {
        let Some(fling) = self.touch.fling else { return };
        let target_px = self.device(0.0, fling.offset(now)).1;
        let delta_px = target_px - self.touch.applied_px;
        self.touch.applied_px = target_px;
        let lines = self.touch.take_lines(delta_px, self.image.cell_h);
        let more = self.finger_lines(lines, cx);
        if more && !fling.done(now) {
            cx.request_tick_at(self.next_glide_tick(&fling));
        } else {
            self.touch.fling = None;
            self.touch.rest_px = 0.0;
        }
    }
}
