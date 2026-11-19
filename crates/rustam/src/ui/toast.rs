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
//! - going away: by the moment, or by a click on the toast; at once, with no frames of fading;
//! - a button (optional, the old hub's `toast_with_action`): its caption and action travel with the toast in the queue;
//!   such a toast stays 8 s; a click on the button takes the action out (`Toasts::press`), the toast goes and `Ui` runs
//!   the action. The config problem of the start is one ("OK", `Ui::config_problem`);
//! - over what: the window's dialogs cover the toast, except the settings page — the old hub said the trash's result on
//!   the Settings dialog itself, so there the toast is drawn over the page (`Ui::compose`).
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use rustam_tree::{Align, Anchor, Behave, Color, Cursor, Edges, Fills, Key, Kind, Measure, Node, Overlay, Point, RectPx, Side, Span, Stroke, TextSpec, logical_px};
use super::text::rgba;
use super::widgets::{TEXT, text};

/// How long a plain toast stays: the old hub's inventory gives no number (libadwaita's default), so 3 s.
pub const PLAIN: Duration = Duration::from_secs(3);
/// An error and a toast with a button stay longer: the old hub's `toast_with_action` sets 8 s (the config problem toast).
pub const ERROR: Duration = Duration::from_secs(8);
const PAD_X: f32 = 16.0;
const PAD_Y: f32 = 9.0;
/// The button of a toast: its inner padding across and the gap between it and the text.
const BUTTON_PAD: f32 = 10.0;
const BUTTON_GAP: f32 = 12.0;
/// The gap between the toast and the bottom edge of the work area.
const MARGIN: f32 = 24.0;
const MAX_CHARS: usize = 160;

pub fn toast_key() -> Key { Key::from_text("toast") }
/// The button of the shown toast.
pub fn toast_button_key() -> Key { toast_key().child_text("button") }

/// What the button of a toast does (after the toast has gone).
pub type ToastAction = Box<dyn FnOnce(&mut super::Ui, &mut crate::app::Cx)>;
/// The button of a toast: its caption and its action (the old hub's `set_button_label` and `connect_button_clicked`).
pub struct ToastButton { pub label: String, pub action: ToastAction }

struct Entry { text: String, error: bool, button: Option<ToastButton> }
struct Shown { entry: Entry, until: Instant, width_px: i32 }

#[derive(Default)]
pub struct Toasts { queue: VecDeque<Entry>, shown: Option<Shown> }

impl Toasts {
    /// A new toast without a button (the window's own toasts go through `push_with`).
    #[cfg(test)]
    pub fn push(&mut self, text: impl Into<String>, error: bool, now: Instant) -> bool { self.push_with(text, error, None, now) }
    /// A new toast, with a button or without: shown at once when nothing is shown, otherwise it waits. True when the
    /// screen changed.
    pub fn push_with(&mut self, text: impl Into<String>, error: bool, button: Option<ToastButton>, now: Instant) -> bool {
        let mut text: String = text.into();
        if text.chars().count() > MAX_CHARS { text = text.chars().take(MAX_CHARS - 1).collect::<String>() + "…"; }
        self.queue.push_back(Entry { text, error, button });
        if self.shown.is_some() { return false; }
        self.show_next(now); true
    }
    fn show_next(&mut self, now: Instant) {
        self.shown = self.queue.pop_front().map(|entry| {
            let until = now + if entry.error || entry.button.is_some() { ERROR } else { PLAIN };
            Shown { entry, until, width_px: 0 }
        });
    }
    /// A click on the button of the shown toast: the toast goes (the next one starts) and its action is handed back to
    /// be run. `None`: no toast with a button is shown.
    pub fn press(&mut self, now: Instant) -> Option<ToastAction> {
        let button = self.shown.as_mut()?.entry.button.take()?;
        self.show_next(now);
        Some(button.action)
    }
    #[cfg(test)]
    pub fn button(&self) -> Option<&str> { self.shown.as_ref()?.entry.button.as_ref().map(|b| b.label.as_str()) }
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
        let mut inner = measure.text(&spec(&shown.entry.text), None, scale120).w;
        if let Some(button) = &shown.entry.button {
            inner += measure.text(&spec(&button.label), None, scale120).w + logical_px(2.0 * BUTTON_PAD + BUTTON_GAP, scale120);
        }
        shown.width_px = inner + 2 * logical_px(PAD_X, scale120);
    }
    /// The toast as a branch over the root, centred over `work` at its bottom edge; `None` when nothing is shown.
    pub fn branch(&self, work: RectPx, scale120: u32) -> Option<Node> {
        let shown = self.shown.as_ref()?;
        // One look for every toast: the old hub's toasts are all a plain `adw::Toast` (no style class of their own, its
        // `style.css` has none for toasts), an error included; an error differs only in how long it stays.
        let (fill, edge) = (rgba(32, 40, 46), rgba(58, 66, 73));
        let mut n = Node::new(toast_key(), Kind::Row);
        n.flex.align = Align::Center;
        n.style.radius = 8.0;
        n.style.padding = Edges { left: PAD_X, top: PAD_Y, right: PAD_X, bottom: PAD_Y };
        n.style.fill = Some(Fills { normal: fill, hover: None, pressed: None, disabled: None, selected: None });
        n.style.stroke = Some(Stroke { color: edge, width: 1.0 });
        n.behave = Behave { click: true, cursor: Cursor::Hand, ..Behave::default() };
        n.children.push(text(toast_key().child_text("label"), shown.entry.text.as_str(), TEXT, 13.0, false));
        if let Some(button) = &shown.entry.button {
            n.flex.gap = BUTTON_GAP;
            let mut b = Node::new(toast_button_key(), Kind::Row);
            b.flex.align = Align::Center;
            b.style.radius = 6.0;
            b.style.padding = Edges { left: BUTTON_PAD, top: 4.0, right: BUTTON_PAD, bottom: 4.0 };
            let white = |a: u8| Color { r: 255, g: 255, b: 255, a };
            b.style.fill = Some(Fills { normal: white(24), hover: Some(white(44)), pressed: Some(white(64)), disabled: None, selected: None });
            b.behave = Behave { hover: true, click: true, cursor: Cursor::Hand, ..Behave::default() };
            b.children.push(text(toast_button_key().child_text("label"), button.label.as_str(), TEXT, 13.0, false));
            n.children.push(b);
        }
        let anchor = Point { x: work.x + (work.w - shown.width_px) / 2, y: work.bottom() - logical_px(MARGIN, scale120) };
        n.overlay = Some(Overlay { anchor: Anchor::Point(anchor), min_width_of_anchor: false, prefer: Side::Above, modal: false });
        Some(n)
    }
}
fn spec(value: &str) -> TextSpec {
    TextSpec { spans: vec![Span { text: value.to_string(), color: TEXT, size: 13.0, weight: 400, italic: false, image: None, family: None }], ..TextSpec::default() }
}

impl super::Ui {
    /// A toast: a line over the work area that goes by itself.
    pub fn toast(&mut self, text: impl Into<String>, cx: &mut crate::app::Cx) { self.toast_with(text, false, cx); }
    /// The same, for the error of an action (the same look, stays longer).
    pub fn toast_error(&mut self, text: impl Into<String>, cx: &mut crate::app::Cx) { self.toast_with(text, true, cx); }
    fn toast_with(&mut self, text: impl Into<String>, error: bool, cx: &mut crate::app::Cx) { self.toast_button_with(text, error, None, cx); }
    /// A toast with a button (`label`, `action`): it stays 8 s, a click on the button runs the action and closes it.
    pub fn toast_button_with(&mut self, text: impl Into<String>, error: bool, button: Option<ToastButton>, cx: &mut crate::app::Cx) {
        if self.toasts.push_with(text, error, button, Instant::now()) { self.request_dues(cx); self.rebuild(cx); }
    }
    /// A problem of the hub's `config.toml` (at the start, and when a new load brings a new one): a toast with "OK", as
    /// the old hub's `config_problem`.
    pub fn config_problem(&mut self, problem: impl Into<String>, cx: &mut crate::app::Cx) {
        self.toast_button_with(problem, true, Some(ToastButton { label: "OK".into(), action: Box::new(|_, _| {}) }), cx);
    }
    /// A click on the button of the toast (the script's `toast-button`): the toast goes, its action runs.
    pub(super) fn toast_button(&mut self, cx: &mut crate::app::Cx) -> bool {
        let Some(action) = self.toasts.press(Instant::now()) else { return false };
        self.request_dues(cx);
        action(self, cx);
        true
    }
    /// The exact times of the four owners of the loop's one slot — the script, the terminal node, the toasts, the
    /// finger's long touch — are asked together, so whoever asks last does not wipe the others out.
    pub(super) fn request_dues(&self, cx: &mut crate::app::Cx) {
        for due in self.schedule.due().into_iter().chain(self.pane_due).chain(self.toasts.due()).chain(self.touch.due()).chain(self.tip.due()).chain(self.usage.due()).chain(self.reader.edge_due()) { cx.request_timer_at(due); }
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
        // The same look as a plain toast (the old hub's toasts are all a plain `adw::Toast`): only the time differs.
        let look = |t: &Toasts| t.branch(RectPx { x: 0, y: 0, w: 800, h: 600 }, 120).map(|n| (n.style.fill.map(|f| f.normal), n.style.stroke.map(|s| s.color)));
        let error = look(&t);
        let mut plain = Toasts::default();
        plain.push("fine", false, t0);
        assert!(error.is_some() && error == look(&plain), "{error:?}");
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
    fn press_at(ui: &mut Ui, cx: &mut Cx, key: Key) {
        let r = ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} is not laid out")).rect;
        let (x, y) = (f64::from(r.x + r.w / 2), f64::from(r.y + r.h / 2));
        ui.event(InputEvent::PointerMove { x, y }, cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, cx);
    }
    #[test]
    fn a_click_on_the_button_runs_its_action_and_closes_the_toast_and_the_next_one_comes() {
        let (mut ui, mut cx) = ui();
        let ran = std::rc::Rc::new(std::cell::Cell::new(0));
        let r2 = ran.clone();
        ui.toast_button_with("It runs in another terminal", false, Some(ToastButton { label: "Show".into(), action: Box::new(move |ui, cx| { r2.set(r2.get() + 1); ui.toast("shown", cx); }) }), &mut cx);
        ui.toast("next", &mut cx);
        assert_eq!((ui.toasts.button(), ui.toasts.waiting()), (Some("Show"), 1));
        let (toast, button) = (ui.laid.get(toast_key()).unwrap().rect, ui.laid.get(toast_button_key()).expect("the button is laid out").rect);
        assert!(button.x > toast.x && button.right() <= toast.right() && button.y >= toast.y && button.bottom() <= toast.bottom(), "{button:?} in {toast:?}");
        press_at(&mut ui, &mut cx, toast_button_key());
        assert_eq!(ran.get(), 1, "the action ran once");
        assert_eq!((ui.toasts.current(), ui.toasts.waiting()), (Some(("next", false)), 1), "the toast went, the next came, the action's own waits");
        assert!(ui.toasts.press(Instant::now()).is_none(), "a toast without a button has nothing to press");
        // The script's word presses it too.
        ui.toast_button_with("again", false, Some(ToastButton { label: "OK".into(), action: Box::new(|_, _| {}) }), &mut cx);
        ui.toasts.dismiss(Instant::now());
        ui.toasts.dismiss(Instant::now());
        assert_eq!(ui.toasts.button(), Some("OK"));
        ui.run_script(parse_script("toast-button").unwrap().remove(0), &mut cx);
        assert!(!ui.toasts.is_shown());
    }
    #[test]
    fn a_config_problem_is_a_toast_with_ok_for_eight_seconds() {
        let (mut ui, mut cx) = ui();
        let t0 = Instant::now();
        ui.config_problem("/x/config.toml is not used — built-in defaults apply: line 2", &mut cx);
        assert_eq!((ui.toasts.current(), ui.toasts.button()), (Some(("/x/config.toml is not used — built-in defaults apply: line 2", true)), Some("OK")));
        let due = ui.toasts.due().unwrap();
        assert!(due >= t0 + ERROR && due <= Instant::now() + ERROR && ERROR == secs(8));
        let mut t = Toasts::default();
        t.push_with("plain with a button", false, Some(ToastButton { label: "OK".into(), action: Box::new(|_, _| {}) }), t0);
        assert_eq!(t.due(), Some(t0 + ERROR), "a button keeps any toast 8 s");
        assert!(matches!(parse_script("toast-ok Some problem;toast-button").unwrap().as_slice(), [ScriptAction::ToastOk(t), ScriptAction::ToastButton] if t == "Some problem"));
        ui.run_script(ScriptAction::ToastOk("p".into()), &mut cx);
        assert_eq!(ui.toasts.waiting(), 1);
    }
}
