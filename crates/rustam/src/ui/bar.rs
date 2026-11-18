//! The action bar over the terminal of a live rustam session, the "who is alive" list under it and the end states.
//!
//! Who owns what:
//! - the state of the program and the counts of agents and tasks: the session unit (it sends `ProgramState`, `Agents`);
//!   the window's copy is the row's `OwnState` in the model, made by `World`;
//! - the answer to `WhoIsAlive` and whether it is shown: `Bars` (in `ViewState`, so that `view` stays a function of its
//!   inputs); the list is a copy of the last answer with its own time and is never refreshed by itself;
//! - the request in flight: `Entry::inflight`, one per session; it is set when `WhoIsAlive` is sent and cleared by
//!   the `Alive` that comes back (or by a failed send). While it is set, "закрыть" is dimmed and asks for nothing;
//! - what to do when the answer comes: `Entry::then`. "Закрыть" asks first; no signal goes out before the answer.
//!   Only the program is alive: `End(Close)` at once; otherwise the list and a choice, and nothing is sent until a
//!   button is pressed;
//! - entering "остались процессы" asks for the list by itself, once per entry into the state (`Bars::leftover`).
use std::collections::{HashMap, HashSet};
use rustam_proto::frame::Message;
use rustam_proto::{Alive, End, EndMode, ProgramState};
use rustam_tree::{Align, Edges, Fills, Flex, Key, Kind, Node};
use super::Ui;
use super::data::program_words;
use super::model::{OwnState, SessionRow};
use super::text::rgba;
use super::view::{dimmed, selected_terminal};
use super::widgets::{MUTED, fill, fixed, text, text_button};

/// One thing the bar or the choice can do. The same ones are run by the buttons and by the script.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act { Who, Close, CloseProgram, EndAll, Cancel, StopUnit, Remove }
impl Act {
    const ALL: [Act; 7] = [Act::Who, Act::Close, Act::CloseProgram, Act::EndAll, Act::Cancel, Act::StopUnit, Act::Remove];
    fn name(self) -> &'static str {
        match self { Act::Who => "bar-who", Act::Close => "bar-close", Act::CloseProgram => "bar-close-program", Act::EndAll => "bar-end-all", Act::Cancel => "bar-cancel", Act::StopUnit => "bar-stop-unit", Act::Remove => "bar-remove" }
    }
    pub fn key(self) -> Key { Key::from_text(self.name()) }
    fn from_key(key: Key) -> Option<Act> { Act::ALL.into_iter().find(|a| a.key() == key) }
    fn label(self) -> &'static str {
        match self { Act::Who => "кто жив", Act::Close => "закрыть", Act::CloseProgram => "Закрыть программу", Act::EndAll => "Завершить всех", Act::Cancel => "Отмена", Act::StopUnit => "Остановить единицу", Act::Remove => "Убрать" }
    }
    fn width(self) -> f32 {
        match self { Act::Who | Act::Close | Act::Remove => 86.0, Act::Cancel => 80.0, Act::EndAll => 130.0, Act::CloseProgram => 150.0, Act::StopUnit => 160.0 }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Then { #[default] Show, Close }

/// What the window knows of one session's list: the last answer, whether a request is out, whether it is shown.
#[derive(Clone, Debug, Default)]
pub struct Entry { pub last: Option<Alive>, pub inflight: bool, pub open: bool, pub choice: bool, then: Then }

#[derive(Debug, Default)]
pub struct Bars { by: HashMap<String, Entry>, leftover: HashSet<String> }
impl Bars {
    pub fn get(&self, id: &str) -> Option<&Entry> { self.by.get(id) }
    /// Take the right to send `WhoIsAlive`: false when a request is already out.
    fn ask(&mut self, id: &str, then: Then) -> bool {
        let entry = self.by.entry(id.to_string()).or_default();
        if entry.inflight { return false; }
        entry.inflight = true; entry.then = then;
        true
    }
    fn unasked(&mut self, id: &str) { if let Some(entry) = self.by.get_mut(id) { entry.inflight = false; } }
    /// The answer came. When it was asked for, it is shown, or (for "закрыть" with only the program alive) the polite
    /// close is returned to be sent. An answer nobody asked for only replaces the copy.
    fn answered(&mut self, id: &str, alive: Alive) -> Option<Message> {
        let entry = self.by.entry(id.to_string()).or_default();
        let asked = std::mem::take(&mut entry.inflight);
        let single = alive.processes.len() <= 1 && alive.agents.by_id.is_empty() && alive.agents.tasks.is_empty();
        entry.last = Some(alive);
        if !asked { return None; }
        match (entry.then, single) {
            (Then::Show, _) => { entry.open = true; entry.choice = false; None }
            (Then::Close, true) => { entry.open = false; entry.choice = false; Some(Message::End(End { mode: EndMode::Close })) }
            (Then::Close, false) => { entry.open = true; entry.choice = true; None }
        }
    }
    fn hide(&mut self, id: &str) -> bool {
        match self.by.get_mut(id) {
            Some(entry) if entry.open || entry.choice => { entry.open = false; entry.choice = false; true }
            _ => false,
        }
    }
    pub fn forget(&mut self, id: &str) { self.by.remove(id); self.leftover.remove(id); }
    /// The program's state as the session news gave it: true when the session has just entered "остались процессы".
    fn entered_leftover(&mut self, id: &str, state: Option<&ProgramState>) -> bool {
        if matches!(state, Some(ProgramState::Leftover)) { self.leftover.insert(id.to_string()) } else { self.leftover.remove(id); false }
    }
}

/// The buttons of the bar for this state, with "dimmed" for the ones that cannot act now; then the choice, when shown.
fn bar_buttons(own: &OwnState, entry: Option<&Entry>) -> Vec<(Act, bool)> {
    let inflight = entry.is_some_and(|e| e.inflight);
    match &own.state {
        Some(ProgramState::Exited { .. }) => vec![(Act::Remove, false)],
        Some(ProgramState::Leftover) => vec![(Act::Who, false), (Act::EndAll, false), (Act::StopUnit, false)],
        Some(ProgramState::CloseRequested) => vec![(Act::Who, false), (Act::EndAll, false)],
        Some(ProgramState::Running) | None => vec![(Act::Who, false), (Act::Close, inflight)],
    }
}
fn choice_buttons(own: &OwnState, entry: Option<&Entry>) -> Vec<Act> {
    let running = matches!(own.state, Some(ProgramState::Running) | None);
    if running && entry.is_some_and(|e| e.choice && e.open) { vec![Act::CloseProgram, Act::EndAll, Act::Cancel] } else { Vec::new() }
}
/// Every act that may run now (what the buttons shown stand for).
fn available(own: &OwnState, entry: Option<&Entry>) -> Vec<Act> {
    let mut acts: Vec<Act> = bar_buttons(own, entry).into_iter().filter(|(_, dimmed)| !dimmed).map(|(act, _)| act).collect();
    acts.extend(choice_buttons(own, entry));
    acts
}

fn button(act: Act, dim: bool) -> Node {
    let mut n = text_button(act.key(), act.label());
    n.size.w = fixed(act.width()); n.size.h = fixed(22.0);
    if dim { dimmed(n) } else { n }
}
const LINE: f32 = 18.0;
const LIST_MAX: usize = 20;
fn lines(alive: &Alive) -> Vec<String> {
    let mut out = vec![format!("список на {}", alive.time)];
    if alive.processes.is_empty() { out.push("процессов нет".into()); }
    for p in &alive.processes { out.push(format!("pid {} · {}{}", p.pid, p.comm, if p.detached { " · отделился" } else { "" })); }
    for (id, agent) in &alive.agents.by_id { out.push(format!("агент {id}{}", if agent.background { " · фоновый" } else { "" })); }
    for task in &alive.agents.tasks { out.push(format!("задача {} · {}", task.kind, task.id)); }
    out
}
fn list(entry: &Entry, alive: &Alive, choice: &[Act]) -> Node {
    let mut all = lines(alive);
    if all.len() > LIST_MAX { let more = all.len() - LIST_MAX; all.truncate(LIST_MAX); all.push(format!("…ещё {more}")); }
    if entry.choice { all.insert(0, "В сессии ещё работают:".into()); }
    let mut panel = Node::new(Key::from_text("bar-list"), Kind::Col);
    panel.size.w = fill();
    panel.size.h = fixed(12.0 + LINE * all.len() as f32 + if choice.is_empty() { 0.0 } else { 34.0 });
    panel.style.fill = Some(Fills { normal: rgba(11, 15, 19), hover: None, pressed: None, disabled: None, selected: None });
    panel.style.padding = Edges { left: 10.0, top: 6.0, right: 10.0, bottom: 6.0 };
    for (i, line) in all.into_iter().enumerate() {
        let mut t = text(Key::from_text("bar-line").child_number(i as u64), line, if entry.choice && i == 0 { rgba(231, 238, 242) } else { MUTED }, 12.0, true);
        t.size.h = fixed(LINE);
        panel.children.push(t);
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
/// The work area of a live rustam session: the bar (28 high), the list when shown, the terminal for the rest.
pub fn work_column(row: &SessionRow, entry: Option<&Entry>, term: Node) -> Node {
    let Some(own) = &row.own else { return term };
    let mut bar = Node::new(Key::from_text("bar"), Kind::Row);
    bar.size.w = fill(); bar.size.h = fixed(28.0);
    bar.flex = Flex { gap: 6.0, align: Align::Center, ..Flex::default() };
    bar.style.fill = Some(Fills { normal: rgba(14, 17, 20), hover: None, pressed: None, disabled: None, selected: None });
    bar.style.padding = Edges { left: 10.0, top: 3.0, right: 6.0, bottom: 3.0 };
    bar.children.push(text(Key::from_text("bar-name"), format!("{} · {}", row.name, program_words(own.state.as_ref())), MUTED, 12.0, true));
    bar.children.extend(bar_buttons(own, entry).into_iter().map(|(act, dim)| button(act, dim)));
    let mut column = Node::new(Key::from_text("work-column"), Kind::Col);
    column.size.w = fill(); column.size.h = fill();
    column.children.push(bar);
    if let Some((entry, alive)) = entry.filter(|e| e.open).and_then(|e| e.last.as_ref().map(|a| (e, a))) {
        column.children.push(list(entry, alive, &choice_buttons(own, Some(entry))));
    }
    column.children.push(term);
    column
}

impl Ui {
    /// The selected row's session and its state, when the work area shows a live rustam session.
    fn bar_target(&self) -> Option<(String, OwnState)> {
        let id = selected_terminal(&self.model, &self.state)?.to_string();
        let own = self.model.sessions.iter().find(|s| s.terminal.as_deref() == Some(id.as_str()))?.own.clone()?;
        Some((id, own))
    }
    /// A click on a key: `None` when it is not a button of the bar.
    pub(super) fn bar_click(&mut self, key: Key) -> Option<bool> { Act::from_key(key).map(|act| self.bar_do(act)) }
    /// Run one act on the selected session, when it is offered now. True when something changed on screen.
    pub(super) fn bar_do(&mut self, act: Act) -> bool {
        let Some((id, _)) = self.bar_target() else { return false };
        self.bar_do_on(&id, act)
    }
    /// The same for the rustam session `id` (the selected one for the bar's buttons, a row's own for its menu).
    pub(super) fn bar_do_on(&mut self, id: &str, act: Act) -> bool {
        let Some(own) = self.model.sessions.iter().find(|s| s.terminal.as_deref() == Some(id)).and_then(|s| s.own.clone()) else { return false };
        let id = id.to_string();
        if !available(&own, self.state.bars.get(&id)).contains(&act) { return false; }
        match act {
            Act::Who if self.state.bars.get(&id).is_some_and(|e| e.open) => self.state.bars.hide(&id),
            Act::Who => self.bar_ask(&id, Then::Show),
            Act::Close => self.bar_ask(&id, Then::Close),
            Act::CloseProgram => { self.state.bars.hide(&id); self.bar_send(&id, Message::End(End { mode: EndMode::Close })); true }
            Act::EndAll => { self.state.bars.hide(&id); self.bar_send(&id, Message::End(End { mode: EndMode::All })); true }
            Act::Cancel => self.state.bars.hide(&id),
            Act::StopUnit => {
                let result = (self.link.hooks.stop)(&id);
                self.set_command_note(result.err().map(|e| format!("единица {id} не остановлена: {e}")));
                true
            }
            Act::Remove => { self.bar_send(&id, Message::Remove); true }
        }
    }
    /// Escape outside the terminal folds the list of the selected session; false when none is shown.
    pub(super) fn bar_fold(&mut self) -> bool {
        let Some((id, _)) = self.bar_target() else { return false };
        self.state.bars.hide(&id)
    }
    /// Send `WhoIsAlive`; the request stays in flight until the answer, or is dropped when it could not be sent.
    fn bar_ask(&mut self, id: &str, then: Then) -> bool {
        if !self.state.bars.ask(id, then) { return false; }
        if !self.bar_send(id, Message::WhoIsAlive) { self.state.bars.unasked(id); }
        true
    }
    fn bar_send(&mut self, id: &str, message: Message) -> bool {
        let result = match (&mut self.link.hooks.send, &self.data) {
            (Some(send), _) => send(id, message),
            (None, Some(data)) => data.send(id, message),
            (None, None) => Err("сессии недоступны".to_string()),
        };
        let ok = result.is_ok();
        self.set_command_note(result.err().map(|e| format!("сессии {id} не отправлено: {e}")));
        ok
    }
    /// The answer of a session to `WhoIsAlive`. True when the picture changes.
    pub(super) fn bar_alive(&mut self, id: &str, alive: Alive) -> bool {
        if let Some(close) = self.state.bars.answered(id, alive) { self.bar_send(id, close); }
        true
    }
    /// The program's state came in the news: entering "остались процессы" asks for the list.
    pub(super) fn bar_state(&mut self, id: &str, state: Option<&ProgramState>) -> bool {
        if self.state.bars.entered_leftover(id, state) { self.bar_ask(id, Then::Show) } else { false }
    }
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
        SessionRow { id: 5, project_id: 0, name: "работа".into(), subtitle: String::new(), live: true, status: Status::Idle, time: String::new(), terminal: Some("s1".into()), card: None,
            own: Some(OwnState { state: Some(state), agents: 0, tasks: 0 }), transcript: None, claude: None, foreign_pid: None }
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
            Message::WhoIsAlive => "who", Message::End(End { mode: EndMode::Close }) => "end-close", Message::End(End { mode: EndMode::All }) => "end-all", Message::Remove => "remove", _ => "other",
        }).collect()
    }
    fn process(pid: u32, comm: &str, detached: bool) -> Process { Process { pid, comm: comm.into(), detached } }
    fn alive(processes: Vec<Process>, agents: Agents) -> Alive { Alive { time: "12:00:01".into(), processes, agents } }
    fn answer(ui: &mut Ui, cx: &mut Cx, a: Alive) { ui.session_event(SessionEvent::Alive("s1".into(), a), cx); }
    fn shown(ui: &Ui, act: Act) -> bool { ui.laid.get(act.key()).is_some() }
    fn line_count(ui: &Ui) -> usize { (0..40).filter(|i| ui.laid.get(Key::from_text("bar-line").child_number(*i)).is_some()).count() }
    fn two() -> Alive { alive(vec![process(10, "claude", false), process(11, "sleep", true)], Agents::default()) }

    #[test]
    fn the_bar_is_over_the_terminal_of_a_live_session_only() {
        let (ui, _, _, _) = live(ProgramState::Running);
        let (bar, term) = (ui.laid.get(Key::from_text("bar")).unwrap().rect, ui.laid.get(crate::ui::view::TERM_VIEW).unwrap().rect);
        assert_eq!(bar.h, 28);
        assert_eq!(term.y, bar.bottom(), "the terminal takes the rest under the bar");
        assert!(shown(&ui, Act::Who) && shown(&ui, Act::Close) && !shown(&ui, Act::Remove));
        // A dead tab (card), and a stored row without a terminal: no bar.
        let card = SessionRow { terminal: None, own: None, card: Some(Card { session: "s1".into(), title: "t".into(), lines: vec![], can_resume: false }), ..own_row(ProgramState::Running) };
        let stored = SessionRow { id: 6, terminal: None, own: None, card: None, ..own_row(ProgramState::Running) };
        for row in [card, stored] {
            let id = row.id;
            let (ui, _, _, _) = window(vec![row], id);
            assert!(ui.laid.get(Key::from_text("bar")).is_none() && !shown(&ui, Act::Who) && ui.laid.get(session_key(id)).is_some());
        }
    }
    #[test]
    fn who_alive_sends_the_request_and_the_answer_opens_the_list() {
        let (mut ui, mut cx, log, _) = live(ProgramState::Running);
        click(&mut ui, &mut cx, Act::Who.key());
        assert_eq!(what(&log), ["who"]);
        assert_eq!(line_count(&ui), 0, "nothing is shown before the answer");
        let mut agents = Agents::default();
        agents.by_id.insert("a1".into(), rustam_proto::Agent { background: true });
        answer(&mut ui, &mut cx, alive(vec![process(10, "claude", false), process(11, "sleep", true)], agents));
        assert_eq!(line_count(&ui), 1 + 2 + 1, "the time, two processes, one agent");
        assert_eq!(what(&log), ["who"], "the answer to a plain request sends nothing");
        click(&mut ui, &mut cx, Act::Who.key());
        assert_eq!(line_count(&ui), 0, "pressing again folds the list");
        assert_eq!(what(&log), ["who"]);
    }
    #[test]
    fn escape_folds_an_open_list_instead_of_quitting() {
        let (mut ui, mut cx, _, _) = live(ProgramState::Running);
        click(&mut ui, &mut cx, Act::Who.key());
        answer(&mut ui, &mut cx, two());
        assert!(line_count(&ui) > 0);
        ui.focus_term = false;
        let esc = InputEvent::Key { raw: 0, keysym: 0xff1b, unshifted: 0xff1b, base: 0xff1b, keypad: false, text: None, mods: crate::wl::input::Modifiers::default(), pressed: true, repeat: false };
        ui.event(esc, &mut cx);
        assert_eq!(line_count(&ui), 0);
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
    fn a_second_close_before_the_answer_sends_nothing() {
        let (mut ui, mut cx, log, _) = live(ProgramState::Running);
        click(&mut ui, &mut cx, Act::Close.key());
        click(&mut ui, &mut cx, Act::Close.key());
        assert!(!ui.bar_do(Act::Close), "the button is dimmed: the act is not offered while the request is out");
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
        let info = SessionInfo { program_state: Some(ProgramState::Leftover), stream_status: None, agents: Agents::default(), title: None, program: None, cwd: None, pid: None, claude_session_id: None };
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
    #[test]
    fn close_requested_offers_end_all_and_exited_offers_remove() {
        let (mut ui, mut cx, log, _) = live(ProgramState::CloseRequested);
        assert!(shown(&ui, Act::EndAll) && !shown(&ui, Act::Close) && !shown(&ui, Act::StopUnit));
        click(&mut ui, &mut cx, Act::EndAll.key());
        assert_eq!(what(&log), ["end-all"]);
        let (mut ui, mut cx, log, _) = live(ProgramState::Exited { code: Some(3), signal: None });
        assert!(shown(&ui, Act::Remove) && !shown(&ui, Act::Who) && !shown(&ui, Act::Close));
        click(&mut ui, &mut cx, Act::Remove.key());
        assert_eq!(what(&log), ["remove"]);
    }
    #[test]
    fn script_actions_take_the_same_paths_as_the_buttons() {
        use crate::ui::ScriptAction;
        let parsed = parse_script("who-alive;close-session;close-program;end-all;stop-unit;remove-session").unwrap();
        assert!(matches!(parsed.as_slice(), [ScriptAction::Bar(Act::Who), ScriptAction::Bar(Act::Close), ScriptAction::Bar(Act::CloseProgram), ScriptAction::Bar(Act::EndAll), ScriptAction::Bar(Act::StopUnit), ScriptAction::Bar(Act::Remove)]));
        let (mut ui, mut cx, log, _) = live(ProgramState::Running);
        ui.run_script(ScriptAction::Bar(Act::Close), &mut cx);
        ui.run_script(ScriptAction::Bar(Act::CloseProgram), &mut cx);
        assert_eq!(what(&log), ["who"], "the choice button is not there before the answer");
        answer(&mut ui, &mut cx, two());
        ui.run_script(ScriptAction::Bar(Act::EndAll), &mut cx);
        assert_eq!(what(&log), ["who", "end-all"]);
    }
}
