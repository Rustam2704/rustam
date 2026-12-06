//! The fingers on the window outside the terminal. Each finger is its own gesture, by its id: a stand-still finger (the
//! thumb that holds the tablet) takes nothing from the others.
//! - A finger that leaves the slop decides its way once: up or down it scrolls what is under it (the lists, the reader,
//!   the overview page, the window of limits — whatever the wheel would scroll there; one finger at a time, the first),
//!   and its lift starts a glide on the frame clock (`Ui::tick`); sideways it is the window's only horizontal gesture: it
//!   takes a handle across it (a divider of the columns), or its lift steps the picture viewer (`gallery_swipe`) or, on
//!   the project list under the strip of folder tabs, the folder's tab (`folder_step`); on the strip the tabs follow it.
//! - A short touch is a click of the left button at its lift; a finger that stands still for the tap's time shows the
//!   pressed look of what it stands on (only the look, `TreeState::show_pressed`: nothing is pressed, nothing closes).
//! - A finger held for half a second decides its target once (`touch_timer`): text under it (`touch_text_hold`), else
//!   the node's menu (the right button), else the node's tooltip, shown at the finger until the next input. A row that
//!   may be dragged goes into the hand when the finger, after its menu, goes on without lifting.
//! - A touch that stops a glide still moving plainly (`Fling::moving_at`) clicks nothing: it was meant to stop it.
//! - A node only for dragging (`behave.drag && !behave.click`: the dividers, the draft's edge) is taken from 12 points
//!   around it: one across the scroll (a divider) when the finger moves along its own axis, one along it (the draft's
//!   edge) at once. Taken, the finger is the pointer's press, moves and release there (the tree's drag).
//!
//! The owner of all of it is `Touch`, one field of `Ui`: the fingers, the glide and their one-shot times. The speed and
//! the glide are `kinetic`'s; the click, the menu and the drags are the pointer's own route (`event_inner`), marked as the
//! finger's (`Ui::by_finger`), so a touch on an open menu, dialog or window of limits is handled as the pointer is. A
//! finger that went down inside the terminal belongs to the terminal (`term/touch.rs`) and never comes here.

use std::time::{Duration, Instant};

use rustam_tree::{Action, Point, logical_px};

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
/// A finger that stands this long shows the pressed look of what it is on (Android's tap timeout): sooner, a scroll that
/// starts would light every row it begins on.
pub(super) const PRESS_SHOWN: Duration = Duration::from_millis(100);
/// How far from a handle (logical points) a finger takes it: a divider is a few points wide, a finger is not.
const HANDLE_REACH: f32 = 12.0;
/// After the menu of a hold, a finger that goes this far (logical points) without lifting takes the row in the hand: more
/// than the slop, since a finger lifting from a long touch slides a little.
const DRAG_AFTER_MENU: f64 = 16.0;
/// A sideways swipe longer than this (logical points) steps the picture viewer, the folder's tab (a touchpad's too).
pub(super) const SWIPE: f64 = 40.0;
const LEFT: u32 = 0x110;
const RIGHT: u32 = 0x111;

/// The way a finger went when it left the slop, decided once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Axis { Sideways, UpDown }

/// What the hold of a finger did (decided once, `touch_timer`). After it the finger neither scrolls nor clicks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hold {
    /// Text under it took it (`touch_text_hold`).
    Text,
    /// The menu of the node opened; `drags`: the node may be dragged (a row with the right to be moved).
    Menu { drags: bool },
    /// The node's tooltip is shown at the finger.
    Tip,
    /// Nothing there answers a hold.
    Nothing,
}

/// A node only for dragging within the finger's reach: the point in it the pointer presses (points of the window), and
/// whether it moves sideways (a divider standing across the scroll) or up and down (the draft's edge).
#[derive(Clone, Copy, Debug)]
struct Handle { at: (f64, f64), sideways: bool }

/// The finger holds the pointer: the press went down at the finger's point plus `offset` and the moves and the lift follow
/// it. `tap`: a handle taken at the touch's Down — a lift that did not move is still a tap on what is under the finger.
#[derive(Clone, Copy, Debug)]
struct Grab { offset: (f64, f64), tap: bool }

struct Finger {
    id: i32,
    /// Where it came down (points of the window) and the compositor's time then.
    down: (f64, f64),
    down_ms: u32,
    /// The last point known (the script's `touch-up` has no point of its own).
    at: (f64, f64),
    /// The vertical position (points) up to which the movement is already scrolled.
    last_y: f64,
    /// The same for a finger that came down on the strip of folder tabs and goes sideways: the strip follows it.
    last_x: f64,
    /// `None` while the finger is inside the slop.
    axis: Option<Axis>,
    /// This finger scrolls (the first that went up or down while no other did).
    scrolls: bool,
    /// When the pressed look shows; `None` once shown, or the finger moved, or it stopped a glide.
    press_due: Option<Instant>,
    /// The pressed look of the node under it is shown.
    pressing: bool,
    /// When the long touch is due; `None` once the finger moved, or the hold came.
    long_due: Option<Instant>,
    hold: Option<Hold>,
    /// It came down on a glide still moving plainly: its lift clicks nothing and it shows no press.
    stopper: bool,
    /// A handle across the scroll within its reach: taken when the finger goes sideways.
    handle: Option<Handle>,
    grab: Option<Grab>,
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

/// What the window keeps of the fingers between events.
#[derive(Default)]
pub(super) struct Touch {
    fingers: Vec<Finger>,
    glide: Option<Glide>,
    /// The part of a movement that has not made a whole device pixel yet.
    rest: f64,
    /// The pointer's events being handled now were made by a finger (`Ui::by_finger`).
    by_finger: bool,
    /// A finger held on text: its word press, its view and its step past the view's edge (`touch_text.rs`).
    pub(super) text: super::touch_text::TouchText,
    /// What `Ui::by_finger` said at each click the tree made (`Ui::apply`), for the tests.
    #[cfg(test)]
    pub(super) clicks: Vec<bool>,
}

impl Touch {
    /// The next time of a finger: its pressed look, its long touch or the next step of a finger on text past its view's edge
    /// (the fourth consumer of the loop's one slot).
    pub(super) fn due(&self) -> Option<Instant> { self.fingers.iter().flat_map(|f| [f.press_due, f.long_due]).flatten().chain(self.text.due()).min() }
    /// Any other input ends a glide.
    pub(super) fn stop_glide(&mut self) { self.glide = None; self.rest = 0.0; }
    fn index(&self, id: i32) -> Option<usize> { self.fingers.iter().position(|f| f.id == id) }
    /// A finger other than `id` holds the pointer (a divider, a row in the hand): the pointer is one, the others only scroll.
    /// A finger holding text holds the pointer's button too (its selection runs on its moves until it lifts).
    fn pointer_held(&self, but: i32) -> bool { self.fingers.iter().any(|f| f.id != but && (f.grab.is_some() || f.hold == Some(Hold::Text))) }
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
            TouchPhase::Down => self.finger_down(id, (x, y), time_ms, now, cx),
            TouchPhase::Move => self.finger_move(id, (x, y), time_ms, cx),
            TouchPhase::Up => self.finger_up(id, (x, y), time_ms, now, cx),
            TouchPhase::Cancel => self.finger_cancel(id, cx),
        }
    }

    fn finger_down(&mut self, id: i32, at: (f64, f64), time_ms: u32, now: Instant, cx: &mut Cx) {
        if self.touch.index(id).is_some() { return; }
        // A touch that stops a glide still moving plainly was meant to stop it: it clicks nothing and shows no press.
        let stopper = self.touch.glide.is_some_and(|glide| glide.fling.moving_at(now));
        self.touch.stop_glide();
        // One touch stops whatever glides: the terminal's too (a finger in the terminal stops the window's, `event_inner`).
        self.with_pane(cx, |pane, _| pane.stop_glide());
        let held = self.touch.pointer_held(id);
        let mut tracker = Tracker::new();
        tracker.push(time_ms, at.1);
        let mut finger = Finger {
            id, down: at, down_ms: time_ms, at, last_y: at.1, last_x: at.0, axis: None, scrolls: false,
            press_due: (!held && !stopper).then_some(now + PRESS_SHOWN), pressing: false,
            long_due: (!held).then_some(now + LONG_PRESS), hold: None, stopper, handle: None, grab: None, tracker,
        };
        match (!held).then(|| self.handle_near(at)).flatten() {
            // A handle moving up and down (the draft's edge) moves along the scroll's own way: within its reach the finger
            // is the handle's from the Down.
            Some(handle) if !handle.sideways => {
                finger.press_due = None;
                finger.long_due = None;
                finger.grab = Some(Grab { offset: (handle.at.0 - at.0, handle.at.1 - at.1), tap: true });
                self.touch.fingers.push(finger);
                self.finger_pointer(InputEvent::PointerMove { x: handle.at.0, y: handle.at.1 }, cx);
                self.finger_pointer(InputEvent::PointerButton { x: handle.at.0, y: handle.at.1, button: LEFT, pressed: true }, cx);
            }
            handle => {
                finger.handle = handle;
                self.touch.fingers.push(finger);
            }
        }
    }

    fn finger_move(&mut self, id: i32, (x, y): (f64, f64), time_ms: u32, cx: &mut Cx) {
        let Some(i) = self.touch.index(id) else { return };
        let held = self.touch.pointer_held(id);
        let other_scrolls = self.touch.fingers.iter().any(|f| f.id != id && f.scrolls);
        let viewer = self.gallery_is_open();
        // A finger that came down on the strip of folder tabs may go sideways: the strip follows it (`folders.rs`).
        let on_strip = self.on_folder_strip(self.touch.fingers[i].down);
        // A finger on the project list under the strip may go sideways: its lift steps the tab (`folders.rs`).
        let on_list = self.on_folder_list(self.touch.fingers[i].down);
        let finger = &mut self.touch.fingers[i];
        finger.at = (x, y);
        let gone = (x - finger.down.0).hypot(y - finger.down.1);
        if let Some(grab) = finger.grab {
            if gone > SLOP { finger.grab = Some(Grab { tap: false, ..grab }); }
            self.finger_pointer(InputEvent::PointerMove { x: x + grab.offset.0, y: y + grab.offset.1 }, cx);
            return;
        }
        finger.tracker.push(time_ms, y);
        if let Some(hold) = finger.hold {
            // A row that may be dragged: the finger that goes on after its menu takes it in the hand.
            if hold == (Hold::Menu { drags: true }) && gone > DRAG_AFTER_MENU && !held { self.take_in_hand(i, cx); }
            // The finger on text drags its selection.
            if hold == Hold::Text { self.touch_text_move((x, y), cx.now(), cx); }
            return;
        }
        if finger.axis.is_none() {
            if gone <= SLOP { return; }
            let (dx, dy) = (x - finger.down.0, y - finger.down.1);
            // Sideways means something only where a sideways gesture is: a handle within reach, the picture viewer.
            // Anywhere else a finger that starts a little aslant still scrolls (the window scrolls only up and down).
            let sideways_here = finger.handle.is_some() || viewer || on_strip || on_list;
            let axis = if sideways_here && dx.abs() > dy.abs() { Axis::Sideways } else { Axis::UpDown };
            finger.axis = Some(axis);
            finger.press_due = None;
            finger.long_due = None;
            finger.scrolls = axis == Axis::UpDown && !other_scrolls;
            let (pressing, handle, down) = (std::mem::take(&mut finger.pressing), finger.handle, finger.down);
            if pressing { self.unshow_press(cx); }
            if let (Axis::Sideways, Some(handle), false) = (axis, handle, held) {
                let offset = (handle.at.0 - down.0, handle.at.1 - down.1);
                self.touch.fingers[i].grab = Some(Grab { offset, tap: false });
                self.finger_pointer(InputEvent::PointerMove { x: handle.at.0, y: handle.at.1 }, cx);
                self.finger_pointer(InputEvent::PointerButton { x: handle.at.0, y: handle.at.1, button: LEFT, pressed: true }, cx);
                self.finger_pointer(InputEvent::PointerMove { x: x + offset.0, y: y + offset.1 }, cx);
                return;
            }
        }
        let finger = &mut self.touch.fingers[i];
        // On the project list a sideways start is the swipe's only while the finger goes more sideways than up and down:
        // one that turns up or down scrolls the list after all, the whole way from where it came down.
        if on_list && !on_strip && !viewer && finger.axis == Some(Axis::Sideways) && (y - finger.down.1).abs() > (x - finger.down.0).abs() {
            finger.axis = Some(Axis::UpDown);
            finger.scrolls = !other_scrolls;
        }
        if on_strip && finger.axis == Some(Axis::Sideways) {
            // the tabs follow the finger: a finger going left brings the tabs on the right
            let (moved, at) = (x - finger.last_x, finger.down);
            finger.last_x = x;
            self.scroll_strip(at, -moved, cx);
            return;
        }
        if !finger.scrolls { return; }
        // the content follows the finger: a finger going up scrolls the wheel's way (down the list)
        let (moved, at) = (y - finger.last_y, finger.down);
        finger.last_y = y;
        self.scroll_points(at, -moved, cx);
    }

    fn finger_up(&mut self, id: i32, at: (f64, f64), time_ms: u32, now: Instant, cx: &mut Cx) {
        let Some(i) = self.touch.index(id) else { return };
        let mut finger = self.touch.fingers.remove(i);
        finger.at = at;
        if finger.pressing { self.unshow_press(cx); }
        let tap = time_ms.wrapping_sub(finger.down_ms) < TAP_MS;
        if let Some(grab) = finger.grab {
            self.pointer_lift((at.0 + grab.offset.0, at.1 + grab.offset.1), cx);
            // A handle taken at the Down that did not move: the touch was a tap on what is under the finger.
            if grab.tap && tap { self.pointer_click(finger.down, LEFT, cx); }
            return;
        }
        // The finger on text lifts: its menu over the selection.
        if finger.hold == Some(Hold::Text) { self.touch_text_lift(at, cx); }
        if finger.hold.is_some() { return; }
        match finger.axis {
            Some(Axis::UpDown) if finger.scrolls => {
                if let Some(fling) = Fling::start(-finger.tracker.velocity(time_ms), now) {
                    let glide = Glide { fling, at: finger.down, applied: 0.0 };
                    self.touch.glide = Some(glide);
                    self.touch.rest = 0.0;
                    cx.request_tick_at(self.next_glide_tick(&glide));
                }
            }
            Some(Axis::Sideways) => {
                let dx = at.0 - finger.down.0;
                // a swipe to the left brings the next picture, as Right does; on the project list, the next tab
                let by = if dx < 0.0 { 1 } else { -1 };
                if dx.abs() > SWIPE && !self.gallery_swipe(by, cx) && self.on_folder_list(finger.down) && self.folder_step(by) { self.rebuild(cx); }
            }
            Some(Axis::UpDown) => {}
            None => if tap && !finger.stopper && !self.touch.pointer_held(id) { self.pointer_click(finger.down, LEFT, cx); },
        }
    }

    fn finger_cancel(&mut self, id: i32, cx: &mut Cx) {
        let Some(i) = self.touch.index(id) else { return };
        let finger = self.touch.fingers.remove(i);
        if finger.pressing { self.unshow_press(cx); }
        // What a cancelled finger held is let go where it was last: the width it reached stays.
        if let Some(grab) = finger.grab { self.pointer_lift((finger.at.0 + grab.offset.0, finger.at.1 + grab.offset.1), cx); }
        if finger.hold == Some(Hold::Text) { self.touch_text_cancel(finger.at, cx); }
        if finger.scrolls { self.touch.rest = 0.0; }
    }

    /// The finger `i` goes on after the menu of its hold on a row that may be dragged: the menu closes and the row is
    /// taken by the pointer's own route — a press where the finger came down and a move to where it is (the tree's drag
    /// starts past its threshold); the finger's moves and its lift follow.
    fn take_in_hand(&mut self, i: usize, cx: &mut Cx) {
        let finger = &mut self.touch.fingers[i];
        finger.grab = Some(Grab { offset: (0.0, 0.0), tap: false });
        let (down, at) = (finger.down, finger.at);
        if self.close_menu() { self.rebuild(cx); }
        self.finger_pointer(InputEvent::PointerMove { x: down.0, y: down.1 }, cx);
        self.finger_pointer(InputEvent::PointerButton { x: down.0, y: down.1, button: LEFT, pressed: true }, cx);
        self.finger_pointer(InputEvent::PointerMove { x: at.0, y: at.1 }, cx);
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

    /// The fingers' times. The tap's time: a finger still standing shows the pressed look of what it is on. The long
    /// touch's: the hold's target is decided once, here (`hold`). Both are one-shot and each finger's own.
    pub(super) fn touch_timer(&mut self, now: Instant, cx: &mut Cx) {
        let came = |due: Option<Instant>| due.is_some_and(|due| due <= now);
        let pressed: Vec<i32> = self.touch.fingers.iter().filter(|f| came(f.press_due)).map(|f| f.id).collect();
        for id in pressed {
            let Some(i) = self.touch.index(id) else { continue };
            self.touch.fingers[i].press_due = None;
            let at = self.touch.fingers[i].down;
            // the tree has one pressed look: the newest finger's
            for finger in &mut self.touch.fingers { finger.pressing = false; }
            let out = self.state.tree.show_pressed(&self.laid, self.point(at.0, at.1));
            self.touch.fingers[i].pressing = self.state.tree.pressed.is_some();
            self.apply(out, cx);
        }
        let held: Vec<i32> = self.touch.fingers.iter().filter(|f| came(f.long_due)).map(|f| f.id).collect();
        for id in held {
            let Some(i) = self.touch.index(id) else { continue };
            let finger = &mut self.touch.fingers[i];
            finger.long_due = None;
            finger.press_due = None;
            let (pressing, at) = (std::mem::take(&mut finger.pressing), finger.down);
            if pressing { self.unshow_press(cx); }
            // While another finger holds the pointer (a handle, a row in the hand, text) this one's hold does nothing.
            let hold = if self.touch.pointer_held(id) { Hold::Nothing } else { self.hold(at, cx) };
            if let Some(i) = self.touch.index(id) { self.touch.fingers[i].hold = Some(hold); }
        }
        // A finger on text standing past its view's edge: the next step of the scroll.
        self.touch_text_edge(now, cx);
    }

    /// The target of a finger held at `at`, decided once in this order: text under it (`touch_text_hold`), the menu of
    /// the node (the right button, as the pointer's), the node's tooltip (shown at once at the finger, until the next
    /// input), else nothing.
    fn hold(&mut self, at: (f64, f64), cx: &mut Cx) -> Hold {
        if self.touch_text_hold(at, cx) { return Hold::Text; }
        let drags = self.drags_at(at);
        let before = self.menu.as_ref().map(|menu| menu.anchor);
        self.pointer_click(at, RIGHT, cx);
        if self.menu.as_ref().is_some_and(|menu| Some(menu.anchor) != before) { return Hold::Menu { drags }; }
        let p = self.point(at.0, at.1);
        let Some((key, text)) = rustam_tree::tooltip_at(&self.laid, p) else { return Hold::Nothing };
        if self.tip.held(key, text, p) { self.rebuild(cx); }
        Hold::Tip
    }
    /// The node the pointer would press at `at` (the nearest that clicks or drags) may be dragged: a row with the right to
    /// be moved (`reorder.rs`).
    fn drags_at(&self, (x, y): (f64, f64)) -> bool {
        rustam_tree::hit(&self.laid, self.point(x, y)).iter().filter_map(|key| self.laid.get(*key))
            .find(|item| !item.behave.disabled && (item.behave.click || item.behave.drag)).is_some_and(|item| item.behave.drag)
    }
    /// The pressed look a finger showed goes.
    fn unshow_press(&mut self, cx: &mut Cx) {
        let out = self.state.tree.drop_shown_pressed(&self.laid);
        self.apply(out, cx);
    }
    /// The pointer's events a finger makes go the pointer's route marked as the finger's.
    pub(super) fn finger_pointer(&mut self, ev: InputEvent, cx: &mut Cx) {
        let was = std::mem::replace(&mut self.touch.by_finger, true);
        self.event_inner(ev, cx);
        self.touch.by_finger = was;
    }
    /// The pointer's event being handled was made by a finger (a tap, a hold, a drag of `touch.rs`): what the pointer
    /// does differently for a finger asks this.
    pub(super) fn by_finger(&self) -> bool { self.touch.by_finger }

    /// The script's finger (`touch-down`, `touch-move`, `touch-up`): the same route as the real one, the time is the
    /// script clock's. `touch-up` has no point: it is the last one of the finger.
    pub(super) fn script_touch(&mut self, phase: TouchPhase, at: Option<(f64, f64)>, cx: &mut Cx) {
        let (x, y) = at.or_else(|| self.touch.fingers.iter().find(|f| f.id == 0).map(|f| f.at)).unwrap_or_default();
        let time_ms = u32::try_from(cx.now().saturating_duration_since(self.started).as_millis()).unwrap_or(u32::MAX);
        self.event(InputEvent::Touch { id: 0, phase, x, y, time_ms }, cx);
    }

    /// Scroll by `points` of finger path (positive = the way the wheel's positive step goes) at the point `at`, with
    /// the rest of earlier movement. `false`: the list is at its end and did not move.
    /// The point (points of the window) is on the strip of folder tabs (`folders.rs`).
    fn on_folder_strip(&self, at: (f64, f64)) -> bool {
        let p = self.point(at.0, at.1);
        self.laid.get(super::folders::strip_key()).is_some_and(|i| p.x >= i.rect.x && p.x < i.rect.x + i.rect.w && p.y >= i.rect.y && p.y < i.rect.y + i.rect.h)
    }
    /// A finger going sideways over the strip of folder tabs: it scrolls by `points` (to the right when positive).
    fn scroll_strip(&mut self, at: (f64, f64), points: f64, cx: &mut Cx) {
        let device = points * f64::from(self.state.scale120) / 120.0 + self.touch.rest;
        let whole = device.trunc();
        self.touch.rest = device - whole;
        if whole == 0.0 { return; }
        let out = self.state.tree.wheel(&self.laid, self.point(at.0, at.1), whole as i32, 0);
        self.apply(out, cx);
    }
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

    /// The node only for dragging (`behave.drag && !behave.click`: a divider, the draft's edge) within the finger's reach
    /// of `at` (points of the window), the nearest; `None` when none is, or the finger is on a popup it does not lie in.
    fn handle_near(&self, (x, y): (f64, f64)) -> Option<Handle> {
        let p = self.point(x, y);
        let reach = logical_px(HANDLE_REACH, self.state.scale120);
        let under = rustam_tree::hit(&self.laid, p);
        let per_point = f64::from(self.state.scale120.max(1)) / 120.0;
        self.laid.items.iter().filter(|i| i.behave.drag && !i.behave.click && !i.behave.disabled && !i.culled).filter_map(|item| {
            let r = item.rect.intersect(item.clip);
            if r.w <= 0 || r.h <= 0 { return None; }
            let gap_x = (r.x - p.x).max(p.x - (r.right() - 1)).max(0);
            let gap_y = (r.y - p.y).max(p.y - (r.bottom() - 1)).max(0);
            if gap_x > reach || gap_y > reach { return None; }
            // A tall handle moves sideways (a divider), a wide one up and down (the draft's edge). The pointer presses it in
            // its middle across, at the finger's place along it.
            let sideways = r.h > r.w;
            let press = if sideways { Point { x: r.x + r.w / 2, y: p.y.clamp(r.y, r.bottom() - 1) } } else { Point { x: p.x.clamp(r.x, r.right() - 1), y: r.y + r.h / 2 } };
            let there = rustam_tree::hit(&self.laid, press);
            if !there.contains(&item.key) { return None; }
            // A finger on a popup (a menu, a picker) the handle does not lie in does not reach through it.
            if under.iter().any(|k| self.laid.get(*k).is_some_and(|o| o.overlay.is_some()) && !there.contains(k)) { return None; }
            let at = ((f64::from(press.x) + 0.5) / per_point, (f64::from(press.y) + 0.5) / per_point);
            Some((gap_x.max(gap_y), Handle { at, sideways }))
        }).min_by_key(|(gap, _)| *gap).map(|(_, handle)| handle)
    }
    /// A finger that held the pointer lifts: the pointer's release there (a drag ends: a width or a height is written, a
    /// row is dropped), and the hover the finger left is let go.
    fn pointer_lift(&mut self, (x, y): (f64, f64), cx: &mut Cx) {
        self.finger_pointer(InputEvent::PointerButton { x, y, button: LEFT, pressed: false }, cx);
        self.finger_pointer(InputEvent::PointerLeave, cx);
    }
    /// The press and the release of a button at the point, by the pointer's own route; the hover the touch left is let go.
    fn pointer_click(&mut self, (x, y): (f64, f64), button: u32, cx: &mut Cx) {
        self.finger_pointer(InputEvent::PointerMove { x, y }, cx);
        self.finger_pointer(InputEvent::PointerButton { x, y, button, pressed: true }, cx);
        self.finger_pointer(InputEvent::PointerButton { x, y, button, pressed: false }, cx);
        self.finger_pointer(InputEvent::PointerLeave, cx);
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
        assert!(ui.touch.due().is_none() && ui.touch.fingers.is_empty());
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
        assert!(heights[0] > 750 && heights[1] < 300, "{heights:?}");
    }
    /// A touchpad's scroll moves the list while its moves come and stops with them, as the terminal's does: after the last
    /// move there is no glide, no tick of one, and the list stays where the moves left it.
    #[test]
    fn a_touchpads_scroll_stops_with_its_last_move() {
        let (mut ui, mut cx) = fresh();
        let (x, y) = spot(&ui);
        for _ in 0..30 {
            ui.event(InputEvent::Wheel { x, y, horizontal_steps: 0.0, vertical_steps: 6.0 / 15.0, horizontal_pixels: 0.0, vertical_pixels: 6.0 }, &mut cx);
        }
        let lifted = offset(&ui);
        assert!(lifted > 0, "the moves scrolled the list");
        assert_eq!(ui.glide_due(), None, "nothing glides after the last move");
        let now = cx.now();
        for ms in [16, 100, 300, 1000] { ui.tick(now + std::time::Duration::from_millis(ms), &mut cx); }
        assert_eq!(offset(&ui), lifted, "the list did not move after the last move");
    }
    /// A measure of the project column's scroll (the sample's 40 projects, 1405×942): the time of the window's handling of
    /// each event (event, rebuild, layout) and of the painting of what it marked, for 40 wheel detents down, then a
    /// touchpad's swipe of 60 moves of 4 px. The median and the worst are printed.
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
        // the window's own pass measures text with the font engine; without it (`Cx::default`) every text measures empty,
        // nothing is measured and the bench left out the measure of the rows a scroll brings in
        let Ok(engine) = crate::fonts::Fonts::new(Some("DejaVu Sans")) else { return };
        let mut cx = Cx::with_text(std::rc::Rc::new(std::cell::RefCell::new(engine)), scale120, Instant::now());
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
        assert_eq!(ui.touch.due(), Some(t0 + PRESS_SHOWN), "first the pressed look");
        ui.timer(t0 + PRESS_SHOWN, &mut cx);
        assert_eq!(ui.touch.due(), Some(t0 + LONG_PRESS));
        assert!(ui.due().is_some_and(|due| due == t0 + LONG_PRESS), "the one-shot time is asked for");
        ui.timer(t0 + Duration::from_millis(499), &mut cx);
        assert!(ui.menu.is_none());
        ui.timer(t0 + LONG_PRESS, &mut cx);
        assert!(ui.menu.is_some(), "the menu of the row");
        assert!(ui.touch.due().is_none(), "the time is spent");
        finger(&mut ui, &mut cx, TouchPhase::Up, at, 700, t0 + Duration::from_millis(700));
        assert_eq!(ui.state.selected_project, selected);
        assert!(ui.menu.is_some() && ui.touch.fingers.is_empty());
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
            if ui.touch.due() == Some(min) { ui.touch.fingers.clear(); }
            else if ui.pane_due == Some(min) { ui.pane_due = None; }
            else if ui.toasts.due() == Some(min) { ui.toasts = Default::default(); }
            else { ui.schedule = Schedule::new(Vec::new()); }
        }
        assert_eq!(ui.dues(), crate::app::Dues::Full(None), "all four were in the slot, one after the other; none is left to wake at");
    }
    /// A finger that starts a little aslant (its first move past the slop more sideways than up) still scrolls the list:
    /// sideways means something only by a handle or in the picture viewer (critic 4.12: the list stood still until the
    /// lift). Far from any handle.
    #[test]
    fn a_finger_that_starts_aslant_still_scrolls_the_list() {
        let (mut ui, mut cx) = fresh();
        let (x, y) = spot(&ui);
        let t0 = Instant::now();
        finger(&mut ui, &mut cx, TouchPhase::Down, (x, y), 0, t0);
        finger(&mut ui, &mut cx, TouchPhase::Move, (x + 9.0, y - 7.0), 20, t0);
        finger(&mut ui, &mut cx, TouchPhase::Move, (x + 12.0, y - 100.0), 40, t0);
        assert!(offset(&ui) >= 90, "the list follows the finger: {}", offset(&ui));
        finger(&mut ui, &mut cx, TouchPhase::Up, (x + 12.0, y - 100.0), 1000, t0);
    }
    /// While one finger holds text (its selection runs on its moves), another finger's tap clicks nothing and its hold
    /// takes nothing: the pointer's button is the first finger's (critic 4.12).
    #[test]
    fn a_finger_holding_text_keeps_the_pointer_from_another() {
        let (mut ui, mut cx) = fresh();
        let t0 = Instant::now();
        let (a, b) = (row_centre(&ui, 0), row_centre(&ui, 1));
        finger(&mut ui, &mut cx, TouchPhase::Down, a, 0, t0);
        // the first finger's hold went to text (as `touch_text_hold` marks it)
        ui.touch.fingers[0].hold = Some(Hold::Text);
        ui.touch.fingers[0].long_due = None;
        ui.touch.fingers[0].press_due = None;
        let selected = ui.state.selected_project;
        ui.finger_event(Sample { id: 1, phase: TouchPhase::Down, x: b.0, y: b.1, time_ms: 100 }, t0, &mut cx);
        assert!(ui.touch.due().is_none_or(|due| due > t0 + LONG_PRESS), "the second finger waits for no hold");
        ui.finger_event(Sample { id: 1, phase: TouchPhase::Up, x: b.0, y: b.1, time_ms: 150 }, t0, &mut cx);
        assert_eq!(ui.state.selected_project, selected, "its tap clicked nothing");
    }
    #[test]
    fn a_finger_that_began_in_the_terminal_does_not_reach_the_list() {
        let (mut ui, mut cx) = fresh();
        let (x, y) = spot(&ui);
        ui.route.touch_term.push(7);
        ui.event(InputEvent::Touch { id: 7, phase: TouchPhase::Move, x, y: y - 60.0, time_ms: 10 }, &mut cx);
        ui.event(InputEvent::Touch { id: 7, phase: TouchPhase::Move, x, y: y - 120.0, time_ms: 20 }, &mut cx);
        assert_eq!(offset(&ui), 0);
        assert!(ui.touch.fingers.is_empty());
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
        assert!(ui.drag.is_none() && ui.state.tree.capture.is_none(), "a divider across the scroll is not taken at the Down");
        finger(&mut ui, &mut cx, TouchPhase::Move, (x + 60.0, y + 5.0), 20, t0);
        finger(&mut ui, &mut cx, TouchPhase::Move, (x + 60.0, y + 5.0), 40, t0);
        // The frame's tick applies the moves (`Ui::drag_tick`).
        crate::app::Content::tick(&mut ui, cx.now(), &mut cx);
        assert_eq!(ui.laid.get(key).unwrap().rect.x, d.x + 60, "the column follows the finger");
        assert!(ui.drag.is_some() && kept(&ui) == before, "nothing is written while the finger holds the divider");
        assert_eq!(offset(&ui), 0, "nothing scrolled");
        finger(&mut ui, &mut cx, TouchPhase::Up, (x + 60.0, y + 5.0), 60, t0);
        assert!(ui.drag.is_none() && ui.touch.fingers.is_empty());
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
        assert!(ui.touch.fingers.is_empty());
    }

    fn finger_of(ui: &mut Ui, cx: &mut Cx, id: i32, phase: TouchPhase, (x, y): (f64, f64), ms: u32, now: Instant) { ui.finger_event(Sample { id, phase, x, y, time_ms: ms }, now, cx); }
    /// The project row under the point, if one is.
    fn row_under(ui: &Ui, (x, y): (f64, f64)) -> Option<u64> {
        let p = ui.point(x, y);
        (0..200).find(|&n| ui.laid.get(project_key(n)).is_some_and(|i| !i.culled && p.x >= i.rect.x && p.x < i.rect.right() && p.y >= i.rect.y && p.y < i.rect.bottom()))
    }
    fn ms(n: u64) -> Duration { Duration::from_millis(n) }

    /// F9: a touch on a glide still moving plainly stops it and clicks nothing, and shows no press; in the glide's tail a
    /// tap is a tap. Before, every touch on a glide clicked the row that happened to be under it.
    #[test]
    fn a_touch_that_stops_a_moving_glide_clicks_nothing_but_one_in_its_tail_taps() {
        let (mut ui, mut cx) = fresh();
        let t0 = Instant::now();
        let at = spot(&ui);
        swipe_up(&mut ui, &mut cx, at, 10.0, 6, t0);
        assert!(ui.touch.glide.is_some_and(|g| g.fling.moving_at(t0 + ms(20))));
        let selected = ui.state.selected_project;
        let row = row_under(&ui, at).expect("a row under the finger");
        assert_ne!(row, selected);
        finger(&mut ui, &mut cx, TouchPhase::Down, at, 80, t0 + ms(20));
        assert!(ui.touch.glide.is_none(), "the glide stopped");
        assert_eq!(ui.touch.due(), Some(t0 + ms(20) + LONG_PRESS), "no pressed look waits, only the hold");
        finger(&mut ui, &mut cx, TouchPhase::Up, at, 130, t0 + ms(70));
        assert_eq!(ui.state.selected_project, selected, "the touch that stopped it clicked nothing");
        // in the tail (the glide no longer moves plainly) a tap selects the row
        swipe_up(&mut ui, &mut cx, at, 10.0, 6, t0 + ms(1000));
        assert!(ui.touch.glide.is_some());
        let row = row_under(&ui, at).expect("a row under the finger");
        finger(&mut ui, &mut cx, TouchPhase::Down, at, 3000, t0 + ms(2400));
        finger(&mut ui, &mut cx, TouchPhase::Up, at, 3050, t0 + ms(2450));
        assert_eq!(ui.state.selected_project, row);
    }
    /// P8: a finger that comes down in the terminal ends the glide of the window's lists (the terminal's own touch ends its
    /// glide, and the window's touch ends the terminal's through `Pane::stop_glide`).
    #[test]
    fn a_finger_down_in_the_terminal_stops_the_lists_glide() {
        let (mut ui, mut cx) = fresh();
        let t0 = Instant::now();
        let at = spot(&ui);
        swipe_up(&mut ui, &mut cx, at, 10.0, 6, t0);
        assert!(ui.touch.glide.is_some());
        // the sample's session 14 has a terminal; choosing it does not stop the glide
        ui.run_script(ScriptAction::SelectSession(14), &mut cx);
        assert!(ui.pane.is_some() && ui.touch.glide.is_some());
        let t = ui.laid.get(crate::ui::view::TERM_VIEW).expect("the terminal").rect;
        let (x, y) = (f64::from(t.x + t.w / 2), f64::from(t.y + t.h / 2));
        ui.event(InputEvent::Touch { id: 3, phase: TouchPhase::Down, x, y, time_ms: 100 }, &mut cx);
        assert_eq!(ui.route.touch_term, [3], "the terminal's finger");
        assert!(ui.touch.glide.is_none(), "the list's glide stopped");
    }
    /// F10: a finger that stands still shows the pressed look of the row after the tap's time — only the look: nothing is
    /// selected, nothing closes; it goes when the finger leaves the slop, at the hold and at the lift.
    #[test]
    fn a_still_finger_shows_the_pressed_look_and_nothing_else() {
        let (mut ui, mut cx) = fresh();
        let t0 = Instant::now();
        let selected = ui.state.selected_project;
        // the row is drawn pressed after the tap's time, nothing is selected; the slop takes the look away
        let at = row_centre(&ui, 3);
        finger(&mut ui, &mut cx, TouchPhase::Down, at, 0, t0);
        ui.timer(t0 + ms(99), &mut cx);
        assert_eq!(ui.state.tree.pressed, None, "not before the tap's time");
        ui.timer(t0 + PRESS_SHOWN, &mut cx);
        assert_eq!(ui.state.tree.pressed, Some(project_key(3)));
        assert_eq!(ui.state.selected_project, selected);
        finger(&mut ui, &mut cx, TouchPhase::Move, (at.0, at.1 - 20.0), 150, t0 + ms(150));
        assert_eq!(ui.state.tree.pressed, None, "a scroll takes it away");
        finger(&mut ui, &mut cx, TouchPhase::Up, (at.0, at.1 - 20.0), 200, t0 + ms(200));
        // the hold takes it away too, and opens the menu
        let row1 = row_centre(&ui, 1);
        let t1 = t0 + ms(1000);
        finger(&mut ui, &mut cx, TouchPhase::Down, row1, 1000, t1);
        ui.timer(t1 + PRESS_SHOWN, &mut cx);
        assert_eq!(ui.state.tree.pressed, Some(project_key(1)));
        ui.timer(t1 + LONG_PRESS, &mut cx);
        assert_eq!(ui.state.tree.pressed, None);
        assert!(ui.menu.is_some());
        finger(&mut ui, &mut cx, TouchPhase::Up, row1, 1600, t1 + ms(600));
        // an open menu stays open under a new finger's Down and its pressed look: a row clear of the menu
        // (the menu of a project has ten items: the row under it is a copy of a pinned or recent one, `project_all_key`; the
        // row above the menu is the first)
        let menu = ui.laid.get(crate::ui::menu::menu_key()).expect("the menu").rect;
        let at = row_centre(&ui, row_under(&ui, (row1.0, f64::from(menu.y) - 70.0)).expect("a row above the menu"));
        let t2 = t1 + ms(1000);
        finger(&mut ui, &mut cx, TouchPhase::Down, at, 2000, t2);
        ui.timer(t2 + PRESS_SHOWN, &mut cx);
        assert!(ui.menu.is_some(), "the Down closes nothing");
        // the look is of what the finger is on, if anything (the menu's dimming takes the pointer)
        let under = rustam_tree::hit(&ui.laid, ui.point(at.0, at.1));
        assert!(ui.state.tree.pressed.is_none_or(|k| under.contains(&k)));
        finger(&mut ui, &mut cx, TouchPhase::Up, at, 2100, t2 + ms(100));
        assert!(ui.menu.is_none(), "the tap outside closed the menu at the lift");
        assert_eq!(ui.state.tree.pressed, None, "the lift takes the look away");
    }
    /// F3, F4: a divider of the columns is taken by a finger 10 points from it when the finger goes sideways; the same
    /// finger going up scrolls the list, a tap there clicks the row under it. Before, only a finger right on the divider
    /// took it, and at its Down.
    #[test]
    fn a_finger_near_a_divider_takes_it_sideways_scrolls_up_and_down_and_taps_the_row() {
        let (mut ui, mut cx) = fresh();
        let key = rustam_tree::Key::from_text("project-divider");
        let d = ui.laid.get(key).unwrap().rect;
        let near = (f64::from(d.x) - 10.0, 400.0);
        let t0 = Instant::now();
        // a tap 10 points right of it is a click of the session row there (left of it lies the project list's scroll bar:
        // its tap is `a_fingers_tap_at_the_right_edge_of_a_list...`)
        let right = (f64::from(d.right()) + 10.0, 400.0);
        let session = ui.model.sessions.iter().map(|s| s.id).find(|&id| ui.laid.get(crate::ui::view::session_key(id)).is_some_and(|i| { let p = ui.point(right.0, right.1); p.y >= i.rect.y && p.y < i.rect.bottom() && p.x >= i.rect.x }));
        let session = session.expect("a session row right of the divider");
        finger(&mut ui, &mut cx, TouchPhase::Down, right, 0, t0);
        finger(&mut ui, &mut cx, TouchPhase::Up, right, 50, t0);
        assert_eq!(ui.touch.clicks, [true], "a click");
        assert_eq!(ui.state.selected_session, Some(session));
        assert_eq!(ui.laid.get(key).unwrap().rect.x, d.x, "the divider stays");
        finger(&mut ui, &mut cx, TouchPhase::Down, near, 0, t0);
        assert!(ui.state.tree.capture.is_none());
        finger(&mut ui, &mut cx, TouchPhase::Move, (near.0 + 50.0, near.1 + 4.0), 20, t0);
        finger(&mut ui, &mut cx, TouchPhase::Move, (near.0 + 50.0, near.1 + 4.0), 40, t0);
        crate::app::Content::tick(&mut ui, cx.now(), &mut cx);
        assert_eq!(ui.laid.get(key).unwrap().rect.x, d.x + 50, "the column follows the finger");
        assert_eq!(offset(&ui), 0);
        finger(&mut ui, &mut cx, TouchPhase::Up, (near.0 + 50.0, near.1 + 4.0), 60, t0);
        assert!(ui.drag.is_none() && ui.state.tree.capture.is_none());
        // up and down from the same place: the list scrolls, the divider stays
        let d = ui.laid.get(key).unwrap().rect;
        let near = (f64::from(d.x) - 10.0, 400.0);
        finger(&mut ui, &mut cx, TouchPhase::Down, near, 1000, t0);
        finger(&mut ui, &mut cx, TouchPhase::Move, (near.0 + 3.0, near.1 - 40.0), 1020, t0);
        assert_eq!(offset(&ui), 40);
        assert_eq!(ui.laid.get(key).unwrap().rect.x, d.x);
        finger(&mut ui, &mut cx, TouchPhase::Up, (near.0 + 3.0, near.1 - 40.0), 2000, t0);
        assert!(ui.drag.is_none() && ui.state.tree.capture.is_none());
    }
    /// A finger's tap at the right edge of the project list, in the track of its scroll bar (10 points left of the divider),
    /// clicks the row under it: the bar is the pointer's, a finger neither swells it nor scrolls a page by it.
    #[test]
    fn a_fingers_tap_at_the_right_edge_of_a_list_clicks_the_row_and_does_not_scroll_a_page() {
        let (mut ui, mut cx) = fresh();
        let d = ui.laid.get(rustam_tree::Key::from_text("project-divider")).unwrap().rect;
        let (_, y) = row_centre(&ui, 2);
        let at = (f64::from(d.x) - 10.0, y);
        assert_ne!(ui.state.selected_project, 2);
        let t0 = Instant::now();
        finger(&mut ui, &mut cx, TouchPhase::Down, at, 0, t0);
        finger(&mut ui, &mut cx, TouchPhase::Up, at, 50, t0);
        assert_eq!(ui.touch.clicks, [true], "a click");
        assert_eq!(ui.state.selected_project, 2, "the row under the finger");
        assert_eq!(offset(&ui), 0, "no page of scroll");
    }
    /// F3, F4: the draft's edge is a node only for dragging: a finger 8 points above it takes it at once and the panel
    /// grows with it; a tap 8 points below it is the head's (it hides the panel).
    #[test]
    fn the_drafts_edge_is_taken_by_a_finger_near_it_and_a_tap_there_is_the_heads() {
        let (mut ui, mut cx) = fresh();
        ui.draft_toggle();
        ui.rebuild(&mut cx);
        let edge = ui.laid.get(crate::ui::draft::edge_key()).expect("the open panel's edge").rect;
        let panel = || crate::ui::draft::panel_key();
        let before = ui.laid.get(panel()).unwrap().rect.h;
        let at = (f64::from(edge.x + 300), f64::from(edge.y) - 8.0);
        let t0 = Instant::now();
        finger(&mut ui, &mut cx, TouchPhase::Down, at, 0, t0);
        for (k, up) in [(1, 50.0), (2, 100.0)] { finger(&mut ui, &mut cx, TouchPhase::Move, (at.0, at.1 - up), 20 * k, t0); }
        finger(&mut ui, &mut cx, TouchPhase::Up, (at.0, at.1 - 100.0), 60, t0);
        assert_eq!(ui.laid.get(panel()).unwrap().rect.h, before + 100, "the panel follows the finger");
        assert_eq!(offset(&ui), 0);
        let edge = ui.laid.get(crate::ui::draft::edge_key()).unwrap().rect;
        let on_head = (f64::from(edge.x + 300), f64::from(edge.bottom()) + 8.0);
        finger(&mut ui, &mut cx, TouchPhase::Down, on_head, 1000, t0);
        finger(&mut ui, &mut cx, TouchPhase::Up, on_head, 1050, t0);
        assert!(!ui.drafts.is_open(), "the tap went to the head under the finger");
    }
    /// P3: each finger is its own gesture. A finger standing still (the thumb that holds the tablet) takes nothing from the
    /// others: another's tap clicks, another's swipe scrolls; while one scrolls, a second one does not scroll too.
    #[test]
    fn a_finger_standing_still_does_not_take_the_touches_of_another() {
        let (mut ui, mut cx) = fresh();
        let t0 = Instant::now();
        let thumb = spot(&ui);
        finger_of(&mut ui, &mut cx, 1, TouchPhase::Down, thumb, 0, t0);
        let row = row_centre(&ui, 2);
        finger_of(&mut ui, &mut cx, 2, TouchPhase::Down, row, 100, t0);
        finger_of(&mut ui, &mut cx, 2, TouchPhase::Up, row, 150, t0);
        assert_eq!(ui.state.selected_project, 2, "the second finger's tap");
        let from = (thumb.0, thumb.1 - 100.0);
        finger_of(&mut ui, &mut cx, 3, TouchPhase::Down, from, 200, t0);
        finger_of(&mut ui, &mut cx, 3, TouchPhase::Move, (from.0, from.1 - 40.0), 220, t0);
        assert_eq!(offset(&ui), 40, "the third finger scrolls");
        finger_of(&mut ui, &mut cx, 4, TouchPhase::Down, from, 230, t0);
        finger_of(&mut ui, &mut cx, 4, TouchPhase::Move, (from.0, from.1 - 60.0), 240, t0);
        assert_eq!(offset(&ui), 40, "one finger scrolls at a time");
        finger_of(&mut ui, &mut cx, 3, TouchPhase::Move, (from.0, from.1 - 50.0), 250, t0);
        assert_eq!(offset(&ui), 50);
        for id in [3, 4] { finger_of(&mut ui, &mut cx, id, TouchPhase::Up, from, 2000, t0); }
        finger_of(&mut ui, &mut cx, 1, TouchPhase::Up, thumb, 3000, t0);
        assert!(ui.touch.fingers.is_empty());
    }
    /// F6, the hold's one dispatcher: on a button with a tooltip and no menu the hold shows the tooltip at once, above the
    /// finger; the lift clicks nothing and leaves it there; the next touch takes it away. Before, any touch event hid it.
    #[test]
    fn a_hold_on_a_button_shows_its_tooltip_above_the_finger_until_the_next_touch() {
        let (mut ui, mut cx) = fresh();
        let b = ui.laid.get(rustam_tree::Key::from_text("new-project")).expect("the + of the projects").rect;
        let at = (f64::from(b.x + b.w / 2), f64::from(b.y + b.h / 2));
        let t0 = Instant::now();
        finger(&mut ui, &mut cx, TouchPhase::Down, at, 0, t0);
        ui.timer(t0 + LONG_PRESS, &mut cx);
        assert!(ui.menu.is_none());
        assert_eq!(ui.tip.shown(), Some("New project (Ctrl+Shift+N)"));
        let plate = ui.laid.get(super::super::tooltip::tip_key()).expect("the plate").rect;
        let y = ui.point(at.0, at.1).y;
        assert!(plate.bottom() <= y || plate.y >= y, "clear of the finger's point: {plate:?} {y}");
        ui.event(InputEvent::Touch { id: 0, phase: TouchPhase::Up, x: at.0, y: at.1, time_ms: 800 }, &mut cx);
        assert!(ui.touch.clicks.is_empty(), "the lift clicked nothing");
        assert!(ui.tip.shown().is_some(), "it stays after the lift");
        let elsewhere = spot(&ui);
        ui.event(InputEvent::Touch { id: 5, phase: TouchPhase::Down, x: elsewhere.0, y: elsewhere.1, time_ms: 2000 }, &mut cx);
        assert!(ui.tip.shown().is_none() && ui.laid.get(super::super::tooltip::tip_key()).is_none(), "the next touch took it away");
    }
    /// F2: after the menu of its hold, a finger that goes on more than 16 points without lifting takes a row that may be
    /// dragged in the hand (the menu closes); less, the menu stays. A row that may not be dragged keeps its menu.
    #[test]
    fn after_the_menu_of_its_hold_a_finger_that_goes_on_takes_the_row_in_the_hand() {
        for granted in [true, false] {
            let (mut ui, mut cx) = fresh();
            if granted { ui.registry = crate::ui::registry::Gate::granted(Box::new(|| Err("no registry in the test".to_owned()))); }
            ui.rebuild(&mut cx);
            let at = row_centre(&ui, 0);
            assert_eq!(ui.laid.get(project_key(0)).unwrap().behave.drag, granted);
            let t0 = Instant::now();
            finger(&mut ui, &mut cx, TouchPhase::Down, at, 0, t0);
            ui.timer(t0 + LONG_PRESS, &mut cx);
            assert!(ui.menu.is_some());
            finger(&mut ui, &mut cx, TouchPhase::Move, (at.0, at.1 + 12.0), 600, t0);
            assert!(ui.menu.is_some() && ui.reorder_lanes().pinned.held.is_none(), "a finger's slide at the lift keeps the menu");
            finger(&mut ui, &mut cx, TouchPhase::Move, (at.0, at.1 + 30.0), 650, t0);
            finger(&mut ui, &mut cx, TouchPhase::Move, (at.0, at.1 + 60.0), 700, t0);
            if granted {
                assert!(ui.menu.is_none(), "the menu closed");
                assert_eq!(ui.reorder_lanes().pinned.held, Some(0), "the row is in the hand");
            } else {
                assert!(ui.menu.is_some() && ui.reorder_lanes().pinned.held.is_none());
            }
            finger(&mut ui, &mut cx, TouchPhase::Up, (at.0, at.1 + 60.0), 800, t0);
            assert!(ui.reorder_lanes().pinned.held.is_none() && ui.state.tree.capture.is_none(), "the lift drops it");
        }
    }
    /// F8: in the picture viewer a sideways swipe past 40 points steps to the next picture (to the left) or the one before
    /// (to the right); a shorter one does nothing; a tap still closes the viewer.
    #[test]
    fn a_sideways_swipe_steps_the_picture_viewer_and_a_tap_closes_it() {
        let (mut ui, mut cx) = fresh();
        let paths = ["/nowhere/a.png", "/nowhere/b.png", "/nowhere/c.png"].map(std::path::PathBuf::from).to_vec();
        ui.gallery_open(paths, 0, &mut cx);
        let at = (700.0, 450.0);
        let t0 = Instant::now();
        let swipe = |ui: &mut Ui, cx: &mut Cx, dx: f64, ms: u32| {
            finger(ui, cx, TouchPhase::Down, at, ms, t0);
            finger(ui, cx, TouchPhase::Move, (at.0 + dx / 2.0, at.1 + 6.0), ms + 20, t0);
            finger(ui, cx, TouchPhase::Up, (at.0 + dx, at.1 + 10.0), ms + 40, t0);
        };
        swipe(&mut ui, &mut cx, -60.0, 0);
        assert_eq!(ui.gallery.position(), Some((1, 3)), "to the left: the next one");
        swipe(&mut ui, &mut cx, -30.0, 1000);
        assert_eq!(ui.gallery.position(), Some((1, 3)), "too short");
        swipe(&mut ui, &mut cx, 60.0, 2000);
        assert_eq!(ui.gallery.position(), Some((0, 3)), "to the right: the one before");
        finger(&mut ui, &mut cx, TouchPhase::Down, at, 3000, t0);
        finger(&mut ui, &mut cx, TouchPhase::Up, at, 3050, t0);
        assert!(!ui.gallery_is_open(), "a tap closes it");
    }
    /// The mark "made by a finger" (`Ui::by_finger`): the click of a finger's tap carries it, the pointer's own click does
    /// not, and it is off outside the finger's events.
    #[test]
    fn a_fingers_click_is_marked_as_the_fingers() {
        let (mut ui, mut cx) = fresh();
        let at = row_centre(&ui, 2);
        let t0 = Instant::now();
        finger(&mut ui, &mut cx, TouchPhase::Down, at, 0, t0);
        finger(&mut ui, &mut cx, TouchPhase::Up, at, 50, t0);
        let (x, y) = row_centre(&ui, 3);
        ui.event(InputEvent::PointerMove { x, y }, &mut cx);
        ui.event(InputEvent::PointerButton { x, y, button: LEFT, pressed: true }, &mut cx);
        ui.event(InputEvent::PointerButton { x, y, button: LEFT, pressed: false }, &mut cx);
        assert_eq!(ui.touch.clicks, [true, false]);
        assert!(!ui.by_finger());
    }
}
