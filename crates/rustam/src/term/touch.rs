//! The finger on the terminal: one finger scrolls the history (or, when the program has the mouse or the alternate
//! screen, sends it the steps of the wheel), a short touch is a click of the left button, a lift after scrolling
//! starts a glide that runs on the frame clock (`Pane::tick`). The speed and the glide are `kinetic`'s; this file
//! owns only the finger's state and the translation to lines.
//! The old hub's rule (terminal.rs :69-86) is kept: a touch gives the terminal focus (the window does that) and
//! never reaches a mouse selection of its own.

use std::time::{Duration, Instant};

use super::behave::BTN_LEFT;
use super::input::{WheelPlan, wheel_plan};
use super::Pane;
use crate::app::Cx;
use crate::kinetic::{Fling, Tracker};
use crate::wl::input::TouchPhase;

/// A finger that moved further than this (logical points) from where it came down is scrolling, not clicking.
const SCROLL_SLOP: f64 = 8.0;
/// A touch that ends sooner than this (ms), without scrolling, is a click.
const TAP_MS: u32 = 500;
/// A finger that stands this long without leaving the slop asks for the context menu: in the terminal (the original's
/// `long_press`, `context.rs:24`) and on the rows of the lists (`ui/touch.rs`).
pub const LONG_PRESS: Duration = Duration::from_millis(500);

struct Finger {
    id: i32,
    /// Where it came down, in points of the window, and the compositor's time then.
    down: (f64, f64),
    down_ms: u32,
    /// The vertical position (points) up to which the movement is already turned into lines.
    last_y: f64,
    scrolling: bool,
    /// When the long touch is due (the loop's clock); `None` once the finger scrolls or the menu was asked for.
    long_due: Option<Instant>,
    /// The long touch fired: the rest of this finger's life is neither a scroll nor a click.
    long_done: bool,
    tracker: Tracker,
}

/// What the node keeps of touch between events.
#[derive(Default)]
pub(super) struct Touch {
    finger: Option<Finger>,
    /// The glide after a lift; the node asks for a tick for as long as it runs.
    pub(super) fling: Option<Fling>,
    /// The distance of the glide already turned into lines, in device pixels.
    applied_px: f64,
    /// Movement that has not made a whole line yet (device pixels, towards older lines positive).
    rest_px: f64,
    /// Where the last finger stood, in device pixels: the point of the mouse reports.
    at: (f64, f64),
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

    pub(super) fn touch_event(&mut self, id: i32, phase: TouchPhase, x: f64, y: f64, time_ms: u32, cx: &mut Cx) {
        match phase {
            TouchPhase::Down => {
                // the first finger only; a second one is ignored from its Down to its Up
                if self.touch.finger.is_some() {
                    return;
                }
                self.stop_fling();
                let mut tracker = Tracker::new();
                tracker.push(time_ms, y);
                let long_due = Some(cx.now() + LONG_PRESS);
                self.touch.finger =
                    Some(Finger { id, down: (x, y), down_ms: time_ms, last_y: y, scrolling: false, long_due, long_done: false, tracker });
                self.touch.applied_px = 0.0;
                self.touch.rest_px = 0.0;
                self.touch.at = self.device(x, y);
                self.request_timer(cx);
            }
            TouchPhase::Move => {
                let Some(finger) = self.touch.finger.as_mut().filter(|f| f.id == id) else { return };
                finger.tracker.push(time_ms, y);
                if finger.long_done {
                    return;
                }
                if !finger.scrolling {
                    let (dx, dy) = (x - finger.down.0, y - finger.down.1);
                    finger.scrolling = dx.hypot(dy) > SCROLL_SLOP;
                    if finger.scrolling {
                        finger.long_due = None;
                    }
                }
                if !finger.scrolling {
                    return;
                }
                let moved = y - finger.last_y;
                finger.last_y = y;
                let at = self.device(x, y);
                self.touch.at = at;
                let delta_px = self.device(0.0, moved).1;
                let lines = self.touch.take_lines(delta_px, self.image.cell_h);
                self.finger_lines(lines, cx);
            }
            TouchPhase::Up => {
                if self.touch.finger.as_ref().is_none_or(|f| f.id != id) {
                    return;
                }
                let Some(finger) = self.touch.finger.take() else { return };
                if finger.long_done {
                    return;
                }
                if finger.scrolling {
                    let now = cx.now();
                    self.touch.fling = Fling::start(finger.tracker.velocity(time_ms), now);
                    if let Some(fling) = self.touch.fling {
                        cx.request_tick_at(self.next_glide_tick(&fling));
                    }
                } else if time_ms.wrapping_sub(finger.down_ms) < TAP_MS {
                    self.tap(finger.down, cx);
                }
            }
            TouchPhase::Cancel => {
                if self.touch.finger.as_ref().is_some_and(|f| f.id == id) {
                    self.touch.finger = None;
                    self.touch.rest_px = 0.0;
                }
            }
        }
    }

    /// The time of the long touch, if a finger waits for it.
    pub(super) fn touch_due(&self) -> Option<Instant> {
        self.touch.finger.as_ref().and_then(|f| f.long_due)
    }

    /// The node's timer: when the long touch is due, the finger asks for the context menu at the point where it came
    /// down, as the right button would there. The time is one-shot and the finger's own.
    pub(super) fn touch_timer(&mut self, now: Instant) {
        let Some(finger) = self.touch.finger.as_mut().filter(|f| f.long_due.is_some_and(|due| due <= now)) else { return };
        finger.long_due = None;
        finger.long_done = true;
        let down = finger.down;
        self.pointer = self.device(down.0, down.1);
        self.context_menu();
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
