//! What the window owns besides the picture: its state file, the launch of a session from "+", and the tab it
//! returns to at the start. The session units own the sessions; the file keeps only what the window chose.
//!
//! Who owns what:
//! - the state file: `Store` (one owner). A change goes into its memory and sets the window's one save time,
//!   `SAVE_DELAY` after the last change (each change moves it: a run of resizes writes once). The time is a one-shot
//!   of the window's shared exact-time slot; when it comes, or when the window closes, what the memory has and the
//!   file has not is written (`flush_state`);
//! - the order of the tabs: `Tab::position` in the file. The rows of tabs (live terminals, dead cards, readers of dead
//!   tabs) are put in that order every time the model is shown (`inject_dead`);
//! - "waiting for my own session": `Link::waiting`, set when a launch is accepted, cleared by that session's
//!   `Added` or by `StartFailed` of its job;
//! - the selection: `ViewState` (the owner's choice) plus `Link::want` (a tab to select when its row appears);
//! - the dead tabs: `Link::dead`, the only list of them. A tab of the file is dead when no unit answers for it at the
//!   start, or when its session is `Removed` while the window runs; `Added` of the same id makes it live again.
//!   Their rows and cards are made from this list (`inject_dead`) every time the model is shown, so the model that
//!   comes from the data never has to know about them. A dead tab whose conversation the store has (its transcript
//!   file was found) gets no card: the stored row of that conversation stands for it and opens the reader.
use std::collections::{BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use rustam_client::journal::SessionRecord;
use rustam_client::launch::{PendingSession, SessionRequest, StartError};
use rustam_client::sessions::SessionEvent;
use rustam_proto::{ProgramState, Resize, frame::Message};
use rustam_state::{Store, Tab, TabKind, WindowState, split_tabs};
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
/// How long after the last change the state file is written (the old hub's `schedule_save`: 500 ms, moved by each change).
pub const SAVE_DELAY: Duration = Duration::from_millis(500);
/// The smallest window the window itself allows (`set_min_size` of `wl/window.rs`).
const MIN_WINDOW: [u32; 2] = [640, 400];

/// The calls to the outside world, replaceable in tests.
pub struct Hooks { pub plugin: PluginFn, pub start: StartFn, pub trust: TrustFn, pub journal: JournalFn, pub send: Option<SendFn>, pub stop: StopFn, pub spawn: SpawnFn, pub reference: super::conversation::ReferenceFn, pub focus: FocusFn, pub pick: super::picker::PickFn }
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
            pick: Box::new(super::picker::portal_pick),
            spawn: Box::new(|handle, command| match handle { Some(handle) => rustam_data::sys::proc::spawn_detached(handle, command), None => Err(io::Error::other("the window is not attached to its loop")) }) }
    }
}

/// A session started from this window that has not shown up yet.
/// `replaces`: the dead tabs of the same conversation, which leave the file when this one is up (the old hub's "replaced").
struct Waiting { id: String, job: u32, dir: PathBuf, launch_name: String, project_id: u64, program: Vec<String>, resume: Option<String>, replaces: Vec<String>, kind: TabKind }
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
    /// When the changes in the state's memory are to be written; `None`: nothing waits.
    save_due: Option<Instant>,
    /// The last size of the window that was neither maximized nor fullscreen (the first one is the start's own).
    size_seen: Option<[u32; 2]>,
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
/// The stored row of a conversation in a project, when the store has its transcript: what the reader of the work area reads.
fn reader_row<'a>(model: &'a Model, project_id: u64, conversation: &str) -> Option<&'a SessionRow> {
    model.sessions.iter().find(|s| s.project_id == project_id && s.terminal.is_none() && s.card.is_none() && s.transcript.is_some() && s.claude.as_deref() == Some(conversation))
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
    /// The rows and cards of the dead tabs go into a model that came from the data (and replace the ones it had), and the
    /// rows of the tabs take the order of the file. A dead tab whose conversation the store has comes back as that
    /// conversation's reader (the old hub's restored tab); without a transcript it is a card.
    pub fn inject_dead(&self, model: &mut Model) {
        model.sessions.retain(|s| s.card.is_none());
        if model.loading { return; }
        for dead in &self.link.dead {
            let Some(project) = model.projects.iter().find(|p| p.dir == dead.tab.project) else { continue };
            if model.sessions.iter().any(|s| s.terminal.as_deref() == Some(dead.tab.session.as_str())) { continue; }
            if dead.resume_id().is_some_and(|c| reader_row(model, project.id, &c).is_some()) { continue; }
            model.sessions.push(SessionRow { id: stable_id(&dead.tab.session), project_id: project.id, name: dead.tab.launch_name.clone(), subtitle: "завершена".into(),
                live: true, status: Status::Gone, time: String::new(), terminal: None, card: Some(dead.card()), own: None, transcript: None, claude: None, foreign_pid: None });
        }
        self.order_tabs(model);
    }
    /// Within each project the rows of tabs come first, by their place in the file (then by their order in the file); the
    /// other rows keep the order the data gave them, after the tabs.
    fn order_tabs(&self, model: &mut Model) {
        let Some(store) = &self.link.store else { return };
        let place: HashMap<&str, (u32, usize)> = store.state().tabs.iter().enumerate().map(|(i, t)| (t.session.as_str(), (t.position, i))).collect();
        let mut reader_place: HashMap<(u64, String), (u32, usize)> = HashMap::new();
        for dead in &self.link.dead {
            let (Some(conversation), Some(&at)) = (dead.resume_id(), place.get(dead.tab.session.as_str())) else { continue };
            let Some(project) = model.projects.iter().find(|p| p.dir == dead.tab.project) else { continue };
            let slot = reader_place.entry((project.id, conversation)).or_insert(at);
            *slot = (*slot).min(at);
        }
        let rank: HashMap<u64, usize> = model.projects.iter().enumerate().map(|(i, p)| (p.id, i)).collect();
        let mut keyed: Vec<((usize, u8, u32, usize), SessionRow)> = std::mem::take(&mut model.sessions).into_iter().enumerate().map(|(i, row)| {
            let own = row.terminal.as_deref().or(row.card.as_ref().map(|c| c.session.as_str())).and_then(|s| place.get(s).copied());
            let read = || (row.terminal.is_none() && row.card.is_none() && row.transcript.is_some()).then_some(row.claude.as_ref()).flatten()
                .and_then(|c| reader_place.get(&(row.project_id, c.clone())).copied());
            let project = rank.get(&row.project_id).copied().unwrap_or(usize::MAX);
            let key = match own.or_else(read) { Some((position, index)) => (project, 0, position, index), None => (project, 1, 0, i) };
            (key, row)
        }).collect();
        keyed.sort_by_key(|(key, _)| *key);
        model.sessions = keyed.into_iter().map(|(_, row)| row).collect();
    }
    /// The row that stands for a tab of the file now: its terminal's, its card's, or the reader of a dead tab's conversation.
    fn tab_row(&self, session: &str) -> Option<&SessionRow> {
        let own = self.model.sessions.iter().find(|s| s.terminal.as_deref() == Some(session) || s.card.as_ref().is_some_and(|c| c.session == session));
        own.or_else(|| {
            let dead = self.link.dead.iter().find(|d| d.tab.session == session)?;
            let project = self.model.projects.iter().find(|p| p.dir == dead.tab.project)?.id;
            reader_row(&self.model, project, &dead.resume_id()?)
        })
    }
    /// The tab that the selected row stands for: its terminal's session, the dead session of its card, or the dead tab
    /// (the first by place) whose conversation the selected reader reads.
    fn selected_tab_session(&self) -> Option<String> {
        if let Some(session) = selected_terminal(&self.model, &self.state).map(str::to_string).or_else(|| selected_card(&self.model, &self.state).map(|c| c.session.clone())) { return Some(session); }
        let id = self.state.selected_session?;
        let row = self.model.sessions.iter().find(|s| s.id == id && s.project_id == self.state.selected_project)?;
        let conversation = row.claude.as_deref().filter(|_| row.transcript.is_some())?;
        let place = |session: &str| self.link.store.as_ref().and_then(|s| s.state().tabs.iter().position(|t| t.session == session).map(|i| (s.state().tabs[i].position, i)));
        self.link.dead.iter().filter(|d| d.resume_id().as_deref() == Some(conversation)).min_by_key(|d| place(&d.tab.session)).map(|d| d.tab.session.clone())
    }
    /// The tab where this conversation runs now: a row with a terminal that continues it.
    fn live_tab_of(&self, conversation: &str) -> Option<String> {
        let in_file = |session: &str| self.link.store.as_ref().is_some_and(|s| s.state().tabs.iter().any(|t| t.session == session && t.claude_session_id.as_deref() == Some(conversation)));
        self.model.sessions.iter().filter_map(|r| r.terminal.as_deref().map(|t| (r, t)))
            .find(|(r, t)| r.claude.as_deref() == Some(conversation) || in_file(t)).map(|(_, t)| t.to_string())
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
    /// A change of the state: into the memory at once, into the file at the save time (`SAVE_DELAY` after the last
    /// change). True when the state changed.
    fn write(&mut self, change: impl FnOnce(&mut WindowState)) -> bool {
        let Some(store) = self.link.store.as_mut() else { return false };
        let changed = store.change(change);
        if changed { self.link.save_due = Some(Instant::now() + SAVE_DELAY); }
        changed
    }
    /// The save time came, or the window closes: what the memory has and the file has not is written now. True when the
    /// file was written. A failed write keeps the change in memory and says so in the note; the next change tries again.
    pub fn flush_state(&mut self) -> bool {
        self.link.save_due = None;
        let Some(store) = self.link.store.as_mut() else { return false };
        match store.flush() {
            Ok(written) => { self.link.notes.write = None; self.refresh_note(); written }
            Err(error) => { self.link.notes.write = Some(format!("файл состояния не записан: {error}")); self.refresh_note(); false }
        }
    }
    /// The save time, when one waits.
    #[cfg(test)]
    pub(super) fn save_due(&self) -> Option<Instant> { self.link.save_due }
    /// The loop is asked for the save time (asking again for the same time costs nothing: the slot keeps the earliest).
    pub(super) fn ask_save_time(&self, cx: &mut Cx) {
        if let Some(due) = self.link.save_due { cx.request_timer_at(due); }
    }
    /// The window's exact time came: the file is written when the save time is among what came. True when the note changed.
    pub(super) fn save_timer(&mut self, now: Instant) -> bool {
        if !self.link.save_due.is_some_and(|due| due <= now) { return false; }
        let before = self.state.note.clone();
        self.flush_state();
        self.state.note != before
    }
    /// The size of the window while it is neither maximized nor fullscreen (logical points). The first one is the size the
    /// window started with; a later different one is the owner's resize and goes to the file at the next save time.
    pub fn window_size(&mut self, width: u32, height: u32) {
        let size = [width, height];
        if self.link.size_seen.replace(size).is_none_or(|seen| seen == size) { return; }
        self.write(|w| w.window_size = Some(size));
    }
    /// The size the window starts with: the one the owner left (not below the window's minimum); `None`: the default.
    pub fn saved_window_size(&self) -> Option<(u32, u32)> {
        let [w, h] = self.link.store.as_ref()?.state().window_size?;
        Some((w.max(MIN_WINDOW[0]), h.max(MIN_WINDOW[1])))
    }
    pub(super) fn selected_dir(&self) -> Option<PathBuf> {
        self.model.projects.iter().find(|p| p.id == self.state.selected_project).map(|p| p.dir.clone()).filter(|d| !d.as_os_str().is_empty())
    }
    /// The chosen project goes to the file; true when the file was written.
    pub fn persist_project(&mut self) -> bool {
        let Some(dir) = self.selected_dir() else { return false };
        self.write(|w| w.selected_project = Some(dir))
    }
    pub fn persist_collapsed(&mut self) -> bool {
        let collapsed = self.state.collapsed;
        self.write(|w| w.collapsed = collapsed)
    }
    /// The widths, the folds and the hidden panel go to the file (once per finished change: a button, F9, the end of a drag).
    pub fn persist_columns(&mut self) -> bool {
        let (p, s, hidden) = (self.state.projects_column(), self.state.sessions_column(), self.state.projects_hidden);
        self.write(|w| {
            w.project_width = p.width; w.project_folded = p.folded;
            w.session_width = s.width; w.session_folded = s.folded;
            w.projects_hidden = hidden;
        })
    }
    /// The chosen tab of the project and whether the project's overview is shown go to the file. The overview keeps the
    /// project's tab (as the old hub keeps `selected` beside `overview_active`); a row that is no tab clears it.
    pub fn persist_tab(&mut self) -> bool {
        let Some(dir) = self.selected_dir() else { return false };
        let overview = self.state.selected_session.is_none();
        let tab = self.selected_tab_session();
        self.write(|w| {
            w.overview_active = overview;
            match tab {
                Some(session) => { w.selected_tab.insert(dir, session); }
                None if overview => {}
                None => { w.selected_tab.remove(&dir); }
            }
        })
    }
    /// At the first load: the project of the last run, when it is still there; its tab is waited for, unless the
    /// overview was shown.
    pub fn restored_project(&mut self) -> Option<u64> {
        let state = self.link.store.as_ref()?.state();
        let dir = state.selected_project.clone()?;
        let id = self.model.projects.iter().find(|p| p.dir == dir)?.id;
        self.link.want = state.selected_tab.get(&dir).filter(|_| !state.overview_active).map(|session| Want { session: session.clone(), by_owner: false, project_id: None });
        Some(id)
    }
    /// Select the wanted tab when its row exists. `Some(by_owner)` when it did; the caller connects the node.
    pub fn resolve_want(&mut self) -> Option<bool> {
        let want = self.link.want.as_ref()?;
        let row = self.tab_row(&want.session)?;
        let (row_id, row_project, by_owner, project_id) = (row.id, row.project_id, want.by_owner, want.project_id);
        if by_owner {
            let target = project_id.unwrap_or(row_project);
            if self.state.selected_project != target { self.state.selected_project = target; self.state.delegates_open = false; self.state.tree.scroll.remove(&SESSION_SCROLL); }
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
        self.write(|w| w.remove_tab(&session));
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
    ///
    /// Every start goes through here (the "+" button, the menu's Resume and Fork, `--open-resume`, the reader's Send, the
    /// card's "Возобновить"), so here is where a conversation is not opened twice (the old hub's dedupe, not for Fork):
    /// when a tab runs it, that tab is selected and nothing starts; its dead tabs are replaced by the new one once it is up.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn launch_program(&mut self, program: Vec<String>, dir: PathBuf, project_id: u64, project_name: &str, launch_name: Option<String>, resume: Option<String>, replaces: Option<String>, fork: bool, prompt: Option<String>) -> bool {
        let mut replaces: Vec<String> = replaces.into_iter().collect();
        if let Some(conversation) = resume.as_deref().filter(|_| !fork) {
            if let Some(session) = self.live_tab_of(conversation) {
                self.link.want = Some(Want { session, by_owner: true, project_id: None });
                if let Some(by_owner) = self.resolve_want() { self.sync_pane(by_owner); }
                return true;
            }
            for dead in self.link.dead.iter().filter(|d| d.resume_id().as_deref() == Some(conversation)) {
                if !replaces.contains(&dead.tab.session) { replaces.push(dead.tab.session.clone()); }
            }
        }
        if self.link.waiting.is_some() || self.link.store.is_none() { return false; }
        self.link.notes.launch = None;
        let is_claude = program.first().is_some_and(|p| rustam_client::launch::is_claude(p));
        // The trust of a folder is Claude Code's own setting: another program does not need it.
        if is_claude && let Err(error) = (self.link.hooks.trust)(&dir) { self.link.notes.launch = Some(format!("доверие к папке {} не записано: {error}", dir.display())); }
        let launch_name = match launch_name {
            Some(name) => name,
            None => {
                let mut name = String::new();
                self.write(|w| name = w.next_launch_name(project_name));
                name
            }
        };
        let kind = if fork { TabKind::Fork } else if resume.is_some() { TabKind::Resume } else if program.get(1).is_some_and(|a| a == "attach") { TabKind::Attach } else { TabKind::New };
        let (cols, rows, cell_w, cell_h) = self.link.size.unwrap_or(DEFAULT_SIZE);
        let plugin_dirs = if is_claude { (self.link.hooks.plugin)().into_iter().collect() } else { Vec::new() };
        let fullscreen = is_claude && self.settings.fullscreen;
        let request = SessionRequest { program: program.clone(), project_dir: dir.clone(), launch_name: launch_name.clone(), cols, rows, cell_w, cell_h,
            colors: crate::term::palette::hello_colors(), plugin_dirs, fullscreen, resume: resume.clone(), fork, prompt };
        // The call to the session bus waits for systemd's answer (milliseconds) with the window's loop stopped.
        match (self.link.hooks.start)(request) {
            Ok(PendingSession { id, job }) => { self.link.waiting = Some(Waiting { id, job, dir, launch_name, project_id, program, resume: resume.filter(|_| !fork), replaces, kind }); self.state.launching = true; }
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
        // The sessions' answers to the texts this window asked them to paste: a message each (`conversation.rs`).
        for event in events { if let SessionEvent::Pasted(id, answer) = event { self.paste_answered(&id, answer, cx); } }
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
                    let tab = Tab { session: id.clone(), project: waiting.dir, launch_name: waiting.launch_name, program: waiting.program.join(" "), claude_session_id: welcome.claude_session_id.clone().or(waiting.resume), kind: waiting.kind, position: 0 };
                    for old in &waiting.replaces {
                        self.write(|w| w.remove_tab(old));
                        self.link.dead.retain(|d| d.tab.session != *old);
                    }
                    // A new tab takes the place after the last one (`put_tab`), as the old hub appends its page.
                    self.write(|w| w.put_tab(tab));
                    self.link.want = Some(Want { session: id.clone(), by_owner: true, project_id: Some(waiting.project_id) });
                    out.changed = true; out.came_up = true;
                }
            }
            SessionEvent::Changed(id, info) => {
                out.changed |= self.bar_state(id, info.program_state.as_ref());
                let known = self.link.store.as_ref().and_then(|s| s.state().tabs.iter().find(|t| t.session == *id)).cloned();
                if let (Some(tab), Some(claude)) = (known, info.claude_session_id.clone())
                    && tab.claude_session_id.as_deref() != Some(claude.as_str()) {
                    self.write(|w| w.put_tab(Tab { claude_session_id: Some(claude), ..tab }));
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
            SessionEvent::Bell(_) | SessionEvent::NewerPeer(_) | SessionEvent::Pasted(..) => {}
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;
    use crate::app::{Content, Size};
    use crate::ui::model::ProjectRow;
    use rustam_proto::{Agents, Welcome};

    const P: &str = "/w/p";
    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rustam-u-s1-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    fn project() -> ProjectRow {
        ProjectRow { id: stable_id(P), name: "p".into(), path: P.into(), dir: P.into(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(),
            pinned: false, archived: false, status: Status::Gone, time: String::new(), icon: None }
    }
    /// A live rustam session's row that continues `claude`.
    fn live_row(session: &str, claude: &str) -> SessionRow {
        SessionRow { id: stable_id(session), project_id: stable_id(P), name: session.into(), subtitle: String::new(), live: true, status: Status::Idle, time: String::new(),
            terminal: Some(session.into()), card: None, own: None, claude: Some(claude.into()), transcript: None, foreign_pid: None }
    }
    /// A stored conversation's row, its transcript a file the test made.
    fn stored_row(claude: &str, files: &Path) -> SessionRow {
        let file = files.join(format!("{claude}.jsonl"));
        std::fs::write(&file, "{}\n").unwrap();
        SessionRow { id: stable_id(claude), project_id: stable_id(P), name: claude.into(), subtitle: String::new(), live: false, status: Status::Gone, time: String::new(),
            terminal: None, card: None, own: None, claude: Some(claude.into()), transcript: Some(file), foreign_pid: None }
    }
    fn tab(session: &str, claude: &str, kind: TabKind, position: u32) -> Tab {
        Tab { session: session.into(), project: P.into(), launch_name: format!("{session}-name"), program: "claude".into(), claude_session_id: Some(claude.into()), kind, position }
    }
    type Starts = Rc<RefCell<Vec<SessionRequest>>>;
    /// A window over a file that holds four tabs (one live, three dead) and a model of one project: the live tab's row
    /// and the stored conversations `c-a`, `c-b`, `c-z`. Starts are recorded and answered `n1`, `n2`…
    fn window(name: &str, change: impl FnOnce(&mut WindowState)) -> (Ui, Cx, Starts, PathBuf) {
        let d = dir(name);
        let path = d.join("window.json");
        let _ = std::fs::remove_file(&path);
        let (mut store, _) = Store::open(path.clone());
        store.update(|w| {
            // the file's order is not the places' order
            w.tabs = vec![tab("t-live", "c-live", TabKind::New, 2), tab("t-card", "c-x", TabKind::Resume, 1), tab("t-read", "c-a", TabKind::Resume, 0), tab("t-reader", "c-b", TabKind::Reader, 3)];
            w.selected_project = Some(P.into());
            change(w);
        }).unwrap();
        let mut ui = Ui::new(Model::loading(), Arc::default(), Arc::default(), Vec::new());
        let starts: Starts = Rc::default();
        let log = starts.clone();
        ui.link.hooks.journal = Box::new(|_| Ok(None));
        ui.link.hooks.plugin = Box::new(|| None);
        ui.link.hooks.trust = Box::new(|_| Ok(true));
        ui.link.hooks.start = Box::new(move |request| { log.borrow_mut().push(request); let n = log.borrow().len(); Ok(PendingSession { id: format!("n{n}"), job: n as u32 }) });
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        ui.open_state(path.clone());
        ui.sessions_up(Some(vec!["t-live".into()]));
        let model = Model { projects: vec![project()], sessions: vec![live_row("t-live", "c-live"), stored_row("c-z", &d), stored_row("c-b", &d), stored_row("c-a", &d)], ..Model::default() };
        ui.apply_model(model, &mut cx);
        (ui, cx, starts, path)
    }
    fn names(ui: &Ui) -> Vec<String> { ui.model.sessions.iter().map(|s| s.name.clone()).collect() }
    fn welcome() -> Welcome {
        Welcome { proto: 1, id: None, program_pid: Some(7), program_name: Some("claude".into()), cwd: Some(P.into()), title: None, state: None,
            claude_session_id: None, agents: Agents::default(), stream_status: None, cols: None, rows: None }
    }
    fn saved(path: &Path) -> WindowState { Store::open(path.to_path_buf()).0.state().clone() }

    #[test]
    fn tabs_come_back_in_their_places_a_dead_one_with_a_transcript_as_its_reader_without_one_as_a_card() {
        let (ui, _, _, _) = window("restore", |w| { w.selected_tab.insert(P.into(), "t-read".into()); });
        assert_eq!(names(&ui), ["c-a", "t-card-name", "t-live", "c-b", "c-z"], "places 0..3, then the rows that are no tabs");
        let cards: Vec<_> = ui.model.sessions.iter().filter_map(|s| s.card.as_ref()).map(|c| c.session.as_str()).collect();
        assert_eq!(cards, ["t-card"], "only the dead tab without a transcript is a card");
        assert_eq!(ui.state.selected_session, Some(stable_id("c-a")), "the chosen tab came back as the reader of its conversation");
        assert!(super::super::view::selected_reader(&ui.model, &ui.state).is_some_and(|(_, p)| p.is_file()));
        assert_eq!(ui.tab_row("t-reader").map(|r| r.id), Some(stable_id("c-b")), "a tab opened only to read is the reader again");
    }
    #[test]
    fn the_overview_comes_back_and_is_written_with_the_tab_kept() {
        let (mut ui, mut cx, _, path) = window("overview", |w| { w.selected_tab.insert(P.into(), "t-live".into()); w.overview_active = true; });
        assert_eq!(ui.state.selected_session, None, "the overview was shown: no tab is taken");
        ui.state.selected_session = Some(stable_id("c-b"));
        assert!(ui.persist_tab());
        ui.flush_state();
        assert_eq!((saved(&path).overview_active, saved(&path).selected_tab.get(Path::new(P)).cloned()), (false, Some("t-reader".into())), "the reader of a dead tab is that tab");
        ui.state.selected_session = None;
        ui.persist_tab();
        ui.close();
        assert_eq!((saved(&path).overview_active, saved(&path).selected_tab.get(Path::new(P)).cloned()), (true, Some("t-reader".into())));
        let mut next = Ui::new(Model::loading(), Arc::default(), Arc::default(), Vec::new());
        next.open_state(path);
        next.apply_model(Model { projects: vec![project()], ..Model::default() }, &mut cx);
        assert_eq!(next.state.selected_session, None);
    }
    #[test]
    fn resume_of_an_open_conversation_selects_its_tab_a_dead_one_is_replaced_and_fork_always_starts() {
        let (mut ui, mut cx, starts, path) = window("dedupe", |_| {});
        ui.state.selected_session = Some(stable_id("c-z"));
        assert!(ui.begin(P.into(), stable_id(P), "p", None, Some("c-live".into()), None));
        assert!(starts.borrow().is_empty() && !ui.link.is_waiting(), "the running conversation starts nothing");
        assert_eq!(ui.state.selected_session, Some(stable_id("t-live")));
        // the reader's Send of the conversation of the dead tab `t-read`: the new tab takes its file entry's place in the list
        assert!(ui.launch_program(vec!["claude".into()], P.into(), stable_id(P), "p", None, Some("c-a".into()), None, false, Some("go on".into())));
        assert_eq!(starts.borrow().len(), 1);
        assert_eq!(ui.link.waiting.as_ref().map(|w| w.replaces.clone()), Some(vec!["t-read".to_string()]));
        ui.session_news(None, vec![SessionEvent::Added("n1".into(), welcome())], &mut cx);
        ui.flush_state();
        let file = saved(&path);
        assert!(file.tabs.iter().all(|t| t.session != "t-read"), "the dead tab is replaced");
        let new = file.tabs.iter().find(|t| t.session == "n1").unwrap();
        assert_eq!((new.kind, new.position, new.claude_session_id.as_deref()), (TabKind::Resume, 4, Some("c-a")));
        assert!(ui.link.dead_sessions().iter().all(|s| *s != "t-read"));
        // Fork of the running conversation: a new conversation, so it starts
        ui.fork_conversation(stable_id("t-live"));
        assert_eq!(starts.borrow().len(), 2);
        assert!(starts.borrow()[1].fork);
    }
    #[test]
    fn a_run_of_resizes_is_written_once_after_the_delay_a_close_writes_at_once_and_the_start_takes_the_size() {
        let (mut ui, mut cx, _, path) = window("size", |_| {});
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();
        ui.floating_size(Size { w: 1405, h: 942 }, &mut cx);
        assert!(ui.save_due().is_none(), "the size the window started with is not a change");
        let t0 = Instant::now();
        for (w, h) in [(1300, 900), (1200, 850), (1100, 700)] { ui.floating_size(Size { w, h }, &mut cx); }
        let due = ui.save_due().expect("one save time");
        assert!(due >= t0 + SAVE_DELAY && cx.take_timer().is_some_and(|at| at <= due), "the loop is asked for it");
        ui.timer(t0, &mut cx);
        assert_eq!(saved(&path).window_size, None, "not before the time");
        ui.timer(due, &mut cx);
        assert_eq!(saved(&path).window_size, Some([1100, 700]));
        assert!(ui.save_due().is_none() && !ui.flush_state(), "written once: nothing is left");
        assert_ne!(std::fs::metadata(&path).unwrap().modified().unwrap(), before);
        ui.floating_size(Size { w: 1000, h: 600 }, &mut cx);
        ui.close();
        assert_eq!(saved(&path).window_size, Some([1000, 600]), "the close does not wait for the time");
        let mut next = Ui::new(Model::loading(), Arc::default(), Arc::default(), Vec::new());
        next.open_state(path.clone());
        assert_eq!(Content::initial_size(&next), Some(Size { w: 1000, h: 600 }));
        let (mut store, _) = Store::open(path.clone());
        store.update(|w| w.window_size = Some([10, 10])).unwrap();
        next.open_state(path);
        assert_eq!(next.saved_window_size(), Some((640, 400)), "not below the window's minimum");
    }
}
