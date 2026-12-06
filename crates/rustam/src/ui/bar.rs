//! The action bar over the terminal of a live rustam session, the "who is alive" list under it and the end states.
//!
//! Who owns what:
//! - the state of the program and the counts of agents and tasks: the session unit (it sends `ProgramState`, `Agents`);
//!   the window's copy is the row's `OwnState` in the model, made by `World`;
//! - the answer to `WhoIsAlive` and whether it is shown: `Bars` (in `ViewState`, so that `view` stays a function of its
//!   inputs); the list is a copy of the last answer with its own time and is never refreshed by itself;
//! - the request in flight: `Entry::inflight`, one per session; it is set when `WhoIsAlive` is sent and cleared by
//!   the `Alive` that comes back (or by a failed send). While it is set, "Close" is dimmed and asks for nothing;
//! - what to do when the answer comes: `Entry::then`. "Close" asks first; no signal goes out before the answer.
//!   Only the program is alive: `End(Close)` at once; otherwise the list and a choice, and nothing is sent until a
//!   button is pressed;
//! - entering "processes left" asks for the list by itself, once per entry into the state (`Bars::leftover`);
//! - "this window's connection to the session is closed while the session may run": `Entry::lost` (the reason), set by
//!   `Disconnected` (not ending) or `ConnectFailed`, cleared by the session's `Added` (attached again) or a reconnect
//!   that went out. A request in flight ends with the connection. While it is set the bar says "Disconnected", its
//!   buttons that send are dimmed and Enter tries once to attach again (`bar_enter`, one try per press).
use std::collections::{HashMap, HashSet};
use rustam_proto::frame::Message;
use rustam_proto::{Alive, End, EndMode, ProgramState};
use rustam_tree::{Align, AxisRule, Edges, SizeRule, Fills, Flex, Key, Kind, Leaf, Node, Wrap};
use super::Ui;
use super::fold::{BarFit, BarLadder};
use super::data::{own_words, program_words};
use crate::i18n::{tr, tr_key, trf};
use super::menu::{self, Target};
use super::model::{Card, OwnState, SessionRow};
use super::view::{dimmed, selected_terminal};
use super::widgets::{fill, fixed, icon_button, text, text_button};
use crate::app::Cx;

/// One thing the bar or the choice can do. The same ones are run by the buttons and by the script.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// The list of who is alive has no button of its own (the owner's word 25.11): it shows itself where it is needed, when
/// "Close" found more than the program alive and when the program left processes behind; each process of it has "Stop".
pub enum Act { Close, CloseProgram, EndAll, Cancel, StopUnit, Remove }
impl Act {
    const ALL: [Act; 6] = [Act::Close, Act::CloseProgram, Act::EndAll, Act::Cancel, Act::StopUnit, Act::Remove];
    fn name(self) -> &'static str {
        match self { Act::Close => "bar-close", Act::CloseProgram => "bar-close-program", Act::EndAll => "bar-end-all", Act::Cancel => "bar-cancel", Act::StopUnit => "bar-stop-unit", Act::Remove => "bar-remove" }
    }
    pub fn key(self) -> Key { Key::from_text(self.name()) }
    fn from_key(key: Key) -> Option<Act> { Act::ALL.into_iter().find(|a| a.key() == key) }
    fn label(self) -> &'static str {
        match self { Act::Close => tr_key("Close"), Act::CloseProgram => tr_key("Close program"), Act::EndAll => tr_key("Kill all"), Act::Cancel => tr_key("Cancel"), Act::StopUnit => tr_key("Stop unit"), Act::Remove => tr_key("Remove") }
    }
}
/// The "Stop" button of one process of the list.
pub fn stop_key(pid: u32) -> Key { Key::from_text("bar-stop").child_number(u64::from(pid)) }

/// The icon buttons of the bar (the old hub's `sessions.rs:840-853`) and its "Resume" (the first button of the bar of a
/// session that does not run). The icon buttons run the acts of the row's menu (`menu::Act`), not copies of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool { CopyReference, Read, ShowLocation, Rename, Resume }
impl Tool {
    const ALL: [Tool; 5] = [Tool::CopyReference, Tool::Read, Tool::ShowLocation, Tool::Rename, Tool::Resume];
    pub const ICONS: [Tool; 4] = [Tool::CopyReference, Tool::Read, Tool::ShowLocation, Tool::Rename];
    /// The name of the key and of the script step `bar <name>`.
    pub fn name(self) -> &'static str {
        match self { Tool::CopyReference => "copy-reference", Tool::Read => "read", Tool::ShowLocation => "show-location", Tool::Rename => "rename", Tool::Resume => "resume" }
    }
    pub fn from_name(name: &str) -> Option<Tool> { Tool::ALL.into_iter().find(|t| t.name() == name) }
    pub fn key(self) -> Key { Key::from_text("bar-tool").child_text(self.name()) }
    fn from_key(key: Key) -> Option<Tool> { Tool::ALL.into_iter().find(|t| t.key() == key) }
    /// The tooltip of an icon button, the label of "Resume".
    fn text(self) -> &'static str {
        match self { Tool::CopyReference => tr_key("Copy reference"), Tool::Read => tr_key("Read transcript"), Tool::ShowLocation => tr_key("Show location"), Tool::Rename => tr_key("Rename…"), Tool::Resume => tr_key("Resume") }
    }
    /// What stands in for the old hub's symbolic icon where no icon theme has it: a glyph of the bar's font.
    fn glyph(self) -> &'static str {
        match self { Tool::CopyReference => "❐", Tool::Read => "☰", Tool::ShowLocation => "⌂", Tool::Rename => "✎", Tool::Resume => "" }
    }
    /// The old hub's icon of the button (`sessions.rs:840-843`), drawn from the icon theme (`theme_icons.rs`); the glyph
    /// stands in where no theme has it.
    fn icon(self) -> &'static str {
        match self { Tool::CopyReference => "edit-copy-symbolic", Tool::Read => "text-x-generic-symbolic", Tool::ShowLocation => "folder-open-symbolic", Tool::Rename => "document-edit-symbolic", Tool::Resume => "" }
    }
    /// The menu act an icon button runs.
    fn act(self) -> Option<menu::Act> {
        match self { Tool::CopyReference => Some(menu::Act::CopyReference), Tool::Read => Some(menu::Act::Read), Tool::ShowLocation => Some(menu::Act::ShowLocation), Tool::Rename => Some(menu::Act::Rename), Tool::Resume => None }
    }
    /// The icon button works for this row by the rules of the same items of the session menu.
    fn works(self, row: &SessionRow) -> bool {
        match self { Tool::CopyReference => row.claude.is_some(), Tool::Read | Tool::ShowLocation => row.transcript.is_some(), Tool::Rename => true, Tool::Resume => false }
    }
}
fn tool_button(tool: Tool, row: &SessionRow) -> Node {
    let mut n = super::theme_icons::with_symbol(icon_button(tool.key(), tool.glyph()), tool.icon());
    n.size.w = fixed(26.0); n.size.h = fixed(22.0); n.style.radius = 4.0;
    if tool.works(row) { n.behave.tooltip = Some(tr(tool.text()).into_owned()); return n; }
    // A dimmed icon says what it is and why it does nothing now, as the dimmed buttons of the overview page do.
    let mut n = dimmed(n);
    n.behave.tooltip = Some(match off_reason(tool) { Some(why) => format!("{}\n{}", tr(tool.text()), tr(why)), None => tr(tool.text()).into_owned() });
    n
}
/// Why an icon of the bar is dimmed: the words the hub says when the same act cannot be done (the old hub's toast
/// "Transcript is not available yet", `sessions.rs:850`; the reference's own reason, `conversation.rs`).
fn off_reason(tool: Tool) -> Option<&'static str> {
    match tool {
        Tool::Read | Tool::ShowLocation => Some(tr_key("Transcript is not available yet")),
        Tool::CopyReference => Some(tr_key("the session has no conversation yet")),
        Tool::Rename | Tool::Resume => None,
    }
}
/// The "Resume" of the bar of a session that does not run (a program that ended in a session that keeps its screen, a held
/// last screen, a dead tab's card): whether the session can be resumed, and the reason it cannot where the owner is told one.
#[derive(Clone, Debug, PartialEq)]
pub struct Resume { can: bool, tip: Option<String> }
impl Resume {
    /// A session whose program ended: it resumes when its conversation is known.
    pub fn live(row: &SessionRow) -> Self { Self { can: row.claude.is_some(), tip: None } }
    /// A held last screen: `can`, the dead tab's own rule (`Held::can_resume`).
    pub fn held(can: bool) -> Self { Self { can, tip: None } }
    /// A dead tab's card: its own rule, with the reason when no conversation id was recorded.
    pub fn card(card: &Card) -> Self { Self { can: card.can_resume, tip: card.no_id.then(|| tr("No conversation id was recorded for this tab").into_owned()) } }
}
/// A text button of the bar: the words with the same padding each side (the chip fits its words), 6 px apart.
fn chip(key: Key, label: &str, dim: bool) -> Node {
    let mut n = text_button(key, label);
    n.size.w = AxisRule::new(SizeRule::Content); n.size.h = fixed(22.0);
    n.style.padding.left = 10.0; n.style.padding.right = 10.0;
    if dim { dimmed(n) } else { n }
}
/// "Resume", the first node of the bar of a session that does not run (as the reader's bar starts with its Resume).
/// It is the reader's Resume in the bar's height: the same fill, corners and least width (`reader/page.rs` `button`), so
/// the two read as one button whichever view of a session that does not run is shown.
fn resume_button(resume: &Resume) -> Node {
    let mut n = chip(Tool::Resume.key(), &tr(Tool::Resume.text()), false);
    n.size.w = AxisRule { rule: SizeRule::Content, min: Some(RESUME_W), max: None };
    n.flex.justify = rustam_tree::Justify::Center;
    n.style.radius = 6.0;
    n.style.fill = Some(Fills { normal: rustam_style::Role::Choice.color(), hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
    n.behave.tooltip = resume.tip.clone();
    if resume.can { n } else { dimmed(n) }
}
/// The least width of "Resume": the reader's.
const RESUME_W: f32 = 72.0;
/// The bar's own text buttons of a session that does not run and has no live session: "Remove" alone.
fn ended_acts() -> Vec<Node> { vec![button(Act::Remove, false)] }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Then { #[default] Show, Close }

/// What the window knows of one session's list: the last answer, whether a request is out, whether it is shown.
#[derive(Clone, Debug, Default)]
/// `stopping`: systemd's stop of the unit was asked and its answer is on its way ("Stop unit" is dimmed until then).
/// `stops`: the processes of the list whose "Stop" went out; the session's next list (sent when the process is gone)
/// clears them.
/// `mem`: what each process of the last answer holds (resident, swap), read when the answer came.
/// `watched`: the close in flight was asked from where this bar is not seen ("Close all sessions", the menu of a tab
/// not shown, `close_all.rs`); `held`: such a close found more than the program alive (or the program had left
/// processes behind), and the session waits to be named in the window of `close_all.rs`, which takes the mark when it
/// shows it. Both go with the entry (`forget`) and with the connection (`disconnected`).
pub struct Entry { pub last: Option<Alive>, pub inflight: bool, pub open: bool, pub choice: bool, then: Then, pub lost: Option<String>, pub stopping: bool, pub stops: Vec<u32>, pub mem: HashMap<u32, (u64, u64)>, watched: bool, pub held: bool }

#[derive(Debug, Default)]
/// `closed`: the sessions this window told to end (`End`, the owner's "Close", "Close program", "Kill all"); a session of
/// it that goes takes its tab with it instead of leaving its last screen or a card (`Ui::absorb`, `Removed`).
pub struct Bars { by: HashMap<String, Entry>, leftover: HashSet<String>, closed: HashSet<String> }
impl Bars {
    /// The owner's end of `id` went out.
    pub(super) fn closing(&mut self, id: &str) { self.closed.insert(id.to_string()); }
    /// The session `id` went: true when it went because the owner ended it from this window (the mark is taken).
    pub fn closed_by_owner(&mut self, id: &str) -> bool { self.closed.remove(id) }
    pub fn get(&self, id: &str) -> Option<&Entry> { self.by.get(id) }
    /// Take the right to send `WhoIsAlive`: false when a request is already out.
    fn ask(&mut self, id: &str, then: Then) -> bool {
        let entry = self.by.entry(id.to_string()).or_default();
        if entry.inflight { return false; }
        entry.inflight = true; entry.then = then;
        true
    }
    fn unasked(&mut self, id: &str) { if let Some(entry) = self.by.get_mut(id) { entry.inflight = false; } }
    /// The answer came. When it was asked for, it is shown, or (for "Close" with only the program alive) the polite
    /// close is returned to be sent. An answer nobody asked for only replaces the copy.
    fn answered(&mut self, id: &str, alive: Alive, mem: HashMap<u32, (u64, u64)>) -> Option<Message> {
        let entry = self.by.entry(id.to_string()).or_default();
        let asked = std::mem::take(&mut entry.inflight);
        let single = alive.processes.len() <= 1 && alive.agents.by_id.is_empty() && alive.agents.tasks.is_empty();
        let watched = std::mem::take(&mut entry.watched);
        if asked && watched && entry.then == Then::Close && !single { entry.held = true; }
        entry.mem = mem;
        entry.last = Some(alive);
        entry.stops.clear();
        if !asked { return None; }
        match (entry.then, single) {
            (Then::Show, _) => { entry.open = true; entry.choice = false; None }
            (Then::Close, true) => { entry.open = false; entry.choice = false; Some(Message::End(End { mode: EndMode::Close })) }
            (Then::Close, false) => { entry.open = true; entry.choice = true; None }
        }
    }
    /// A close asked from where the bar is not seen went out (`Ui::bar_ask_close`).
    fn watch(&mut self, id: &str) { if let Some(entry) = self.by.get_mut(id) { entry.watched = true; } }
    /// A session whose program left processes behind, closed from where its bar is not seen: named in the window.
    pub(super) fn hold(&mut self, id: &str) { self.by.entry(id.to_string()).or_default().held = true; }
    /// The sessions waiting to be named in the window of `close_all.rs`.
    pub fn held(&self) -> impl Iterator<Item = &str> { self.by.iter().filter(|(_, e)| e.held).map(|(id, _)| id.as_str()) }
    /// The window named `id`: the mark is taken.
    pub(super) fn unhold(&mut self, id: &str) { if let Some(entry) = self.by.get_mut(id) { entry.held = false; } }
    fn hide(&mut self, id: &str) -> bool {
        match self.by.get_mut(id) {
            Some(entry) if entry.open || entry.choice => { entry.open = false; entry.choice = false; true }
            _ => false,
        }
    }
    pub fn forget(&mut self, id: &str) { self.by.remove(id); self.leftover.remove(id); }
    /// This window's connection to `id` closed: the request in flight will get no answer. `alive`: the session may still
    /// run, so the bar says "Disconnected" until it is attached again. True when that request was a close (it will not
    /// go out now, so nothing may wait for it).
    pub fn disconnected(&mut self, id: &str, reason: &str, alive: bool) -> bool {
        let entry = if alive { Some(self.by.entry(id.to_string()).or_default()) } else { self.by.get_mut(id) };
        let Some(entry) = entry else { return false };
        let closing = std::mem::take(&mut entry.inflight) && entry.then == Then::Close;
        if closing { entry.choice = false; }
        (entry.watched, entry.held) = (false, false);
        if alive { entry.lost = Some(reason.to_string()); }
        closing
    }
    /// The session is up and its socket did not take this window (`ConnectFailed`), or a reconnect failed: the reason.
    pub fn lost(&mut self, id: &str, reason: &str) { self.by.entry(id.to_string()).or_default().lost = Some(reason.to_string()); }
    /// Attached again (its `Added`, or a reconnect that went out). True when the bar said "Disconnected".
    pub fn found(&mut self, id: &str) -> bool { self.by.get_mut(id).is_some_and(|e| e.lost.take().is_some()) }
    /// The stop of the unit was asked (`true`) or answered (`false`, `SessionEvent::Stopped`).
    pub fn stopping(&mut self, id: &str, on: bool) {
        if on { self.by.entry(id.to_string()).or_default().stopping = true; } else if let Some(entry) = self.by.get_mut(id) { entry.stopping = false; }
    }
    /// The program's state as the session news gave it: true when the session has just entered "processes left".
    fn entered_leftover(&mut self, id: &str, state: Option<&ProgramState>) -> bool {
        if matches!(state, Some(ProgramState::Leftover)) { self.leftover.insert(id.to_string()) } else { self.leftover.remove(id); false }
    }
}

/// The buttons of the bar for this state, with "dimmed" for the ones that cannot act now; then the choice, when shown.
fn bar_buttons(own: &OwnState, entry: Option<&Entry>) -> Vec<(Act, bool)> {
    let inflight = entry.is_some_and(|e| e.inflight);
    // Without the connection nothing can be sent: only "Stop unit" (systemd's) still acts.
    let cut = entry.is_some_and(|e| e.lost.is_some());
    let stopping = entry.is_some_and(|e| e.stopping);
    match &own.state {
        // "Remove" takes the tab out of the window's file whether the session hears it or not (`remove_ended`), as the
        // strip's Close did: it is not dimmed by a lost connection.
        Some(ProgramState::Exited { .. }) => vec![(Act::Remove, false)],
        Some(ProgramState::Leftover) => vec![(Act::EndAll, cut), (Act::StopUnit, stopping), (Act::Remove, cut)],
        Some(ProgramState::CloseRequested) => vec![(Act::EndAll, cut)],
        Some(ProgramState::Running) | None => vec![(Act::Close, inflight || cut)],
    }
}
fn choice_buttons(own: &OwnState, entry: Option<&Entry>) -> Vec<Act> {
    let running = matches!(own.state, Some(ProgramState::Running) | None);
    if running && entry.is_some_and(|e| e.choice && e.open && e.lost.is_none()) { vec![Act::CloseProgram, Act::EndAll, Act::Cancel] } else { Vec::new() }
}
/// Every act that may run now (what the buttons shown stand for).
fn available(own: &OwnState, entry: Option<&Entry>) -> Vec<Act> {
    let mut acts: Vec<Act> = bar_buttons(own, entry).into_iter().filter(|(_, dimmed)| !dimmed).map(|(act, _)| act).collect();
    acts.extend(choice_buttons(own, entry));
    acts
}

fn button(act: Act, dim: bool) -> Node { chip(act.key(), &tr(act.label()), dim) }
const LINE: f32 = 18.0;
/// A line of a process: its words and its "Stop" button.
const PROCESS_LINE: f32 = 24.0;
const LIST_MAX: usize = 20;
/// The longest command line a line of the list shows; the rest is cut with "…".
const COMMAND_MAX: usize = 90;
/// How long a process has lived, in the two largest units.
fn age_words(secs: u64) -> String {
    match secs {
        0..60 => trf("{0}s", &[&secs]),
        60..3600 => trf("{0}m {1}s", &[&(secs / 60), &format!("{:02}", secs % 60)]),
        3600..86400 => trf("{0}h {1}m", &[&(secs / 3600), &format!("{:02}", secs % 3600 / 60)]),
        _ => trf("{0}d {1}h", &[&(secs / 86400), &(secs % 86400 / 3600)]),
    }
}
/// What a process is in words: its command line (its name from an older session, which sends none), how long it has
/// lived, its pid.
fn process_words(p: &rustam_proto::Process) -> String {
    let name = if p.command.is_empty() { p.comm.clone() } else if p.command.chars().count() > COMMAND_MAX { format!("{}…", p.command.chars().take(COMMAND_MAX).collect::<String>()) } else { p.command.clone() };
    let age = p.age.map(|a| trf(" · running {0}", &[&age_words(a)])).unwrap_or_default();
    let detached = if p.detached { tr(" · detached") } else { std::borrow::Cow::Borrowed("") };
    trf("{0}{1} · pid {2}{3}", &[&name, &age, &p.pid, &detached])
}
/// The lines of the list: the words of each, and the pid of the process it stands for (its "Stop").
fn lines(alive: &Alive, mem: &HashMap<u32, (u64, u64)>) -> Vec<(String, Option<u32>)> {
    let mut out = vec![(trf("list at {0}", &[&alive.time]), None)];
    if alive.processes.is_empty() { out.push((tr("no processes").into_owned(), None)); }
    for p in &alive.processes { out.push((format!("{}{}", process_words(p), mem.get(&p.pid).map(|m| super::memory::process_suffix(*m)).unwrap_or_default()), Some(p.pid))); }
    for (id, agent) in &alive.agents.by_id { out.push((trf("agent {0}{1}", &[&id, &if agent.background { tr(" · background") } else { std::borrow::Cow::Borrowed("") }]), None)); }
    for task in &alive.agents.tasks { out.push((trf("task {0} · {1}", &[&task.kind, &task.id]), None)); }
    out
}
fn list(entry: &Entry, alive: &Alive, choice: &[Act]) -> Node {
    let mut all = lines(alive, &entry.mem);
    if all.len() > LIST_MAX { let more = all.len() - LIST_MAX; all.truncate(LIST_MAX); all.push((trf("…{0} more", &[&more]), None)); }
    if entry.choice { all.insert(0, (tr("Still running in the session:").into_owned(), None)); }
    let mut panel = Node::new(Key::from_text("bar-list"), Kind::Col);
    panel.size.w = fill();
    let height: f32 = all.iter().map(|(_, pid)| if pid.is_some() { PROCESS_LINE } else { LINE }).sum();
    panel.size.h = fixed(12.0 + height + if choice.is_empty() { 0.0 } else { 34.0 });
    panel.style.fill = Some(Fills { normal: rustam_style::Role::PanelDeep.color(), hover: None, pressed: None, disabled: None, selected: None });
    panel.style.padding = Edges { left: 10.0, top: 6.0, right: 10.0, bottom: 6.0 };
    for (i, (line, pid)) in all.into_iter().enumerate() {
        let mut t = text(Key::from_text("bar-line").child_number(i as u64), line, if entry.choice && i == 0 { rustam_style::Role::Text.color() } else { rustam_style::Role::TextMuted.color() }, 12.0, true);
        t.size.h = fixed(LINE);
        let Some(pid) = pid else { panel.children.push(t); continue };
        // A process: its words, then "Stop" (dimmed while its stop is on its way or the window is cut off).
        t.size.w = fill();
        let mut stop = text_button(stop_key(pid), &tr("Stop"));
        stop.size.w = AxisRule::new(SizeRule::Content); stop.size.h = fixed(20.0);
        stop.style.padding.left = 10.0; stop.style.padding.right = 10.0;
        let stop = if entry.stops.contains(&pid) || entry.lost.is_some() { dimmed(stop) } else { stop };
        let mut row = Node::new(Key::from_text("bar-process").child_number(u64::from(pid)), Kind::Row);
        row.size.w = fill(); row.size.h = fixed(PROCESS_LINE);
        row.flex = Flex { gap: 8.0, align: Align::Center, ..Flex::default() };
        row.children = vec![t, stop];
        panel.children.push(row);
    }
    if !choice.is_empty() {
        let mut row = Node::new(Key::from_text("bar-choice"), Kind::Row);
        row.size.w = fill(); row.size.h = fixed(34.0);
        row.flex = Flex { gap: 6.0, align: Align::Center, ..Flex::default() };
        row.children = choice.iter().map(|&act| button(act, false)).collect();
        panel.children.push(row);
    }
    panel
}
/// What the bar says after the row's name: what its program does, or that this window is cut off from the session (the
/// words of the terminal's own label for a closed connection, `term/state.rs`).
fn bar_words(own: &OwnState, lost: Option<&str>) -> String {
    match lost { Some(reason) => trf("Disconnected: {0}. Press Enter to reconnect", &[&reason]), None => own_words(own) }
}
/// The bar of a tab (28 high): the row's name with what its program does, then the questions button when there is one and
/// the four icon buttons.
/// The bar's height.
pub const BAR_H: f32 = 28.0;
/// `lead`: "Resume", before the name, of the bar of a session that does not run. `acts`: the bar's own text buttons (Close,
/// Remove…), which stand after the icons. Both stay in the bar at every step but `More`. The bar's shrink (`BarFit`): the row cuts the
/// name to its kept letters (`NAME_KEPT`), then the secondary buttons go from the last into the list «⋯» (`Out`, the
/// panel buttons keeping their words), then the panel buttons become icons (`Icons`) and the row cuts the name on; at
/// `More` the bar is the name and «⋯» alone.
fn name_bar(row: &SessionRow, words: &str, ask: Vec<Node>, fit: BarFit, lead: Option<Node>, acts: Vec<Node>) -> Node {
    let mut bar = Node::new(Key::from_text("bar"), Kind::Row);
    bar.size.w = fill(); bar.size.h = fixed(BAR_H);
    bar.flex = Flex { gap: 6.0, align: Align::Center, ..Flex::default() };
    bar.style.fill = Some(Fills { normal: rustam_style::Role::Panel.color(), hover: None, pressed: None, disabled: None, selected: None });
    bar.style.padding = Edges { left: 10.0, top: 3.0, right: 6.0, bottom: 3.0 };
    // The narrowest work area: the name and «⋯», which lists every button (`more_branch`), "Resume" first.
    if fit != BarFit::More { bar.children.extend(lead); }
    bar.children.push(text(Key::from_text("bar-name"), format!("{} · {words}", row.name), rustam_style::Role::TextMuted.color(), 12.0, true));
    if fit == BarFit::More { bar.children.push(more_button()); return bar; }
    let ask = if fit >= BarFit::Icons { ask.into_iter().map(iconified).collect() } else { ask };
    // The icons are a flow one line high in a clip: in a narrow bar, once the name is down to its first letters and "…",
    // the row narrows the flow, its last icons go to a next line the clip does not show, and the buttons after it (Close)
    // stay in the bar. They give way from the last: Rename first, then Show location, Read, Copy reference, and the
    // questions button, which leads the flow, last. (The fit moves the secondary ones into «⋯» before that is needed.)
    let mut icons = Node::new(Key::from_text("bar-icons"), Kind::Row);
    icons.flex = Flex { gap: 6.0, align: Align::Start, wrap: Some(Wrap { cell_w: 0.0, columns: 0, own_widths: true, whole: false }), ..Flex::default() };
    icons.children.extend(ask);
    icons.children.extend(Tool::ICONS.into_iter().take(fit.tools_shown(Tool::ICONS.len())).map(|tool| tool_button(tool, row)));
    if !icons.children.is_empty() {
        let mut clip = Node::new(Key::from_text("bar-icons-clip"), Kind::Clip);
        clip.size.h = fixed(22.0);
        clip.children.push(icons);
        bar.children.push(clip);
    }
    bar.children.extend(acts);
    if fit.has_more() { bar.children.push(more_button()); }
    bar
}
/// The bar in the old hub's `Clip` (`clip.rs`): it asks the work area for no width, so the terminal under it is never
/// wider than the work area, and a bar narrower than its least (the name's first letters, the questions and Close) is cut
/// at the edge.
fn clipped(bar: Node) -> Node {
    let mut clip = Node::new(Key::from_text("bar-clip"), Kind::Clip);
    clip.size.w = fill(); clip.size.h = bar.size.h;
    clip.children.push(bar);
    clip
}
/// The work area of a tab whose session ended while its last screen was shown (the screen is held, `ViewState::held`): the
/// bar of a session that does not run (`Resume` first, then the name of the row that stands for the tab now, the right
/// panels' buttons, the four icon buttons, "Remove") over the last screen, which has the work area to its bottom.
pub fn held_column(row: &SessionRow, term: Node, resume: &Resume, ask: Vec<Node>, fit: BarFit) -> Node {
    let mut column = Node::new(Key::from_text("work-column"), Kind::Col);
    column.size.w = fill(); column.size.h = fill();
    column.children = vec![clipped(ended_bar(row, ask, fit, resume)), term];
    column
}
/// The work area of a dead tab's card: the bar of a session that does not run over it (as over a held last screen), so that
/// its acts — "Rename…" among them — are reached as on any tab. `ask`: the buttons of the right panels an ended tab has
/// (`Ui::right_parts`).
pub fn card_column(row: &SessionRow, card: Node, resume: &Resume, ask: Vec<Node>, fit: BarFit) -> Node {
    let mut column = Node::new(Key::from_text("work-column"), Kind::Col);
    column.size.w = fill(); column.size.h = fill();
    column.children = vec![clipped(ended_bar(row, ask, fit, resume)), card];
    column
}
/// What the bar of a live session needs so that no button of it goes past the work area's edge, as one row of its own
/// content width: the bar's padding, the name down to its first three letters and "…", every button of it — "Resume" of an
/// ended program, those of the right panels (`ask`), the four icons and the bar's own text buttons. The window lays it out
/// to keep the work area at least this wide beside the right panel (`ViewState::bar_least`): the columns give way for it
/// (`ViewState::room`), not the bar's buttons (p-crit3 B2).
pub fn least_row(row: &SessionRow, entry: Option<&Entry>, ask: Vec<Node>) -> Option<Node> {
    let own = row.own.as_ref()?;
    Some(least_bar(live_bar(row, own, entry, ask, BarFit::Labels)))
}
/// What the work area of a tab that does not run needs (`held_column`, `card_column`): its bar whole.
pub fn ended_least_row(row: &SessionRow, ask: Vec<Node>, resume: &Resume) -> Node {
    least_bar(ended_bar(row, ask, BarFit::Labels, resume))
}
/// The bar of a session that does not run and has no live session: "Resume", the name and the right panels' buttons, the
/// four icons, "Remove".
fn ended_bar(row: &SessionRow, ask: Vec<Node>, fit: BarFit, resume: &Resume) -> Node {
    name_bar(row, &program_words(Some(&ProgramState::Exited { code: None, signal: None })), ask, fit, Some(resume_button(resume)), ended_acts())
}
/// The key of the node of the steps of a live or ended bar (`ladder_row`).
pub fn ladder_key() -> Key { Key::from_text("bar-ladder") }
/// What the bar of a live session needs at each step of its shrink (`ladder`).
pub fn ladder_row(row: &SessionRow, own: &OwnState, entry: Option<&Entry>, ask: Vec<Node>) -> Node {
    ladder(least_row(row, entry, ask.clone()), |fit| live_bar(row, own, entry, ask.clone(), fit))
}
/// What the bar of a session that does not run needs at each step of its shrink (`ladder`).
pub fn ended_ladder_row(row: &SessionRow, ask: Vec<Node>, resume: &Resume) -> Node {
    ladder(Some(ended_least_row(row, ask.clone(), resume)), |fit| ended_bar(row, ask.clone(), fit, resume))
}
/// What a bar needs at each step of its shrink (`fold::BarLadder`), as one node whose children are measured one by one:
/// first the bar's least (`first`), then the same bar with its name cut to its kept letters (`NAME_KEPT`) and its buttons
/// with their words, with one to four of the secondary buttons in «⋯» and the words kept, and last the bar with the panel
/// buttons as icons, all four in «⋯» and its name cut to its first letters. `bar`: the bar at a step.
fn ladder(first: Option<Node>, bar: impl Fn(BarFit) -> Node) -> Node {
    let kept = |fit: BarFit| name_kept(natural_bar(bar(fit)));
    let rows = [
        kept(BarFit::Labels),
        kept(BarFit::Out(1)), kept(BarFit::Out(2)), kept(BarFit::Out(3)), kept(BarFit::Out(4)),
        least_bar(bar(BarFit::Icons)),
    ];
    let mut ladder = Node::new(ladder_key(), Kind::Col);
    ladder.children = first.into_iter().chain(rows).collect();
    ladder
}
/// What a bar needs (`node`: `ladder_row`'s, or a bar's one least row such as the reader's), in logical px at `scale120`:
/// its least with every button whole, its least with the right panels' buttons as icons, and the steps of its shrink
/// (`fold::BarLadder`; a bar of one row has the two steps of words and icons only). The layout's own rules measure each
/// (`rustam_tree::least_width`: the name at its first characters and "…"; `natural_width`: the name whole).
pub fn measure_steps(node: &Node, scale120: u32, measure: &dyn rustam_tree::Measure) -> (f32, f32, BarLadder) {
    let logical = |px: i32| (px as f32 * 120.0 / scale120 as f32).ceil();
    let steps = node.key == ladder_key() && node.children.len() == 7;
    let first = if steps { &node.children[0] } else { node };
    let least = rustam_tree::least_width(first, scale120, measure);
    // The same bar with its right panels' buttons as icons; never more than with their words (a font whose words are
    // narrower than an icon: the words stay).
    let icons = rustam_tree::least_width(&iconified(first.clone()), scale120, measure).min(least);
    let (least, icons) = (logical(least), logical(icons));
    if !steps { return (least, icons, BarLadder::flat(least, icons)); }
    // The name at its kept letters with one more secondary button gone at each step, so each is at most the step before
    // it; the last step is the bar with its panel buttons as icons and the name cut to its first letters.
    let kept = |n: usize| logical(rustam_tree::natural_width(&node.children[n], scale120, measure));
    let labels = kept(1).max(least);
    let mut out = [labels; 4];
    let mut last = labels;
    for (i, need) in out.iter_mut().enumerate() { last = kept(2 + i).min(last); *need = last; }
    let cut = logical(rustam_tree::least_width(&node.children[6], scale120, measure)).min(last).min(icons);
    (least, icons, BarLadder { labels, out, cut })
}
/// `least_bar` with the name whole: the width the bar needs to show everything it has with nothing cut.
fn natural_bar(bar: Node) -> Node {
    let mut bar = least_bar(bar);
    for child in &mut bar.children { if child.key == Key::from_text("bar-name") { child.size.w = AxisRule::new(SizeRule::Content); } }
    bar
}
/// How many letters of the bar's text (the name and what its program does) stay before any button gives way: the bar
/// cuts the rest with "…" first, and only then puts its secondary buttons into «⋯» and its panel buttons' words away.
pub const NAME_KEPT: usize = 12;
/// `bar` (a `natural_bar`) with its text as the bar shows it cut to its first `NAME_KEPT` letters and "…" (whole when no
/// longer than that): what the bar needs before its buttons give way.
fn name_kept(mut bar: Node) -> Node {
    for child in &mut bar.children {
        if child.key != Key::from_text("bar-name") { continue; }
        let Kind::Leaf(rustam_tree::Leaf::Text(spec)) = &mut child.kind else { continue };
        let whole: String = spec.spans.iter().map(|s| s.text.as_str()).collect();
        if whole.chars().count() <= NAME_KEPT + 1 { continue; }
        let cut: String = whole.chars().take(NAME_KEPT).collect::<String>().trim_end().to_owned() + "…";
        spec.spans.truncate(1);
        if let Some(span) = spec.spans.first_mut() { span.text = cut; }
    }
    bar
}
/// The bar's least row, made from the bar itself (its nodes, padding and gaps): the icons' flow, which a narrow bar wraps
/// to the line its clip does not show (so the flow and its clip need no width), is put in the row as one line of its
/// items, and the row's least width (`rustam_tree::least_width`, the layout's own rule) counts every icon. The name stays
/// the bar's own text («sh · running»), whose least is its first three characters and "…" as the bar cuts it («sh »
/// and "…"; a copy cut from the row's name alone, «sh…», came out a space narrower and the clip lost Rename, p-crit4 B1).
fn least_bar(mut bar: Node) -> Node {
    bar.key = Key::from_text("bar-least");
    bar.size.w = AxisRule::new(SizeRule::Content);
    let icons = Key::from_text("bar-icons-clip");
    bar.children = std::mem::take(&mut bar.children).into_iter()
        .flat_map(|child| if child.key == icons { child.children.into_iter().flat_map(|flow| flow.children).collect() } else { vec![child] })
        .collect();
    bar
}
/// The bar of a live session as its work area shows it: the name bar, "Resume" before it when its program ended, and the
/// bar's own text buttons after it.
fn live_bar(row: &SessionRow, own: &OwnState, entry: Option<&Entry>, ask: Vec<Node>, fit: BarFit) -> Node {
    let acts = bar_buttons(own, entry).into_iter().map(|(act, dim)| button(act, dim)).collect();
    let lead = super::view::ended(row).then(|| resume_button(&Resume::live(row)));
    name_bar(row, &bar_words(own, entry.and_then(|e| e.lost.as_deref())), ask, fit, lead, acts)
}
/// The work area of a live rustam session: the bar (28 high), the list when shown, the terminal for the rest (a program that
/// ended leaves its last screen the whole of it). `ask`: the
/// button of the session's questions (`ask.rs`), right after the name, which gives way to it. `fit`: what the bar shows
/// of its buttons in the work area's width (`fold.rs`).
pub fn work_column(row: &SessionRow, entry: Option<&Entry>, term: Node, ask: Vec<Node>, fit: BarFit) -> Node {
    let Some(own) = &row.own else { return term };
    let bar = live_bar(row, own, entry, ask, fit);
    let mut column = Node::new(Key::from_text("work-column"), Kind::Col);
    column.size.w = fill(); column.size.h = fill();
    column.children.push(clipped(bar));
    if let Some((entry, alive)) = entry.filter(|e| e.open).and_then(|e| e.last.as_ref().map(|a| (e, a))) {
        column.children.push(list(entry, alive, &choice_buttons(own, Some(entry))));
    }
    column.children.push(term);
    column
}

/// «⋯» of the narrowest bar (`BarFit::More`) and the list it opens.
pub fn more_key() -> Key { Key::from_text("bar-more") }
pub fn more_branch_key() -> Key { Key::from_text("bar-more-list") }
fn more_button() -> Node {
    let mut n = super::theme_icons::with_symbol(icon_button(more_key(), "⋯"), "view-more-symbolic");
    n.size.w = fixed(26.0); n.size.h = fixed(22.0); n.style.radius = 4.0;
    n.behave.tooltip = Some(tr("The session's buttons").into_owned());
    n
}
/// The icon and the glyph standing in for it of a right panel's button (`BarFit::Icons`), by the button's key.
fn panel_icon(key: Key) -> Option<(&'static str, &'static str)> {
    if key == super::ask::button_key() { Some(("dialog-question-symbolic", "?")) }
    else if key == super::report::button_key() { Some(("x-office-document-symbolic", "▤")) }
    else if key == super::chat::button_key() { Some(("dialog-messages-symbolic", "✉")) }
    else { None }
}
/// `node` with every right panel's button in it as its icon (`BarFit::Icons`): the same key, fill, tooltip and marks (the
/// reports' "new" dot); the questions' count stays after the icon. Used for the bar and for its measured least alike.
pub fn iconified(mut node: Node) -> Node {
    let Some((icon, glyph)) = panel_icon(node.key) else {
        node.children = std::mem::take(&mut node.children).into_iter().map(iconified).collect();
        return node;
    };
    let Some(i) = node.children.iter().position(|c| matches!(c.kind, Kind::Leaf(Leaf::Text(_)))) else { return node };
    let Kind::Leaf(Leaf::Text(spec)) = &node.children[i].kind else { return node };
    let words: String = spec.spans.iter().map(|s| s.text.as_str()).collect();
    let color = spec.spans.first().map_or(rustam_style::Role::Text.color(), |s| s.color);
    let count = words.rsplit_once(' ').map(|(_, n)| n.to_owned()).filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
    node.children[i] = super::theme_icons::symbol(node.children[i].key, icon, glyph, color);
    if let Some(count) = count { node.children.insert(i + 1, text(node.key.child_text("count"), count, color, 12.0, true)); }
    node.flex.gap = 4.0; node.flex.align = Align::Center;
    node.style.padding.left = 5.0; node.style.padding.right = 5.0;
    node
}
/// The list «⋯» opens under itself: the buttons the bar gave up at `fit`, each with its words and the same key as in the
/// bar, so a click on it is the button's click — the last of the four tools while the bar is at `Out`; at `More` all of
/// them: "Resume" first (`resume`: a session that does not run), the right panels' buttons, the four tools and the bar's
/// own (a live session's, or "Remove" of one that does not run).
pub fn more_branch(row: &SessionRow, entry: Option<&Entry>, ask: Vec<Node>, resume: Option<&Resume>, fit: BarFit) -> Node {
    const ROW: f32 = 26.0;
    const GAP: f32 = 4.0;
    const PAD: f32 = 6.0;
    // Exactly what the bar gave up (`name_bar`): the last secondary buttons while `Out`, every button at `More`.
    let all = fit == BarFit::More;
    let mut items: Vec<Node> = if all { resume.map(resume_button).into_iter().chain(ask).collect() } else { Vec::new() };
    let shown = fit.tools_shown(Tool::ICONS.len());
    items.extend(Tool::ICONS.into_iter().skip(shown).map(|tool| {
        let b = text_button(tool.key(), &tr(tool.text()));
        if tool.works(row) { b } else { let mut b = dimmed(b); b.behave.tooltip = off_reason(tool).map(|why| tr(why).into_owned()); b }
    }));
    if all {
        match (&row.own, resume) {
            (Some(own), _) => items.extend(bar_buttons(own, entry).into_iter().map(|(act, dim)| button(act, dim))),
            (None, Some(_)) => items.extend(ended_acts()),
            (None, None) => {}
        }
    }
    for item in &mut items {
        item.size.w = fill(); item.size.h = fixed(ROW); item.flex.justify = rustam_tree::Justify::Start;
        item.style.padding.left = 10.0; item.style.padding.right = 10.0;
    }
    let mut list = Node::new(more_branch_key().child_text("list"), Kind::Col);
    list.size.w = fill();
    list.flex.gap = GAP;
    list.style.padding = Edges { left: PAD, top: PAD, right: PAD, bottom: PAD };
    list.style.radius = 8.0;
    list.style.fill = Some(Fills { normal: rustam_style::Role::MenuGround.color(), hover: None, pressed: None, disabled: None, selected: None });
    list.style.stroke = Some(rustam_tree::Stroke { color: rustam_style::Role::Edge.color(), width: 1.0 });
    let height = 2.0 * PAD + items.len() as f32 * (ROW + GAP) - GAP;
    list.size.h = fixed(height);
    list.children = items;
    let mut branch = Node::new(more_branch_key(), Kind::Col);
    branch.size.w = fixed(MORE_W); branch.size.h = fixed(height);
    branch.overlay = Some(rustam_tree::Overlay { anchor: rustam_tree::Anchor::NodeRect(more_key()), min_width_of_anchor: false, prefer: rustam_tree::Side::Below, modal: true });
    branch.children.push(list);
    branch
}
/// The width of the list «⋯» opens: within the narrowest window (`wl/window.rs` `MIN_SIZE`).
const MORE_W: f32 = 180.0;

impl Ui {
    /// The "Resume" of the bar the work area shows now: the selected tab's when it is a session that does not run (a
    /// program that ended, a held last screen, a dead tab's card with no reader over it); `None` for any other page.
    pub(super) fn resume_shown(&self) -> Option<Resume> {
        let row = super::view::selected_row(&self.model, &self.state)?;
        if selected_terminal(&self.model, &self.state).is_some() { return super::view::ended(row).then(|| Resume::live(row)); }
        if let Some(held) = self.state.held.as_ref().filter(|_| super::view::holds(&self.state, row)) { return Some(Resume::held(held.can_resume)); }
        if self.reader.row().is_some() { return None; }
        row.card.as_ref().map(Resume::card)
    }
    /// The selected row's session and its state, when the work area shows a live rustam session.
    pub(super) fn bar_target(&self) -> Option<(String, OwnState)> {
        let id = selected_terminal(&self.model, &self.state)?.to_string();
        let own = self.model.sessions.iter().find(|s| s.terminal.as_deref() == Some(id.as_str()))?.own.clone()?;
        Some((id, own))
    }
    /// A click on a key: `None` when it is not a button of the bar.
    pub(super) fn bar_click(&mut self, key: Key, cx: &mut Cx) -> Option<bool> {
        if key == more_key() { self.state.bar_more = !self.state.bar_more; return Some(true); }
        if let Some(act) = Act::from_key(key) { return Some(self.bar_do(act, cx)); }
        let (id, _) = self.bar_target()?;
        let pid = self.state.bars.get(&id)?.last.as_ref()?.processes.iter().map(|p| p.pid).find(|pid| stop_key(*pid) == key)?;
        Some(self.bar_stop(pid, cx))
    }
    /// "Stop" of one process of the selected session's list: the session ends it and sends a fresh list when it is gone.
    /// False when the list shows no such process, its stop is already on its way, or nothing can be sent.
    pub(super) fn bar_stop(&mut self, pid: u32, cx: &mut Cx) -> bool {
        let Some((id, _)) = self.bar_target() else { return false };
        let Some(entry) = self.state.bars.get(&id) else { return false };
        let listed = entry.open && entry.last.as_ref().is_some_and(|a| a.processes.iter().any(|p| p.pid == pid));
        if !listed || entry.lost.is_some() || entry.stops.contains(&pid) { return false; }
        if !self.bar_send(&id, Message::StopProcess(rustam_proto::StopProcess { pid }), cx) { return false; }
        if let Some(entry) = self.state.bars.by.get_mut(&id) { entry.stops.push(pid); }
        true
    }
    /// The script's `stop-process N`: "Stop" of the N-th process (from 1) of the selected session's list.
    pub(super) fn bar_stop_nth(&mut self, n: usize, cx: &mut Cx) -> bool {
        let Some((id, _)) = self.bar_target() else { return false };
        let Some(pid) = self.state.bars.get(&id).and_then(|e| e.last.as_ref()).and_then(|a| a.processes.get(n.checked_sub(1)?)).map(|p| p.pid) else { return false };
        self.bar_stop(pid, cx)
    }
    /// A click on an icon button of the bar or on its "Resume": `None` when it is neither.
    pub(super) fn bar_tool_click(&mut self, key: Key, cx: &mut Cx) -> Option<bool> { Tool::from_key(key).map(|tool| self.bar_tool(tool, cx)) }
    /// Run one tool on the selected row, when it is offered now (the same check as the button's dimming). True when
    /// something changed on screen.
    pub(super) fn bar_tool(&mut self, tool: Tool, cx: &mut Cx) -> bool {
        match tool {
            Tool::Resume => self.resume_selected(cx),
            _ => {
                // The row of the bar: the live session's, the one that stands for a held last screen, or a dead tab's card.
                let live = self.bar_target().and_then(|(id, _)| self.model.sessions.iter().find(|s| s.terminal.as_deref() == Some(id.as_str())).map(|s| s.id));
                let card = || super::view::selected_card(&self.model, &self.state).and(self.state.selected_session);
                let Some(row_id) = live.or_else(|| self.held_selected().and(self.state.selected_session)).or_else(card) else { return false };
                let Some(row) = self.model.sessions.iter().find(|s| s.id == row_id) else { return false };
                let (row_id, works) = (row.id, tool.works(row));
                let Some(act) = tool.act().filter(|_| works) else { return false };
                self.run_act(act, Target::Session(row_id), cx);
                true
            }
        }
    }
    /// Run one act on the selected session, when it is offered now. True when something changed on screen.
    pub(super) fn bar_do(&mut self, act: Act, cx: &mut Cx) -> bool {
        // "Remove" of a tab that has no live session: its held last screen or its card goes.
        if act == Act::Remove && let Some(session) = self.held_selected().or_else(|| super::view::selected_card(&self.model, &self.state).map(|c| c.session.clone())) {
            return self.drop_dead(&session, cx);
        }
        let Some((id, _)) = self.bar_target() else { return false };
        self.bar_do_on(&id, act, cx)
    }
    /// The same for the rustam session `id` (the selected one for the bar's buttons, a row's own for its menu).
    pub(super) fn bar_do_on(&mut self, id: &str, act: Act, cx: &mut Cx) -> bool { self.bar_do_on_reporting(id, act, true, cx) }
    /// Why "Close" of the session `id` is not offered now (the check `bar_do_on_reporting` makes, said in words); `None`
    /// when it is offered.
    pub(super) fn close_refusal(&self, id: &str) -> Option<String> {
        let Some(own) = self.model.sessions.iter().find(|s| s.terminal.as_deref() == Some(id)).and_then(|s| s.own.as_ref()) else {
            return Some(tr("the state of its program is not known yet").into_owned());
        };
        let entry = self.state.bars.get(id);
        if available(own, entry).contains(&Act::Close) { return None; }
        Some(match (&own.state, entry) {
            (_, Some(Entry { lost: Some(reason), .. })) => trf("this window is cut off from the session ({0})", &[&reason]),
            (Some(ProgramState::Exited { .. }), _) => tr("its program has exited").into_owned(),
            (Some(ProgramState::Leftover), _) => tr("its program has left processes behind").into_owned(),
            (Some(ProgramState::CloseRequested), _) => tr("a close of its program is already requested").into_owned(),
            _ => tr("the question who is alive is already on its way").into_owned(),
        })
    }
    /// A caller with its own failure message can leave the generic send toast out.
    pub(super) fn bar_do_on_reporting(&mut self, id: &str, act: Act, report: bool, cx: &mut Cx) -> bool {
        let Some(own) = self.model.sessions.iter().find(|s| s.terminal.as_deref() == Some(id)).and_then(|s| s.own.clone()) else { return false };
        let id = id.to_string();
        if !available(&own, self.state.bars.get(&id)).contains(&act) { return false; }
        match act {
            Act::Close =>self.bar_ask(&id, Then::Close, report, cx),
            Act::CloseProgram => { self.state.bars.hide(&id); self.bar_send(&id, Message::End(End { mode: EndMode::Close }), cx); true }
            Act::EndAll => { self.state.bars.hide(&id); self.bar_send(&id, Message::End(End { mode: EndMode::All }), cx); true }
            // The close is refused: a deletion waiting for this session's end waits no more.
            Act::Cancel => { self.after_close_dropped(&id); self.state.bars.hide(&id) }
            Act::StopUnit => { self.set_command_note(None); self.stop_unit(&id); true }
            Act::Remove => { self.remove_ended(&id, cx); true }
        }
    }
    /// Enter while the bar of the selected tab says "Disconnected": one try to attach this window to the session again
    /// (`Sessions::reconnect`). The key (with its repeats and its release) is the window's then, not the terminal's.
    /// A try that went out clears the mark (the session's `Added` follows, or `Disconnected` again); a failed one keeps
    /// it with the new reason and says why. False when the key is no Enter or the selected tab is not cut off.
    pub(super) fn bar_enter(&mut self, ev: &crate::wl::input::InputEvent, cx: &mut Cx) -> bool {
        let crate::wl::input::InputEvent::Key { raw, keysym: 0xff0d | 0xff8d, pressed: true, repeat, .. } = ev else { return false };
        let Some((id, _)) = self.bar_target() else { return false };
        if self.state.bars.get(&id).is_none_or(|e| e.lost.is_none()) { return false; }
        if !self.swallowed.contains(raw) { self.swallowed.push(*raw); }
        if *repeat { return true; }
        let result = match (&mut self.link.hooks.reconnect, &self.data) {
            (Some(reconnect), _) => reconnect(&id),
            (None, Some(data)) => data.reconnect(&id),
            (None, None) => Err(tr("sessions are unavailable").into_owned()),
        };
        match result {
            Ok(()) => { self.state.bars.found(&id); }
            Err(why) => { self.state.bars.lost(&id, &why); self.toast_error(trf("Could not reconnect to session {0}: {1}", &[&id, &why]), cx); }
        }
        self.rebuild(cx);
        true
    }
    /// Escape folds the open list of the selected session even while the terminal has the keyboard (a press on the bar's
    /// button no longer takes it from the terminal, so the list is folded by the key before the terminal sees it, and the
    /// release is the window's too). False when no list is shown, or the key is no plain Escape.
    pub(super) fn bar_escape(&mut self, ev: &crate::wl::input::InputEvent, cx: &mut Cx) -> bool {
        let crate::wl::input::InputEvent::Key { raw, keysym: 0xff1b, pressed: true, mods, .. } = ev else { return false };
        if !self.term_keys() || mods.shift || mods.ctrl || mods.alt || mods.logo || !self.bar_fold() { return false; }
        if !self.swallowed.contains(raw) { self.swallowed.push(*raw); }
        self.rebuild(cx);
        true
    }
    /// Escape folds what the window's fold opened over the work area first (the columns, the list «⋯»: `fold_escape`),
    /// then the list of the selected session; false when none is shown.
    pub(super) fn bar_fold(&mut self) -> bool {
        if self.fold_escape() { return true; }
        let Some((id, _)) = self.bar_target() else { return false };
        self.state.bars.hide(&id)
    }
    /// Send `WhoIsAlive`; the request stays in flight until the answer, or is dropped when it could not be sent.
    fn bar_ask(&mut self, id: &str, then: Then, report: bool, cx: &mut Cx) -> bool {
        let (changed, failure) = self.bar_ask_quiet(id, then);
        if let Some(why) = failure && report { self.toast_error(why, cx); }
        changed
    }
    /// The same without a word to the owner: the failure's sentence goes to the caller, which says it or has a better one.
    fn bar_ask_quiet(&mut self, id: &str, then: Then) -> (bool, Option<String>) {
        if !self.state.bars.ask(id, then) { return (false, None); }
        let failure = self.bar_try_send(id, Message::WhoIsAlive).err();
        if failure.is_some() { self.state.bars.unasked(id); }
        (true, failure)
    }
    /// Send, and say a failure as a toast over the work area (the list of who is alive is shown under the bar, not in
    /// a column), stamped with the time of the pass.
    pub(super) fn bar_send(&mut self, id: &str, message: Message, cx: &mut Cx) -> bool {
        match self.bar_try_send(id, message) {
            Ok(()) => true,
            Err(why) => { self.toast_error(why, cx); false }
        }
    }
    /// The one place a message leaves for a session. The error is the sentence for the owner; who shows it is the caller's.
    fn bar_try_send(&mut self, id: &str, message: Message) -> Result<(), String> {
        let ends = matches!(message, Message::End(_));
        let result = match (&mut self.link.hooks.send, &self.data) {
            (Some(send), _) => send(id, message),
            (None, Some(data)) => data.send(id, message),
            (None, None) => Err(tr("sessions are unavailable").into_owned()),
        };
        if ends && result.is_ok() { self.state.bars.closing(id); }
        result.map_err(|e| trf("Could not send to session {0}: {1}", &[&id, &e]))
    }
    /// The answer of a session to `WhoIsAlive` (the picture changes). A close that could not be sent comes back as the
    /// sentence to show (`Absorbed::toast`): the deletion's own when a deletion waited for that close, else the send's.
    pub(super) fn bar_alive(&mut self, id: &str, alive: Alive) -> Option<String> {
        // What each process holds is read now, with the answer; the view reads no files.
        let mem = alive.processes.iter().filter_map(|p| Some((p.pid, (self.link.hooks.process_memory)(p.pid)?))).collect();
        let close = self.state.bars.answered(id, alive, mem)?;
        let why = self.bar_try_send(id, close).err()?;
        // A close that could not be sent is a close that will not come: a deletion waiting for it waits no more.
        let deleting = self.after_close_pending(id);
        self.after_close_dropped(id);
        Some(if deleting { tr(super::delete::NOT_NOW).into_owned() } else { why })
    }
    /// "Close" of the session `id` asked from where its bar is not seen (`close_all.rs`): the same question as the bar's
    /// button, said back instead of shown. `Err`: why it cannot be asked now, or why the question did not go out.
    pub(super) fn bar_ask_close(&mut self, id: &str) -> Result<(), String> {
        if let Some(why) = self.close_refusal(id) { return Err(why); }
        match self.bar_ask_quiet(id, Then::Close) {
            (_, Some(failure)) => Err(failure),
            (true, None) => { self.state.bars.watch(id); Ok(()) }
            (false, None) => Err(tr("the question who is alive is already on its way").into_owned()),
        }
    }
    /// What is alive in the session's last answer, in one line: the processes by name, then the agents and tasks.
    pub(super) fn alive_line(&self, id: &str) -> String {
        let Some(alive) = self.state.bars.get(id).and_then(|e| e.last.as_ref()) else { return tr("its program has left processes behind").into_owned() };
        let mut parts: Vec<String> = alive.processes.iter().map(|p| if p.comm.is_empty() { format!("pid {}", p.pid) } else { p.comm.clone() }).collect();
        if !alive.agents.by_id.is_empty() { parts.push(trf("agents: {0}", &[&alive.agents.by_id.len()])); }
        if !alive.agents.tasks.is_empty() { parts.push(trf("tasks: {0}", &[&alive.agents.tasks.len()])); }
        parts.join(", ")
    }
    /// The program's state came in the news: entering "processes left" asks for the list. The second value is the
    /// sentence of a question that could not be sent.
    pub(super) fn bar_state(&mut self, id: &str, state: Option<&ProgramState>) -> (bool, Option<String>) {
        if self.state.bars.entered_leftover(id, state) { self.bar_ask_quiet(id, Then::Show) } else { (false, None) }
    }
}

/// Test helper: the laid bar of a session that is not running (`what`) has "Resume" as its first node, before the name, and
/// "Remove" as its last text button, after the icons and inside the bar; none of the old strip's nodes or the card's own
/// buttons is there.
#[cfg(test)]
pub(super) fn assert_ended_bar(ui: &Ui, what: &str) {
    fn find(node: &Node, key: Key) -> Option<&Node> { if node.key == key { Some(node) } else { node.children.iter().find_map(|c| find(c, key)) } }
    let rect = |key: Key| ui.laid.get(key).unwrap_or_else(|| panic!("{what}: no {key:?}")).rect;
    let bar = rect(Key::from_text("bar"));
    let (resume, name, remove) = (rect(Tool::Resume.key()), rect(Key::from_text("bar-name")), rect(Act::Remove.key()));
    assert_eq!(find(&ui.root, Key::from_text("bar")).and_then(|b| b.children.first()).map(|c| c.key), Some(Tool::Resume.key()), "{what}: Resume is the bar's first child");
    assert!(bar.x <= resume.x && resume.right() <= name.x, "{what}: Resume {resume:?} before the name {name:?}");
    assert!(Tool::ICONS.iter().all(|t| rect(t.key()).right() <= remove.x) && remove.right() <= bar.right(), "{what}: Remove {remove:?} last in the bar {bar:?}");
    for gone in ["session-ended", "resume-tab", "read-tab", "drop-tab"] { assert!(ui.laid.get(Key::from_text(gone)).is_none(), "{what}: {gone} is gone"); }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;
    use rustam_client::sessions::{SessionEvent, SessionInfo};
    use rustam_proto::{Agents, Process};
    use crate::app::{Content, Cx, Size};
    use crate::ui::model::{Card, Model, ProjectRow, Status};
    use crate::ui::{UiStats, parse_script};
    use crate::wl::input::InputEvent;
    use crate::ui::view::session_key;

    type Log = Rc<RefCell<Vec<Message>>>;
    type Stops = Rc<RefCell<Vec<String>>>;
    fn project() -> ProjectRow {
        ProjectRow { id: 0, name: "p".into(), path: "/p".into(), dir: "/p".into(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: None }
    }
    fn own_row(state: ProgramState) -> SessionRow {
        SessionRow { id: 5, project_id: 0, name: "work".into(), subtitle: String::new(), live: true, status: Status::Idle, time: String::new(), terminal: Some("s1".into()), card: None,
            own: Some(OwnState { state: Some(state), agents: 0, tasks: 0, shell: None }), transcript: None, claude: None, foreign_pid: None }
    }
    fn window(rows: Vec<SessionRow>, selected: u64) -> (Ui, Cx, Log, Stops) {
        let model = Model { projects: vec![project()], sessions: rows, ..Model::default() };
        let mut ui = Ui::new(model, Arc::new(UiStats::default()), Arc::default(), Vec::new());
        ui.state.selected_session = Some(selected);
        let log: Log = Rc::default();
        let stops: Stops = Rc::default();
        let sent = log.clone();
        ui.link.hooks.send = Some(Box::new(move |id, message| { assert_eq!(id, "s1"); sent.borrow_mut().push(message); Ok(()) }));
        let stopped = stops.clone();
        ui.link.hooks.stop = Box::new(move |id| { stopped.borrow_mut().push(id.to_string()); Ok(()) });
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        (ui, cx, log, stops)
    }
    fn live(state: ProgramState) -> (Ui, Cx, Log, Stops) { window(vec![own_row(state)], 5) }
    fn click(ui: &mut Ui, cx: &mut Cx, key: Key) {
        let r = ui.laid.get(key).unwrap_or_else(|| panic!("no button {key:?}")).rect;
        let (x, y) = (f64::from(r.x + r.w / 2), f64::from(r.y + r.h / 2));
        ui.event(InputEvent::PointerMove { x, y }, cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, cx);
    }
    fn what(log: &Log) -> Vec<&'static str> {
        log.borrow().iter().map(|m| match m {
            Message::WhoIsAlive => "who", Message::End(End { mode: EndMode::Close }) => "end-close", Message::End(End { mode: EndMode::All }) => "end-all", Message::Remove => "remove",
            Message::StopProcess(_) => "stop", _ => "other",
        }).collect()
    }
    fn process(pid: u32, comm: &str, detached: bool) -> Process { Process { pid, comm: comm.into(), detached, ..Default::default() } }
    fn alive(processes: Vec<Process>, agents: Agents) -> Alive { Alive { time: "12:00:01".into(), processes, agents } }
    fn answer(ui: &mut Ui, cx: &mut Cx, a: Alive) { ui.session_event(SessionEvent::Alive("s1".into(), a), cx); }
    fn shown(ui: &Ui, act: Act) -> bool { ui.laid.get(act.key()).is_some() }
    fn line_count(ui: &Ui) -> usize { (0..40).filter(|i| ui.laid.get(Key::from_text("bar-line").child_number(*i)).is_some()).count() }
    fn two() -> Alive { alive(vec![process(10, "claude", false), process(11, "sleep", true)], Agents::default()) }

    use rustam_client::budget::Budget;
    use super::super::memory::Do;
    /// 24 of 25 GB, 3 GB of swap, slowed 40%: the work is at its budget.
    fn at_limit() -> Budget { Budget { current: 24 << 30, high: Some(25 << 30), swap: 3 << 30, swap_max: Some(28 << 30), stall_pct: 40.0, ..Default::default() } }
    fn strip_shown(ui: &Ui) -> bool { ui.laid.get(Key::from_text("memory-strip")).is_some() }
    fn list_shown(ui: &Ui) -> bool { ui.laid.get(Key::from_text("memory-list")).is_some() }
    fn tell(ui: &mut Ui, cx: &mut Cx, budget: Budget) { ui.session_event(SessionEvent::Budget(budget), cx); }
    fn row_mark_text(ui: &Ui) -> bool { ui.laid.get(session_key(5).child_text("memory")).is_some() }
    /// The main window with a budget of 25 GB under a fence of 40 GB (the settings', not this machine's).
    fn owns_budget(ui: &mut Ui) {
        let limits = |m: rustam_proto::unit::MemoryLimits| rustam_proto::unit::MemoryLimits { all_high: 25 << 30, all_max: 40 << 30, ..m };
        ui.settings.machine = limits(ui.settings.machine);
        ui.settings.memory = limits(ui.settings.memory);
        ui.limits_live = true;
    }

    /// The strip is there while the work is at the budget or the kernel killed something since the window looked, whichever
    /// session is selected, and only then; the rows of the sessions that have consumers carry their mark meanwhile.
    #[test]
    fn the_budget_strip_and_the_row_mark_follow_the_reading() {
        let (mut ui, mut cx, _, _) = live(ProgramState::Running);
        owns_budget(&mut ui);
        assert!(!strip_shown(&ui) && !row_mark_text(&ui));
        tell(&mut ui, &mut cx, Budget { current: 1 << 30, oom_kills: 2, ..at_limit() });
        assert!(!strip_shown(&ui), "the two kills were there before the window looked");
        tell(&mut ui, &mut cx, at_limit());
        assert!(strip_shown(&ui) && row_mark_text(&ui));
        for act in [Do::Raise, Do::List] { assert!(ui.laid.get(act.key()).is_some(), "{act:?} is offered at the budget"); }
        assert!(ui.laid.get(Do::Dismiss.key()).is_none(), "no kills, no Dismiss");
        tell(&mut ui, &mut cx, Budget { current: 1 << 30, ..at_limit() });
        assert!(!strip_shown(&ui) && !row_mark_text(&ui), "far from the budget: nothing");
        tell(&mut ui, &mut cx, Budget { current: 1 << 30, oom_kills: 3, ..at_limit() });
        assert!(strip_shown(&ui) && !row_mark_text(&ui), "a kill shows the strip, not the row's mark");
        assert!(ui.laid.get(Do::Dismiss.key()).is_some() && ui.laid.get(Do::Raise.key()).is_none());
        click(&mut ui, &mut cx, Do::Dismiss.key());
        assert!(!strip_shown(&ui), "dismissed");
    }
    /// A held child at the budget shows the strip; only the window that owns the budget offers a Raise.
    #[test]
    fn a_held_child_shows_the_strip_and_only_the_owner_of_the_budget_raises() {
        let (mut ui, mut cx, _, _) = live(ProgramState::Running);
        owns_budget(&mut ui);
        let held = Budget { held: 1, ..at_limit() };
        tell(&mut ui, &mut cx, held);
        assert!(strip_shown(&ui) && ui.laid.get(Do::Raise.key()).is_some());
        click(&mut ui, &mut cx, Do::List.key());
        assert!(ui.state.memory.consumers()[0].cap.is_some(), "the sample holds its largest");
        ui.limits_live = false;
        tell(&mut ui, &mut cx, held);
        assert!(strip_shown(&ui) && ui.laid.get(Do::Raise.key()).is_none(), "not the main window: no Raise");
    }
    /// "What uses it" opens the list under the strip, largest first; "Pause" and "Stop" go to their calls and the list shows
    /// the answers; "Raise" asks for the budget and a quarter (to half a GB) and is dimmed until it is answered.
    #[test]
    fn the_list_pauses_and_stops_and_the_raise_asks_for_a_bigger_budget() {
        let (mut ui, mut cx, _, _) = live(ProgramState::Running);
        owns_budget(&mut ui);
        let calls: Rc<RefCell<Vec<String>>> = Rc::default();
        let (a, b, c) = (calls.clone(), calls.clone(), calls.clone());
        ui.link.hooks.budget_set = Box::new(move |limits| { a.borrow_mut().push(format!("budget {}", limits.all_high)); Ok(()) });
        ui.link.hooks.memory_pause = Box::new(move |unit, on| { b.borrow_mut().push(format!("{unit} pause {on}")); Ok(()) });
        ui.link.hooks.memory_stop = Box::new(move |unit| { c.borrow_mut().push(format!("{unit} stop")); Ok(()) });
        tell(&mut ui, &mut cx, Budget { current: 1 << 30, ..at_limit() });
        tell(&mut ui, &mut cx, at_limit());
        assert!(!list_shown(&ui));
        click(&mut ui, &mut cx, Do::List.key());
        assert!(list_shown(&ui));
        let sizes: Vec<u64> = ui.state.memory.consumers().iter().map(|c| c.current + c.swap).collect();
        assert!(sizes.len() >= 3 && sizes.windows(2).all(|w| w[0] >= w[1]), "largest first: {sizes:?}");
        let first = ui.state.memory.consumers()[0].unit.clone();
        click(&mut ui, &mut cx, Do::Pause(0).key());
        assert_eq!(calls.borrow().last(), Some(&format!("{first} pause true")));
        assert!(ui.state.memory.consumers()[0].frozen, "the answer is shown");
        click(&mut ui, &mut cx, Do::Pause(0).key());
        assert_eq!(calls.borrow().last(), Some(&format!("{first} pause false")));
        assert!(!ui.state.memory.consumers()[0].frozen);
        let before = ui.state.memory.consumers().len();
        let session = ui.state.memory.consumers()[1].unit.clone();
        assert!(session.ends_with(".service"), "the sample's second is a whole session: {session}");
        let calls_before = calls.borrow().len();
        click(&mut ui, &mut cx, Do::Stop(1).key());
        assert!(ui.state.memory.armed(&session) && calls.borrow().len() == calls_before, "the first Stop of a whole session only asks");
        click(&mut ui, &mut cx, Do::Pause(0).key());
        assert!(!ui.state.memory.armed(&session), "any other act takes the question back");
        click(&mut ui, &mut cx, Do::Pause(0).key());
        click(&mut ui, &mut cx, Do::Stop(1).key());
        click(&mut ui, &mut cx, Do::Stop(1).key());
        assert!(calls.borrow().last().is_some_and(|s| s.ends_with(" stop")), "the second Stop stops it");
        assert_eq!(ui.state.memory.consumers().len(), before - 1, "the stopped unit is off the list");
        let before = ui.state.memory.consumers().len();
        click(&mut ui, &mut cx, Do::Stop(0).key());
        assert!(ui.state.memory.consumers().len() == before - 1 && calls.borrow().last().is_some_and(|s| s.ends_with(" stop")), "a command's scope stops at once");
        ui.link.deferred = Some(Vec::new());
        click(&mut ui, &mut cx, Do::Raise.key());
        let target = super::super::memory::raise_target(25 << 30);
        assert_eq!(calls.borrow().last(), Some(&format!("budget {target}")), "25 GB x 1.25 to half a GB");
        assert!(ui.state.memory.raising(), "on its way until BudgetSet");
        tell(&mut ui, &mut cx, at_limit());
        assert!(!strip_shown(&ui), "the budget is the new one at once: 24 GB is far from 31.5");
        assert!(!ui.memory_do(Do::Raise, &mut cx), "no strip, no raise");
        assert_eq!(calls.borrow().iter().filter(|s| s.starts_with("budget")).count(), 1, "a second raise asks for nothing");
        let kept = ui.link.deferred.take().unwrap();
        for event in kept { ui.session_event(event, &mut cx); }
        assert!(!ui.state.memory.raising() && !strip_shown(&ui), "raised: the strip is gone");
        assert_eq!(ui.settings.memory.all_high, target, "the settings have it too");
    }
    /// The bar's list of who is alive says what each process holds.
    #[test]
    fn the_processes_list_says_what_each_process_holds() {
        let (mut ui, mut cx, _, _) = live(ProgramState::Running);
        ui.link.hooks.process_memory = Box::new(|pid| match pid { 10 => Some((1 << 30, 0)), 11 => Some((3 << 30, 1 << 30)), _ => None });
        answer(&mut ui, &mut cx, two());
        let entry = ui.state.bars.get("s1").unwrap();
        assert_eq!(entry.mem.get(&11), Some(&(3 << 30, 1 << 30)));
        assert_eq!(lines(entry.last.as_ref().unwrap(), &entry.mem)[2].0.rsplit(" · ").take(2).collect::<Vec<_>>(), ["swap 1.0 GB", "3.0 GB"]);
    }

    /// A narrow work area (the critic's 26.11, 200 px): the bar no longer pushes its buttons past the window's edge. The name
    /// is down to its first letters and "…", the last icons give way, Close stays in the bar, and the terminal is as wide as
    /// the work area.
    #[test]
    fn in_a_narrow_work_area_close_stays_in_the_bar_and_the_last_icons_give_way() {
        let (mut ui, mut cx, _, _) = live(ProgramState::Running);
        let culled = |ui: &Ui, key: Key| ui.laid.get(key).is_none_or(|item| item.culled);
        assert!(Tool::ICONS.into_iter().all(|t| !culled(&ui, t.key())), "a wide bar shows every icon");
        ui.run_script(crate::ui::ScriptAction::DragDivider(crate::ui::Side::Projects, 800.0), &mut cx);
        ui.run_script(crate::ui::ScriptAction::DragDivider(crate::ui::Side::Sessions, 800.0), &mut cx);
        let work = ui.state.work_width_px();
        assert!(work <= 220, "a narrow work area: {work} px");
        let term = ui.laid.get(crate::ui::view::TERM_VIEW).unwrap().rect;
        assert_eq!(term.w, work, "the terminal is as wide as the work area");
        let close = ui.laid.get(Act::Close.key()).unwrap();
        assert!(!close.culled && close.rect.right() <= term.right(), "Close is in the bar: {:?}, the work area ends at {}", close.rect, term.right());
        let name = ui.laid.get(Key::from_text("bar-name")).unwrap().rect;
        // The rig measures words 0 wide, so the name has no letters of its own to keep here: with «Questions» and
        // «Reports» the buttons take what the bar has and the name is down to nothing (with real letters it keeps its
        // first ones: `a_narrowing_bar_gives_up_the_name_then_the_icons_and_keeps_close`); it never goes over Close.
        assert!(name.right() <= close.rect.x);
    }
    /// The bar alone, with the questions button and letters 7 px wide: as the work area narrows, the name goes down to its
    /// first letters and "…" first, then the icons give way from the last (Rename) to the first, and Close is the last
    /// thing the bar keeps whole; nothing of it is ever laid past the work area's edge.
    #[test]
    fn a_narrowing_bar_gives_up_the_name_then_the_icons_and_keeps_close() {
        use rustam_tree::{Leaf, Measure, ScrollOffsets, SizePx, TermSpec, TextSpec, ImageSpec};
        struct Letters;
        impl Measure for Letters {
            fn text(&self, spec: &TextSpec, width: Option<i32>, _: u32) -> SizePx {
                let w = spec.spans.iter().map(|s| s.text.chars().count() as i32 * 7).sum();
                SizePx { w: width.map_or(w, |limit| w.min(limit)), h: 16 }
            }
            fn image(&self, _: &ImageSpec, _: u32) -> SizePx { SizePx { w: 16, h: 16 } }
        }
        let lay = |width: i32| {
            let mut term = Node::new(crate::ui::view::TERM_VIEW, Kind::Leaf(Leaf::Term(TermSpec { id: 1 })));
            term.size.w = fill(); term.size.h = fill();
            let ask = text_button(Key::from_text("ask-button"), "Questions");
            let column = work_column(&own_row(ProgramState::Running), None, term, vec![ask, crate::ui::report::button(false, false)], BarFit::Labels);
            rustam_tree::layout(&column, SizePx { w: width, h: 300 }, 120, &Letters, &ScrollOffsets::new())
        };
        let shown = |laid: &rustam_tree::Laid, key: Key| laid.get(key).is_some_and(|item| !item.culled);
        let icons = |laid: &rustam_tree::Laid| Tool::ICONS.into_iter().filter(|t| shown(laid, t.key())).collect::<Vec<_>>();
        let wide = lay(600);
        assert_eq!(icons(&wide), Tool::ICONS, "a wide bar shows every icon");
        let mut before = Tool::ICONS.len();
        for width in (120..=600).rev().step_by(10) {
            let laid = lay(width);
            let close = laid.get(Act::Close.key()).unwrap().rect;
            let term = laid.get(crate::ui::view::TERM_VIEW).unwrap().rect;
            assert_eq!(term.w, width, "the terminal is as wide as the work area");
            let now = icons(&laid);
            assert_eq!(now, Tool::ICONS[..now.len()], "{width} px: the icons give way from the last");
            assert!(now.len() <= before, "{width} px: a narrower bar never shows more icons");
            before = now.len();
            let name = laid.get(Key::from_text("bar-name")).unwrap().rect;
            if !now.is_empty() || close.right() <= width {
                assert!(close.right() <= width, "{width} px: Close stays in the bar while there is room for it");
            }
            if !now.is_empty() { assert!(shown(&laid, Key::from_text("ask-button")), "{width} px: the questions button gives way after the icons"); }
            // «Reports» is whole in the bar's clip or not shown at all, and gives way before «Questions».
            let clip = laid.get(Key::from_text("bar-icons-clip")).unwrap().rect;
            let reports = laid.get(crate::ui::report::button_key()).unwrap();
            if !reports.culled { assert!(reports.rect.right() <= clip.right() && reports.rect.y >= clip.y && reports.rect.bottom() <= clip.bottom(), "{width} px: «Reports» {:?} is whole inside the clip {clip:?}", reports.rect); }
            if shown(&laid, crate::ui::report::button_key()) { assert!(shown(&laid, Key::from_text("ask-button")), "{width} px: «Questions» stays while «Reports» does"); }
            if now.len() < Tool::ICONS.len() {
                assert_eq!(name.w, 4 * 7, "{width} px: the icons give way only once the name is down to three letters and \"…\"");
            }
            for tool in &now { assert!(laid.get(tool.key()).unwrap().rect.right() <= close.x, "{width} px: {tool:?} stands before Close"); }
        }
        assert!(lay(200).get(Act::Close.key()).unwrap().rect.right() <= 200, "the critic's 200 px keep Close");
        assert!(icons(&lay(200)).len() < Tool::ICONS.len());
    }
    /// p-crit4 B1: a work area as wide as the bar's least (`least_row`, measured as the window does,
    /// `rustam_tree::least_width`) shows the bar with its name at three characters and "…" and every icon on its line —
    /// for a live `sh` («sh · running», cut to «sh » and "…") as for a longer name, with and without the panels' buttons,
    /// and the bar of an ended tab (`ended_least_row`, with its Resume and Remove) the same. The least made from the name alone («sh…») was a space
    /// narrower, and Rename went to the line the clip hides.
    #[test]
    fn a_work_area_as_wide_as_the_bar_s_least_shows_every_icon() {
        use rustam_tree::{Leaf, Measure, ScrollOffsets, SizePx, TermSpec, TextSpec, ImageSpec};
        struct Letters;
        impl Measure for Letters {
            fn text(&self, spec: &TextSpec, width: Option<i32>, _: u32) -> SizePx {
                let w = spec.spans.iter().map(|s| s.text.chars().count() as i32 * 7).sum();
                SizePx { w: width.map_or(w, |limit| w.min(limit)), h: 16 }
            }
            fn image(&self, _: &ImageSpec, _: u32) -> SizePx { SizePx { w: 16, h: 16 } }
        }
        let panels = || vec![text_button(Key::from_text("ask-button"), "Questions"), crate::ui::report::button(true, false)];
        let term = || {
            let mut term = Node::new(crate::ui::view::TERM_VIEW, Kind::Leaf(Leaf::Term(TermSpec { id: 1 })));
            term.size.w = fill(); term.size.h = fill();
            term
        };
        let check = |column: Node, least: Node, what: &str| {
            let width = rustam_tree::least_width(&least, 120, &Letters);
            let laid = rustam_tree::layout(&column, SizePx { w: width, h: 300 }, 120, &Letters, &ScrollOffsets::new());
            let clip = laid.get(Key::from_text("bar-icons-clip")).unwrap().rect;
            for tool in Tool::ICONS {
                let icon = laid.get(tool.key()).unwrap();
                assert!(!icon.culled && icon.rect.y >= clip.y && icon.rect.bottom() <= clip.bottom() && icon.rect.right() <= clip.right(),
                    "{what} at its least {width} px: {tool:?} {:?} shows in the clip {clip:?}", icon.rect);
            }
            assert!(laid.get(Key::from_text("bar-name")).unwrap().rect.w >= 4 * 7, "{what}: the name keeps three characters and \"…\"");
        };
        for name in ["sh", "work", "a"] {
            let row = SessionRow { name: name.into(), ..own_row(ProgramState::Running) };
            for ask in [panels(), Vec::new()] {
                check(work_column(&row, None, term(), ask.clone(), BarFit::Labels), least_row(&row, None, ask.clone()).unwrap(), &format!("live «{name}»"));
                for can in [true, false] {
                    let resume = Resume::held(can);
                    check(card_column(&row, term(), &resume, ask.clone(), BarFit::Labels), ended_least_row(&row, ask.clone(), &resume), &format!("ended «{name}»"));
                }
            }
        }
    }
    /// As the room shrinks the bar gives way in one order, measured as the window measures it (`measure_steps`, a font
    /// with a width for every letter): the name is cut to its kept letters, then the secondary buttons go from the last into
    /// the list «⋯» one by one with the panel buttons' words kept, then the words go and the name is cut to its first
    /// letters while the panel buttons and Close stay, and only at the least of that do they go into «⋯» too. Every button
    /// out of the bar is in the list.
    #[test]
    fn as_the_room_shrinks_the_name_then_the_secondary_buttons_give_way_before_the_words() {
        use rustam_tree::{Leaf, Measure, ScrollOffsets, SizePx, TermSpec, TextSpec, ImageSpec};
        struct Letters;
        impl Measure for Letters {
            fn text(&self, spec: &TextSpec, width: Option<i32>, _: u32) -> SizePx {
                let w = spec.spans.iter().map(|s| s.text.chars().count() as i32 * 7).sum();
                SizePx { w: width.map_or(w, |limit| w.min(limit)), h: 16 }
            }
            fn image(&self, _: &ImageSpec, _: u32) -> SizePx { SizePx { w: 16, h: 16 } }
        }
        let panels = || vec![text_button(Key::from_text("ask-button"), "Questions"), crate::ui::report::button(true, false)];
        let term = || {
            let mut term = Node::new(crate::ui::view::TERM_VIEW, Kind::Leaf(Leaf::Term(TermSpec { id: 1 })));
            term.size.w = fill(); term.size.h = fill();
            term
        };
        let row = SessionRow { name: "A long session name".into(), ..own_row(ProgramState::Running) };
        let own = row.own.clone().unwrap();
        let ladder_node = ladder_row(&row, &own, None, panels());
        let (least, icons, ladder) = measure_steps(&ladder_node, 120, &Letters);
        // (The first secondary button out frees nothing: «⋯» takes its place, so that step is the words' own width and the
        // bar goes from four buttons to two and «⋯» in one step.)
        assert!(ladder.labels > least && ladder.cut < icons && ladder.cut < ladder.out[3] && ladder.out[3] < ladder.out[2] && ladder.out[2] < ladder.out[1] && ladder.out[1] < ladder.out[0] && ladder.out[0] <= ladder.labels, "{ladder:?} least {least} icons {icons}");
        // The bar's text cut to its kept letters, as the steps with words measure it.
        let name_kept = (NAME_KEPT as i32 + 1) * 7;
        let mut seen = Vec::new();
        for work in (ladder.cut as i32 - 30..=ladder.labels as i32 + 30).rev() {
            let fit = ladder.fit(work as f32);
            if seen.last() != Some(&fit) { seen.push(fit); }
            let laid = rustam_tree::layout(&work_column(&row, None, term(), panels(), fit), SizePx { w: work, h: 300 }, 120, &Letters, &ScrollOffsets::new());
            let name = laid.get(Key::from_text("bar-name")).unwrap().rect;
            // The secondary buttons the bar still shows: each on the bar's line and inside the work area.
            let shown: Vec<Tool> = Tool::ICONS.into_iter().filter(|t| laid.get(t.key()).is_some_and(|i| !i.culled && i.rect.w > 0 && i.rect.right() <= work)).collect();
            if work >= ladder.cut as i32 {
                assert_eq!(shown, Tool::ICONS[..fit.tools_shown(Tool::ICONS.len())], "{work} px, {fit:?}: the last of the secondary buttons are the first to go");
                if fit < BarFit::Icons {
                    assert!(name.w >= name_kept - 1, "{work} px, {fit:?}: the name keeps its kept letters while the words stand ({} px)", name.w);
                    assert!(laid.get(Key::from_text("ask-button")).is_some_and(|b| b.rect.w > 60), "{work} px, {fit:?}: Questions keeps its word");
                }
                // A step with words is taken only where the step before it would cut the name below its kept letters.
                if let BarFit::Out(n) = fit {
                    let before = if n <= 2 { BarFit::Labels } else { BarFit::Out(n - 1) };
                    let laid = rustam_tree::layout(&work_column(&row, None, term(), panels(), before), SizePx { w: work, h: 300 }, 120, &Letters, &ScrollOffsets::new());
                    let tools = Tool::ICONS.into_iter().filter(|t| laid.get(t.key()).is_some_and(|i| !i.culled && i.rect.w > 0 && i.rect.right() <= work)).count();
                    let name_w = laid.get(Key::from_text("bar-name")).unwrap().rect.w;
                    let cut = name_w < name_kept || tools < before.tools_shown(Tool::ICONS.len()) || laid.get(Act::Close.key()).unwrap().rect.right() > work;
                    assert!(cut, "{work} px, {fit:?}: a secondary button went while {before:?} kept the name's kept letters ({name_w} px) and its {tools} buttons");
                }
                assert!(laid.get(Act::Close.key()).unwrap().rect.right() <= work, "{work} px, {fit:?}: Close inside the work area");
            }
            assert_eq!(laid.get(more_key()).is_some(), fit.has_more(), "{work} px, {fit:?}");
            // What left the bar is in the list «⋯» opens.
            let list = more_branch(&row, None, panels(), None, fit);
            for tool in Tool::ICONS.into_iter().skip(fit.tools_shown(Tool::ICONS.len())) { assert!(find(&list, tool.key()).is_some(), "{work} px, {fit:?}: {tool:?} is in the list"); }
            if fit == BarFit::More { for key in [Act::Close.key(), Key::from_text("ask-button"), crate::ui::report::button_key()] { assert!(find(&list, key).is_some(), "{work} px: {key:?} is in the list"); } }
            else { assert!(find(&list, Act::Close.key()).is_none(), "{work} px, {fit:?}: Close is still in the bar"); }
        }
        assert_eq!(seen, [BarFit::Labels, BarFit::Out(2), BarFit::Out(3), BarFit::Out(4), BarFit::Icons, BarFit::More], "every step is taken, in this order");
    }
    /// Names of 8, 20 and 45 letters in work areas 1500, 1000, 700 and 500 wide with the three panel buttons: the words
    /// Questions, Reports and Chat stay while the name can still be cut or a secondary button can still go (p-crit3 B2: a
    /// 45-letter name in 1000 kept itself whole and lost the words).
    #[test]
    fn a_long_name_is_cut_before_the_panel_buttons_lose_their_words() {
        use rustam_tree::{Measure, SizePx, TextSpec, ImageSpec};
        struct Letters;
        impl Measure for Letters {
            fn text(&self, spec: &TextSpec, width: Option<i32>, _: u32) -> SizePx {
                let w = spec.spans.iter().map(|s| s.text.chars().count() as i32 * 7).sum();
                SizePx { w: width.map_or(w, |limit| w.min(limit)), h: 16 }
            }
            fn image(&self, _: &ImageSpec, _: u32) -> SizePx { SizePx { w: 16, h: 16 } }
        }
        let panels = || vec![crate::ui::ask::button(2, false), crate::ui::report::button(true, false), crate::ui::chat::button(true)];
        let fits = |len: usize| {
            let row = SessionRow { name: "n".repeat(len), ..own_row(ProgramState::Running) };
            let own = row.own.clone().unwrap();
            let (_, _, ladder) = measure_steps(&ladder_row(&row, &own, None, panels()), 120, &Letters);
            [1500.0, 1000.0, 700.0, 500.0].map(|work| ladder.fit(work))
        };
        use BarFit::{Labels, Out, Icons};
        // 8, 20 and 45 letters: the bar's text («name · running») is cut to the same kept letters before anything goes, so
        // they take the same steps (the order before this kept a 45-letter name whole and showed icons from 700 down).
        assert_eq!([fits(8), fits(20), fits(45)], [[Labels, Labels, Labels, Out(2)]; 3]);
        // Narrower, the words go only once every secondary button is in «⋯» and the name is at its kept letters.
        let row = SessionRow { name: "n".repeat(45), ..own_row(ProgramState::Running) };
        let own = row.own.clone().unwrap();
        let (_, _, ladder) = measure_steps(&ladder_row(&row, &own, None, panels()), 120, &Letters);
        assert_eq!((ladder.fit(ladder.out[3]), ladder.fit(ladder.out[3] - 1.0)), (Out(4), Icons));
    }
    #[test]
    fn the_bar_is_over_the_terminal_of_a_live_session_only() {
        let (ui, _, _, _) = live(ProgramState::Running);
        let (bar, term) = (ui.laid.get(Key::from_text("bar")).unwrap().rect, ui.laid.get(crate::ui::view::TERM_VIEW).unwrap().rect);
        assert_eq!(bar.h, 28);
        assert_eq!(term.y, bar.bottom(), "the terminal takes the rest under the bar");
        assert!(shown(&ui, Act::Close) && !shown(&ui, Act::Remove));
        assert!(ui.laid.get(Key::from_text("bar-who")).is_none() && !has_words(&ui.root, "Who's alive"), "the list has no button of its own");
        // A dead tab (card): the bar of an ended tab, without the buttons of a session; a stored row without a terminal: no bar.
        let card = SessionRow { terminal: None, own: None, card: Some(Card { session: "s1".into(), title: "t".into(), lines: vec![], can_resume: false, no_id: true, ended: false, tip: String::new(), screen: None }), ..own_row(ProgramState::Running) };
        let stored = SessionRow { id: 6, terminal: None, own: None, card: None, ..own_row(ProgramState::Running) };
        for (row, bar) in [(card, true), (stored, false)] {
            let id = row.id;
            let (ui, _, _, _) = window(vec![row], id);
            assert!(ui.laid.get(Key::from_text("bar")).is_some() == bar && !shown(&ui, Act::Close) && ui.laid.get(session_key(id)).is_some());
        }
    }
    fn has_words(n: &Node, words: &str) -> bool {
        use rustam_tree::Leaf;
        matches!(&n.kind, Kind::Leaf(Leaf::Text(spec)) if spec.spans.iter().any(|s| s.text.contains(words))) || n.children.iter().any(|c| has_words(c, words))
    }
    /// The owner's word 25.11: the list "Close" shows is a working one. Each process says what it is (its command line,
    /// how long it has lived) and has "Stop", which asks the session to end it; "Stop" is dimmed until the session's
    /// fresh list, which no longer has the process.
    #[test]
    fn each_process_of_the_list_says_what_it_is_and_has_a_stop_that_ends_it() {
        let (mut ui, mut cx, log, _) = live(ProgramState::Running);
        click(&mut ui, &mut cx, Act::Close.key());
        let mut agents = Agents::default();
        agents.by_id.insert("a1".into(), rustam_proto::Agent { background: true });
        let task = Process { command: "codex-task brief.md -C /w -e high".into(), age: Some(135), ..process(11, "codex-task", true) };
        answer(&mut ui, &mut cx, alive(vec![process(10, "claude", false), task.clone()], agents.clone()));
        assert_eq!(line_count(&ui), 1 + 1 + 2 + 1, "the title, the time, two processes, one agent");
        assert!(has_words(&ui.root, "codex-task brief.md -C /w -e high · running 2m 15s · pid 11 · detached"), "the command line and its age");
        assert!(has_words(&ui.root, "claude · pid 10"), "an older session's process: its name");
        assert!(ui.laid.get(stop_key(10)).is_some() && ui.laid.get(stop_key(11)).is_some(), "a Stop for each process");
        click(&mut ui, &mut cx, stop_key(11));
        assert_eq!(what(&log), ["who", "stop"]);
        assert!(matches!(log.borrow().last(), Some(Message::StopProcess(s)) if s.pid == 11));
        assert!(disabled(&ui, stop_key(11)) && !disabled(&ui, stop_key(10)), "dimmed while its stop is on its way");
        click(&mut ui, &mut cx, stop_key(11));
        assert_eq!(what(&log), ["who", "stop"], "a dimmed Stop sends nothing");
        // The session's fresh list (the process is gone): the list stays open with the rest and the choice.
        answer(&mut ui, &mut cx, alive(vec![process(10, "claude", false)], agents));
        assert!(ui.laid.get(stop_key(11)).is_none() && ui.laid.get(stop_key(10)).is_some() && shown(&ui, Act::CloseProgram));
        assert_eq!(what(&log), ["who", "stop"], "a list nobody asked for sends nothing");
        // The script's step takes the same path.
        assert!(ui.bar_stop_nth(1, &mut cx) && matches!(log.borrow().last(), Some(Message::StopProcess(s)) if s.pid == 10));
        assert!(!ui.bar_stop_nth(5, &mut cx));
        assert_eq!((age_words(59), age_words(61), age_words(7322), age_words(90000)), ("59s".into(), "1m 01s".into(), "2h 02m".into(), "1d 1h".into()));
    }
    #[test]
    fn a_plain_failed_send_uses_the_pass_time_for_its_generic_toast() {
        let (mut ui, mut cx, _, _) = live(ProgramState::Running);
        let now = std::time::Instant::now() - std::time::Duration::from_secs(60);
        cx.set_now(now);
        ui.link.hooks.send = Some(Box::new(|_, _| Err("gone".into())));
        assert!(ui.bar_do(Act::Close, &mut cx));
        assert_eq!(ui.toasts.current(), Some(("Could not send to session s1: gone", true)));
        assert_eq!(ui.toasts.due(), Some(now + super::super::toast::ERROR));
    }
    #[test]
    fn escape_folds_an_open_list_instead_of_quitting() {
        let (mut ui, mut cx, _, _) = live(ProgramState::Running);
        click(&mut ui, &mut cx, Act::Close.key());
        answer(&mut ui, &mut cx, two());
        assert!(line_count(&ui) > 0);
        ui.keys_off_terminal();
        let esc = InputEvent::Key { raw: 0, keysym: 0xff1b, unshifted: 0xff1b, base: 0xff1b, keypad: false, text: None, mods: crate::wl::input::Modifiers::default(), pressed: true, repeat: false };
        ui.event(esc, &mut cx);
        assert_eq!(line_count(&ui), 0);
    }
    #[test]
    fn escape_folds_an_open_list_while_the_terminal_keeps_the_keyboard() {
        let (mut ui, mut cx, _, _) = live(ProgramState::Running);
        click(&mut ui, &mut cx, Act::Close.key());
        answer(&mut ui, &mut cx, two());
        assert!(line_count(&ui) > 0);
        // This window has no node (a row of the model only, so every layout drops the holder): the holder is set as the
        // node's presence would have it, after the press, which no longer takes it.
        ui.keys = crate::ui::Holder::Terminal;
        let esc = |pressed| InputEvent::Key { raw: 7, keysym: 0xff1b, unshifted: 0xff1b, base: 0xff1b, keypad: false, text: None, mods: crate::wl::input::Modifiers::default(), pressed, repeat: false };
        ui.event(esc(true), &mut cx);
        assert_eq!(line_count(&ui), 0, "Esc folds the list");
        assert!(ui.term_keys() && ui.swallowed == vec![7], "the key was the window's, not the session's");
        ui.event(esc(false), &mut cx);
        assert!(ui.swallowed.is_empty());
        ui.event(esc(true), &mut cx);
        assert!(ui.swallowed.is_empty(), "no list: Esc goes to the session");
    }
    #[test]
    fn close_with_only_the_program_alive_asks_first_and_then_closes_at_once() {
        let (mut ui, mut cx, log, _) = live(ProgramState::Running);
        click(&mut ui, &mut cx, Act::Close.key());
        assert_eq!(what(&log), ["who"], "no signal before the answer");
        answer(&mut ui, &mut cx, alive(vec![process(10, "claude", false)], Agents::default()));
        assert_eq!(what(&log), ["who", "end-close"]);
        assert!(!shown(&ui, Act::CloseProgram) && line_count(&ui) == 0);
    }
    #[test]
    fn close_with_two_processes_shows_the_choice_and_sends_nothing() {
        let (mut ui, mut cx, log, _) = live(ProgramState::Running);
        click(&mut ui, &mut cx, Act::Close.key());
        answer(&mut ui, &mut cx, two());
        assert_eq!(what(&log), ["who"], "End did not go");
        assert!(shown(&ui, Act::CloseProgram) && shown(&ui, Act::EndAll) && shown(&ui, Act::Cancel));
        assert!(ui.laid.get(Key::from_text("bar-line").child_number(0)).is_some());
        assert_eq!(line_count(&ui), 1 + 1 + 2, "the title, the time, two processes");
        click(&mut ui, &mut cx, Act::CloseProgram.key());
        assert_eq!(what(&log), ["who", "end-close"]);
        assert!(!shown(&ui, Act::CloseProgram), "the choice is gone");
    }
    #[test]
    fn the_end_all_and_cancel_buttons_of_the_choice() {
        let (mut ui, mut cx, log, _) = live(ProgramState::Running);
        click(&mut ui, &mut cx, Act::Close.key());
        answer(&mut ui, &mut cx, two());
        click(&mut ui, &mut cx, Act::EndAll.key());
        assert_eq!(what(&log), ["who", "end-all"]);
        let (mut ui, mut cx, log, _) = live(ProgramState::Running);
        click(&mut ui, &mut cx, Act::Close.key());
        answer(&mut ui, &mut cx, two());
        click(&mut ui, &mut cx, Act::Cancel.key());
        assert_eq!(what(&log), ["who"], "cancel sends nothing");
        assert!(!shown(&ui, Act::Cancel) && line_count(&ui) == 0);
    }
    #[test]
    fn the_text_buttons_fit_their_words_with_one_padding_and_a_failed_send_is_a_toast_not_a_note() {
        let (mut ui, mut cx, _, _) = live(ProgramState::Leftover);
        let (end, close) = (button(Act::EndAll, false), button(Act::Close, false));
        assert_eq!((end.size.w, end.style.padding), (close.size.w, close.style.padding), "one build: the width follows the words, the same padding");
        assert_eq!(end.size.w, AxisRule::new(SizeRule::Content));
        let (end, stop) = (ui.laid.get(Act::EndAll.key()).unwrap().rect, ui.laid.get(Act::StopUnit.key()).unwrap().rect);
        assert_eq!(end.x + end.w + 6, stop.x, "6 px between the buttons");
        ui.link.hooks.send = Some(Box::new(|_, _| Err("the session is gone".into())));
        click(&mut ui, &mut cx, Act::EndAll.key());
        assert_eq!(ui.toasts.current(), Some(("Could not send to session s1: the session is gone", true)));
        assert!(ui.state.note.is_none(), "nothing in the project column");
    }
    #[test]
    fn a_second_close_before_the_answer_sends_nothing() {
        let (mut ui, mut cx, log, _) = live(ProgramState::Running);
        click(&mut ui, &mut cx, Act::Close.key());
        click(&mut ui, &mut cx, Act::Close.key());
        assert!(!ui.bar_do(Act::Close, &mut cx), "the button is dimmed: the act is not offered while the request is out");
        assert_eq!(what(&log), ["who"]);
        answer(&mut ui, &mut cx, two());
        assert_eq!(what(&log), ["who"]);
    }
    #[test]
    fn leftover_asks_by_itself_and_offers_end_all_and_stop_unit() {
        let (mut ui, mut cx, log, stops) = live(ProgramState::Running);
        let mut row = own_row(ProgramState::Leftover);
        row.own.as_mut().unwrap().agents = 0;
        ui.model.sessions = vec![row];
        let info = SessionInfo { program_state: Some(ProgramState::Leftover), stream_status: None, agents: Agents::default(), title: None, program: None, cwd: None, pid: None, claude_session_id: None, activity: None, build: None, claude: None };
        ui.session_event(SessionEvent::Changed("s1".into(), info.clone()), &mut cx);
        assert_eq!(what(&log), ["who"], "the list was asked for without a click");
        ui.session_event(SessionEvent::Changed("s1".into(), info), &mut cx);
        assert_eq!(what(&log), ["who"], "once per entry into the state");
        answer(&mut ui, &mut cx, alive(vec![process(11, "sleep", true)], Agents::default()));
        assert_eq!(line_count(&ui), 2);
        assert!(shown(&ui, Act::EndAll) && shown(&ui, Act::StopUnit) && !shown(&ui, Act::Close));
        click(&mut ui, &mut cx, Act::StopUnit.key());
        assert_eq!(*stops.borrow(), ["s1"]);
        click(&mut ui, &mut cx, Act::EndAll.key());
        assert_eq!(what(&log), ["who", "end-all"]);
    }
    /// A3b-03: systemd's stop runs off the window's loop; "Stop unit" is dimmed until its answer, which says a refusal.
    #[test]
    fn stop_unit_is_dimmed_until_its_answer_comes_and_a_refusal_is_said() {
        let (mut ui, mut cx, _, stops) = live(ProgramState::Leftover);
        ui.link.deferred = Some(Vec::new());
        click(&mut ui, &mut cx, Act::StopUnit.key());
        assert_eq!(*stops.borrow(), ["s1"]);
        let own = ui.model.sessions[0].own.clone().unwrap();
        assert!(bar_buttons(&own, ui.state.bars.get("s1")).contains(&(Act::StopUnit, true)), "dimmed while the stop is on its way");
        click(&mut ui, &mut cx, Act::StopUnit.key());
        assert_eq!(stops.borrow().len(), 1, "a dimmed button does not act");
        ui.session_event(SessionEvent::Stopped("s1".into(), Err("access denied".into())), &mut cx);
        assert!(bar_buttons(&own, ui.state.bars.get("s1")).contains(&(Act::StopUnit, false)));
        assert!(ui.state.note.as_deref().is_some_and(|n| n.contains("Could not stop s1: access denied")), "{:?}", ui.state.note);
    }
    #[test]
    fn close_requested_offers_end_all_and_exited_offers_remove() {
        let (mut ui, mut cx, log, _) = live(ProgramState::CloseRequested);
        assert!(shown(&ui, Act::EndAll) && !shown(&ui, Act::Close) && !shown(&ui, Act::StopUnit));
        click(&mut ui, &mut cx, Act::EndAll.key());
        assert_eq!(what(&log), ["end-all"]);
        let (mut ui, mut cx, log, _) = live(ProgramState::Exited { code: Some(3), signal: None });
        assert!(shown(&ui, Act::Remove) && !shown(&ui, Act::Close));
        click(&mut ui, &mut cx, Act::Remove.key());
        assert_eq!(what(&log), ["remove"]);
    }
    fn disabled(ui: &Ui, key: Key) -> bool { find(&ui.root, key).unwrap_or_else(|| panic!("no node {key:?}")).behave.disabled }
    fn find(node: &Node, key: Key) -> Option<&Node> { if node.key == key { Some(node) } else { node.children.iter().find_map(|c| find(c, key)) } }
    #[test]
    fn the_four_icon_buttons_run_the_menu_acts_and_are_dimmed_by_its_rules() {
        let mut row = own_row(ProgramState::Running);
        row.claude = Some("c1".into());
        let (mut ui, mut cx, _, _) = window(vec![row.clone()], 5);
        let asked: Rc<RefCell<usize>> = Rc::default();
        let a = asked.clone();
        ui.link.hooks.reference = Box::new(move |_| { *a.borrow_mut() += 1; Ok("ref".into()) });
        let spawned: Rc<RefCell<Vec<String>>> = Rc::default();
        let s = spawned.clone();
        ui.link.hooks.spawn = Box::new(move |_, c| { s.borrow_mut().push(format!("{} {}", c.get_program().to_string_lossy(), c.get_args().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" "))); Ok(1) });
        let tips: Vec<_> = Tool::ICONS.iter().map(|t| find(&ui.root, t.key()).and_then(|n| n.behave.tooltip.clone()).unwrap()).collect();
        // A dimmed one says why under its name (no transcript yet for Read and Show location here).
        assert_eq!(tips, ["Copy reference", "Read transcript\nTranscript is not available yet", "Show location\nTranscript is not available yet", "Rename…"]);
        let bar = ui.laid.get(Key::from_text("bar")).unwrap().rect;
        assert!(Tool::ICONS.iter().all(|t| { let r = ui.laid.get(t.key()).unwrap().rect; r.y >= bar.y && r.bottom() <= bar.bottom() }), "in the bar");
        // The open session's menu: Copy reference with a conversation, Rename always; Read and Show location with a transcript.
        assert!(!disabled(&ui, Tool::CopyReference.key()) && !disabled(&ui, Tool::Rename.key()));
        assert!(disabled(&ui, Tool::Read.key()) && disabled(&ui, Tool::ShowLocation.key()));
        click(&mut ui, &mut cx, Tool::CopyReference.key());
        assert_eq!(*asked.borrow(), 1, "the menu's Copy reference asked for the reference");
        assert!(!ui.bar_tool(Tool::ShowLocation, &mut cx) && spawned.borrow().is_empty(), "dimmed: nothing runs");
        click(&mut ui, &mut cx, Tool::Rename.key());
        assert!(ui.dialog.is_some(), "the menu's Rename… opened its dialog");
        // With a transcript Show location opens its folder; without a conversation Copy reference is dimmed.
        let transcript = crate::ui::test_dir::TestDir::new("k3", "bar-location").file("c1.jsonl");
        std::fs::write(&*transcript, "{}\n").unwrap();
        let mut row = own_row(ProgramState::Running);
        row.transcript = Some(transcript.to_path_buf());
        let (mut ui, mut cx, _, _) = window(vec![row], 5);
        let spawned: Rc<RefCell<Vec<String>>> = Rc::default();
        let s = spawned.clone();
        ui.link.hooks.spawn = Box::new(move |_, c| { s.borrow_mut().push(format!("{} {}", c.get_program().to_string_lossy(), c.get_args().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" "))); Ok(1) });
        assert!(disabled(&ui, Tool::CopyReference.key()) && !disabled(&ui, Tool::ShowLocation.key()) && !disabled(&ui, Tool::Read.key()));
        assert_eq!(find(&ui.root, Tool::CopyReference.key()).and_then(|n| n.behave.tooltip.clone()).as_deref(), Some("Copy reference\nthe session has no conversation yet"));
        click(&mut ui, &mut cx, Tool::ShowLocation.key());
        assert_eq!(*spawned.borrow(), [format!("xdg-open {}", transcript.parent().unwrap().display())]);
        // No bar, no buttons: a stored row.
        let stored = SessionRow { id: 6, terminal: None, own: None, ..own_row(ProgramState::Running) };
        let (ui, _, _, _) = window(vec![stored], 6);
        assert!(Tool::ICONS.iter().all(|t| ui.laid.get(t.key()).is_none()));
        use crate::ui::ScriptAction;
        let parsed = parse_script("bar copy-reference;bar read;bar show-location;bar rename;bar resume").unwrap();
        assert!(matches!(parsed.as_slice(), [ScriptAction::BarTool(Tool::CopyReference), ScriptAction::BarTool(Tool::Read), ScriptAction::BarTool(Tool::ShowLocation), ScriptAction::BarTool(Tool::Rename), ScriptAction::BarTool(Tool::Resume)]));
        assert!(parse_script("bar nothing").is_err());
    }
    #[test]
    fn an_ended_program_keeps_the_whole_terminal_under_a_bar_with_resume_first_and_remove_last() {
        let mut row = own_row(ProgramState::Exited { code: Some(0), signal: None });
        row.claude = Some("c1".into());
        let (mut ui, mut cx, log, _) = window(vec![row], 5);
        assert_ended_bar(&ui, "an ended program");
        let (term, work) = (ui.laid.get(crate::ui::view::TERM_VIEW).unwrap().rect, ui.laid.get(Key::from_text("work-column")).unwrap().rect);
        assert_eq!(term.bottom(), work.bottom(), "the last screen has the work area to its bottom: no room kept for a strip");
        assert!(!disabled(&ui, Tool::Resume.key()) && !disabled(&ui, Act::Remove.key()));
        let mark = find(&ui.root, session_key(5)).unwrap();
        assert!(find(mark, session_key(5).child_text("stop")).is_some() && mark.behave.tooltip.as_deref() == Some("/p\nc1"), "{:?}", mark.behave.tooltip);
        // Remove: the session is told to go, the selection leaves the row.
        click(&mut ui, &mut cx, Act::Remove.key());
        assert_eq!(what(&log), ["remove"]);
        assert_eq!(ui.state.selected_session, None);
        // Without a conversation Resume is dimmed (and it is still the first node of the bar).
        let (ui, _, _, _) = live(ProgramState::Exited { code: Some(0), signal: None });
        assert_ended_bar(&ui, "an ended program without a conversation");
        assert!(disabled(&ui, Tool::Resume.key()));
        // A program that left processes behind: the same two ends, Remove after Kill all and Stop unit.
        let (ui, _, _, _) = live(ProgramState::Leftover);
        assert_ended_bar(&ui, "a program that left processes behind");
        let (stop, kill, remove) = (ui.laid.get(Act::StopUnit.key()).unwrap().rect, ui.laid.get(Act::EndAll.key()).unwrap().rect, ui.laid.get(Act::Remove.key()).unwrap().rect);
        assert!(kill.right() <= stop.x && stop.right() <= remove.x, "Remove is the last text button");
        // A running session's bar has neither.
        let (ui, _, _, _) = live(ProgramState::Running);
        assert!(ui.laid.get(Tool::Resume.key()).is_none() && !shown(&ui, Act::Remove) && ui.laid.get(Key::from_text("bar")).unwrap().rect.h == 28);
    }
    #[test]
    fn a_dormant_card_has_no_buttons_of_its_own_its_bar_has_resume_and_remove_and_the_row_a_ring() {
        let file = crate::ui::test_dir::TestDir::new("bar", "dormant").file("t.jsonl");
        std::fs::write(&file, "{}\n").unwrap();
        let card = Card { session: "s9".into(), title: "t".into(), lines: vec![], can_resume: false, no_id: true, ended: false, tip: "/p".into(), screen: None };
        let row = |transcript: Option<std::path::PathBuf>| SessionRow { id: 9, terminal: None, own: None, card: Some(card.clone()), transcript, ..own_row(ProgramState::Running) };
        let (mut ui, mut cx, _, _) = window(vec![row(None)], 9);
        assert_ended_bar(&ui, "a dead tab's card");
        assert_eq!(find(&ui.root, Key::from_text("bar-name")).map(|n| matches!(&n.kind, Kind::Leaf(rustam_tree::Leaf::Text(_)))), Some(true));
        let words = |key: Key| match &find(&ui.root, key).unwrap().children[0].kind { Kind::Leaf(rustam_tree::Leaf::Text(t)) => t.spans[0].text.clone(), _ => String::new() };
        assert_eq!((words(Tool::Resume.key()), words(Act::Remove.key())), ("Resume".to_string(), "Remove".to_string()));
        assert!(disabled(&ui, Tool::Resume.key()) && disabled(&ui, Tool::Read.key()) && !disabled(&ui, Act::Remove.key()));
        assert_eq!(find(&ui.root, Tool::Resume.key()).unwrap().behave.tooltip.as_deref(), Some("No conversation id was recorded for this tab"));
        assert!(!ui.read_tab(&mut cx), "no transcript: nothing to read");
        let mark = find(&ui.root, session_key(9)).unwrap();
        assert!(find(mark, session_key(9).child_text("ring")).is_some() && find(mark, session_key(9).child_text("stop")).is_none());
        // With a conversation id the card's Resume is on, without a reason to give.
        let resumable = SessionRow { card: Some(Card { can_resume: true, no_id: false, ..card.clone() }), ..row(None) };
        let (ui, _, _, _) = window(vec![resumable], 9);
        assert!(!disabled(&ui, Tool::Resume.key()) && find(&ui.root, Tool::Resume.key()).unwrap().behave.tooltip.is_none());
        // With a transcript file the words' step "read-tab" opens the reader of the row (the bar's icon is the same act).
        let (mut ui, _, _, _) = window(vec![row(Some(file.to_path_buf()))], 9);
        assert!(!disabled(&ui, Tool::Read.key()));
        ui.run_script(crate::ui::ScriptAction::ReadTab, &mut cx);
        assert_eq!(ui.state.reading, Some(9));
        assert!(crate::ui::view::selected_reader(&ui.model, &ui.state).is_some_and(|(id, p)| id == 9 && p == file.as_path()));
        assert_eq!(ui.reader.row(), Some(9), "the reader follows the row");
        // Remove drops the dead tab: the card goes.
        let (mut ui, mut cx, _, _) = window(vec![row(None)], 9);
        click(&mut ui, &mut cx, Act::Remove.key());
        assert_eq!(ui.state.selected_session, None, "the card went");
        // An ended tab's card has the stop mark.
        let ended = SessionRow { card: Some(Card { ended: true, ..card.clone() }), ..row(None) };
        let (ui, _, _, _) = window(vec![ended], 9);
        assert!(find(&ui.root, session_key(9)).and_then(|m| find(m, session_key(9).child_text("stop"))).is_some());
    }
    /// The bar of a session that is not running keeps "Resume" before the name and "Remove" after the icons at every step of
    /// its shrink down to `Icons`, inside the work area, in a live session whose program ended as in a dead tab's bar; at
    /// `More` the list «⋯» opens has both, Resume first; the bar fits the least it measures at `Labels`.
    #[test]
    fn the_ended_bar_keeps_resume_and_remove_at_every_step_and_the_list_has_them_at_more() {
        use rustam_tree::{Leaf, Measure, ScrollOffsets, SizePx, TermSpec, TextSpec, ImageSpec};
        struct Letters;
        impl Measure for Letters {
            fn text(&self, spec: &TextSpec, width: Option<i32>, _: u32) -> SizePx {
                let w = spec.spans.iter().map(|s| s.text.chars().count() as i32 * 7).sum();
                SizePx { w: width.map_or(w, |limit| w.min(limit)), h: 16 }
            }
            fn image(&self, _: &ImageSpec, _: u32) -> SizePx { SizePx { w: 16, h: 16 } }
        }
        let panels = || vec![text_button(Key::from_text("ask-button"), "Questions"), crate::ui::report::button(true, false)];
        let term = || {
            let mut term = Node::new(crate::ui::view::TERM_VIEW, Kind::Leaf(Leaf::Term(TermSpec { id: 1 })));
            term.size.w = fill(); term.size.h = fill();
            term
        };
        let exited = SessionRow { name: "A long session name".into(), claude: Some("c1".into()), ..own_row(ProgramState::Exited { code: Some(1), signal: None }) };
        let dead = SessionRow { name: "A long session name".into(), own: None, terminal: None, ..own_row(ProgramState::Running) };
        let resume = Resume::held(true);
        let own = exited.own.clone().unwrap();
        for (what, row, ladder_node, column) in [
            ("an ended program", &exited, ladder_row(&exited, &own, None, panels()), Box::new(|fit| work_column(&exited, None, term(), panels(), fit)) as Box<dyn Fn(BarFit) -> Node>),
            ("a held screen", &dead, ended_ladder_row(&dead, panels(), &resume), Box::new(|fit| held_column(&dead, term(), &resume, panels(), fit))),
            ("a card", &dead, ended_ladder_row(&dead, panels(), &resume), Box::new(|fit| card_column(&dead, term(), &resume, panels(), fit))),
        ] {
            let (least, _, ladder) = measure_steps(&ladder_node, 120, &Letters);
            // The least the window keeps the bar: every button whole in it.
            let laid = rustam_tree::layout(&column(BarFit::Labels), SizePx { w: least as i32, h: 300 }, 120, &Letters, &ScrollOffsets::new());
            for key in [Tool::Resume.key(), Act::Remove.key()] { assert!(laid.get(key).is_some_and(|i| !i.culled && i.rect.right() <= least as i32), "{what} at its least {least}: {key:?}"); }
            for work in (ladder.cut as i32 - 30..=ladder.labels as i32 + 30).rev() {
                let fit = ladder.fit(work as f32);
                let laid = rustam_tree::layout(&column(fit), SizePx { w: work, h: 300 }, 120, &Letters, &ScrollOffsets::new());
                let list = more_branch(row, None, panels(), Some(&resume), fit);
                if fit == BarFit::More {
                    assert!(laid.get(Tool::Resume.key()).is_none() && laid.get(Act::Remove.key()).is_none(), "{what} at {work}: the name and «⋯» alone");
                    let keys: Vec<Key> = find(&list, more_branch_key().child_text("list")).unwrap().children.iter().map(|c| c.key).collect();
                    assert_eq!(keys.first(), Some(&Tool::Resume.key()), "{what} at {work}: Resume leads the list");
                    assert!(keys.contains(&Act::Remove.key()), "{what} at {work}: Remove is in the list");
                    continue;
                }
                if work < ladder.cut as i32 { continue; }
                let (resume_at, remove_at, name) = (laid.get(Tool::Resume.key()).unwrap().rect, laid.get(Act::Remove.key()).unwrap().rect, laid.get(Key::from_text("bar-name")).unwrap().rect);
                assert!(resume_at.x >= 0 && resume_at.right() <= name.x + 1 && remove_at.right() <= work, "{what} at {work}, {fit:?}: Resume {resume_at:?} before the name {name:?}, Remove {remove_at:?} inside");
                assert!(find(&list, Tool::Resume.key()).is_none() && find(&list, Act::Remove.key()).is_none(), "{what} at {work}, {fit:?}: both still in the bar");
            }
        }
    }
    /// p-crit4 B2: the bar above a shell's terminal says what the row says, from the one source (`data::own_words`):
    /// "at the prompt", "running cat", not "running" beside a row's "at the prompt".
    #[test]
    fn the_bar_of_a_shell_says_what_its_row_says() {
        let words = |shell: Option<rustam_proto::Activity>, state: ProgramState| {
            let own = OwnState { state: Some(state), agents: 0, tasks: 0, shell };
            let mut term = Node::new(crate::ui::view::TERM_VIEW, Kind::Leaf(rustam_tree::Leaf::Term(rustam_tree::TermSpec { id: 1 })));
            term.size.w = fill();
            let column = work_column(&SessionRow { own: Some(own.clone()), ..own_row(ProgramState::Running) }, None, term, vec![], BarFit::Labels);
            let bar = find(&column, Key::from_text("bar-name")).expect("the bar's name");
            let Kind::Leaf(rustam_tree::Leaf::Text(t)) = &bar.kind else { panic!("text") };
            (t.spans[0].text.clone(), format!("work · {}", own_words(&own)))
        };
        let at = |working, command: Option<&str>| Some(rustam_proto::Activity { working, command: command.map(String::from) });
        for (shell, state, says) in [
            (at(false, None), ProgramState::Running, crate::ui::data::AT_THE_PROMPT.to_string()),
            (at(true, None), ProgramState::Running, crate::ui::data::RUNNING.to_string()),
            (at(false, Some("cat")), ProgramState::Running, "running cat".to_string()),
            (None, ProgramState::Running, crate::ui::data::RUNNING.to_string()),
            (at(false, None), ProgramState::Leftover, "processes left".to_string()),
        ] {
            let (bar, row) = words(shell.clone(), state);
            assert_eq!(bar, row, "{shell:?}");
            assert_eq!(bar, format!("work · {says}"));
        }
    }
    /// A dead tab's card had no menu and no bar, so its "Rename…" could not be reached. It has the menu of a tab (the right
    /// button on its row) and the bar of a tab whose program ended over it, whose icons run the row's acts; its "Close"
    /// lets the tab go as "Discard" does.
    #[test]
    fn a_card_has_the_menu_and_the_bar_of_a_tab_whose_program_ended() {
        let card = Card { session: "s9".into(), title: "t".into(), lines: vec![], can_resume: false, no_id: true, ended: true, tip: "/p".into(), screen: None };
        let row = SessionRow { id: 9, name: "sleeper".into(), terminal: None, own: None, card: Some(card), ..own_row(ProgramState::Running) };
        let (mut ui, mut cx, _, _) = window(vec![row], 9);
        // the bar over the card: the name, "ended", the four icons
        let bar_name = find(&ui.root, Key::from_text("bar-name")).expect("a bar over the card");
        assert!(matches!(&bar_name.kind, Kind::Leaf(rustam_tree::Leaf::Text(t)) if t.spans[0].text == format!("sleeper · {}", crate::ui::data::ENDED)));
        assert!(find(&ui.root, Key::from_text("dead-card")).is_some(), "the card is under it");
        for tool in Tool::ICONS { assert!(ui.laid.get(tool.key()).is_some(), "{tool:?}"); }
        assert!(!disabled(&ui, Tool::Rename.key()));
        click(&mut ui, &mut cx, Tool::Rename.key());
        assert!(matches!(&ui.dialog, Some(crate::ui::dialog::Dialog::Prompt { .. })), "Rename… opened its prompt");
        // Esc closes the prompt as the owner does (`dialog_event` lays the window out again). `close_dialog` alone leaves
        // the last layout with the modal dialog in it, which shuts off every node under it: the row's centre hit nothing.
        ui.event(InputEvent::Key { raw: 9, keysym: 0xff1b, unshifted: 0xff1b, base: 0xff1b, keypad: false, text: None, mods: Default::default(), pressed: true, repeat: false }, &mut cx);
        assert!(ui.dialog.is_none() && ui.laid.modal_top.is_none(), "the prompt and its modal layer are gone");
        // the right button at the row's centre: the tab's menu
        let r = ui.laid.get(session_key(9)).expect("the card's row").rect;
        let (x, y) = (f64::from(r.x + r.w / 2), f64::from(r.y + r.h / 2));
        ui.event(InputEvent::PointerMove { x, y }, &mut cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x111, pressed: true }, &mut cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x111, pressed: false }, &mut cx);
        let menu = ui.menu.clone().expect("the row's menu");
        assert_eq!(menu.target, Target::Session(9));
        let labels: Vec<&str> = menu.items.iter().map(|i| i.label).collect();
        assert_eq!(labels, ["Close", "Copy reference", "Continue in new session…", "Rename…", "Move to project…", "Delete…", "Select"]);
        let on = |label: &str| menu.items.iter().find(|i| i.label == label).is_some_and(|i| i.act.is_some());
        assert!(on("Close") && on("Rename…"));
        // its Close: the card goes as by Discard
        ui.script_menu_close(&mut cx);
        ui.run_act(menu::Act::Close, Target::Session(9), &mut cx);
        assert_eq!(ui.state.selected_session, None, "the card went");
    }
    #[test]
    fn script_actions_take_the_same_paths_as_the_buttons() {
        use crate::ui::ScriptAction;
        let parsed = parse_script("stop-process 2;close-session;close-program;end-all;stop-unit;remove-session").unwrap();
        assert!(parse_script("who-alive").is_err(), "the list has no step of its own");
        assert!(matches!(parsed.as_slice(), [ScriptAction::BarStop(2), ScriptAction::Bar(Act::Close), ScriptAction::Bar(Act::CloseProgram), ScriptAction::Bar(Act::EndAll), ScriptAction::Bar(Act::StopUnit), ScriptAction::Bar(Act::Remove)]));
        let (mut ui, mut cx, log, _) = live(ProgramState::Running);
        ui.run_script(ScriptAction::Bar(Act::Close), &mut cx);
        ui.run_script(ScriptAction::Bar(Act::CloseProgram), &mut cx);
        assert_eq!(what(&log), ["who"], "the choice button is not there before the answer");
        answer(&mut ui, &mut cx, two());
        ui.run_script(ScriptAction::Bar(Act::EndAll), &mut cx);
        assert_eq!(what(&log), ["who", "end-all"]);
    }
    /// A4-08: a closed connection ends the request in flight (a close tells so: nothing may wait for it); a session that
    /// may still run is marked until it is attached again; an ending one is not, and no entry is made for it.
    #[test]
    fn a_closed_connection_ends_the_request_in_flight_and_marks_a_session_that_may_run() {
        let mut bars = Bars::default();
        assert!(bars.ask("a", Then::Close));
        assert!(bars.disconnected("a", "eof", true), "the close in flight will not go");
        let entry = bars.get("a").unwrap();
        assert!(!entry.inflight && entry.lost.as_deref() == Some("eof"));
        assert!(bars.ask("a", Then::Show));
        assert!(!bars.disconnected("a", "eof", true), "a list asked for is no close");
        assert!(bars.found("a") && !bars.found("a"), "attached again, once");
        assert!(!bars.disconnected("b", "eof", false) && bars.get("b").is_none(), "an ending session gets no entry");
        let own = OwnState { state: Some(ProgramState::Running), agents: 0, tasks: 0, shell: None };
        bars.lost("a", "refused");
        assert_eq!(bar_buttons(&own, bars.get("a")), [(Act::Close, true)], "nothing that sends acts while cut off");
        let leftover = OwnState { state: Some(ProgramState::Leftover), ..own };
        assert!(bar_buttons(&leftover, bars.get("a")).contains(&(Act::StopUnit, false)), "systemd's stop still acts");
    }
}
