//! A session that waits for the owner to allow a tool is hard to miss (owner 26.11: "such requests are easy to miss —
//! make the window's head red").
//!
//! Who owns what:
//! - the ask itself is the program's: Claude Code says `state=blocked:kind=permission` in its OSC 7501 the moment its
//!   permission prompt opens and its next state the moment the prompt is gone, however it went (allowed, refused, Esc —
//!   no hook tells the last two). The session keeps it in `SessionInfo::stream_status`, the window's copy of the sessions
//!   (`data.rs` `World`) reads it into `Model::permission` (`data::permission_ask`). That map is the one source of all
//!   below; nothing here keeps a second copy of whether a session asks, so everything goes out with the model's next
//!   state — no timer, no look;
//! - this file draws it: the notice lane — the window's first row, always there and empty while nothing is told (owner
//!   28.11: the strip lay over the heads of the columns and the bar of the terminal and covered their buttons), so a
//!   notice coming or going moves nothing and resizes no terminal; in it the red strip ("<session> asks permission:
//!   <command>", "Show" goes to the session that waits longest); the red mark and ground of the session's row in the
//!   list and the rail;
//! - the list of all that waits: a click on the strip while more than one ask waits opens it under the strip — a menu
//!   of the window (`menu.rs`, `Target::Notices`: one field `Ui.menu`, made from the model before every layout, closed
//!   by a click outside, Esc, a chosen line), `LIST_ROWS` lines at a time, the rest scrolls; a line goes to its session;
//! - the desktop notification is the `Notifier`'s (`rustam-tray::notify`): this file says which asks it shows — the ones
//!   that came while the window was not in front — and closes each when its ask goes or the window comes to the front.
use std::collections::BTreeMap;
use rustam_tree::{Align, AxisRule, Color, Edges, Fills, Flex, Justify, Key, Kind, Node, SizeRule};
use super::Ui;
use super::model::{Model, PermissionAsk};
use super::widgets::{fill, fixed, text};
use crate::app::Cx;
use crate::i18n::{tr, trf, tr_key};

/// The height of the notice lane and of the strip in it. The lane is a row of the window at all times, so the strip takes
/// no room from anything when it comes (critic p-perm-crit B1: a strip that pushed the columns down changed the terminal's
/// size, two SIGWINCH for the program the owner works in, and moved every button under the pointer).
pub const STRIP_H: f32 = 28.0;
/// How many lines the list of the lane shows at a time; the rest scrolls (owner 28.11).
pub const LIST_ROWS: usize = 5;
/// What a click on the strip does while more than one ask waits.
const LIST_TIP: &str = tr_key("Show all that wait");

pub fn strip_key() -> Key { Key::from_text("permission-strip") }
pub fn show_key() -> Key { strip_key().child_text("show") }
pub fn lane_key() -> Key { Key::from_text("notice-lane") }

/// The ask that waits longest: what "Show" goes to.
pub fn oldest(model: &Model) -> Option<(&str, &PermissionAsk)> {
    model.permission.iter().min_by_key(|(_, ask)| ask.order).map(|(id, ask)| (id.as_str(), ask))
}
/// Who asks, in words: the session's name as its row shows it, in quotes (a row named by its program's title — "Kill zzq
/// process" — must not read as a sentence about a process), and its project; the id itself when no row holds it.
pub(super) fn name_of(model: &Model, id: &str) -> String {
    let Some(row) = model.sessions.iter().find(|s| s.terminal.as_deref() == Some(id)) else { return format!("«{id}»") };
    match model.projects.iter().find(|p| p.id == row.project_id) {
        Some(project) => trf("«{0}» in {1}", &[&row.name, &project.name]),
        None => format!("«{}»", row.name),
    }
}
/// The words of the strip: the session that waits longest and what it asks; with more, how many more (`extra`: the grey
/// notices of the lane, `notices.rs`, wait behind the asks and are counted with them).
pub fn words(model: &Model, extra: usize) -> Option<(String, Option<String>)> {
    let (id, ask) = oldest(model)?;
    let more = model.permission.len() - 1 + extra;
    Some((trf("{0} asks permission: {1}", &[&name_of(model, id), &ask.what]), (more > 0).then(|| trf("+{0} more waiting", &[&more]))))
}

/// The colours of a strip of the lane: its ground, the ground under the pointer, the "Show" button's ground and its
/// words. The red of an ask; the grey of a notice (`notices.rs`).
pub struct LaneLook { pub ground: Color, pub hover: Color, pub show: Fills, pub show_text: Color }
impl LaneLook {
    pub fn red() -> Self {
        Self { ground: rustam_style::Role::PermitStrip.color(), hover: rustam_style::Role::PermitStripHover.color(), show: Fills { normal: rustam_style::Role::StripButton.color(), hover: Some(rustam_style::Role::PermitButtonHover.color()), pressed: Some(rustam_style::Role::PermitButtonPressed.color()), disabled: None, selected: None }, show_text: rustam_style::Role::PermitStrip.color() }
    }
    pub fn grey() -> Self {
        Self { ground: rustam_style::Role::NoticeStrip.color(), hover: rustam_style::Role::NoticeStripHover.color(), show: Fills { normal: rustam_style::Role::StripButton.color(), hover: Some(rustam_style::Role::NoticeButtonHover.color()), pressed: Some(rustam_style::Role::NoticeButtonPressed.color()), disabled: None, selected: None }, show_text: rustam_style::Role::NoticeStrip.color() }
    }
}

/// The strip over the whole window while any session asks. `None` while none does. `extra`: the notices behind the asks.
pub fn strip(model: &Model, extra: usize) -> Option<Node> {
    let (line, more) = words(model, extra)?;
    Some(lane_strip(strip_key(), &LaneLook::red(), "⚠", line, more, tr("Go to the session that waits longest").into_owned(), None))
}
/// A strip of the lane: the sign, the one line of words, the count of the rest with its "▾" (the strip is then the button
/// of their list), «Show» and, for a notice the owner may let go, «×».
/// `notice`: the strip of that notice (`notices.rs`): its buttons are keyed by it and it has «×»; `None`: an ask's strip.
pub fn lane_strip(key: Key, look: &LaneLook, sign: &str, line: String, more: Option<String>, show_tip: String, notice: Option<u64>) -> Node {
    let mut n = Node::new(key, Kind::Row);
    n.size.w = fill(); n.size.h = fixed(STRIP_H);
    n.flex = Flex { gap: 10.0, align: Align::Center, ..Flex::default() };
    n.style.padding = Edges { left: 12.0, top: 0.0, right: 8.0, bottom: 0.0 };
    n.style.fill = Some(Fills { normal: look.ground, hover: None, pressed: None, disabled: None, selected: None });
    let mut mark = text(key.child_text("sign"), sign, rustam_style::Role::TextOnStrong.color(), 15.0, false);
    mark.size.w = AxisRule::new(SizeRule::Content);
    n.children.push(mark);
    // One line: a narrow window cuts the command with "…"; the whole of it is the tooltip.
    // More than one waits: the strip itself is the button of their list, and looks it (RU-130(5)): it darkens under the
    // pointer, the pointer is the hand, as over the other wide places a click acts on (a message of the Chat panel, a
    // link of a report), and the count with its "▾" says what the click does in its tooltip.
    if more.is_some() {
        n.behave = rustam_tree::Behave { hover: true, click: true, cursor: rustam_tree::Cursor::Hand, tooltip: Some(tr(LIST_TIP).into_owned()), ..rustam_tree::Behave::default() };
        if let Some(fills) = &mut n.style.fill { fills.hover = Some(look.hover); }
    }
    let mut said = text(key.child_text("words"), &line, rustam_style::Role::TextOnStrong.color(), 13.0, true);
    if let Kind::Leaf(rustam_tree::Leaf::Text(spec)) = &mut said.kind { for s in &mut spec.spans { s.weight = 700; } }
    // over the words, which fill most of the strip, the tooltip says what the click does too
    said.behave.tooltip = Some(if more.is_some() { format!("{line}\n{}", tr(LIST_TIP)) } else { line });
    n.children.push(said);
    if let Some(more) = more {
        // the chevron after the count says it opens a list (the strip is its button): the row is the count's place
        // (the list is anchored to it), its words and its chevron are its children
        let mut count = Node::new(key.child_text("more"), Kind::Row);
        count.size.w = AxisRule::new(SizeRule::Content);
        count.flex = Flex { gap: 4.0, align: Align::Center, ..Flex::default() };
        count.children.push(text(key.child_text("more").child_text("count"), more, rustam_style::Role::TextOnStrong.color(), 12.0, false));
        count.children.push(super::widgets::chevron(key.child_text("more").child_text("chevron"), super::icons::Chevron::Down, 12.0, rustam_style::Role::TextOnStrong.color()));
        // While the list is open under it the count is lit (`menu::light` takes the hover fill): the strip's darker
        // shade, not the window's hover colour.
        count.style.fill = Some(Fills { normal: Color { r: 0, g: 0, b: 0, a: 0 }, hover: Some(look.hover), pressed: None, disabled: None, selected: None });
        count.behave.tooltip = Some(tr(LIST_TIP).into_owned());
        count.style.radius = 4.0;
        count.style.padding = Edges { left: 6.0, top: 2.0, right: 6.0, bottom: 2.0 };
        n.children.push(count);
    }
    let button_key = |name: &str| { let k = key.child_text(name); notice.map_or(k, |n| k.child_number(n)) };
    let mut show = super::widgets::text_button(button_key("show"), &tr("Show"));
    show.size.w = AxisRule::new(SizeRule::Content); show.size.h = fixed(22.0);
    show.flex.justify = Justify::Center;
    show.style.padding = Edges { left: 16.0, top: 0.0, right: 16.0, bottom: 0.0 };
    show.style.fill = Some(look.show.clone());
    if let Some(label) = show.children.first_mut() && let Kind::Leaf(rustam_tree::Leaf::Text(spec)) = &mut label.kind {
        for s in &mut spec.spans { s.color = look.show_text; s.weight = 700; }
    }
    show.behave.tooltip = Some(show_tip);
    n.children.push(show);
    if notice.is_some() {
        let mut x = super::widgets::icon_button(button_key("close"), "×");
        x.size.w = fixed(22.0); x.size.h = fixed(22.0);
        x.flex.justify = Justify::Center;
        x.style.radius = 4.0;
        x.style.fill = Some(Fills { normal: Color { r: 0, g: 0, b: 0, a: 0 }, hover: Some(look.hover), pressed: Some(look.hover), disabled: None, selected: None });
        if let Some(label) = x.children.first_mut() && let Kind::Leaf(rustam_tree::Leaf::Text(spec)) = &mut label.kind { for s in &mut spec.spans { s.color = rustam_style::Role::TextOnStrong.color(); } }
        x.behave.tooltip = Some(tr("Dismiss").into_owned());
        n.children.push(x);
    }
    n
}
/// The window's view under the notice lane: the lane is the first row, empty while nothing is told, the strip in it
/// (`Ui::lane_strip`: the red one of an ask, else the grey one of a notice).
pub fn under_lane(view: Node, strip: Option<Node>) -> Node {
    let mut lane = Node::new(lane_key(), Kind::Row);
    lane.size.w = fill(); lane.size.h = fixed(STRIP_H);
    lane.style.fill = Some(Fills { normal: rustam_style::Role::Lane.color(), hover: None, pressed: None, disabled: None, selected: None });
    lane.children.extend(strip);
    let mut col = Node::new(Key::from_text("under-lane"), Kind::Col);
    col.size.w = fill(); col.size.h = fill();
    col.children.push(lane);
    col.children.push(view);
    col
}
/// The lines of the lane's list: every ask that waits, the longest first, each going to its session.
pub fn items(model: &Model) -> Vec<super::menu::Item> {
    let mut asks: Vec<_> = model.permission.iter().collect();
    asks.sort_by_key(|(_, ask)| ask.order);
    asks.into_iter().map(|(id, ask)| super::menu::Item { label: "", act: Some(super::menu::Act::Notice(ask.order)), danger: false, why: None, shown: Some(format!("{}: {}", name_of(model, id), ask.what)), sub: None, tick: None }).collect()
}

/// The row of a session that asks: a red ground and a red "!" before its right column (the list), at its end (the rail).
pub fn with_row_mark(mut row: Node, asks: bool) -> Node {
    if !asks { return row; }
    if let Some(fills) = &mut row.style.fill { fills.normal = rustam_style::Role::PermitRow.color(); }
    let mut badge = Node::new(row.key.child_text("permission"), Kind::Row);
    badge.size.w = fixed(18.0); badge.size.h = fixed(18.0);
    badge.flex = Flex { align: Align::Center, justify: Justify::Center, ..Flex::default() };
    badge.style.radius = 9.0;
    badge.style.fill = Some(Fills { normal: rustam_style::Role::PermitBadge.color(), hover: None, pressed: None, disabled: None, selected: None });
    let mut mark = text(row.key.child_text("permission-mark"), "!", rustam_style::Role::TextOnStrong.color(), 12.0, false);
    if let Kind::Leaf(rustam_tree::Leaf::Text(spec)) = &mut mark.kind { for s in &mut spec.spans { s.weight = 800; } }
    badge.children.push(mark);
    let at = row.children.iter().position(|c| c.key == row.key.child_text("right")).unwrap_or(row.children.len());
    row.children.insert(at, badge);
    row
}
/// Whether the session `terminal` asks.
pub fn asks(model: &Model, terminal: Option<&str>) -> bool { terminal.is_some_and(|t| model.permission.contains_key(t)) }

/// A script's step on the stand, which has no session behind its rows: `perm-ask ID TEXT` makes the session `ID` ask for
/// TEXT (as Claude Code's `msg` says it: "approve Bash: …"), `perm-clear ID` takes it back, `perm-show` presses "Show".
#[derive(Clone, Debug, PartialEq)]
pub enum Step { Ask(String, String), Clear(String), Show }
pub fn parse_step(part: &str) -> Option<Result<Step, String>> {
    let part = part.trim();
    if part == "perm-show" { return Some(Ok(Step::Show)); }
    if let Some(rest) = part.strip_prefix("perm-clear ") { return Some(Ok(Step::Clear(rest.trim().into()))); }
    let rest = part.strip_prefix("perm-ask ")?;
    Some(match rest.trim().split_once(' ') {
        Some((id, msg)) if !msg.trim().is_empty() => Ok(Step::Ask(id.into(), msg.trim().into())),
        _ => Err(format!("perm-ask wants an id and a request: {part:?}")),
    })
}

/// Which asks the desktop shows as notifications: an ask that came while the window was not in front is posted once, and
/// closed when it goes or when the window comes to the front (its strip says it there). An ask seen in front is not posted
/// later: the owner has seen it. Kept by the ask's place (`PermissionAsk::order`), so a new ask of the same session is new.
#[derive(Default)]
pub struct Alerts {
    sink: Option<Sink>,
    /// The asks told, posted or seen, by session: their place.
    told: BTreeMap<String, u64>,
    /// The ones of them on the desktop now, with the request they say.
    posted: BTreeMap<String, (u64, String)>,
    /// The window is in front (the compositor's `activated`); `true` until the compositor says otherwise.
    front: Option<bool>,
    /// The children paused before the fence, as the sessions last told (`SessionEvent::FencePaused`, the main window's
    /// governor owns them): one notification each, keyed `fence:<unit>`, posted whether the window is in front or not (a
    /// pause stops work the owner may be waiting for) and closed when the pause goes — lifted by the governor once the
    /// pressure went, the owner's Resume or Stop, the child gone.
    paused: Vec<rustam_client::sessions::PausedChild>,
}
/// The notification key of a child paused before the fence.
fn fence_key(unit: &str) -> String { format!("fence:{unit}") }
enum Sink {
    Bus(rustam_tray::notify::Notifier),
    #[cfg(test)]
    Record(std::rc::Rc<std::cell::RefCell<Vec<String>>>),
}
impl Sink {
    fn show(&self, key: &str, summary: &str, body: &str) {
        match self {
            Sink::Bus(n) => n.show(key, summary, body),
            #[cfg(test)]
            Sink::Record(log) => log.borrow_mut().push(format!("show {key}: {summary} — {body}")),
        }
    }
    fn close(&self, key: &str) {
        match self {
            Sink::Bus(n) => n.close(key),
            #[cfg(test)]
            Sink::Record(log) => log.borrow_mut().push(format!("close {key}")),
        }
    }
}
impl Alerts {
    fn front(&self) -> bool { self.front.unwrap_or(true) }
    /// The children paused before the fence are these now: the desktop follows (`model` names their sessions).
    fn sync_paused(&mut self, now: Vec<rustam_client::sessions::PausedChild>, model: &Model) {
        let before = std::mem::replace(&mut self.paused, now);
        let Some(sink) = &self.sink else { return };
        for gone in before.iter().filter(|b| !self.paused.iter().any(|p| p.unit == b.unit)) { sink.close(&fence_key(&gone.unit)); }
        for child in self.paused.iter().filter(|p| !before.contains(p)) { Self::post_paused(sink, child, model); }
    }
    fn post_paused(sink: &Sink, child: &rustam_client::sessions::PausedChild, model: &Model) {
        let summary = match child.session.as_deref() {
            Some(id) => trf("rustam paused in {0}: {1}", &[&name_of(model, id), &child.command]),
            None => trf("rustam paused: {0}", &[&child.command]),
        };
        sink.show(&fence_key(&child.unit), &summary,
            &tr("rustam memory is almost full. Resume lets it grow until the kernel kills it at the memory limit; Stop ends it now."));
    }
    /// Make the desktop say what the model says now.
    fn sync(&mut self, model: &Model) {
        let front = self.front();
        let Some(sink) = &self.sink else { return };
        self.told.retain(|id, order| model.permission.get(id).is_some_and(|a| a.order == *order));
        let gone: Vec<String> = self.posted.iter().filter(|(id, (order, _))| front || model.permission.get(*id).is_none_or(|a| a.order != *order)).map(|(id, _)| id.clone()).collect();
        for id in gone { sink.close(&id); self.posted.remove(&id); }
        for (id, ask) in &model.permission {
            // The same prompt asks for another command (critic C1): its notification says the new one, in its place.
            let changed = self.posted.get(id).is_some_and(|(order, what)| *order == ask.order && *what != ask.what);
            if self.told.get(id) == Some(&ask.order) && !changed { continue; }
            self.told.insert(id.clone(), ask.order);
            if front { continue; }
            sink.show(id, &trf("{0} asks permission", &[&name_of(model, id)]), &ask.what);
            self.posted.insert(id.clone(), (ask.order, ask.what.clone()));
        }
    }
}

/// The notifications' "Show" pressed: which session, and the token to raise the window with.
pub type Shows = std::rc::Rc<std::cell::RefCell<Vec<(String, Option<String>)>>>;

impl Ui {
    /// The model changed: the desktop follows it.
    pub(super) fn sync_alerts(&mut self) { self.alerts.sync(&self.model); }
    /// The compositor says whether the window is in front.
    pub(super) fn alerts_front(&mut self, front: bool) {
        if self.alerts.front == Some(front) { return; }
        self.alerts.front = Some(front);
        self.alerts.sync(&self.model);
    }
    /// The live window posts its notifications on the session bus (`attach`); a test window, the sample and a window of
    /// a stand never do.
    pub(super) fn start_alerts(&mut self, handle: &calloop::LoopHandle<'static, crate::wl::Win>) {
        if !self.alerts_wanted { return; }
        let shows = std::rc::Rc::clone(&self.alert_shows);
        // The ids this window's notifications have on the desktop, in the runtime folder (gone with the login, as the
        // server's ids are), one file per window's data: a window that was killed leaves its notification there, the next
        // one closes it (critic C2).
        let ledger = std::env::var_os("XDG_RUNTIME_DIR").map(|run| {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            self.places.paths.cache.hash(&mut hasher);
            std::path::PathBuf::from(run).join("rustam").join(format!("notifications-{:016x}", hasher.finish()))
        });
        match rustam_tray::notify::Notifier::new(handle, "rustam", "rustam", None, ledger, move |id, token| shows.borrow_mut().push((id, token))) {
            Ok(n) => {
                let n = n.translating(|text| tr(text).into_owned());
                self.alerts.sink = Some(Sink::Bus(n));
                self.alerts.sync(&self.model);
                let paused = std::mem::take(&mut self.alerts.paused);
                self.alerts.sync_paused(paused, &self.model);
            }
            Err(error) => eprintln!("rustam: notifications: {error}"),
        }
    }
    /// The sessions told which children are paused before the fence now.
    pub(super) fn fence_paused(&mut self, now: Vec<rustam_client::sessions::PausedChild>) { self.alerts.sync_paused(now, &self.model); }
    /// "Show" of a notification: the session's terminal (of a pause before the fence: the session the child is of, where the
    /// memory strip says Resume and Stop), the window raised with the token the desktop gave.
    pub(super) fn take_alert_shows(&mut self, cx: &mut Cx) {
        let shows: Vec<_> = self.alert_shows.borrow_mut().drain(..).collect();
        for (key, token) in shows {
            if token.is_some() { self.activation = token; }
            let id = match key.strip_prefix("fence:") {
                Some(unit) => match self.alerts.paused.iter().find(|p| p.unit == unit).and_then(|p| p.session.clone()) { Some(id) => id, None => continue },
                None => key,
            };
            self.show_terminal(&id, cx);
        }
    }
    #[cfg(test)]
    pub(super) fn record_alerts(&mut self) -> std::rc::Rc<std::cell::RefCell<Vec<String>>> {
        let log = std::rc::Rc::default();
        self.alerts.sink = Some(Sink::Record(std::rc::Rc::clone(&log)));
        self.alerts.sync(&self.model);
        log
    }
    pub(super) fn permission_click(&mut self, key: Key, cx: &mut Cx) -> Option<bool> {
        if key == strip_key() { return Some(self.open_notices()); }
        if key != show_key() { return None; }
        let id = oldest(&self.model)?.0.to_owned();
        Some(self.show_terminal(&id, cx) != (0, 0))
    }
    /// The list of all that waits, under the strip (under its "+N more waiting" when laid). Nothing with one line or none.
    pub(super) fn open_notices(&mut self) -> bool {
        let items = self.lane_items();
        if items.len() < 2 { return false; }
        let grey = super::notices::strip_key();
        let from = [strip_key().child_text("more"), strip_key(), grey.child_text("more"), grey].into_iter().find_map(|key| self.laid.get(key).map(|item| (key, item.rect)));
        self.show_menu(super::menu::Menu { anchor: rustam_tree::Point { x: 0, y: 0 }, around: from, target: super::menu::Target::Notices, items, actions: false, sends: false, width: super::menu::WIDTH, finger: false, sub: None });
        true
    }
    /// A line of the list chosen: the session of the ask of that place, when it still waits.
    pub(super) fn show_notice(&mut self, order: u64, cx: &mut Cx) -> bool {
        let Some(id) = self.model.permission.iter().find(|(_, ask)| ask.order == order).map(|(id, _)| id.clone()) else { return false };
        self.show_terminal(&id, cx) != (0, 0)
    }
    pub(super) fn script_permission(&mut self, step: Step, cx: &mut Cx) -> (usize, u64) {
        let mut next = self.model.clone();
        match step {
            Step::Show => { let Some(id) = oldest(&self.model).map(|(id, _)| id.to_owned()) else { return (0, 0) }; return self.show_terminal(&id, cx); }
            Step::Clear(id) => { next.permission.remove(&id); }
            Step::Ask(id, msg) => {
                let order = next.permission.values().map(|a| a.order).max().unwrap_or(0) + 1;
                let what = super::data::permission_words(&msg);
                next.permission.entry(id).or_insert(PermissionAsk { what, order });
            }
        }
        self.apply_model(next, cx);
        (1, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::foreign::tests::{Rig, click, rig};
    use super::super::model::SessionRow;
    use super::super::view::session_key;
    use crate::app::Content;
    use crate::wl::input::InputEvent;

    /// The rig's window with a second terminal row (`s4`, row 4) beside `s1` (row 1), the first one shown.
    fn window(name: &str) -> Rig {
        let mut r = rig(name);
        let mut model = r.ui.model.clone();
        model.sessions.push(SessionRow { id: 4, name: "second".into(), terminal: Some("s4".into()), claude: None, ..model.sessions[0].clone() });
        r.ui.apply_model(model, &mut r.cx);
        r
    }
    fn step(r: &mut Rig, line: &str) {
        for s in super::super::parse_script(line).unwrap() { r.ui.run_script(s, &mut r.cx); }
    }
    fn laid(r: &Rig, key: Key) -> bool { r.ui.laid.get(key).is_some() }
    fn strip_words(r: &Rig) -> Option<String> { words(&r.ui.model, r.ui.notices.len()).map(|(line, more)| format!("{line}{}", more.map(|m| format!(" | {m}")).unwrap_or_default())) }

    /// Owner 26.11: while a session asks for permission the window says so over everything — a red strip with the session,
    /// the command and «Show» — and the session's row is red with a "!"; the strip goes with the ask, by the model alone.
    #[test]
    fn an_ask_puts_the_strip_over_the_window_and_marks_its_row_until_it_goes() {
        let mut r = window("perm-strip");
        assert!(!laid(&r, strip_key()), "no ask: no strip");
        step(&mut r, "perm-ask s4 approve Bash: kill $(pgrep zzq)");
        assert_eq!(strip_words(&r).as_deref(), Some("«second» in p asks permission: kill $(pgrep zzq)"));
        assert!(laid(&r, strip_key()) && laid(&r, show_key()), "the strip and its «Show» are laid out");
        let strip = r.ui.laid.get(strip_key()).unwrap().rect;
        assert_eq!((strip.x, strip.y), (0, 0), "the strip is the window's head");
        assert!(laid(&r, session_key(4).child_text("permission")), "the asking row has the red mark");
        assert!(!laid(&r, session_key(1).child_text("permission")), "the other row has none");
        // A second session asks: the one that asked first stays named, with the count of the rest.
        step(&mut r, "perm-ask s1 approve Write: /etc/hosts");
        assert_eq!(strip_words(&r).as_deref(), Some("«second» in p asks permission: kill $(pgrep zzq) | +1 more waiting"));
        // «Show» goes to the one that waits longest, its terminal takes the keyboard.
        click(&mut r, session_key(1));
        assert_eq!(r.ui.state.selected_session, Some(1));
        click(&mut r, show_key());
        assert_eq!(r.ui.state.selected_session, Some(4), "Show goes to the oldest ask");
        // Its prompt is answered: the other one is named now; the last one answered, everything goes.
        step(&mut r, "perm-clear s4");
        assert_eq!(strip_words(&r).as_deref(), Some("«s1» in p asks permission: Write: /etc/hosts"));
        assert!(!laid(&r, session_key(4).child_text("permission")));
        step(&mut r, "perm-clear s1");
        assert!(!laid(&r, strip_key()) && r.ui.model.permission.is_empty(), "no ask: no strip");
    }

    /// Critic p-perm-crit B1: the strip lies over the window and moves nothing — the shown terminal keeps its size (no
    /// SIGWINCH for the program the owner works in) and the columns keep their places.
    #[test]
    fn the_strip_takes_no_room_from_the_terminal_or_the_columns() {
        let mut r = window("perm-room");
        click(&mut r, session_key(1));
        let rects = |r: &Rig| [super::super::view::TERM_VIEW, Key::from_text("sessions-panel"), Key::from_text("projects-panel")].map(|k| r.ui.laid.get(k).map(|n| n.rect));
        let before = rects(&r);
        assert!(before[0].is_some(), "the terminal is shown");
        step(&mut r, "perm-ask s4 approve Bash: ls");
        assert!(laid(&r, strip_key()));
        assert_eq!(rects(&r), before, "an ask moves nothing");
        let strip = r.ui.laid.get(strip_key()).unwrap().rect;
        assert_eq!((strip.x, strip.y, strip.w), (0, 0, r.ui.state.viewport.w), "the strip spans the window's top edge");
        step(&mut r, "perm-clear s4");
        assert_eq!(rects(&r), before);
    }

    /// Owner 28.11: the lane is a row of the window whether anything is told or not, so the strip covers nothing; a click
    /// on the strip while more than one ask waits lists them all, five lines at a time, and a line goes to its session.
    #[test]
    fn the_lane_is_always_there_and_its_strip_lists_all_that_wait() {
        use super::super::menu;
        let mut r = window("perm-lane");
        click(&mut r, session_key(1));
        let lane = r.ui.laid.get(lane_key()).expect("the lane with nothing to tell").rect;
        assert_eq!((lane.x, lane.y, lane.w), (0, 0, r.ui.state.viewport.w));
        let under = |r: &Rig| [super::super::view::TERM_VIEW, Key::from_text("sessions-panel"), Key::from_text("projects-panel")].map(|k| r.ui.laid.get(k).map(|n| n.rect));
        assert!(under(&r).iter().flatten().all(|rect| rect.y >= lane.bottom()), "nothing of the window is under the lane");
        step(&mut r, "perm-ask s4 approve Bash: ls");
        assert_eq!(r.ui.laid.get(strip_key()).unwrap().rect, lane, "the strip fills the lane");
        click(&mut r, strip_key());
        assert!(r.ui.menu.is_none(), "one ask: the strip says it all, no list");
        step(&mut r, "perm-ask s1 approve Write: /etc/hosts");
        click(&mut r, session_key(1));
        click(&mut r, strip_key());
        let shown = |r: &Rig| r.ui.menu.as_ref().map(|m| m.items.iter().map(|it| it.shown.clone().unwrap()).collect::<Vec<_>>());
        assert_eq!(shown(&r), Some(vec!["«second» in p: ls".to_owned(), "«s1» in p: Write: /etc/hosts".to_owned()]), "the longest wait first");
        let first = menu::item_key_of(0, &r.ui.menu.as_ref().unwrap().items[0]);
        click(&mut r, first);
        assert!(r.ui.menu.is_none());
        assert_eq!(r.ui.state.selected_session, Some(4), "a line goes to its session");
        // Five lines at a time, however many wait; the list goes when one is left.
        let mut model = r.ui.model.clone();
        for k in 0..7u64 { model.permission.insert(format!("x{k}"), PermissionAsk { what: "ls".into(), order: 10 + k }); }
        r.ui.apply_model(model, &mut r.cx);
        click(&mut r, strip_key());
        let menu = r.ui.menu.clone().expect("the list");
        assert_eq!(menu.items.len(), 9);
        let (two, nine) = (menu::size(&menu::Menu { items: menu.items[..2].to_vec(), ..menu.clone() }, r.ui.state.viewport, r.ui.state.scale120).h, menu::size(&menu, r.ui.state.viewport, r.ui.state.scale120).h);
        let row = (menu::ROW * r.ui.state.scale120 as f32 / 120.0).round() as i32;
        assert_eq!(nine - two, 3 * row, "nine lines are as high as five");
        let mut model = r.ui.model.clone();
        model.permission.retain(|id, _| id == "s1");
        r.ui.apply_model(model, &mut r.cx);
        assert!(r.ui.menu.is_none(), "one ask left: the list goes");
    }

    /// RU-130 (3): a line of the lane's list is the ask it shows, not its place: when an ask goes while the list is open the
    /// lines shift, and a click aimed at a line reaches that line's ask — the place it stood at reaches nothing.
    #[test]
    fn a_line_of_the_list_is_picked_by_its_ask_when_the_lines_shift() {
        use super::super::menu;
        let mut r = window("perm-shift");
        click(&mut r, session_key(4));
        step(&mut r, "perm-ask s4 approve Bash: a");
        step(&mut r, "perm-ask s1 approve Bash: b");
        step(&mut r, "perm-ask x1 approve Bash: c");
        click(&mut r, strip_key());
        let items = r.ui.menu.as_ref().expect("the list").items.clone();
        assert_eq!(items.len(), 3);
        let keys: Vec<Key> = items.iter().enumerate().map(|(k, it)| menu::item_key_of(k, it)).collect();
        // The first ask goes: the lines shift up by one.
        step(&mut r, "perm-clear s4");
        let menu_now = r.ui.menu.clone().expect("the list stays with two asks");
        assert_eq!(menu_now.items.len(), 2);
        assert!(menu::item_pos(&menu_now, keys[0]).is_none(), "the line of the gone ask reaches nothing");
        assert!(menu::item_pos(&menu_now, menu::item_key(1)).is_none(), "a place reaches no line of this list");
        assert_eq!(menu::item_pos(&menu_now, keys[1]).map(|k| menu_now.items[k].act), Some(menu_now.items[0].act), "the line of s1 is still the line of s1");
        assert!(laid(&r, keys[1]) && laid(&r, keys[2]) && !laid(&r, keys[0]), "the lines are laid out by their asks");
        click(&mut r, keys[1]);
        assert_eq!(r.ui.state.selected_session, Some(1), "the click on s1's line goes to s1, not to its neighbour");
    }

    /// RU-130 (5): with more than one ask waiting the strip shows a sign that it opens a list; with one it shows none.
    #[test]
    fn the_strip_shows_a_sign_that_it_opens_a_list_only_when_more_than_one_waits() {
        let mut r = window("perm-sign");
        let more_text = |r: &Rig| -> Option<String> {
            let strip = strip(&r.ui.model, 0)?;
            let node = strip.children.iter().find(|c| c.key == strip_key().child_text("more"))?;
            let words = node.children.iter().find(|c| c.key == strip_key().child_text("more").child_text("count"))?;
            assert!(node.children.iter().any(|c| matches!(&c.kind, Kind::Leaf(rustam_tree::Leaf::Image(spec)) if super::super::icons::Chevron::of(&spec.source) == Some(super::super::icons::Chevron::Down))), "the chevron of a list");
            match &words.kind { Kind::Leaf(rustam_tree::Leaf::Text(spec)) => Some(spec.spans.iter().map(|s| s.text.as_str()).collect()), _ => None }
        };
        step(&mut r, "perm-ask s4 approve Bash: a");
        assert_eq!(more_text(&r), None, "one ask: no list, no sign");
        step(&mut r, "perm-ask s1 approve Bash: b");
        assert_eq!(more_text(&r).as_deref(), Some("+1 more waiting"), "two asks: the count, with the chevron of a list beside it");
    }

    /// RU-130 (5): while the strip opens the list it looks like a thing to click: the hand over it, a darker red under
    /// the pointer, and a tooltip that says what the click does over the strip, its count and its words. With one ask
    /// the strip opens nothing and shows none of it.
    #[test]
    fn the_strip_that_opens_the_list_shows_it_can_be_clicked() {
        let mut r = window("perm-hand");
        let behave = |r: &Rig, key: Key| strip(&r.ui.model, 0).and_then(|s| std::iter::once(&s).chain(&s.children).find(|n| n.key == key).map(|n| (n.behave.clone(), n.style.fill.as_ref().and_then(|f| f.hover))));
        step(&mut r, "perm-ask s4 approve Bash: a");
        let (one, hover) = behave(&r, strip_key()).unwrap();
        assert!(!one.click && hover.is_none() && one.tooltip.is_none(), "one ask: the strip is no button");
        assert_eq!(behave(&r, strip_key().child_text("words")).unwrap().0.tooltip.as_deref(), Some("«second» in p asks permission: a"));
        step(&mut r, "perm-ask s1 approve Bash: b");
        let (two, hover) = behave(&r, strip_key()).unwrap();
        assert_eq!((two.click, two.cursor, two.tooltip.as_deref()), (true, rustam_tree::Cursor::Hand, Some(LIST_TIP)));
        assert_eq!(hover, Some(rustam_style::Role::PermitStripHover.color()), "it darkens under the pointer");
        assert_eq!(behave(&r, strip_key().child_text("more")).unwrap().0.tooltip.as_deref(), Some(LIST_TIP));
        assert!(behave(&r, strip_key().child_text("words")).unwrap().0.tooltip.is_some_and(|t| t.ends_with(LIST_TIP)));
        // the window gives the pointer the hand over the strip
        let words = r.ui.laid.get(strip_key().child_text("words")).unwrap().rect;
        r.cx.take_cursor();
        r.ui.event(InputEvent::PointerMove { x: f64::from(words.x + 4), y: f64::from(words.y + words.h / 2) }, &mut r.cx);
        assert_eq!(r.cx.take_cursor(), Some(rustam_tree::Cursor::Hand));
    }

    /// The asks of the rig's window: `s4`, `s1`, and seven more of their own rows (`x0`…`x6`, rows 10…16), the longest
    /// wait first.
    fn nine_asks(name: &str) -> Rig {
        let mut r = window(name);
        click(&mut r, session_key(1));
        let mut model = r.ui.model.clone();
        for k in 0..7u64 { model.sessions.push(SessionRow { id: 10 + k, name: format!("x{k}"), terminal: Some(format!("x{k}")), claude: None, ..model.sessions[0].clone() }); }
        model.permission.insert("s4".into(), PermissionAsk { what: "ls".into(), order: 1 });
        model.permission.insert("s1".into(), PermissionAsk { what: "ls".into(), order: 2 });
        for k in 0..7u64 { model.permission.insert(format!("x{k}"), PermissionAsk { what: format!("ls {k}"), order: 10 + k }); }
        r.ui.apply_model(model, &mut r.cx);
        r
    }
    fn esc(r: &mut Rig) {
        for pressed in [true, false] { r.ui.event(InputEvent::Key { raw: 1, keysym: 0xff1b, unshifted: 0xff1b, base: 0xff1b, keypad: false, text: None, mods: crate::wl::input::Modifiers::default(), pressed, repeat: false }, &mut r.cx); }
    }
    /// The line `k` of the open list is laid out and seen whole inside it.
    fn line_seen(r: &Rig, k: usize) -> bool {
        use super::super::menu;
        let Some(m) = r.ui.laid.get(menu::body_key()).map(|i| i.rect) else { return false };
        let Some(it) = r.ui.menu.as_ref().and_then(|menu| menu.items.get(k)) else { return false };
        r.ui.laid.get(menu::item_key_of(k, it)).is_some_and(|i| i.rect.y >= m.y && i.rect.bottom() <= m.bottom())
    }

    /// RU-130 (6): Esc closes the lane's list and nothing else; the strip opens it again.
    #[test]
    fn esc_closes_the_lanes_list() {
        let mut r = nine_asks("perm-esc");
        click(&mut r, strip_key());
        assert!(r.ui.menu.is_some());
        esc(&mut r);
        assert!(r.ui.menu.is_none() && !laid(&r, super::super::menu::body_key()), "Esc closed the list");
        assert_eq!(r.ui.state.selected_session, Some(1), "and went nowhere");
        assert!(!r.cx.take_quit());
        click(&mut r, strip_key());
        assert!(r.ui.menu.is_some(), "the strip opens it again");
    }

    /// RU-130 (6): the list shows five lines; the wheel brings the sixth and the ones after it into view, and a click on
    /// the seventh goes to its session.
    #[test]
    fn the_lanes_list_scrolls_to_its_lines_past_the_fifth() {
        use super::super::menu;
        let mut r = nine_asks("perm-scroll");
        click(&mut r, strip_key());
        assert_eq!(r.ui.menu.as_ref().map(|m| m.items.len()), Some(9));
        assert!((0..LIST_ROWS).all(|k| line_seen(&r, k)) && !line_seen(&r, 5) && !line_seen(&r, 6), "five lines at a time");
        let body = r.ui.laid.get(menu::body_key()).unwrap().rect;
        let (x, y) = (f64::from(body.x + body.w / 2), f64::from(body.y + body.h / 2));
        r.ui.event(InputEvent::Wheel { x, y, horizontal_steps: 0.0, vertical_steps: 10.0, horizontal_pixels: 0.0, vertical_pixels: 0.0 }, &mut r.cx);
        assert!(line_seen(&r, 6) && line_seen(&r, 8) && !line_seen(&r, 0), "the wheel brought the last lines");
        let seventh = menu::item_key_of(6, &r.ui.menu.as_ref().unwrap().items[6]);
        click(&mut r, seventh);
        assert!(r.ui.menu.is_none());
        assert_eq!(r.ui.state.selected_session, Some(14), "the seventh line is x4's ask");
    }

    /// RU-130 (6): a line whose ask went between the press and the release chooses nothing: the line is gone from the
    /// list, the press does not become a click on the line that took its place, and the act of a gone ask goes nowhere.
    #[test]
    fn a_line_whose_ask_went_chooses_nothing() {
        use super::super::menu;
        let mut r = nine_asks("perm-gone");
        click(&mut r, strip_key());
        let first = menu::item_key_of(0, &r.ui.menu.as_ref().unwrap().items[0]);
        let b = r.ui.laid.get(first).unwrap().rect;
        let (x, y) = (f64::from(b.x + b.w / 2), f64::from(b.y + b.h / 2));
        r.ui.event(InputEvent::PointerMove { x, y }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, &mut r.cx);
        step(&mut r, "perm-clear s4");
        r.ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, &mut r.cx);
        assert_eq!(r.ui.state.selected_session, Some(1), "no session was chosen");
        assert!(!laid(&r, first), "the line of the gone ask is not in the list");
        assert!(!r.ui.show_notice(1, &mut r.cx), "the act of the gone ask goes nowhere");
        assert_eq!(r.ui.state.selected_session, Some(1));
    }

    /// Critic C1: the same prompt asks for another command: the notification says the new one.
    #[test]
    fn a_new_command_of_the_same_prompt_updates_its_notification() {
        let mut r = window("perm-c1");
        let log = r.ui.record_alerts();
        r.ui.alerts_front(false);
        step(&mut r, "perm-ask s4 approve Bash: ls");
        let mut next = r.ui.model.clone();
        next.permission.get_mut("s4").unwrap().what = "rm -r x".into();
        r.ui.apply_model(next, &mut r.cx);
        assert_eq!(log.borrow().last().map(String::as_str), Some("show s4: «second» in p asks permission — rm -r x"));
        assert_eq!(log.borrow().len(), 2);
    }

    /// The desktop is told only of the asks that came while the window was not in front, and each notification goes when
    /// its ask goes or when the window comes to the front; an ask seen in front is never posted later.
    #[test]
    fn a_notification_for_an_ask_that_came_behind_the_owners_back_and_none_for_one_he_saw() {
        let mut r = window("perm-alerts");
        let log = r.ui.record_alerts();
        r.ui.alerts_front(false);
        step(&mut r, "perm-ask s4 approve Bash: kill $(pgrep zzq)");
        assert_eq!(log.borrow().as_slice(), ["show s4: «second» in p asks permission — kill $(pgrep zzq)"]);
        step(&mut r, "perm-clear s4");
        assert_eq!(log.borrow().last().map(String::as_str), Some("close s4"), "the ask went: its notification goes");
        step(&mut r, "perm-ask s1 approve Bash: ls");
        r.ui.alerts_front(true);
        assert_eq!(log.borrow().last().map(String::as_str), Some("close s1"), "the window came to the front: its strip says it");
        r.ui.alerts_front(false);
        assert_eq!(log.borrow().len(), 4, "an ask seen in front is not posted again");
        step(&mut r, "perm-ask s4 approve Bash: rm -r x");
        r.ui.alerts_front(true);
        step(&mut r, "perm-ask s1 approve Bash: ls");
        assert_eq!(log.borrow().len(), 6, "show s4, close s4; nothing for an ask that came in front");
        // A tray of the window counts the asks as waiting for the owner already (`Status::Blocked` of the row).
    }

    /// One desktop notification per pause before the fence (critic 4 C1): posted when the governor pauses a child, in front
    /// or not; the same set told again posts nothing; closed when the pause goes; "Show" goes to the child's session.
    #[test]
    fn one_notification_per_pause_before_the_fence_closed_when_the_pause_goes() {
        use rustam_client::sessions::{PausedChild, SessionEvent};
        let mut r = window("perm-fence");
        let log = r.ui.record_alerts();
        let child = |unit: &str, session: &str| PausedChild { unit: unit.into(), session: Some(session.into()), command: "cargo test".into() };
        let words = "rustam memory is almost full. Resume lets it grow until the kernel kills it at the memory limit; Stop ends it now.";
        r.ui.session_event(SessionEvent::FencePaused(vec![child("u4", "s4")]), &mut r.cx);
        assert_eq!(log.borrow().as_slice(), [format!("show fence:u4: rustam paused in «second» in p: cargo test — {words}")]);
        r.ui.session_event(SessionEvent::FencePaused(vec![child("u4", "s4")]), &mut r.cx);
        assert_eq!(log.borrow().len(), 1, "the same pause is not posted again");
        r.ui.session_event(SessionEvent::FencePaused(vec![child("u4", "s4"), child("u1", "s1")]), &mut r.cx);
        assert_eq!(log.borrow().len(), 2, "a second pause: its own notification");
        r.ui.alert_shows.borrow_mut().push(("fence:u4".into(), None));
        r.ui.take_alert_shows(&mut r.cx);
        assert_eq!(r.ui.selected_tab_session().as_deref(), Some("s4"), "Show goes to the paused child's session");
        r.ui.session_event(SessionEvent::FencePaused(vec![child("u1", "s1")]), &mut r.cx);
        assert_eq!(log.borrow().last().map(String::as_str), Some("close fence:u4"), "lifted, resumed or stopped: its notification goes");
        r.ui.session_event(SessionEvent::FencePaused(Vec::new()), &mut r.cx);
        assert_eq!(log.borrow().last().map(String::as_str), Some("close fence:u1"));
        assert_eq!(log.borrow().len(), 4);
    }

    #[test]
    fn the_steps_of_a_script() {
        assert_eq!(parse_step("perm-ask s1 approve Bash: ls -l"), Some(Ok(Step::Ask("s1".into(), "approve Bash: ls -l".into()))));
        assert_eq!(parse_step("perm-clear s1"), Some(Ok(Step::Clear("s1".into()))));
        assert_eq!(parse_step("perm-show"), Some(Ok(Step::Show)));
        assert!(matches!(parse_step("perm-ask s1"), Some(Err(_))));
        assert_eq!(parse_step("ask-show x"), None);
    }
}
