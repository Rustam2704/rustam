//! The toasts: a short line over the bottom edge of the work area that goes away by itself ("Path copied!", the
//! error of an action).
//!
//! Who owns what:
//! - the queue, the one that is shown and its time: `Toasts` (the field `Ui.toasts`), nobody else. One toast is shown
//!   at a time, the next ones wait their turn; the time is one exact moment (`Toasts::due`), never a ticking timer.
//!   `Ui` only hands that moment to the loop's single exact-time slot together with the script's and the node's;
//! - on screen: `branch` makes the toast a branch "over" the root (a plain overlay of the tree, no surface of its own,
//!   it does not dim the window and takes no keys);
//! - the width: it is measured when the window is rebuilt (`fit`) because the toast is centred over the work area;
//! - going away: by the moment, or by a click on the toast; at once, with no frames of fading.
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use rustam_tree::{Align, Anchor, Behave, Color, Cursor, Edges, Fills, Key, Kind, Measure, Node, Overlay, Point, RectPx, Side, Span, Stroke, TextSpec, logical_px};
use super::text::rgba;
use super::widgets::text;

/// How long a plain toast stays: the old hub's inventory gives no number (libadwaita's default), so 3 s.
pub const PLAIN: Duration = Duration::from_secs(3);
/// An error stays longer: the old hub's only number in the inventory is 8 s (the config problem toast).
pub const ERROR: Duration = Duration::from_secs(8);
const PAD_X: f32 = 16.0;
const PAD_Y: f32 = 9.0;
/// The gap between the toast and the bottom edge of the work area.
const MARGIN: f32 = 24.0;
const MAX_CHARS: usize = 160;

pub fn toast_key() -> Key { Key::from_text("toast") }

struct Entry { text: String, error: bool }
struct Shown { entry: Entry, until: Instant, width_px: i32 }

#[derive(Default)]
pub struct Toasts { queue: VecDeque<Entry>, shown: Option<Shown> }

impl Toasts {
    /// A new toast: shown at once when nothing is shown, otherwise it waits. True when the screen changed.
    pub fn push(&mut self, text: impl Into<String>, error: bool, now: Instant) -> bool {
        let mut text: String = text.into();
        if text.chars().count() > MAX_CHARS { text = text.chars().take(MAX_CHARS - 1).collect::<String>() + "…"; }
        self.queue.push_back(Entry { text, error });
        if self.shown.is_some() { return false; }
        self.show_next(now); true
    }
    fn show_next(&mut self, now: Instant) {
        self.shown = self.queue.pop_front().map(|entry| {
            let until = now + if entry.error { ERROR } else { PLAIN };
            Shown { entry, until, width_px: 0 }
        });
    }
    /// The moment the shown toast goes away; `None` when nothing is shown (so nothing is asked of the loop).
    pub fn due(&self) -> Option<Instant> { self.shown.as_ref().map(|s| s.until) }
    pub fn is_shown(&self) -> bool { self.shown.is_some() }
    #[cfg(test)]
    pub fn current(&self) -> Option<(&str, bool)> { self.shown.as_ref().map(|s| (s.entry.text.as_str(), s.entry.error)) }
    #[cfg(test)]
    pub fn waiting(&self) -> usize { self.queue.len() }
    /// The time has come: the shown toast goes and the next one (if any) starts its own time. True when the screen changed.
    pub fn expire(&mut self, now: Instant) -> bool {
        if !self.shown.as_ref().is_some_and(|s| s.until <= now) { return false; }
        self.show_next(now); true
    }
    /// A click on the toast: it goes at once, the next one starts. True when the screen changed.
    pub fn dismiss(&mut self, now: Instant) -> bool {
        if self.shown.is_none() { return false; }
        self.show_next(now); true
    }
    /// Measure the shown toast (device pixels): the layout needs its width to put it in the middle.
    pub fn fit(&mut self, measure: &impl Measure, scale120: u32) {
        let Some(shown) = self.shown.as_mut() else { return };
        let inner = measure.text(&spec(&shown.entry.text), None, scale120).w;
        shown.width_px = inner + 2 * logical_px(PAD_X, scale120);
    }
    /// The toast as a branch over the root, centred over `work` at its bottom edge; `None` when nothing is shown.
    pub fn branch(&self, work: RectPx, scale120: u32) -> Option<Node> {
        let shown = self.shown.as_ref()?;
        let (fill, edge) = if shown.entry.error { (rgba(74, 28, 28), rgba(150, 60, 56)) } else { (rgba(32, 40, 46), rgba(58, 66, 73)) };
        let mut n = Node::new(toast_key(), Kind::Row);
        n.flex.align = Align::Center;
        n.style.radius = 8.0;
        n.style.padding = Edges { left: PAD_X, top: PAD_Y, right: PAD_X, bottom: PAD_Y };
        n.style.fill = Some(Fills { normal: fill, hover: None, pressed: None, disabled: None, selected: None });
        n.style.stroke = Some(Stroke { color: edge, width: 1.0 });
        n.behave = Behave { click: true, cursor: Cursor::Hand, ..Behave::default() };
        n.children.push(text(toast_key().child_text("label"), shown.entry.text.as_str(), rgba(232, 238, 242), 13.0, false));
        let anchor = Point { x: work.x + (work.w - shown.width_px) / 2, y: work.bottom() - logical_px(MARGIN, scale120) };
        n.overlay = Some(Overlay { anchor: Anchor::Point(anchor), min_width_of_anchor: false, prefer: Side::Above, modal: false });
        Some(n)
    }
}
fn spec(value: &str) -> TextSpec {
    TextSpec { spans: vec![Span { text: value.to_string(), color: Color { r: 232, g: 238, b: 242, a: 255 }, size: 13.0, weight: 400, italic: false, image: None }], ..TextSpec::default() }
}

impl super::Ui {
    /// A toast: a line over the work area that goes by itself.
    pub fn toast(&mut self, text: impl Into<String>, cx: &mut crate::app::Cx) { self.toast_with(text, false, cx); }
    /// The same, for the error of an action (another colour, stays longer).
    pub fn toast_error(&mut self, text: impl Into<String>, cx: &mut crate::app::Cx) { self.toast_with(text, true, cx); }
    fn toast_with(&mut self, text: impl Into<String>, error: bool, cx: &mut crate::app::Cx) {
        if self.toasts.push(text, error, Instant::now()) { self.request_dues(cx); self.rebuild(cx); }
    }
    /// The exact times of the four owners of the loop's one slot — the script, the terminal node, the toasts, the
    /// finger's long touch — are asked together, so whoever asks last does not wipe the others out.
    pub(super) fn request_dues(&self, cx: &mut crate::app::Cx) {
        for due in self.schedule.due().into_iter().chain(self.pane_due).chain(self.toasts.due()).chain(self.touch.due()) { cx.request_timer_at(due); }
    }
    /// A click on the toast closes it at once.
    pub(super) fn toast_clicked(&mut self, cx: &mut crate::app::Cx) -> bool {
        let changed = self.toasts.dismiss(Instant::now());
        if changed { self.request_dues(cx); }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use crate::app::{Board, Content, Cx, Rect, Size};
    use crate::ui::menu::{Act, Target};
    use crate::ui::model::{Model, ProjectRow, Status};
    use crate::ui::{ScriptAction, Ui, UiStats, parse_script};
    use crate::wl::input::InputEvent;

    fn ui() -> (Ui, Cx) {
        let project = ProjectRow { id: 0, name: "p".into(), path: "/p".into(), dir: "/tmp/p".into(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: None };
        let model = Model { projects: vec![project], ..Model::default() };
        let mut ui = Ui::new(model, Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        cx.take_marks(Rect::new(0, 0, 1405, 942));
        (ui, cx)
    }
    fn secs(n: u64) -> Duration { Duration::from_secs(n) }

    #[test]
    fn two_toasts_are_shown_one_after_the_other_and_then_nothing_asks_for_time() {
        let t0 = Instant::now();
        let mut t = Toasts::default();
        assert!(t.due().is_none());
        assert!(t.push("first", false, t0));
        assert!(!t.push("second", false, t0), "the second waits");
        assert_eq!((t.current(), t.waiting(), t.due()), (Some(("first", false)), 1, Some(t0 + PLAIN)));
        assert!(!t.expire(t0 + PLAIN - Duration::from_millis(1)), "not before its time");
        assert!(t.expire(t0 + PLAIN));
        assert_eq!((t.current(), t.waiting(), t.due()), (Some(("second", false)), 0, Some(t0 + 2 * PLAIN)));
        assert!(t.expire(t0 + 2 * PLAIN));
        assert!(t.current().is_none() && t.due().is_none(), "no toast, no time asked");
        assert!(!t.expire(t0 + secs(100)));
    }
    #[test]
    fn an_error_stays_longer_and_a_click_closes_at_once() {
        let t0 = Instant::now();
        let mut t = Toasts::default();
        t.push("bad", true, t0); t.push("next", false, t0);
        assert_eq!(t.due(), Some(t0 + ERROR));
        assert!(t.dismiss(t0 + secs(1)));
        assert_eq!((t.current(), t.due()), (Some(("next", false)), Some(t0 + secs(1) + PLAIN)));
        assert!(t.dismiss(t0 + secs(2)));
        assert!(t.current().is_none() && t.due().is_none());
        assert!(!t.dismiss(t0 + secs(3)));
    }
    #[test]
    fn a_toast_is_a_branch_over_the_root_and_a_click_on_it_closes_it() {
        let (mut ui, mut cx) = ui();
        ui.toast("Path copied!", &mut cx);
        let item = ui.laid.get(toast_key()).expect("the toast is laid out");
        assert!(item.overlay.is_some_and(|o| !o.modal) && item.dim.is_none(), "an overlay of the tree that does not dim");
        let work = ui.laid.get(Key::from_text("work-panel")).unwrap().rect;
        assert!(item.rect.bottom() <= work.bottom() && item.rect.y > work.bottom() - 120, "{:?} in {work:?}", item.rect);
        let r = item.rect;
        let (x, y) = (f64::from(r.x + r.w / 2), f64::from(r.y + r.h / 2));
        ui.event(InputEvent::PointerMove { x, y }, &mut cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, &mut cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, &mut cx);
        assert!(!ui.toasts.is_shown() && ui.laid.get(toast_key()).is_none());
        assert!(ui.toasts.due().is_none());
    }
    #[test]
    fn the_time_of_the_toast_goes_through_the_timer_and_leaves_the_script_and_the_node_alone() {
        let (mut ui, mut cx) = ui();
        let t0 = Instant::now();
        // The script's next step is 5 s away, the node's 20 s: the toast's 3 s is the earliest, and the others must survive it.
        ui.schedule = crate::ui::Schedule::new(parse_script("wait 5000;hover 1,1").unwrap());
        ui.schedule.start(t0);
        ui.schedule.take_due(t0);
        ui.pane_due = Some(t0 + secs(20));
        ui.toast("Path copied!", &mut cx);
        let (toast_due, script_due) = (ui.toasts.due().unwrap(), ui.schedule.due().unwrap());
        assert_eq!(cx.take_timer(), Some(toast_due.min(script_due)), "the earliest of the three is asked");
        assert!(toast_due < script_due);
        // The toast's moment comes: it goes, the others stay in their owners and are asked again, the toast's is not.
        ui.timer(toast_due + Duration::from_millis(1), &mut cx);
        assert!(ui.toasts.current().is_none() && ui.toasts.due().is_none());
        assert_eq!((ui.schedule.due(), ui.pane_due), (Some(script_due), Some(t0 + secs(20))));
        assert_eq!(cx.take_timer(), Some(script_due));
        // Asked together again: the earliest wins and nothing is lost in the owners.
        ui.toast("again", &mut cx);
        assert_eq!(cx.take_timer(), ui.schedule.due().into_iter().chain(ui.pane_due).chain(ui.toasts.due()).min());
        assert!(ui.pane_due.is_some() && ui.toasts.due().is_some() && ui.schedule.due().is_some());
    }
    #[test]
    fn copy_path_of_a_project_shows_path_copied_and_the_script_makes_a_toast() {
        let (mut ui, mut cx) = ui();
        ui.run_act(Act::CopyPath, Target::Project(0), &mut cx);
        assert_eq!(cx.take_copies(), vec![(Board::Clipboard, "/tmp/p".to_string())]);
        assert_eq!(ui.toasts.current(), Some(("Path copied!", false)));
        let list = parse_script("toast Done it;toast-x").map(|_| ());
        assert!(list.is_err(), "an unknown word stays an error");
        let list = parse_script("toast Done it").unwrap();
        assert!(matches!(&list[0], ScriptAction::Toast(t) if t == "Done it"));
        ui.run_script(list[0].clone(), &mut cx);
        assert_eq!(ui.toasts.waiting(), 1, "the second waits for the first");
    }
}
