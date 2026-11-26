//! The finger on the window outside the terminal: one finger scrolls what is under it (the lists, the reader, the
//! overview page, the window of limits — whatever the wheel would scroll at that point), a lift after scrolling starts
//! a glide that runs on the frame clock (`Ui::tick`), a short touch is a click of the left button, a finger that stands
//! still for half a second is a click of the right one (the menu of the row).
//! The owner of all of it is `Touch`, one field of `Ui`: the finger, the glide and the one-shot time of the long touch.
//! The speed and the glide are `kinetic`'s; the click and the menu are the pointer's own route (`event_inner`), so a
//! touch on an open menu, dialog or window of limits is handled as the pointer is. A finger that went down inside the
//! terminal belongs to the terminal (`term/touch.rs`) and never comes here.

use std::time::{Duration, Instant};

use rustam_tree::Action;

use super::Ui;
use crate::app::{Content, Cx};
use crate::kinetic::{Fling, Tracker};
use crate::wl::input::{InputEvent, TouchPhase};

/// A finger that moved further than this (logical points) from where it came down is scrolling, not clicking.
const SLOP: f64 = 8.0;
/// A touch that ends sooner than this (ms), without scrolling, is a click.
const TAP_MS: u32 = 500;
/// A finger that stands this long without leaving the slop asks for the menu of the row.
pub(super) const LONG_PRESS: Duration = crate::term::LONG_PRESS;
const LEFT: u32 = 0x110;
const RIGHT: u32 = 0x111;

struct Finger {
    id: i32,
    /// Where it came down (points of the window) and the compositor's time then.
    down: (f64, f64),
    down_ms: u32,
    /// The last point known (the script's `touch-up` has no point of its own).
    at: (f64, f64),
    /// The vertical position (points) up to which the movement is already scrolled.
    last_y: f64,
    scrolling: bool,
    /// When the long touch is due; `None` once the finger scrolls, or the menu was asked for.
    long_due: Option<Instant>,
    /// The long touch fired: the rest of this finger's life does nothing.
    long_done: bool,
    /// It came down on a divider of the columns: the whole life of this finger is the pointer's press, moves and
    /// release there (the width changes by the pointer's own drag, and is written when the finger lifts).
    divider: bool,
    tracker: Tracker,
}

/// The glide after a lift: the point that was under the finger when it came down, and how much of the path is
/// already scrolled (points).
#[derive(Clone, Copy)]
struct Glide {
    fling: Fling,
    at: (f64, f64),
    applied: f64,
}

/// What the window keeps of the finger between events.
#[derive(Default)]
pub(super) struct Touch {
    finger: Option<Finger>,
    glide: Option<Glide>,
    /// The part of a movement that has not made a whole device pixel yet.
    rest: f64,
}

impl Touch {
    /// The time of the long touch, if a finger is waiting for it (the fourth consumer of the loop's one slot).
    pub(super) fn due(&self) -> Option<Instant> { self.finger.as_ref().and_then(|f| f.long_due) }
    /// Any other input ends a glide.
    pub(super) fn stop_glide(&mut self) { self.glide = None; self.rest = 0.0; }
}

impl Ui {
    /// The next tick of the running glide (the one `touch_tick` asks for), `None` without a glide: one of the window's
    /// frame ticks (`Ui::ticks`).
    pub(super) fn glide_due(&self) -> Option<Instant> { self.touch.glide.as_ref().map(|glide| self.next_glide_tick(glide)) }
}

/// One report of a finger: which, what it did, where (points of the window) and the compositor's time.
#[derive(Clone, Copy, Debug)]
pub(super) struct Sample { pub(super) id: i32, pub(super) phase: TouchPhase, pub(super) x: f64, pub(super) y: f64, pub(super) time_ms: u32 }

impl Ui {
    /// `now` is the loop's clock (the long touch and the glide run on it); the sample's time is the compositor's.
    pub(super) fn finger_event(&mut self, Sample { id, phase, x, y, time_ms }: Sample, now: Instant, cx: &mut Cx) {
        match phase {
            TouchPhase::Down => {
                // the first finger only; a second one is ignored from its Down to its Up
                if self.touch.finger.is_some() { return; }
                self.touch.stop_glide();
                let mut tracker = Tracker::new();
                tracker.push(time_ms, y);
                let divider = self.on_divider(x, y);
                let due = (!divider).then_some(now + LONG_PRESS);
                self.touch.finger = Some(Finger { id, down: (x, y), down_ms: time_ms, at: (x, y), last_y: y, scrolling: false, long_due: due, long_done: false, divider, tracker });
                if divider {
                    self.event_inner(InputEvent::PointerMove { x, y }, cx);
                    self.event_inner(InputEvent::PointerButton { x, y, button: LEFT, pressed: true }, cx);
                }
            }
            TouchPhase::Move => {
                let Some(finger) = self.touch.finger.as_mut().filter(|f| f.id == id) else { return };
                finger.at = (x, y);
                if finger.divider { self.event_inner(InputEvent::PointerMove { x, y }, cx); return; }
                finger.tracker.push(time_ms, y);
                if finger.long_done { return; }
                if !finger.scrolling {
                    finger.scrolling = (x - finger.down.0).hypot(y - finger.down.1) > SLOP;
                    if finger.scrolling { finger.long_due = None; }
                }
                if !finger.scrolling { return; }
                // the content follows the finger: a finger going up scrolls the wheel's way (down the list)
                let (moved, at) = (y - finger.last_y, finger.down);
                finger.last_y = y;
                self.scroll_points(at, -moved, cx);
            }
            TouchPhase::Up => {
                if self.touch.finger.as_ref().is_none_or(|f| f.id != id) { return; }
                let Some(finger) = self.touch.finger.take() else { return };
                if finger.divider { self.divider_lift(finger.at, cx); return; }
                if finger.long_done { return; }
                if finger.scrolling {
                    if let Some(fling) = Fling::start(-finger.tracker.velocity(time_ms), now) {
                        let glide = Glide { fling, at: finger.down, applied: 0.0 };
                        self.touch.glide = Some(glide);
                        self.touch.rest = 0.0;
                        cx.request_tick_at(self.next_glide_tick(&glide));
                    }
                } else if time_ms.wrapping_sub(finger.down_ms) < TAP_MS {
                    self.pointer_click(finger.down, LEFT, cx);
                }
            }
            TouchPhase::Cancel => {
                if self.touch.finger.as_ref().is_some_and(|f| f.id == id) {
                    // a divider held by a cancelled finger is let go where it was last: the width it reached stays
                    if let Some(finger) = self.touch.finger.take().filter(|f| f.divider) { self.divider_lift(finger.at, cx); }
                    self.touch.rest = 0.0;
                }
            }
        }
    }

    /// A touchpad's scroll ended at `at` with `velocity` (surface px per second, the wheel's sign): the scroll under it glides
    /// on as after a finger's lift (gtkscrolledwindow.c's `scroll_controller_decelerate`), from the speed the touchpad moved
    /// it at (its steps times the wheel's step, `node_host::touchpad_points`). The glide is the one of the fingers: one
    /// owner, one tick at a time, none at rest.
    pub(super) fn wheel_glide(&mut self, at: (f64, f64), velocity: f64, now: Instant, cx: &mut Cx) {
        let step = self.wheel_step.px(&self.settings.look, self.state.scale120, self.pane.as_ref().map(|open| &open.pane));
        let Some(fling) = Fling::start(super::node_host::touchpad_points(velocity, step, self.state.scale120), now) else { return };
        let glide = Glide { fling, at, applied: 0.0 };
        self.touch.glide = Some(glide);
        self.touch.rest = 0.0;
        cx.request_tick_at(self.next_glide_tick(&glide));
    }
    /// One frame of the glide: the distance by `now`, less what was applied. Asks for the next tick while the glide
    /// runs and the list has not ended.
    pub(super) fn touch_tick(&mut self, now: Instant, cx: &mut Cx) {
        let Some(Glide { fling, at, applied }) = self.touch.glide else { return };
        let target = fling.offset(now);
        let glide = Glide { fling, at, applied: target };
        self.touch.glide = Some(glide);
        let moved = self.scroll_points(at, target - applied, cx);
        if moved && !fling.done(now) {
            cx.request_tick_at(self.next_glide_tick(&glide));
        } else {
            self.touch.stop_glide();
        }
    }

    /// The time of the long touch: when it has come the finger asks for the menu of the row under it, as the right
    /// button would. The time is one-shot and the finger's own.
    pub(super) fn touch_timer(&mut self, now: Instant, cx: &mut Cx) {
        let Some(finger) = self.touch.finger.as_mut().filter(|f| f.long_due.is_some_and(|due| due <= now)) else { return };
        finger.long_due = None;
        finger.long_done = true;
        let at = finger.down;
        self.pointer_click(at, RIGHT, cx);
    }

    /// The script's finger (`touch-down`, `touch-move`, `touch-up`): the same route as the real one, the time is the
    /// script clock's. `touch-up` has no point: it is the last one of the finger.
    pub(super) fn script_touch(&mut self, phase: TouchPhase, at: Option<(f64, f64)>, cx: &mut Cx) {
        let (x, y) = at.or_else(|| self.touch.finger.as_ref().map(|f| f.at)).unwrap_or_default();
        let time_ms = u32::try_from(cx.now().saturating_duration_since(self.started).as_millis()).unwrap_or(u32::MAX);
        self.event(InputEvent::Touch { id: 0, phase, x, y, time_ms }, cx);
    }

    /// Scroll by `points` of finger path (positive = the way the wheel's positive step goes) at the point `at`, with
    /// the rest of earlier movement. `false`: the list is at its end and did not move.
    fn scroll_points(&mut self, at: (f64, f64), points: f64, cx: &mut Cx) -> bool {
        let device = points * f64::from(self.state.scale120) / 120.0 + self.touch.rest;
        let whole = device.trunc();
        self.touch.rest = device - whole;
        if whole == 0.0 { return true; }
        let out = self.state.tree.wheel(&self.laid, self.point(at.0, at.1), 0, whole as i32);
        let moved = out.actions.iter().any(|a| matches!(a, Action::Scrolled(..)));
        self.apply(out, cx);
        moved
    }

    /// When the glide's next tick is due: the moment the next whole device pixel has come (the inverse of the glide's
    /// offset), or its end if it stops before. A tick between pixels would scroll nothing and commit nothing (no frame
    /// signal follows), so it is never asked for: at most one tick per pixel and one for the end.
    fn next_glide_tick(&self, glide: &Glide) -> Instant {
        let end = glide.fling.done_at();
        let px_per_point = f64::from(self.state.scale120) / 120.0;
        if px_per_point <= 0.0 {
            return end;
        }
        let next = glide.applied + (glide.fling.total().signum() - self.touch.rest) / px_per_point;
        glide.fling.reach(next).map_or(end, |at| at.min(end))
    }

    /// The point (points of the window) is on one of the dividers of the columns.
    fn on_divider(&self, x: f64, y: f64) -> bool {
        let p = self.point(x, y);
        ["project-divider", "session-divider"].into_iter().filter_map(|k| self.laid.get(rustam_tree::Key::from_text(k)))
            .any(|i| p.x >= i.rect.x && p.x < i.rect.right() && p.y >= i.rect.y && p.y < i.rect.bottom())
    }
    /// The finger on a divider lifts: the pointer's release there (the drag ends and the width is written), and the hover
    /// the finger left is let go.
    fn divider_lift(&mut self, (x, y): (f64, f64), cx: &mut Cx) {
        self.event_inner(InputEvent::PointerButton { x, y, button: LEFT, pressed: false }, cx);
        self.event_inner(InputEvent::PointerLeave, cx);
    }
    /// The press and the release of a button at the point, by the pointer's own route; the hover the touch left is let go.
    fn pointer_click(&mut self, (x, y): (f64, f64), button: u32, cx: &mut Cx) {
        self.event_inner(InputEvent::PointerMove { x, y }, cx);
        self.event_inner(InputEvent::PointerButton { x, y, button, pressed: true }, cx);
        self.event_inner(InputEvent::PointerButton { x, y, button, pressed: false }, cx);
        self.event_inner(InputEvent::PointerLeave, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use crate::app::Size;
    use crate::ui::model::Model;
    use crate::ui::view::{PROJECT_SCROLL, project_key};
    use crate::ui::{Schedule, ScriptAction, UiStats, parse_script};

    fn fresh() -> (Ui, Cx) {
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        (ui, cx)
    }
    fn offset(ui: &Ui) -> i32 { ui.state.tree.scroll.get(&PROJECT_SCROLL).map_or(0, |o| o.y) }
    /// A point inside the project list, well below its top.
    fn spot(ui: &Ui) -> (f64, f64) { let l = ui.laid.get(PROJECT_SCROLL).unwrap().rect; (f64::from(l.x + 20), f64::from(l.y + 300)) }
    fn row_centre(ui: &Ui, n: u64) -> (f64, f64) { let r = ui.laid.get(project_key(n)).unwrap().rect; (f64::from(r.x + r.w / 2), f64::from(r.y + r.h / 2)) }
    fn wheel(ui: &mut Ui, cx: &mut Cx, dy: i32) {
        let (x, y) = spot(ui);
        let out = ui.state.tree.wheel(&ui.laid, ui.point(x, y), 0, dy);
        ui.apply(out, cx);
    }
    /// How far the list scrolls at most; the list is put back at the top.
    fn max_offset(ui: &mut Ui, cx: &mut Cx) -> i32 { wheel(ui, cx, 100_000); let m = offset(ui); wheel(ui, cx, -100_000); m }
    fn finger(ui: &mut Ui, cx: &mut Cx, phase: TouchPhase, (x, y): (f64, f64), ms: u32, now: Instant) { ui.finger_event(Sample { id: 0, phase, x, y, time_ms: ms }, now, cx); }
    /// A finger goes down at `from`, moves up by `step` points every 10 ms `n` times and lifts.
    fn swipe_up(ui: &mut Ui, cx: &mut Cx, from: (f64, f64), step: f64, n: u32, t0: Instant) {
        finger(ui, cx, TouchPhase::Down, from, 0, t0);
        for k in 1..=n { finger(ui, cx, TouchPhase::Move, (from.0, from.1 - step * f64::from(k)), 10 * k, t0); }
        finger(ui, cx, TouchPhase::Up, (from.0, from.1 - step * f64::from(n)), 10 * n, t0);
    }

    #[test]
    fn the_finger_scrolls_the_list_by_as_many_points_as_it_moved() {
        let (mut ui, mut cx) = fresh();
        let (x, y) = spot(&ui);
        let t0 = Instant::now();
        finger(&mut ui, &mut cx, TouchPhase::Down, (x, y), 0, t0);
        finger(&mut ui, &mut cx, TouchPhase::Move, (x, y - 40.0), 100, t0);
        assert_eq!(offset(&ui), 40);
        finger(&mut ui, &mut cx, TouchPhase::Move, (x, y - 100.0), 200, t0);
        assert_eq!(offset(&ui), 100);
        finger(&mut ui, &mut cx, TouchPhase::Move, (x, y - 70.0), 300, t0);
        assert_eq!(offset(&ui), 70, "moving back scrolls back");
        finger(&mut ui, &mut cx, TouchPhase::Up, (x, y - 70.0), 1000, t0);
        assert_eq!(offset(&ui), 70);
        assert!(ui.touch.glide.is_none(), "a finger that stood still before the lift glides nowhere");
    }
    #[test]
    fn a_movement_inside_the_slop_is_not_a_scroll() {
        let (mut ui, mut cx) = fresh();
        let (x, y) = spot(&ui);
        let t0 = Instant::now();
        finger(&mut ui, &mut cx, TouchPhase::Down, (x, y), 0, t0);
        finger(&mut ui, &mut cx, TouchPhase::Move, (x, y - 5.0), 20, t0);
        assert_eq!(offset(&ui), 0);
        assert!(ui.touch.due().is_some(), "the long touch still waits");
        finger(&mut ui, &mut cx, TouchPhase::Move, (x, y - 9.0), 40, t0);
        assert_eq!(offset(&ui), 9, "past the slop the whole path is scrolled");
    }
    #[test]
    fn a_short_touch_on_a_row_selects_it() {
        let (mut ui, mut cx) = fresh();
        assert_ne!(ui.state.selected_project, 1);
        let at = row_centre(&ui, 1);
        let t0 = Instant::now();
        finger(&mut ui, &mut cx, TouchPhase::Down, at, 1000, t0);
        finger(&mut ui, &mut cx, TouchPhase::Up, at, 1100, t0);
        assert_eq!(ui.state.selected_project, 1);
        assert!(ui.touch.due().is_none() && ui.touch.finger.is_none());
        // a touch that lasted half a second without the menu having come (the time never fired) is not a click
        let other = row_centre(&ui, 0);
        finger(&mut ui, &mut cx, TouchPhase::Down, other, 2000, t0);
        finger(&mut ui, &mut cx, TouchPhase::Up, other, 2600, t0);
        assert_eq!(ui.state.selected_project, 1);
    }
    #[test]
    fn a_fast_lift_glides_with_a_shrinking_step_and_stops() {
        let (mut ui, mut cx) = fresh();
        let max = max_offset(&mut ui, &mut cx);
        assert!(max > 600, "the list must be long enough for the glide: {max}");
        let t0 = Instant::now();
        let at = spot(&ui);
        swipe_up(&mut ui, &mut cx, at, 10.0, 6, t0);
        assert_eq!(offset(&ui), 60);
        assert!(ui.touch.glide.is_some());
        assert!(cx.take_deadline().is_some(), "the glide asks for a tick");
        let (mut steps, mut last) = (Vec::new(), offset(&ui));
        for k in 1..=400u32 {
            ui.touch_tick(t0 + Duration::from_millis(16 * u64::from(k)), &mut cx);
            steps.push(offset(&ui) - last);
            last = offset(&ui);
            if ui.touch.glide.is_none() { break; }
            assert!(cx.take_deadline().is_some(), "a running glide asks for the next tick");
        }
        assert!(ui.touch.glide.is_none(), "the glide ends");
        assert!(steps.len() > 8, "{steps:?}");
        assert!(steps[0] > steps[5] && steps[5] > steps[steps.len() - 3], "the step shrinks: {steps:?}");
        assert!(last - 60 > 200 && last < max, "went on after the lift and stopped inside the list: {last}");
        assert!(cx.take_deadline().is_none());
    }
    /// The glide on the window's clock: a tick is taken only when it was asked for. Every tick it asks for lies ahead of
    /// the one it got (a tick that scrolls no whole pixel marks nothing and gets no frame signal; asking for "now" then
    /// was a stall at the window or a busy loop), and so driven it still runs to its end.
    #[test]
    fn the_glide_asks_for_its_next_pixel_and_runs_to_its_end() {
        let (mut ui, mut cx) = fresh();
        let t0 = Instant::now();
        let at = spot(&ui);
        swipe_up(&mut ui, &mut cx, at, 10.0, 6, t0);
        let (mut ticks, mut next) = (0, cx.take_deadline());
        while let Some(due) = next {
            ticks += 1;
            assert!(ticks < 5000, "a tick per pixel at most");
            cx.set_now(due);
            ui.touch_tick(due, &mut cx);
            next = cx.take_deadline();
            if ui.touch.glide.is_none() { break; }
            assert!(next.is_some_and(|n| n > due), "the next tick lies ahead of {ticks}: {next:?}");
        }
        assert!(ui.touch.glide.is_none(), "the glide ends");
        let moved = offset(&ui) - 60;
        assert!(moved > 200, "it went on after the lift: {moved}");
        // the dots of the sample model ask for their own ticks too; the glide adds at most one per pixel and the end
        assert!(ticks <= 2 * moved, "{ticks} ticks for {moved} pixels");
    }
    /// One detent of the wheel moves the project column as far as it moves the terminal (three rows of its font), in a
    /// short column and in a tall one; a touchpad's 15 surface px are one step of it. Before: GTK's `pow(page, 2/3)` of
    /// the column's height (89 px at 942, 45 at 300) and 2.5 px for a touchpad's px.
    #[test]
    fn a_wheel_step_is_the_terminals_in_a_short_and_a_tall_column() {
        let Some(row) = crate::term::glyphs_at(&crate::term::Look::default(), 120, 1.0).ok().map(|g| g.metrics().cell_h) else { return };
        let terminal = 3 * i32::try_from(row).unwrap();
        let mut heights = Vec::new();
        for h in [942, 300] {
            let (mut ui, mut cx) = fresh();
            ui.resize(Size { w: 1405, h }, 120, &mut cx);
            let l = ui.laid.get(PROJECT_SCROLL).unwrap().rect;
            heights.push(l.h);
            let (x, y) = (f64::from(l.x + 20), f64::from(l.y + l.h / 2));
            ui.event(InputEvent::Wheel { x, y, horizontal_steps: 0.0, vertical_steps: 1.0, horizontal_pixels: 0.0, vertical_pixels: 0.0 }, &mut cx);
            assert_eq!(offset(&ui), terminal, "a column {} px high", l.h);
            ui.event(InputEvent::Wheel { x, y, horizontal_steps: 0.0, vertical_steps: 1.0, horizontal_pixels: 0.0, vertical_pixels: 15.0 }, &mut cx);
            assert_eq!(offset(&ui), 2 * terminal, "a touchpad's 15 px are a step, a column {} px high", l.h);
        }
        assert!(heights[0] > 800 && heights[1] < 300, "{heights:?}");
    }
    /// A measure of the project column's scroll (the sample's 40 projects, 1405×942): the time of the window's handling of
    /// each event (event, rebuild, layout) and of the painting of what it marked, for 40 wheel detents down, then a
    /// touchpad's swipe of 60 moves of 4 px and its glide to the end, tick by tick. The median and the worst are printed.
    /// At the scale 1 with the sample's icons, at 1 with an emoji on every project, at 1.5 with them.
    #[test]
    #[ignore = "a measure, run by hand in release"]
    fn project_scroll_bench() {
        for (scale120, emoji) in [(120, false), (120, true), (180, true)] { project_bench(scale120, emoji); }
    }
    fn project_bench(scale120: u32, emoji: bool) {
        eprintln!("project-bench scale {scale120}, an emoji on every project: {emoji}");
        let Ok(mut fonts) = crate::fonts::Fonts::new(Some("DejaVu Sans")) else { return };
        let mut model = Model::sample();
        if emoji { for p in &mut model.projects { p.icon = Some("emoji:🦊".into()); } }
        let mut ui = Ui::new(model, Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, scale120, &mut cx);
        let (w, h) = ((1405 * scale120 / 120) as usize, (942 * scale120 / 120) as usize);
        let bounds = crate::app::Rect::new(0, 0, w as i32, h as i32);
        let mut frame = vec![0u8; w * h * 4];
        let mut paint = |ui: &mut Ui, cx: &mut Cx| -> f64 {
            let marks = cx.take_marks(bounds);
            let at = Instant::now();
            ui.draw(&mut crate::app::Canvas::new(crate::app::Target { data: &mut frame, w: w as u32, h: h as u32 }, &mut fonts, scale120), &marks);
            at.elapsed().as_secs_f64() * 1000.0
        };
        paint(&mut ui, &mut cx);
        let (x, y) = spot(&ui);
        let report = |name: &str, v: &[f64]| { let mut s = v.to_vec(); s.sort_by(f64::total_cmp); if s.is_empty() { return; } eprintln!("project-bench {name}: n {}, median {:.2} ms, worst {:.2} ms", s.len(), s[s.len() / 2], s[s.len() - 1]); };
        type Paint<'a> = dyn FnMut(&mut Ui, &mut Cx) -> f64 + 'a;
        fn run(ui: &mut Ui, cx: &mut Cx, ev: InputEvent, paint: &mut Paint<'_>, events: &mut Vec<f64>, paints: &mut Vec<f64>, moves: &mut Vec<i32>) {
            let before = offset(ui);
            let at = Instant::now();
            ui.event(ev, cx);
            events.push(at.elapsed().as_secs_f64() * 1000.0);
            paints.push(paint(ui, cx));
            moves.push(offset(ui) - before);
        }
        let (mut events, mut paints, mut moves) = (Vec::new(), Vec::new(), Vec::new());
        // ten detents down, ten up, twice: inside the list, so every one moves it
        for i in 0..40 {
            let steps = if (i / 10) % 2 == 0 { 1.0 } else { -1.0 };
            run(&mut ui, &mut cx, InputEvent::Wheel { x, y, horizontal_steps: 0.0, vertical_steps: steps, horizontal_pixels: 0.0, vertical_pixels: 0.0 }, &mut paint, &mut events, &mut paints, &mut moves);
        }
        report("wheel event", &events);
        report("wheel paint", &paints);
        eprintln!("project-bench wheel moves (px): {:?}", &moves[..8]);
        wheel(&mut ui, &mut cx, -100_000);
        paint(&mut ui, &mut cx);
        let (mut events, mut paints, mut moves) = (Vec::new(), Vec::new(), Vec::new());
        for _ in 0..60 {
            run(&mut ui, &mut cx, InputEvent::Wheel { x, y, horizontal_steps: 0.0, vertical_steps: 4.0 / 15.0, horizontal_pixels: 0.0, vertical_pixels: 4.0 }, &mut paint, &mut events, &mut paints, &mut moves);
        }
        report("touchpad event", &events);
        report("touchpad paint", &paints);
        eprintln!("project-bench touchpad moves (px): {:?}", &moves[..8]);
        let t0 = Instant::now();
        cx.set_now(t0);
        let _ = cx.take_deadline();
        ui.event(InputEvent::WheelGlide { x, y, velocity: 1500.0 }, &mut cx);
        let (mut ticks, mut paints, mut moves, mut gaps) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut last = t0;
        while let Some(due) = cx.take_deadline() {
            if ui.touch.glide.is_none() || ticks.len() > 5000 { break; }
            cx.set_now(due);
            gaps.push(due.saturating_duration_since(last).as_secs_f64() * 1000.0);
            last = due;
            let before = offset(&ui);
            let at = Instant::now();
            ui.touch_tick(due, &mut cx);
            ticks.push(at.elapsed().as_secs_f64() * 1000.0);
            paints.push(paint(&mut ui, &mut cx));
            moves.push(offset(&ui) - before);
        }
        report("glide tick", &ticks);
        report("glide paint", &paints);
        report("glide gap between asked ticks", &gaps);
        eprintln!("project-bench glide: {} ticks, {} px, first moves {:?}", ticks.len(), moves.iter().sum::<i32>(), &moves[..moves.len().min(8)]);
    }
    #[test]
    fn the_end_of_the_list_stops_the_glide() {
        let (mut ui, mut cx) = fresh();
        let max = max_offset(&mut ui, &mut cx);
        wheel(&mut ui, &mut cx, max - 10);
        let t0 = Instant::now();
        let at = spot(&ui);
        swipe_up(&mut ui, &mut cx, at, 10.0, 6, t0);
        assert_eq!(offset(&ui), max);
        assert!(ui.touch.glide.is_some());
        cx.take_deadline();
        ui.touch_tick(t0 + Duration::from_millis(16), &mut cx);
        assert!(ui.touch.glide.is_none() && cx.take_deadline().is_none());
        assert_eq!(offset(&ui), max);
    }
    #[test]
    fn a_new_touch_stops_the_glide() {
        let (mut ui, mut cx) = fresh();
        let t0 = Instant::now();
        let at = spot(&ui);
        swipe_up(&mut ui, &mut cx, at, 10.0, 6, t0);
        ui.touch_tick(t0 + Duration::from_millis(16), &mut cx);
        let before = offset(&ui);
        assert!(ui.touch.glide.is_some());
        let at = spot(&ui);
        finger(&mut ui, &mut cx, TouchPhase::Down, at, 500, t0 + Duration::from_millis(20));
        assert!(ui.touch.glide.is_none());
        ui.touch_tick(t0 + Duration::from_millis(40), &mut cx);
        assert_eq!(offset(&ui), before);
    }
    /// The window's frame ticks are the set its owners hold (`Ui::ticks`): a glide stopped by a new touch between two
    /// ticks leaves it at once, and what stays is only the films' own tick (the sample's dots run).
    #[test]
    fn a_glide_stopped_between_ticks_leaves_the_windows_ticks() {
        use crate::app::Dues;
        let (mut ui, mut cx) = fresh();
        let t0 = Instant::now();
        let at = spot(&ui);
        swipe_up(&mut ui, &mut cx, at, 10.0, 6, t0);
        ui.touch_tick(t0 + Duration::from_millis(16), &mut cx);
        let glide = ui.glide_due().expect("the glide holds its next tick");
        let films = ui.players.due();
        // the list's bar fades in as the glide scrolls it: its frames are the window's too
        let bar = ui.state.tree.bars.tick_due();
        assert!(bar.is_some());
        assert_eq!(ui.ticks(), Dues::of([Some(glide), films, bar].into_iter().flatten()));
        let at = spot(&ui);
        finger(&mut ui, &mut cx, TouchPhase::Down, at, 500, t0 + Duration::from_millis(20));
        assert_eq!(ui.glide_due(), None);
        let bar = ui.state.tree.bars.tick_due();
        assert_eq!(ui.ticks(), Dues::of([ui.players.due(), bar].into_iter().flatten()), "only the films' and the bar's fade are left");
        // With the films frozen and the bar's fade in done nothing ticks at all.
        ui.players.sync(&[], t0 + Duration::from_millis(30), &mut cx);
        // (the fade in takes 1 s; the fade out is a timer 2 s after the scroll, not a tick)
        let later = cx.now() + Duration::from_millis(1500);
        cx.set_now(later);
        ui.tick(later, &mut cx);
        assert_eq!(ui.ticks(), Dues::Full(None));
    }
    #[test]
    fn a_long_touch_opens_the_menu_of_the_row_and_its_lift_selects_nothing() {
        let (mut ui, mut cx) = fresh();
        let selected = ui.state.selected_project;
        let at = row_centre(&ui, 1);
        let t0 = Instant::now();
        finger(&mut ui, &mut cx, TouchPhase::Down, at, 0, t0);
        assert_eq!(ui.touch.due(), Some(t0 + LONG_PRESS));
        assert!(ui.due().is_some_and(|due| due == t0 + LONG_PRESS), "the one-shot time is asked for");
        ui.timer(t0 + Duration::from_millis(499), &mut cx);
        assert!(ui.menu.is_none());
        ui.timer(t0 + LONG_PRESS, &mut cx);
        assert!(ui.menu.is_some(), "the menu of the row");
        assert!(ui.touch.due().is_none(), "the time is spent");
        finger(&mut ui, &mut cx, TouchPhase::Up, at, 700, t0 + Duration::from_millis(700));
        assert_eq!(ui.state.selected_project, selected);
        assert!(ui.menu.is_some() && ui.touch.finger.is_none());
    }
    #[test]
    fn a_movement_before_the_time_takes_the_long_touch_away() {
        let (mut ui, mut cx) = fresh();
        let (x, y) = spot(&ui);
        let t0 = Instant::now();
        finger(&mut ui, &mut cx, TouchPhase::Down, (x, y), 0, t0);
        finger(&mut ui, &mut cx, TouchPhase::Move, (x, y - 20.0), 100, t0);
        assert!(ui.touch.due().is_none());
        ui.timer(t0 + LONG_PRESS, &mut cx);
        assert!(ui.menu.is_none());
        // a lift takes it away too
        let at = row_centre(&ui, 1);
        finger(&mut ui, &mut cx, TouchPhase::Up, (x, y - 20.0), 200, t0);
        finger(&mut ui, &mut cx, TouchPhase::Down, at, 300, t0);
        finger(&mut ui, &mut cx, TouchPhase::Up, at, 350, t0);
        assert!(ui.touch.due().is_none());
        ui.timer(t0 + Duration::from_secs(5), &mut cx);
        assert!(ui.menu.is_none());
    }
    #[test]
    fn the_four_owners_of_the_loops_time_do_not_wipe_each_other_out() {
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), parse_script("wait 3000;hover 1,1").unwrap());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        let now = Instant::now();
        ui.initial(&mut cx);
        ui.timer(Instant::now(), &mut cx);
        ui.toast("hello".to_string(), &mut cx);
        ui.pane_due = Some(now + Duration::from_millis(1234));
        let at = spot(&ui);
        finger(&mut ui, &mut cx, TouchPhase::Down, at, 0, now);
        // The window reads the full set after every call: the nearest wakes, a dropped one leaves and the others stay.
        for _ in 0..4 {
            let all = [ui.schedule.due(), ui.pane_due, ui.toasts.due(), ui.touch.due()];
            let min = all.iter().flatten().min().copied().unwrap();
            assert_eq!(ui.dues(), crate::app::Dues::Full(Some(min)));
            if ui.touch.due() == Some(min) { ui.touch.finger = None; }
            else if ui.pane_due == Some(min) { ui.pane_due = None; }
            else if ui.toasts.due() == Some(min) { ui.toasts = Default::default(); }
            else { ui.schedule = Schedule::new(Vec::new()); }
        }
        assert_eq!(ui.dues(), crate::app::Dues::Full(None), "all four were in the slot, one after the other; none is left to wake at");
    }
    #[test]
    fn a_finger_that_began_in_the_terminal_does_not_reach_the_list() {
        let (mut ui, mut cx) = fresh();
        let (x, y) = spot(&ui);
        ui.route.touch_term.push(7);
        ui.event(InputEvent::Touch { id: 7, phase: TouchPhase::Move, x, y: y - 60.0, time_ms: 10 }, &mut cx);
        ui.event(InputEvent::Touch { id: 7, phase: TouchPhase::Move, x, y: y - 120.0, time_ms: 20 }, &mut cx);
        assert_eq!(offset(&ui), 0);
        assert!(ui.touch.finger.is_none());
        ui.event(InputEvent::Touch { id: 7, phase: TouchPhase::Up, x, y: y - 120.0, time_ms: 30 }, &mut cx);
        assert!(ui.route.touch_term.is_empty() && ui.touch.glide.is_none());
    }
    #[test]
    fn a_finger_on_a_divider_drags_it_as_the_pointer_does_and_the_width_is_written_on_the_lift() {
        let (mut ui, mut cx) = fresh();
        let path = crate::ui::test_dir::TestDir::new("touch", "divider").file("state.json");
        ui.open_state(path.to_path_buf());
        ui.rebuild(&mut cx);
        let key = rustam_tree::Key::from_text("project-divider");
        let d = ui.laid.get(key).unwrap().rect;
        let (x, y) = (f64::from(d.x) + f64::from(d.w) / 2.0, 400.0);
        let kept = |ui: &Ui| ui.link.store().unwrap().state().project_width;
        let (before, selected) = (kept(&ui), ui.state.selected_project);
        let t0 = Instant::now();
        finger(&mut ui, &mut cx, TouchPhase::Down, (x, y), 0, t0);
        assert!(ui.touch.due().is_none(), "a divider has no menu: no long touch waits");
        finger(&mut ui, &mut cx, TouchPhase::Move, (x + 60.0, y + 5.0), 20, t0);
        finger(&mut ui, &mut cx, TouchPhase::Move, (x + 60.0, y + 5.0), 40, t0);
        // The frame's tick applies the moves (`Ui::drag_tick`).
        crate::app::Content::tick(&mut ui, cx.now(), &mut cx);
        assert_eq!(ui.laid.get(key).unwrap().rect.x, d.x + 60, "the column follows the finger");
        assert!(ui.drag.is_some() && kept(&ui) == before, "nothing is written while the finger holds the divider");
        assert_eq!(offset(&ui), 0, "nothing scrolled");
        finger(&mut ui, &mut cx, TouchPhase::Up, (x + 60.0, y + 5.0), 60, t0);
        assert!(ui.drag.is_none() && ui.touch.finger.is_none());
        assert_eq!(kept(&ui), ui.state.project_width, "the lift writes the width");
        assert_ne!(kept(&ui), before);
        assert_eq!(ui.state.selected_project, selected, "no click");
        // the script's finger takes the same route
        let d = ui.laid.get(key).unwrap().rect;
        let (x, y) = (f64::from(d.x) + f64::from(d.w) / 2.0, 400.0);
        ui.run_script(ScriptAction::Touch(TouchPhase::Down, Some((x, y))), &mut cx);
        ui.run_script(ScriptAction::Touch(TouchPhase::Move, Some((x - 40.0, y))), &mut cx);
        ui.run_script(ScriptAction::Touch(TouchPhase::Move, Some((x - 40.0, y))), &mut cx);
        ui.run_script(ScriptAction::Touch(TouchPhase::Up, None), &mut cx);
        assert_eq!(ui.laid.get(key).unwrap().rect.x, d.x - 40);
        assert_eq!(kept(&ui), ui.state.project_width);
    }
    #[test]
    fn the_scripts_finger_goes_the_real_route() {
        assert_eq!(parse_script("touch-down 10,20;touch-move 10,60;touch-up").unwrap().len(), 3);
        assert!(parse_script("touch-up 3").is_err() && parse_script("touch-down 3").is_err());
        let (mut ui, mut cx) = fresh();
        let (x, y) = spot(&ui);
        ui.run_script(ScriptAction::Touch(TouchPhase::Down, Some((x, y))), &mut cx);
        ui.run_script(ScriptAction::Touch(TouchPhase::Move, Some((x, y - 50.0))), &mut cx);
        assert_eq!(offset(&ui), 50);
        ui.run_script(ScriptAction::Touch(TouchPhase::Up, None), &mut cx);
        assert!(ui.touch.finger.is_none());
    }
}
