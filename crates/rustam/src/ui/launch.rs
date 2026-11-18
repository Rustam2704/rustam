//! What the window owns besides the picture: its state file, the launch of a session from "+", and the tab it
//! returns to at the start. The session units own the sessions; the file keeps only what the window chose.
//!
//! Who owns what:
//! - the state file: `Store` (one owner, written at once when something changes, never on a timer);
//! - "waiting for my own session": `Link::waiting`, set when a launch is accepted, cleared by that session's
//!   `Added` or by `StartFailed` of its job;
//! - the selection: `ViewState` (the owner's choice) plus `Link::want` (a tab to select when its row appears);
//! - the dead tabs: `Link::dead`, the only list of them. A tab of the file is dead when no unit answers for it at the
//!   start, or when its session is `Removed` while the window runs; `Added` of the same id makes it live again.
//!   Their rows and cards are made from this list (`inject_dead`) every time the model is shown, so the model that
//!   comes from the data never has to know about them.
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use rustam_client::journal::SessionRecord;
use rustam_client::launch::{PendingSession, SessionRequest, StartError};
use rustam_client::sessions::SessionEvent;
use rustam_proto::{ProgramState, Resize, frame::Message};
use rustam_state::{Store, Tab, split_tabs};
use super::Ui;
use super::columns::Column;
use super::data::stable_id;
use super::model::{Card, Model, SessionRow, Status};
use super::view::{SESSION_SCROLL, selected_card, selected_terminal};
use crate::app::Cx;
use crate::wl::Win;
use calloop::LoopHandle;

/// Columns, rows and cell size of a terminal that was never shown.
const DEFAULT_SIZE: (u16, u16, u16, u16) = (138, 53, 10, 20);

/// The calls to the outside world, replaceable in tests.
pub struct Hooks { pub plugin: PluginFn, pub start: StartFn, pub trust: TrustFn, pub journal: JournalFn, pub send: Option<SendFn>, pub stop: StopFn, pub spawn: SpawnFn, pub reference: super::conversation::ReferenceFn, pub focus: FocusFn }
/// Bring the window of a foreign terminal forward: takes the process and its ancestors (the terminal is one of them).
pub type FocusFn = Box<dyn FnMut(&[u32]) -> Result<(), String>>;
/// The folder of the input-redo plugin when it is there (never written by the window itself).
pub type PluginFn = Box<dyn FnMut() -> Option<PathBuf>>;
/// Start a helper program apart from the window (the loop handle is `None` until the window is attached to its loop).
pub type SpawnFn = Box<dyn FnMut(Option<&LoopHandle<'static, Win>>, std::process::Command) -> io::Result<u32>>;
/// Sending to a session; `None` sends through the window's own session connections (`Data`).
pub type SendFn = Box<dyn FnMut(&str, Message) -> Result<(), String>>;
pub type StopFn = Box<dyn FnMut(&str) -> Result<(), String>>;
pub type StartFn = Box<dyn FnMut(SessionRequest) -> Result<PendingSession, StartError>>;
pub type TrustFn = Box<dyn FnMut(&Path) -> io::Result<bool>>;
pub type JournalFn = Box<dyn FnMut(&str) -> Result<Option<SessionRecord>, String>>;
impl Default for Hooks {
    fn default() -> Self {
        Self { plugin: Box::new(rustam_data::load::existing_input_redo), start: Box::new(rustam_client::launch::start_session_nowait), trust: Box::new(rustam_data::store::trust::ensure_trusted), journal: Box::new(rustam_client::journal::read_session), send: None, stop: Box::new(rustam_client::units::stop_session),
            reference: Box::new(|_| Err("the window has no data source".to_owned())),
            focus: Box::new(rustam_client::focus::activate_window_for),
            spawn: Box::new(|handle, command| match handle { Some(handle) => rustam_data::sys::proc::spawn_detached(handle, command), None => Err(io::Error::other("the window is not attached to its loop")) }) }
    }
}

/// A session started from this window that has not shown up yet.
struct Waiting { id: String, job: u32, dir: PathBuf, launch_name: String, project_id: u64, program: Vec<String>, resume: Option<String>, replaces: Option<String> }
/// A tab of the file without a live session, with what the journal said about it (read once, when it died).
struct Dead { tab: Tab, record: Result<Option<SessionRecord>, String> }
impl Dead {
    /// The Claude Code conversation to continue: the last one the journal saw, else the tab's.
    fn resume_id(&self) -> Option<String> {
        let seen = self.record.as_ref().ok().and_then(Option::as_ref).and_then(|r| r.claude_session_id.clone());
        seen.or_else(|| self.tab.claude_session_id.clone())
    }
    fn card(&self) -> Card {
        let tab = &self.tab;
        let mut lines = vec![format!("программа: {}", tab.program), format!("каталог: {}", tab.project.display())];
        match &self.record {
            Ok(Some(r)) => {
                lines.push(match &r.ended {
                    Some((time, reason)) => format!("{}: {}", clock(*time), reason_words(reason, r.state.as_ref())),
                    None => "оборвалась без записи о конце (перезагрузка или сбой)".into(),
                });
                if let Some((time, alive)) = &r.alive {
                    let names: Vec<_> = alive.processes.iter().map(|p| p.comm.as_str()).collect();
                    lines.push(if names.is_empty() { format!("последний список процессов, {}: пуст", clock(*time)) } else { format!("последний список процессов, {}: {}", clock(*time), names.join(", ")) });
                }
            }
            Ok(None) => lines.push("в журнале записей нет".into()),
            Err(error) => lines.push(format!("в журнале записей нет (журнал не прочитан: {error})")),
        }
        Card { session: tab.session.clone(), title: tab.launch_name.clone(), lines, can_resume: tab.program.split(' ').next().is_some_and(rustam_client::launch::is_claude) && self.resume_id().is_some() }
    }
}
fn clock(time: SystemTime) -> String { chrono::DateTime::<chrono::Local>::from(time).format("%d.%m %H:%M:%S").to_string() }
fn reason_words(reason: &str, state: Option<&ProgramState>) -> String {
    match reason {
        "ProgramExited" => match state {
            Some(ProgramState::Exited { code: Some(code), .. }) => format!("программа завершилась с кодом {code}"),
            Some(ProgramState::Exited { code: None, signal: Some(signal) }) => format!("программа завершилась по сигналу {signal}"),
            _ => "программа завершилась".into(),
        },
        "KilledAll" => "завершена вместе с процессами".into(),
        "ViewedAfterExit" => "программа завершилась, окно это видело".into(),
        other => other.into(),
    }
}
/// What the state file and the window's state take from one piece of session news (before the model is shown).
#[derive(Default)]
pub struct Absorbed { changed: bool, came_up: bool, failed: bool }

/// A tab to select as soon as its row exists. `by_owner`: the owner asked for it (the "+" button), so the
/// terminal takes the focus; otherwise it is the tab of the last run, returned without taking anything.
struct Want { session: String, by_owner: bool, project_id: Option<u64> }
#[derive(Default)]
struct Notes { open: Option<String>, write: Option<String>, launch: Option<String>, command: Option<String> }

#[derive(Default)]
pub struct Link {
    store: Option<Store>,
    pub hooks: Hooks,
    waiting: Option<Waiting>,
    want: Option<Want>,
    size: Option<(u16, u16, u16, u16)>,
    notes: Notes,
    dead: Vec<Dead>,
    /// The sessions the window was connected to when it began to watch them; `None` while it does not watch (or cannot).
    live_at_start: Option<Vec<String>>,
    dead_checked: bool,
}
impl Link {
    /// The size of the last terminal node, for the next session to start with.
    pub fn remember_size(&mut self, size: &Resize) { self.size = Some((size.cols, size.rows, size.cell_w, size.cell_h)); }
    /// The owner chose something himself: the tab of the last run no longer applies.
    pub fn cancel_restore(&mut self) { if self.want.as_ref().is_some_and(|w| !w.by_owner) { self.want = None; } }
    #[cfg(test)]
    pub fn store(&self) -> Option<&Store> { self.store.as_ref() }
    pub fn is_waiting(&self) -> bool { self.waiting.is_some() }
    /// Why nothing can start now: an earlier launch is unresolved, or the window has no state file (the sample).
    pub(super) fn cannot_start(&self) -> Option<&'static str> {
        if self.waiting.is_some() { Some("An earlier session is still starting") } else if self.store.is_none() { Some("This window has no state file: sessions cannot be started here") } else { None }
    }
    /// The counters of launch names by project name (what the next default name is counted from).
    pub(super) fn name_counters(&self) -> std::collections::BTreeMap<String, u32> { self.store.as_ref().map(|s| s.state().name_counters.clone()).unwrap_or_default() }
    /// A launch name that a tab of the state file still has in one of these folders and whose session is not dead.
    pub(super) fn name_in_use(&self, dirs: &[&Path], name: &str) -> bool {
        self.store.as_ref().is_some_and(|s| s.state().tabs.iter().any(|t| t.launch_name == name && dirs.iter().any(|d| t.project == *d) && self.dead.iter().all(|d| d.tab.session != t.session)))
    }
    #[cfg(test)]
    pub fn dead_sessions(&self) -> Vec<&str> { self.dead.iter().map(|d| d.tab.session.as_str()).collect() }
}
/// The tab that the selected row stands for: its terminal's session, or the dead session of its card.
fn selected_tab_session(model: &Model, state: &super::view::ViewState) -> Option<String> {
    selected_terminal(model, state).map(str::to_string).or_else(|| selected_card(model, state).map(|c| c.session.clone()))
}

impl Ui {
    /// The node of this session takes the redo key: its program is a `claude` (the tab of the state file says so) and the
    /// input-redo plugin is in the hub's data folder. Worked out again whenever a node is made: the tab keeps nothing.
    pub(super) fn redo_for(&mut self, session: &str) -> bool {
        let claude = self.link.store.as_ref().and_then(|s| s.state().tabs.iter().find(|t| t.session == session).map(|t| t.program.clone()))
            .is_some_and(|program| program.split(' ').next().is_some_and(rustam_client::launch::is_claude));
        claude && (self.link.hooks.plugin)().is_some()
    }
    /// Open the window's state file (live mode only): the sections come back folded as they were left.
    pub fn open_state(&mut self, path: PathBuf) {
        let (store, error) = Store::open(path);
        let saved = store.state();
        self.state.collapsed = saved.collapsed;
        let defaults = super::view::ViewState::default();
        self.state.set_projects_column(Column::restored(saved.project_width, saved.project_folded, defaults.project_width));
        self.state.set_sessions_column(Column::restored(saved.session_width, saved.session_folded, defaults.session_width));
        self.state.projects_hidden = saved.projects_hidden;
        self.link.store = Some(store);
        self.link.notes.open = error;
        self.refresh_note();
        self.check_dead_at_start();
    }
    /// The window began to watch the sessions: `live` are those it is connected to (`None`: it cannot watch, nothing is judged dead).
    pub fn sessions_up(&mut self, live: Option<Vec<String>>) {
        self.link.live_at_start = live;
        self.check_dead_at_start();
    }
    /// Tabs of the file minus the live sessions are the dead ones; judged once, when both are known.
    fn check_dead_at_start(&mut self) {
        if self.link.dead_checked { return; }
        let (Some(store), Some(live)) = (&self.link.store, &self.link.live_at_start) else { return };
        let live: BTreeSet<String> = live.iter().cloned().collect();
        let dead: Vec<Tab> = split_tabs(&store.state().tabs, &live).1.into_iter().cloned().collect();
        self.link.dead_checked = true;
        for tab in dead { let record = (self.link.hooks.journal)(&tab.session); self.link.dead.push(Dead { tab, record }); }
    }
    /// The rows and cards of the dead tabs go into a model that came from the data (and replace the ones it had).
    pub fn inject_dead(&self, model: &mut Model) {
        model.sessions.retain(|s| s.card.is_none());
        if model.loading { return; }
        for dead in &self.link.dead {
            let Some(project) = model.projects.iter().find(|p| p.dir == dead.tab.project) else { continue };
            if model.sessions.iter().any(|s| s.terminal.as_deref() == Some(dead.tab.session.as_str())) { continue; }
            model.sessions.push(SessionRow { id: stable_id(&dead.tab.session), project_id: project.id, name: dead.tab.launch_name.clone(), subtitle: "завершена".into(),
                live: true, status: Status::Gone, time: String::new(), terminal: None, card: Some(dead.card()), own: None, transcript: None, claude: None, foreign_pid: None });
        }
    }
    /// The dead list changed without a new model: the shown one gets the new rows.
    pub fn reinject_dead(&mut self) {
        let mut model = std::mem::take(&mut self.model);
        self.inject_dead(&mut model);
        self.model = model;
    }
    /// What the last command from another launch could not do (cleared by the next command).
    pub(super) fn set_command_note(&mut self, note: Option<String>) { self.link.notes.command = note; self.refresh_note(); }
    fn refresh_note(&mut self) {
        let n = &self.link.notes;
        let line = [n.open.as_deref(), n.write.as_deref(), n.launch.as_deref(), n.command.as_deref()].into_iter().flatten().collect::<Vec<_>>().join("; ");
        self.state.note = (!line.is_empty()).then_some(line);
    }
    fn write(&mut self, change: impl FnOnce(&mut Store) -> io::Result<bool>) -> bool {
        let Some(store) = self.link.store.as_mut() else { return false };
        match change(store) {
            Ok(written) => { self.link.notes.write = None; self.refresh_note(); written }
            Err(error) => { self.link.notes.write = Some(format!("файл состояния не записан: {error}")); self.refresh_note(); false }
        }
    }
    pub(super) fn selected_dir(&self) -> Option<PathBuf> {
        self.model.projects.iter().find(|p| p.id == self.state.selected_project).map(|p| p.dir.clone()).filter(|d| !d.as_os_str().is_empty())
    }
    /// The chosen project goes to the file; true when the file was written.
    pub fn persist_project(&mut self) -> bool {
        let Some(dir) = self.selected_dir() else { return false };
        self.write(|s| s.update(|w| w.selected_project = Some(dir)))
    }
    pub fn persist_collapsed(&mut self) -> bool {
        let collapsed = self.state.collapsed;
        self.write(|s| s.update(|w| w.collapsed = collapsed))
    }
    /// The widths, the folds and the hidden panel go to the file (once per finished change: a button, F9, the end of a drag).
    pub fn persist_columns(&mut self) -> bool {
        let (p, s, hidden) = (self.state.projects_column(), self.state.sessions_column(), self.state.projects_hidden);
        self.write(|st| st.update(|w| {
            w.project_width = p.width; w.project_folded = p.folded;
            w.session_width = s.width; w.session_folded = s.folded;
            w.projects_hidden = hidden;
        }))
    }
    /// The chosen tab of the project goes to the file; a row without a terminal clears it.
    pub fn persist_tab(&mut self) -> bool {
        let Some(dir) = self.selected_dir() else { return false };
        let tab = selected_tab_session(&self.model, &self.state);
        self.write(|s| s.update(|w| match tab {
            Some(session) => { w.selected_tab.insert(dir, session); }
            None => { w.selected_tab.remove(&dir); }
        }))
    }
    /// At the first load: the project of the last run, when it is still there; its tab is waited for.
    pub fn restored_project(&mut self) -> Option<u64> {
        let state = self.link.store.as_ref()?.state();
        let dir = state.selected_project.clone()?;
        let id = self.model.projects.iter().find(|p| p.dir == dir)?.id;
        self.link.want = state.selected_tab.get(&dir).map(|session| Want { session: session.clone(), by_owner: false, project_id: None });
        Some(id)
    }
    /// Select the wanted tab when its row exists. `Some(by_owner)` when it did; the caller connects the node.
    pub fn resolve_want(&mut self) -> Option<bool> {
        let want = self.link.want.as_ref()?;
        let row = self.model.sessions.iter().find(|s| s.terminal.as_deref() == Some(want.session.as_str()) || s.card.as_ref().is_some_and(|c| c.session == want.session))?;
        let (row_id, row_project, by_owner, project_id) = (row.id, row.project_id, want.by_owner, want.project_id);
        if by_owner {
            let target = project_id.unwrap_or(row_project);
            if self.state.selected_project != target { self.state.selected_project = target; self.state.tree.scroll.remove(&SESSION_SCROLL); }
        } else if self.state.selected_project != row_project || self.state.selected_session.is_some() {
            // The owner already looks at something else: nothing is taken from him.
            self.link.want = None;
            return None;
        }
        self.state.selected_session = Some(row_id);
        self.link.want = None;
        if by_owner { self.persist_project(); self.persist_tab(); }
        Some(by_owner)
    }
    /// The "+" button. True when something changed on screen. Nothing starts while an earlier launch is unresolved.
    pub fn launch(&mut self) -> bool {
        let Some(project) = self.model.projects.iter().find(|p| p.id == self.state.selected_project) else { return false };
        if project.dir.as_os_str().is_empty() { return false; }
        let (dir, name, project_id) = (project.dir.clone(), project.name.clone(), project.id);
        self.begin(dir, project_id, &name, None, None, None)
    }
    /// "Возобновить" on the card of the selected dead tab: the same launch as "+", with the tab's name and its conversation.
    pub fn resume_tab(&mut self) -> bool {
        let Some(card) = selected_card(&self.model, &self.state).filter(|c| c.can_resume) else { return false };
        let Some(dead) = self.link.dead.iter().find(|d| d.tab.session == card.session) else { return false };
        let (dir, name, id, session) = (dead.tab.project.clone(), dead.tab.launch_name.clone(), dead.resume_id(), dead.tab.session.clone());
        let Some(project_id) = self.model.projects.iter().find(|p| p.dir == dir).map(|p| p.id) else { return false };
        self.begin(dir, project_id, "", Some(name), id, Some(session))
    }
    /// "Убрать" on the card of the selected dead tab: the tab leaves the file, the row and the card go, the project summary shows.
    pub fn drop_tab(&mut self) -> bool {
        let Some(session) = selected_card(&self.model, &self.state).map(|c| c.session.clone()) else { return false };
        self.write(|s| s.remove_tab(&session));
        self.link.dead.retain(|d| d.tab.session != session);
        self.state.selected_session = None;
        self.reinject_dead();
        self.persist_tab();
        true
    }
    /// Start a session: from "+" (`launch_name` is counted from the project's name) or to resume a dead tab.
    pub(super) fn begin(&mut self, dir: PathBuf, project_id: u64, project_name: &str, launch_name: Option<String>, resume: Option<String>, replaces: Option<String>) -> bool {
        self.begin_program(vec![self.settings.claude_bin.clone()], dir, project_id, project_name, launch_name, resume, replaces)
    }
    /// The same start with another program in the terminal (the "Attach" of a background row runs `claude attach <job>`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn begin_program(&mut self, program: Vec<String>, dir: PathBuf, project_id: u64, project_name: &str, launch_name: Option<String>, resume: Option<String>, replaces: Option<String>) -> bool {
        self.launch_program(program, dir, project_id, project_name, launch_name, resume, replaces, false, None)
    }
    /// The start itself. `fork`: `resume` is the conversation to branch from (`--fork-session`): a new conversation, so the
    /// launch name goes to Claude Code and the tab does not take the old conversation's id. `prompt`: the first message of a
    /// resumed conversation (the reader's composer); it is not used without `resume`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn launch_program(&mut self, program: Vec<String>, dir: PathBuf, project_id: u64, project_name: &str, launch_name: Option<String>, resume: Option<String>, replaces: Option<String>, fork: bool, prompt: Option<String>) -> bool {
        if self.link.waiting.is_some() || self.link.store.is_none() { return false; }
        self.link.notes.launch = None;
        let is_claude = program.first().is_some_and(|p| rustam_client::launch::is_claude(p));
        // The trust of a folder is Claude Code's own setting: another program does not need it.
        if is_claude && let Err(error) = (self.link.hooks.trust)(&dir) { self.link.notes.launch = Some(format!("доверие к папке {} не записано: {error}", dir.display())); }
        let launch_name = match launch_name {
            Some(name) => name,
            None => {
                let Some(store) = self.link.store.as_mut() else { return false };
                match store.next_launch_name(project_name) {
                    Ok(launch_name) => launch_name,
                    Err(error) => {
                        let n = store.state().name_counters.get(project_name).copied().unwrap_or(1);
                        self.link.notes.write = Some(format!("файл состояния не записан: {error}"));
                        format!("{project_name}-r{n}")
                    }
                }
            }
        };
        let (cols, rows, cell_w, cell_h) = self.link.size.unwrap_or(DEFAULT_SIZE);
        let plugin_dirs = if is_claude { (self.link.hooks.plugin)().into_iter().collect() } else { Vec::new() };
        let fullscreen = is_claude && self.settings.fullscreen;
        let request = SessionRequest { program: program.clone(), project_dir: dir.clone(), launch_name: launch_name.clone(), cols, rows, cell_w, cell_h,
            colors: crate::term::palette::hello_colors(), plugin_dirs, fullscreen, resume: resume.clone(), fork, prompt };
        // The call to the session bus waits for systemd's answer (milliseconds) with the window's loop stopped.
        match (self.link.hooks.start)(request) {
            Ok(PendingSession { id, job }) => { self.link.waiting = Some(Waiting { id, job, dir, launch_name, project_id, program, resume: resume.filter(|_| !fork), replaces }); self.state.launching = true; }
            Err(error) => self.link.notes.launch = Some(format!("запуск сессии не удался: {error}")),
        }
        self.refresh_note();
        true
    }
    /// The news of one batch from the session units, in the order the window must take it: the file and the dead list
    /// first (a session may come and go inside one batch), then the model they were built from, then the selection.
    pub fn session_news(&mut self, model: Option<Model>, events: Vec<SessionEvent>, cx: &mut Cx) {
        let before = self.state.note.clone();
        let absorbed: Vec<Absorbed> = events.iter().map(|e| self.absorb(e)).collect();
        match model {
            Some(model) => { self.apply_model(model, cx); }
            None if absorbed.iter().any(|a| a.changed) => {
                let mut model = self.model.clone();
                model.sessions.retain(|s| s.card.is_none());
                self.apply_model(model, cx);
            }
            None => {}
        }
        for a in absorbed { self.settle(a, cx, &before); }
    }
    /// One piece of news on its own (the model is the one already shown).
    #[cfg(test)]
    pub fn session_event(&mut self, event: SessionEvent, cx: &mut Cx) { self.session_news(None, vec![event], cx); }
    /// State changes: no model, no selection, no drawing.
    fn absorb(&mut self, event: &SessionEvent) -> Absorbed {
        let mut out = Absorbed::default();
        match event {
            SessionEvent::Added(id, welcome) => {
                out.changed |= self.bar_state(id, welcome.state.as_ref());
                let before = self.link.dead.len();
                self.link.dead.retain(|d| d.tab.session != *id);
                out.changed |= self.link.dead.len() != before;
                if let Some(waiting) = self.link.waiting.take_if(|w| w.id == *id) {
                    self.state.launching = false;
                    let tab = Tab { session: id.clone(), project: waiting.dir, launch_name: waiting.launch_name, program: waiting.program.join(" "), claude_session_id: welcome.claude_session_id.clone().or(waiting.resume) };
                    if let Some(old) = &waiting.replaces {
                        self.write(|s| s.remove_tab(old));
                        self.link.dead.retain(|d| d.tab.session != *old);
                    }
                    self.write(|s| s.put_tab(tab));
                    self.link.want = Some(Want { session: id.clone(), by_owner: true, project_id: Some(waiting.project_id) });
                    out.changed = true; out.came_up = true;
                }
            }
            SessionEvent::Changed(id, info) => {
                out.changed |= self.bar_state(id, info.program_state.as_ref());
                let known = self.link.store.as_ref().and_then(|s| s.state().tabs.iter().find(|t| t.session == *id)).cloned();
                if let (Some(tab), Some(claude)) = (known, info.claude_session_id.clone())
                    && tab.claude_session_id.as_deref() != Some(claude.as_str()) {
                    self.write(|s| s.put_tab(Tab { claude_session_id: Some(claude), ..tab }));
                }
            }
            SessionEvent::StartFailed(job) => {
                if self.link.waiting.take_if(|w| w.job == *job).is_some() {
                    self.state.launching = false;
                    self.link.notes.launch = Some(format!("запуск сессии не удался: {}", StartError::JobFailed));
                    self.refresh_note();
                    out.changed = true; out.failed = true;
                }
            }
            // The row goes away with the model; a tab of the file becomes a dead one, with what the journal knows of it.
            SessionEvent::Alive(id, alive) => out.changed |= self.bar_alive(id, alive.clone()),
            SessionEvent::Removed(id, _) => {
                self.state.bars.forget(id);
                let tab = self.link.store.as_ref().and_then(|s| s.state().tabs.iter().find(|t| t.session == *id)).cloned();
                if let Some(tab) = tab.filter(|t| self.link.dead.iter().all(|d| d.tab.session != t.session)) {
                    let record = (self.link.hooks.journal)(id);
                    self.link.dead.push(Dead { tab, record });
                    out.changed = true;
                }
            }
            SessionEvent::Bell(_) | SessionEvent::NewerPeer(_) => {}
        }
        out
    }
    /// After the model: a launch that came up selects its row.
    fn settle(&mut self, absorbed: Absorbed, cx: &mut Cx, note_before: &Option<String>) {
        if absorbed.failed { self.reader_start_failed(cx); }
        if absorbed.came_up {
            // The message of the composer is on its way into the new session: the field is empty now.
            self.reader.compose_done();
            self.reinject_dead();
            if let Some(by_owner) = self.resolve_want() { self.sync_pane(by_owner); }
        }
        if absorbed.changed || self.state.note != *note_before { self.rebuild(cx); }
    }
}
