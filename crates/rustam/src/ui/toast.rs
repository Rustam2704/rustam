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
use rustam_tree::{Align, Anchor, Behave, Cursor, Edges, Fills, Key, Kind, Leaf, Measure, Node, Overlay, Point, RectPx, Side, Span, Stroke, TextSpec, logical_px};
use super::text::rgba;
use super::widgets::{fixed, text};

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
/// A bound on what is ever measured; the real limit of a long text is `MAX_LINES`.
const MAX_CHARS: usize = 480;
/// The widest a toast grows (logical px, the plate with its padding and button); a text that does not fit one line of it
/// wraps by words (a path without spaces: after each "/", or between letters) into at most `MAX_LINES` lines, then "…".
const MAX_WIDTH: f32 = 560.0;
const MAX_LINES: i32 = 6;

pub fn toast_key() -> Key { Key::from_text("toast") }
/// The button of the shown toast.
pub fn toast_button_key() -> Key { toast_key().child_text("button") }

/// What the button of a toast does (after the toast has gone).
pub type ToastAction = Box<dyn FnOnce(&mut super::Ui, &mut crate::app::Cx)>;
/// The button of a toast: its caption and its action (the old hub's `set_button_label` and `connect_button_clicked`).
pub struct ToastButton { pub label: String, pub action: ToastAction }

/// `progress`: a step of a long run (the batch of summaries, "2/7 … /path"): the next step replaces it.
struct Entry { text: String, error: bool, button: Option<ToastButton>, progress: bool, long: bool }
impl Entry {
    /// How long it stays once shown.
    fn life(&self) -> Duration { if self.error || self.button.is_some() || self.long { ERROR } else { PLAIN } }
    /// The same message: the same text and kind, and no button (a button's action is its own, never merged).
    fn same(&self, other: &Entry) -> bool { self.button.is_none() && other.button.is_none() && self.error == other.error && self.text == other.text }
}
/// `width_px`, `wrap_px` and `cut` are the measure of `Toasts::fit`: the plate's width; the width of the text when it
/// wraps (`None`: one line); the text shortened to `MAX_LINES` lines (`None`: the whole text).
struct Shown { entry: Entry, until: Instant, width_px: i32, wrap_px: Option<i32>, cut: Option<String> }
impl Shown {
    fn new(entry: Entry, now: Instant) -> Self { Self { until: now + entry.life(), entry, width_px: 0, wrap_px: None, cut: None } }
    /// The text as drawn.
    fn text(&self) -> &str { self.cut.as_deref().unwrap_or(&self.entry.text) }
}

/// How many toasts may wait behind the shown one; past it the oldest waiting one goes (the newest tell what is now).
pub const WAITING: usize = 5;

#[derive(Default)]
pub struct Toasts {
    queue: VecDeque<Entry>, shown: Option<Shown>,
    /// The line of a window that takes over from another build ("Updated to rustam …"), until the hand-over comes to it
    /// (`Content::took_over`).
    arrival: Option<(rustam_proto::build::Build, rustam_proto::build::Build)>,
    /// A build that did not come up, until the first load of `config.toml` has said the window's language (`Ui::start_failed_waits`).
    failed: Option<Failed>,
}
/// What the toast of a build that did not come up says (`Ui::toast_start_failed`).
pub(super) struct Failed { id: String, why: Option<String>, unit: Option<String> }

impl Toasts {
    /// A new toast without a button (the window's own toasts go through `push_with`).
    #[cfg(test)]
    pub fn push(&mut self, text: impl Into<String>, error: bool, now: Instant) -> bool { self.push_with(text, error, None, now) }
    /// A new toast, with a button or without: shown at once when nothing is shown, otherwise it waits. True when the
    /// screen or the shown toast's time changed.
    pub fn push_with(&mut self, text: impl Into<String>, error: bool, button: Option<ToastButton>, now: Instant) -> bool {
        self.add(Entry { text: text.into(), error, button, progress: false, long: false }, now)
    }
    /// A step of a long run: it replaces the step before it — on screen when that one is shown and nothing waits,
    /// otherwise in the queue (it goes to the back, after what the run said since). True as `push_with`.
    pub fn push_progress(&mut self, text: impl Into<String>, now: Instant) -> bool {
        self.add(Entry { text: text.into(), error: false, button: None, progress: true, long: false }, now)
    }
    /// A step of a run that is slow between its steps (a download): as `push_progress`, and it stays as long as an error
    /// does, so the gap between two steps is not blank.
    pub fn push_step(&mut self, text: impl Into<String>, now: Instant) -> bool {
        self.add(Entry { text: text.into(), error: false, button: None, progress: true, long: true }, now)
    }
    /// A plain toast that stays as long as an error does: the only sign of what happened (the window that took over).
    pub fn push_long(&mut self, text: impl Into<String>, now: Instant) -> bool {
        self.add(Entry { text: text.into(), error: false, button: None, progress: false, long: true }, now)
    }
    /// The run that told its steps is over: its step goes, on screen and in the queue, and the next toast starts. True
    /// when the screen changed.
    pub fn end_progress(&mut self, now: Instant) -> bool {
        self.queue.retain(|e| !e.progress);
        if !self.shown.as_ref().is_some_and(|s| s.entry.progress) { return false; }
        self.show_next(now);
        true
    }
    /// The one way into the queue. A message equal to one that waits is not queued again; equal to the shown one, it
    /// starts the shown one's time again (or, when others wait, is dropped). The queue keeps at most `WAITING`.
    fn add(&mut self, mut entry: Entry, now: Instant) -> bool {
        if entry.text.chars().count() > MAX_CHARS { entry.text = entry.text.chars().take(MAX_CHARS - 1).collect::<String>() + "…"; }
        if entry.progress {
            if self.queue.is_empty() && self.shown.as_ref().is_some_and(|s| s.entry.progress) {
                self.shown = Some(Shown::new(entry, now));
                return true;
            }
            self.queue.retain(|e| !e.progress);
        }
        if self.queue.iter().any(|e| e.same(&entry)) { return false; }
        if let Some(shown) = self.shown.as_mut().filter(|s| s.entry.same(&entry)) {
            if !self.queue.is_empty() { return false; }
            shown.until = now + shown.entry.life();
            return true;
        }
        if self.queue.len() >= WAITING {
            // The oldest that only tells something goes; one with a button is an offer the user can still take ("Restart
            // now"), so it keeps its place unless every waiting toast has one.
            let plain = self.queue.iter().position(|e| e.button.is_none()).unwrap_or(0);
            self.queue.remove(plain);
        }
        self.queue.push_back(entry);
        if self.shown.is_some() { return false; }
        self.show_next(now); true
    }
    fn show_next(&mut self, now: Instant) {
        self.shown = self.queue.pop_front().map(|entry| Shown::new(entry, now));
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
    /// Measure the shown toast (device pixels): the layout needs its width to put it in the middle. `avail_px` is the
    /// width of the work area it stands over. A text that is one line of up to `MAX_WIDTH` (and of the work area less
    /// its margins) stays one line, as wide as it is; a longer one is as wide as the most allowed and wraps, its height
    /// is then the layout's (the text node has a fixed width), cut with "…" past `MAX_LINES` lines.
    pub fn fit(&mut self, measure: &impl Measure, scale120: u32, avail_px: i32) {
        let Some(shown) = self.shown.as_mut() else { return };
        let mut extra = 2 * logical_px(PAD_X, scale120);
        if let Some(button) = &shown.entry.button {
            extra += measure.text(&spec(&button.label), None, scale120).w + logical_px(2.0 * BUTTON_PAD + BUTTON_GAP, scale120);
        }
        let natural = measure.text(&spec(&shown.entry.text), None, scale120).w;
        let room = (logical_px(MAX_WIDTH, scale120).min(avail_px - 2 * logical_px(MARGIN, scale120)) - extra).max(logical_px(40.0, scale120));
        if natural <= room {
            (shown.width_px, shown.wrap_px, shown.cut) = (natural + extra, None, None);
            return;
        }
        let limit = MAX_LINES * measure.text(&spec("Mg"), None, scale120).h;
        let fits = |text: &str| measure.text(&wrapped_spec(text), Some(room), scale120).h <= limit;
        shown.cut = if fits(&shown.entry.text) { None } else {
            // The longest start of the text that, with "…", is still `MAX_LINES` lines.
            let chars: Vec<char> = shown.entry.text.chars().collect();
            let with = |n: usize| chars[..n].iter().collect::<String>().trim_end().to_owned() + "…";
            let (mut low, mut high) = (0, chars.len());
            while low < high {
                let mid = (low + high).div_ceil(2);
                if fits(&with(mid)) { low = mid } else { high = mid - 1 }
            }
            Some(with(low))
        };
        (shown.width_px, shown.wrap_px) = (room + extra, Some(room));
    }
    /// The toast as a branch over the root, centred over `work` at its bottom edge; `None` when nothing is shown.
    pub fn branch(&self, work: RectPx, scale120: u32) -> Option<Node> {
        let shown = self.shown.as_ref()?;
        // One look for every toast: the old hub's toasts are all a plain `adw::Toast` (no style class of their own, its
        // `style.css` has none for toasts), an error included; an error differs only in how long it stays.
        let (fill, edge) = (rgba(32, 40, 46), rustam_style::Role::Edge.color());
        let mut n = Node::new(toast_key(), Kind::Row);
        n.flex.align = Align::Center;
        n.style.radius = 8.0;
        n.style.padding = Edges { left: PAD_X, top: PAD_Y, right: PAD_X, bottom: PAD_Y };
        n.style.fill = Some(Fills { normal: fill, hover: None, pressed: None, disabled: None, selected: None });
        n.style.stroke = Some(Stroke { color: edge, width: 1.0 });
        n.behave = Behave { click: true, cursor: Cursor::Arrow, ..Behave::default() };
        let mut label = text(toast_key().child_text("label"), shown.text(), rustam_style::Role::Text.color(), 13.0, false);
        if let Some(px) = shown.wrap_px {
            label.kind = Kind::Leaf(Leaf::Text(wrapped_spec(shown.text())));
            label.size.w = fixed(px as f32 * 120.0 / scale120.max(1) as f32);
        }
        n.children.push(label);
        if let Some(button) = &shown.entry.button {
            n.flex.gap = BUTTON_GAP;
            let mut b = Node::new(toast_button_key(), Kind::Row);
            b.flex.align = Align::Center;
            b.style.radius = 6.0;
            b.style.padding = Edges { left: BUTTON_PAD, top: 4.0, right: BUTTON_PAD, bottom: 4.0 };
            // The look of the window's other buttons (a dialog's plain button): its ground, its edge and the same fill
            // under the pointer and pressed, so the button lights up as they do.
            b.style.fill = Some(Fills { normal: rustam_style::Role::Button.color(), hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
            b.style.stroke = Some(Stroke { color: rustam_style::Role::Edge.color(), width: 1.0 });
            b.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, ..Behave::default() };
            b.children.push(text(toast_button_key().child_text("label"), button.label.as_str(), rustam_style::Role::Text.color(), 13.0, false));
            n.children.push(b);
        }
        let anchor = Point { x: work.x + (work.w - shown.width_px) / 2, y: work.bottom() - logical_px(MARGIN, scale120) };
        n.overlay = Some(Overlay { anchor: Anchor::Point(anchor), min_width_of_anchor: false, prefer: Side::Above, modal: false });
        Some(n)
    }
}
fn spec(value: &str) -> TextSpec {
    TextSpec { spans: vec![Span { text: value.to_string(), color: rustam_style::Role::Text.color(), size: 13.0, weight: 400, italic: false, image: None, family: None }], ..TextSpec::default() }
}
/// The wrapped look of a long text: the same spans, one after each "/", so that a path breaks there (the layout breaks
/// at spaces and, in a word wider than the line, between letters).
fn wrapped_spec(value: &str) -> TextSpec {
    TextSpec { spans: value.split_inclusive('/').map(|part| Span { text: part.to_string(), color: rustam_style::Role::Text.color(), size: 13.0, weight: 400, italic: false, image: None, family: None }).collect(), wrap: true, ..TextSpec::default() }
}

impl super::Ui {
    /// A toast: a line over the work area that goes by itself.
    pub fn toast(&mut self, text: impl Into<String>, cx: &mut crate::app::Cx) { self.toast_with(text, false, cx); }
    /// The same, for the error of an action (the same look, stays longer).
    pub fn toast_error(&mut self, text: impl Into<String>, cx: &mut crate::app::Cx) { self.toast_with(text, true, cx); }
    fn toast_with(&mut self, text: impl Into<String>, error: bool, cx: &mut crate::app::Cx) { self.toast_button_with(text, error, None, cx); }
    /// A toast with a button (`label`, `action`): it stays 8 s, a click on the button runs the action and closes it.
    pub fn toast_button_with(&mut self, text: impl Into<String>, error: bool, button: Option<ToastButton>, cx: &mut crate::app::Cx) {
        if self.toasts.push_with(text, error, button, cx.now()) { self.rebuild(cx); }
    }
    /// A step of a long run of the window (the batch of summaries): it replaces the run's step before it instead of
    /// waiting behind it (`Toasts::push_progress`).
    pub(super) fn toast_progress(&mut self, text: impl Into<String>, cx: &mut crate::app::Cx) {
        if self.toasts.push_progress(text, cx.now()) { self.rebuild(cx); }
    }
    /// A line that stays as long as an error toast does, without being one.
    pub fn toast_long(&mut self, text: impl Into<String>, cx: &mut crate::app::Cx) {
        if self.toasts.push_long(text, cx.now()) { self.rebuild(cx); }
    }
    /// The line a window that takes over shows once the hand-over has come to it: kept, not shown. A window that is shown
    /// and then refused never says it (critic 6, C1).
    /// The builds are kept, the words are made when the line is shown (`takeover::arrival_line`), in the window's language by then.
    pub fn arrival_waits(&mut self, from: rustam_proto::build::Build, own: rustam_proto::build::Build) { self.toasts.arrival = Some((from, own)); }
    /// The window came back because build `id` did not come up: its toast is said once the window knows its language (the
    /// first load of `config.toml`, `wake`); a window without data says it now.
    pub fn start_failed_waits(&mut self, id: &str, why: Option<&str>, unit: Option<&str>, cx: &mut crate::app::Cx) {
        let failed = Failed { id: id.to_owned(), why: why.map(str::to_owned), unit: unit.map(str::to_owned) };
        if self.data.is_some() { self.toasts.failed = Some(failed); } else { self.toast_start_failed(&failed.id, failed.why.as_deref(), failed.unit.as_deref(), cx); }
    }
    /// The first load of `config.toml` came: the toast that waited for the language is said.
    pub(super) fn said_failed(&mut self, cx: &mut crate::app::Cx) {
        if let Some(failed) = self.toasts.failed.take() { self.toast_start_failed(&failed.id, failed.why.as_deref(), failed.unit.as_deref(), cx); }
    }
    /// The hand-over came to this window (`R` written, the name is its own: `takeover::Child::take_arrived`): the line that
    /// waited is shown now.
    pub(super) fn arrived(&mut self, cx: &mut crate::app::Cx) {
        if let Some((from, own)) = self.toasts.arrival.take() { self.toast_long(crate::takeover::arrival_line(&from, &own), cx); }
    }
    /// A step of the download of an update (`Toasts::push_step`).
    pub(super) fn toast_step(&mut self, text: impl Into<String>, cx: &mut crate::app::Cx) {
        if self.toasts.push_step(text, cx.now()) { self.rebuild(cx); }
    }
    /// The run that told its steps is over.
    pub(super) fn toast_progress_end(&mut self, cx: &mut crate::app::Cx) {
        if self.toasts.end_progress(cx.now()) { self.rebuild(cx); }
    }
    /// A problem of the hub's `config.toml` (at the start, and when a new load brings a new one): a toast with "OK", as
    /// the old hub's `config_problem`.
    pub fn config_problem(&mut self, problem: impl Into<String>, cx: &mut crate::app::Cx) {
        self.toast_button_with(problem, true, Some(ToastButton { label: crate::i18n::tr("OK").into_owned(), action: Box::new(|_, _| {}) }), cx);
    }
    /// A click on the button of the toast (the script's `toast-button`): the toast goes, its action runs.
    pub(super) fn toast_button(&mut self, cx: &mut crate::app::Cx) -> bool {
        let Some(action) = self.toasts.press(cx.now()) else { return false };
        action(self, cx);
        true
    }
    /// The earliest exact time of all the owners of the loop's one slot — the script, the terminal node, the toasts, the
    /// finger's long touch, the tooltip, the usage ring, the reader's and the summary's scroll past the edge, the state file's save. Each owner
    /// holds its own time; the window reads them all after every call (`Content::dues`), so a time an owner dropped (a
    /// toast clicked away, a released trough) wakes nothing, and nobody's time wipes another's out.
    pub(super) fn due(&self) -> Option<Instant> {
        self.schedule.due().into_iter().chain(self.pane_due).chain(self.toasts.due()).chain(self.touch.due()).chain(self.tip.due()).chain(self.usage.due()).chain(self.reader.edge_due()).chain(self.overview_edge_due()).chain(self.save_due())
            // a scroll bar's fade out
            .chain(self.state.tree.bars.due(self.state.tree.held_bar())).min()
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

    /// The line keeps the two builds, not words: the window learns its language after the line is made, and says it in that one.
    #[test]
    fn the_line_of_a_window_that_takes_over_is_said_in_the_language_it_has_when_it_is_shown() {
        let (mut ui, mut cx) = ui();
        let build = |version: &str| rustam_proto::build::Build { version: version.into(), release: true, ..rustam_proto::build::Build::own() };
        ui.arrival_waits(build("0.3.0"), build("0.4.0"));
        crate::i18n::set(crate::i18n::Lang::Ru);
        ui.took_over(&mut cx);
        let said = ui.toasts.current().map(|(text, _)| text.to_owned());
        crate::i18n::set(crate::i18n::Lang::En);
        assert!(said.as_deref().is_some_and(|text| text.starts_with("Обновлено до rustam")), "{said:?}");
    }

    #[test]
    fn the_line_of_a_window_that_takes_over_waits_until_the_hand_over_has_come_to_it() {
        let (mut ui, mut cx) = ui();
        let build = |version: &str| rustam_proto::build::Build { version: version.into(), release: true, ..rustam_proto::build::Build::own() };
        ui.arrival_waits(build("0.3.0"), build("0.4.0"));
        assert!(ui.toasts.current().is_none(), "shown, not yet the window: nothing is said");
        ui.took_over(&mut cx);
        assert_eq!(ui.toasts.current(), Some(("Updated to rustam 0.4.0", false)));
        ui.toasts.dismiss(cx.now());
        ui.took_over(&mut cx);
        assert!(ui.toasts.current().is_none(), "said once");
    }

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
        assert_eq!(ui.due(), Some(toast_due.min(script_due)), "the earliest of the three is asked");
        assert!(toast_due < script_due);
        // The toast's moment comes: it goes, the others stay in their owners and are asked again, the toast's is not.
        ui.timer(toast_due + Duration::from_millis(1), &mut cx);
        assert!(ui.toasts.current().is_none() && ui.toasts.due().is_none());
        assert_eq!((ui.schedule.due(), ui.pane_due), (Some(script_due), Some(t0 + secs(20))));
        assert_eq!(ui.due(), Some(script_due));
        // Asked together again: the earliest wins and nothing is lost in the owners.
        ui.toast("again", &mut cx);
        assert_eq!(ui.due(), ui.schedule.due().into_iter().chain(ui.pane_due).chain(ui.toasts.due()).min());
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
    /// The owner's case (26.11): the pointer on the toast's button lights it up as the window's other buttons (the theme's
    /// fill under the pointer, the dialog button's look), and the button's place is painted again.
    #[test]
    fn the_button_under_the_pointer_lights_up_as_the_window_buttons() {
        let (mut ui, mut cx) = ui();
        ui.toast_button_with("1 question from far", false, Some(ToastButton { label: "Show".into(), action: Box::new(|_, _| {}) }), &mut cx);
        let full = Rect::new(0, 0, 1405, 942);
        cx.take_marks(full);
        let button = ui.laid.get(toast_button_key()).expect("the button is laid out").rect;
        ui.event(InputEvent::PointerMove { x: f64::from(button.x + button.w / 2), y: f64::from(button.y + button.h / 2) }, &mut cx);
        assert_eq!(ui.state.tree.hover, Some(toast_button_key()));
        assert!(cx.take_marks(full).iter().any(|m| m.x0 <= button.x && m.x1 >= button.right() && m.y0 <= button.y && m.y1 >= button.bottom()), "the button is painted again");
        let dialog = crate::ui::dialog::button_with(Key::from_text("b"), "Show", false, false);
        let fill = |n: &Node| n.style.fill.as_ref().map(|f| (f.normal, f.hover, f.pressed));
        let ours = ui.toasts.branch(RectPx { x: 0, y: 0, w: 800, h: 600 }, 120).unwrap().children.into_iter().find(|n| n.key == toast_button_key()).unwrap();
        assert_eq!(fill(&ours), fill(&dialog), "the window's button look");
        assert_eq!(ours.style.fill.as_ref().and_then(|f| f.hover), Some(rustam_style::Role::Hover.color()));
    }
    #[test]
    fn a_config_problem_is_a_toast_with_ok_for_eight_seconds() {
        let (mut ui, mut cx) = ui();
        let t0 = cx.now();
        ui.config_problem("/x/config.toml is not used — built-in defaults apply: line 2", &mut cx);
        assert_eq!((ui.toasts.current(), ui.toasts.button()), (Some(("/x/config.toml is not used — built-in defaults apply: line 2", true)), Some("OK")));
        let due = ui.toasts.due().unwrap();
        assert!(due == t0 + ERROR && ERROR == secs(8));
        let mut t = Toasts::default();
        t.push_with("plain with a button", false, Some(ToastButton { label: "OK".into(), action: Box::new(|_, _| {}) }), t0);
        assert_eq!(t.due(), Some(t0 + ERROR), "a button keeps any toast 8 s");
        assert!(matches!(parse_script("toast-ok Some problem;toast-button").unwrap().as_slice(), [ScriptAction::ToastOk(t), ScriptAction::ToastButton] if t == "Some problem"));
        ui.run_script(ScriptAction::ToastOk("p".into()), &mut cx);
        assert_eq!(ui.toasts.waiting(), 1);
    }
    #[test]
    fn ten_equal_toasts_in_a_row_are_one_and_the_shown_one_starts_its_time_again() {
        let (mut ui, mut cx) = ui();
        let t0 = cx.now();
        for _ in 0..10 { ui.toast("Deleting is off: this window may not change the project list", &mut cx); }
        assert_eq!((ui.toasts.current(), ui.toasts.waiting()), (Some(("Deleting is off: this window may not change the project list", false)), 0), "ten clicks, one toast");
        let mut t = Toasts::default();
        t.push("same", false, t0);
        assert!(t.push("same", false, t0 + secs(2)), "the shown one's time changed");
        assert_eq!((t.waiting(), t.due()), (0, Some(t0 + secs(2) + PLAIN)));
        // Behind another one, equal to the shown or to a waiting one: not queued again.
        t.push("other", false, t0); t.push("same", false, t0); t.push("other", false, t0);
        assert_eq!(t.waiting(), 1);
        // An error with the same text is another message; a toast with a button is never merged (its action is its own).
        t.push("other", true, t0);
        assert_eq!(t.waiting(), 2);
    }
    #[test]
    fn the_queue_keeps_the_newest_five_waiting() {
        let t0 = Instant::now();
        let mut t = Toasts::default();
        for k in 0..20 { t.push(format!("m{k}"), false, t0); }
        assert_eq!((t.current(), t.waiting()), (Some(("m0", false)), WAITING));
        let mut seen = Vec::new();
        while t.dismiss(t0) { if let Some((text, _)) = t.current() { seen.push(text.to_owned()); } }
        assert_eq!(seen, ["m15", "m16", "m17", "m18", "m19"], "the oldest waiting went");
    }
    #[test]
    fn a_waiting_toast_with_a_button_is_not_pushed_out_by_plain_ones() {
        let t0 = Instant::now();
        let mut t = Toasts::default();
        t.push("shown", false, t0);
        let button = ToastButton { label: "Restart now".into(), action: Box::new(|_, _| {}) };
        t.push_with("installed", false, Some(button), t0);
        for k in 0..20 { t.push(format!("m{k}"), false, t0); }
        assert_eq!(t.waiting(), WAITING);
        let mut seen = Vec::new();
        while t.dismiss(t0) { if let Some((text, _)) = t.current() { seen.push(text.to_owned()); } }
        assert_eq!(seen, ["installed", "m16", "m17", "m18", "m19"], "the offer kept its place; the plain ones went");
    }
    /// Every letter 8 px wide, a line 16 high; a wrapped text is laid by the window's own rule (`text::layout`).
    struct Letters;
    impl Measure for Letters {
        fn text(&self, spec: &TextSpec, max: Option<i32>, scale120: u32) -> rustam_tree::SizePx {
            super::super::text::layout(spec, max, scale120, |s, _| Size { w: s.chars().count() as u32 * 8, h: 16 }).size
        }
        fn image(&self, _: &rustam_tree::ImageSpec, _: u32) -> rustam_tree::SizePx { rustam_tree::SizePx::default() }
    }
    /// The toast of `text` fitted over `avail` px and laid out in a window of 1405 x 900: the plate's rectangle, the
    /// toast's node and the text as drawn.
    fn plate(text: &str, avail: i32) -> (RectPx, Node, String) {
        let mut t = Toasts::default();
        t.push(text, true, Instant::now());
        t.fit(&Letters, 120, avail);
        let drawn = t.shown.as_ref().unwrap().text().to_owned();
        let mut root = Node::new(Key::from_text("root"), Kind::Stack);
        root.children.extend(t.branch(RectPx { x: 0, y: 0, w: 1405, h: 900 }, 120));
        let laid = rustam_tree::layout(&root, rustam_tree::SizePx { w: 1405, h: 900 }, 120, &Letters, &rustam_tree::ScrollOffsets::new());
        let node = root.children.remove(0);
        (laid.get(toast_key()).unwrap().rect, node, drawn)
    }
    #[test]
    fn a_short_toast_is_one_line_as_wide_as_its_text_and_a_long_one_wraps_in_a_plate_of_the_widest_width() {
        let (short, node, drawn) = plate("Path copied!", 1405);
        assert_eq!((short.w, short.h, drawn.as_str()), (12 * 8 + 32, 16 + 18, "Path copied!"), "one line, as before");
        assert!(matches!(&node.children[0].kind, Kind::Leaf(Leaf::Text(s)) if !s.wrap && s.spans.len() == 1));
        let long = "Could not restore: The original place is occupied: /home/user/.claude/projects/-home-user-ai-claude-rustam/cad5ff0e-1234-5678-9abc-def012345678.jsonl";
        let (wide, _, drawn) = plate(long, 1405);
        assert_eq!(drawn, long, "nothing of it is cut: it fits the lines");
        assert_eq!(wide.w, 560, "the widest plate");
        assert!(wide.h > short.h && wide.h <= 6 * 16 + 18, "grown by the lines: {wide:?}");
        // A narrow work area: the plate keeps its margins.
        assert!(plate(long, 400).0.w <= 400 - 48);
    }
    #[test]
    fn a_text_past_six_lines_ends_with_an_ellipsis_and_a_path_without_spaces_stays_in_the_plate() {
        let words = "word ".repeat(100);
        let (rect, _, drawn) = plate(&words, 1405);
        assert!(drawn.ends_with('…') && drawn.chars().count() < words.chars().count(), "{drawn:?}");
        assert_eq!(rect.h, 6 * 16 + 18, "six lines and no more");
        // One word of 400 letters and a path of 30 folders: every line is inside the text's width (the plate's less its padding).
        let path = format!("/{}", "folder/".repeat(30));
        for text in ["x".repeat(400), path.clone()] {
            let (rect, node, drawn) = plate(&text, 1405);
            let Kind::Leaf(Leaf::Text(spec)) = &node.children[0].kind else { panic!("the label is a text") };
            let size = Letters.text(spec, Some(560 - 32), 120);
            assert!(size.w <= 560 - 32 && rect.w == 560 && rect.h <= 6 * 16 + 18, "{rect:?} {size:?}");
            assert!(!drawn.is_empty());
        }
        // A path breaks after a "/": the second line starts with a folder, not in the middle of a name.
        let (_, node, _) = plate(&path, 1405);
        let Kind::Leaf(Leaf::Text(spec)) = &node.children[0].kind else { panic!() };
        let lines = super::super::text::layout(spec, Some(560 - 32), 120, |s, _| Size { w: s.chars().count() as u32 * 8, h: 16 });
        let first: Vec<_> = lines.pieces.iter().filter(|p| p.y > 0 && p.x == 0).map(|p| p.text.as_str()).collect();
        assert!(!first.is_empty() && first.iter().all(|t| t.starts_with("folder/")), "{first:?}");
    }
    #[test]
    fn a_step_of_the_batch_replaces_the_step_before_it() {
        let t0 = Instant::now();
        let mut t = Toasts::default();
        assert!(t.push_progress("1/3 … /a", t0));
        assert!(t.push_progress("2/3 … /b", t0 + secs(1)), "the shown step is replaced on screen");
        assert_eq!((t.current(), t.waiting(), t.due()), (Some(("2/3 … /b", false)), 0, Some(t0 + secs(1) + PLAIN)));
        // An error of that step waits; the next step goes behind it, and the one after replaces that one in the queue.
        t.push("no generator", true, t0);
        assert!(!t.push_progress("3/3 … /c", t0));
        t.push("no generator", true, t0);
        t.push("another", true, t0);
        assert!(!t.push_progress("done soon", t0));
        assert_eq!(t.waiting(), 3, "one error, the other error, one step");
        let mut seen = Vec::new();
        while t.dismiss(t0) { if let Some((text, _)) = t.current() { seen.push(text.to_owned()); } }
        assert_eq!(seen, ["no generator", "another", "done soon"]);
    }
}
