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
//!   `Added`, or as a failed start by `StartFailed` of its job, its `Removed` (it ended before it came up) or its
//!   `ConnectFailed` (its unit is up and its socket did not take this window);
//! - the selection: `ViewState` (the owner's choice) plus `Link::want` (a tab to select when its row appears);
//! - the dead tabs: `Link::dead`, the only list of them. A tab of the file is dead when no unit answers for it at the
//!   start, or when its session is `Removed` while the window runs; `Added` of the same id makes it live again.
//!   Their rows and cards are made from this list (`inject_dead`) every time the model is shown, so the model that
//!   comes from the data never has to know about them. A dead tab whose conversation the store has (its transcript
//!   file was found) gets no card: the stored row of that conversation stands for it and opens the reader.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use rustam_client::journal::SessionRecord;
use rustam_client::launch::{PendingSession, SessionRequest, StartError};
use rustam_client::sessions::SessionEvent;
use rustam_proto::{End, EndMode, ProgramState, Resize, frame::Message};
use rustam_state::{Store, Tab, TabKind, WindowState, split_tabs};
use super::Ui;
use super::columns::Column;
use super::data::stable_id;
use super::model::{Card, Model, SessionRow, Status};
use super::view::{Held, selected_card, selected_terminal};
use crate::app::Cx;
use crate::wl::Win;
use calloop::LoopHandle;
use crate::i18n::{tr, tr_key, trf};

/// Columns, rows and cell size of a terminal that was never shown.
const DEFAULT_SIZE: (u16, u16, u16, u16) = (138, 53, 10, 20);
/// How long after the last change the state file is written (the old hub's `schedule_save`: 500 ms, moved by each change).
pub const SAVE_DELAY: Duration = Duration::from_millis(500);
/// What the row of a dead tab's reader says under its name (the old hub's reader tab).
pub const READ_ONLY: &str = tr_key("Read-only");
/// The smallest window the window itself allows (`set_min_size` of `wl/window.rs`).
const MIN_WINDOW: [u32; 2] = [crate::wl::MIN_SIZE.0, crate::wl::MIN_SIZE.1];

/// The calls to the outside world, replaceable in tests.
pub struct Hooks { pub plugin: PluginFn, pub start: StartFn, pub journal: JournalFn, pub send: Option<SendFn>, pub stop: StopFn, pub spawn: SpawnFn, pub reference: super::conversation::ReferenceFn, pub focus: FocusFn, pub pick: super::picker::PickFn, pub continued: super::conversation::ContinueFn,
    pub reconnect: Option<ReconnectFn>, pub rename_live: RenameLiveFn,
    /// The memory strip's calls without the window's sessions (tests, the sample): the window answers them at once.
    pub budget_set: BudgetSetFn, pub memory_pause: MemoryPauseFn, pub memory_stop: MemoryStopFn,
    /// What a process holds (`/proc/<pid>/status`), read when the answer to "who is alive" arrives.
    pub process_memory: Box<dyn FnMut(u32) -> Option<(u64, u64)>> }
/// Give the work slice its budget.
pub type BudgetSetFn = Box<dyn FnMut(rustam_proto::unit::MemoryLimits) -> Result<(), String>>;
/// Freeze (`true`) or thaw a unit of the work slice.
pub type MemoryPauseFn = Box<dyn FnMut(&str, bool) -> Result<(), String>>;
/// Stop a unit of the work slice.
pub type MemoryStopFn = Box<dyn FnMut(&str) -> Result<(), String>>;
/// Give a running Claude Code a new name over its messaging socket (`rustam_data::peer`): the socket, the folder of its
/// session records (its key file), its pid and the name. The window's own copy has the name already; Claude Code takes
/// it in its session file, transcript, `/status` and `--resume` list. On a worker: a failure is written to the log, and
/// the name still reaches Claude Code with the next "Resume" (`--name`).
pub type RenameLiveFn = Box<dyn FnMut(PathBuf, PathBuf, u32, String)>;
fn rename_live_on_worker(socket: PathBuf, sessions: PathBuf, pid: u32, name: String) {
    std::thread::spawn(move || {
        let key = rustam_data::peer::key_for(&sessions, pid);
        if let Err(error) = rustam_data::peer::rename_live(&socket, key.as_deref(), &name) { eprintln!("rustam: rename of the running Claude Code {pid}: {error}"); }
    });
}
/// Attach this window's observer to a session once more (one try); `None` uses the window's own session connections (`Data`).
pub type ReconnectFn = Box<dyn FnMut(&str) -> Result<(), String>>;
/// Bring the window of a foreign terminal forward: takes the process and its ancestors (the terminal is one of them).
pub type FocusFn = Box<dyn FnMut(&[u32]) -> Result<(), String>>;
/// The folder of the input-redo plugin when it is there (`plugin_hook`).
/// It compares and writes files, so it runs on a worker (`trust::Trusts::ask`), once per window for the nodes (`redo_for`).
pub type PluginFn = std::sync::Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>;
/// The input-redo plugin of a window. With the right to write (`may_write`): the store's folder with the files as this
/// build has them (`store::mods::input_redo` writes those that differ or are missing, at each ask). Without it: only
/// the folder that is already there (`load::existing_input_redo`); a test window writes nothing.
pub fn plugin_hook(places: &std::sync::Arc<rustam_data::load::Places>, may_write: bool) -> PluginFn {
    let places = places.clone();
    if !may_write { return std::sync::Arc::new(move || rustam_data::load::existing_input_redo(&places.data)); }
    std::sync::Arc::new(move || rustam_data::store::mods::input_redo(&places.data).map_err(|error| eprintln!("rustam: input-redo plugin: {error}")).ok())
}
/// Start a helper program apart from the window (the loop handle is `None` until the window is attached to its loop).
pub type SpawnFn = Box<dyn FnMut(Option<&LoopHandle<'static, Win>>, std::process::Command) -> io::Result<u32>>;
/// Sending to a session; `None` sends through the window's own session connections (`Data`).
pub type SendFn = Box<dyn FnMut(&str, Message) -> Result<(), String>>;
pub type StopFn = Box<dyn FnMut(&str) -> Result<(), String>>;
pub type StartFn = Box<dyn FnMut(SessionRequest) -> Result<PendingSession, StartError>>;
pub type JournalFn = Box<dyn FnMut(&str) -> Result<Option<SessionRecord>, String>>;
impl Default for Hooks {
    fn default() -> Self {
        // The window gives the plugin hook its folders (`Ui::with_places`, `live_data`); a bare `Hooks` has none.
        Self { plugin: std::sync::Arc::new(|| None), start: Box::new(rustam_client::launch::start_session_nowait), journal: Box::new(rustam_client::journal::read_session), send: None, stop: Box::new(rustam_client::units::stop_session),
            reference: Box::new(|_| Err(tr("the window has no data source").into_owned())),
            continued: Box::new(|_| Err(tr("the window has no data source").into_owned())),
            focus: Box::new(rustam_client::focus::activate_window_for),
            pick: Box::new(super::picker::portal_pick),
            reconnect: None,
            rename_live: Box::new(rename_live_on_worker),
            budget_set: Box::new(|_| Ok(())), memory_pause: Box::new(|_, _| Ok(())), memory_stop: Box::new(|_| Ok(())), process_memory: Box::new(rustam_client::memory::process_memory),
            spawn: Box::new(|handle, command| match handle { Some(handle) => rustam_data::sys::proc::spawn_detached(handle, command), None => Err(io::Error::other("the window is not attached to its loop")) }) }
    }
}

/// A session started from this window that has not shown up yet.
/// `replaces`: the dead tabs of the same conversation, which leave the file when this one is up (the old hub's "replaced").
/// `paste`: the text the session's input box gets once it is up ("Continue in new session…", `paste_when_up`).
/// `reader`: the reader row whose composer's message this start carries (its field empties when this start comes up and
/// gets its text back when it fails; another start leaves it alone).
/// `ticket`: the start asked of the client (`Sessions::start`); `session`: systemd's answer to it (`SessionEvent::Started`),
/// `None` while the answer is on its way — the window goes on meanwhile, "+" stays dimmed.
/// `ids`: the ids of the start's three tries (`launch::start_ids`), made at the click; its tab is shown under the first
/// until systemd says which try it took (`shown`).
/// `from`: the project and the row chosen at the click, chosen again when the start fails while its tab is chosen.
struct Waiting { ticket: u64, ids: [String; 3], from: (u64, Option<u64>), session: Option<PendingSession>, dir: PathBuf, launch_name: String, project_id: u64, program: Vec<String>, resume: Option<String>, replaces: Vec<String>, kind: TabKind, paste: Option<String>, reader: Option<u64> }
impl Waiting {
    fn is_session(&self, id: &str) -> bool { self.session.as_ref().is_some_and(|s| s.id == id) }
    fn is_job(&self, job: u32) -> bool { self.session.as_ref().is_some_and(|s| s.job == job) }
    /// The session id the tab of this start stands for now: systemd's answer, else the first try's.
    fn shown(&self) -> &str { self.session.as_ref().map_or(self.ids[0].as_str(), |s| s.id.as_str()) }
    /// The row of the tab of this start, shown from the click until its session is `Added` (the old hub showed its
    /// page at once and started the process behind it): the launch name, working, in the start's project. Its second
    /// line says the start (`data::STARTING`): nothing runs yet, and what the program does comes with its session.
    fn row(&self) -> SessionRow {
        SessionRow { id: stable_id(self.shown()), project_id: self.project_id, name: self.launch_name.clone(), subtitle: super::data::STARTING.into(), live: true, status: Status::Working,
            time: String::new(), terminal: Some(self.shown().to_owned()), card: None, own: None, transcript: None, claude: None, foreign_pid: None }
    }
}
/// A tab of the file without a live session, with what the journal said about it (read once, when it died; `None`
/// while that read is on its way: `SessionEvent::Journal` fills it).
/// `ended`: the session was `Removed` while this window ran (otherwise the tab came back dormant at the start).
/// `font_scale`: the font scale the tab's terminal had when it ended (1 for a tab that came back dormant: nothing kept it).
struct Dead { tab: Tab, record: Option<Result<Option<SessionRecord>, String>>, ended: bool, font_scale: f64 }
impl Dead {
    /// The Claude Code conversation to continue: the last one the journal saw, else the tab's.
    fn resume_id(&self) -> Option<String> {
        let seen = self.record.as_ref().and_then(|r| r.as_ref().ok()).and_then(Option::as_ref).and_then(|r| r.claude_session_id.clone());
        seen.or_else(|| self.tab.claude_session_id.clone())
    }
    fn card(&self, claude_bin: &str) -> Card {
        let tab = &self.tab;
        let mut lines = vec![trf("program: {0}", &[&tab.program]), trf("folder: {0}", &[&tab.project.display()])];
        match &self.record {
            None => lines.push(tr("reading the journal…").into_owned()),
            Some(Ok(Some(r))) => {
                lines.push(match &r.ended {
                    Some((time, reason)) => format!("{}: {}", clock(*time), reason_words(reason, r.state.as_ref())),
                    None => tr("cut off with no end record (a reboot or a crash)").into_owned(),
                });
                if let Some((time, alive)) = &r.alive {
                    let names: Vec<_> = alive.processes.iter().map(|p| p.comm.as_str()).collect();
                    lines.push(if names.is_empty() { trf("last process list, {0}: empty", &[&clock(*time)]) } else { trf("last process list, {0}: {1}", &[&clock(*time), &names.join(", ")]) });
                }
            }
            Some(Ok(None)) => lines.push(tr("no records in the journal").into_owned()),
            Some(Err(error)) => lines.push(trf("no records in the journal (could not read the journal: {0})", &[&error])),
        }
        let id = self.resume_id();
        let screen = match &self.record { Some(Ok(Some(r))) => r.last_screen.as_ref().map(|s| super::model::ScreenRef::new(&tab.session, s).with_font_scale(self.font_scale)), _ => None };
        Card { screen, session: tab.session.clone(), title: tab.launch_name.clone(), lines, can_resume: self.can_resume(claude_bin), no_id: id.is_none(), ended: self.ended,
            tip: format!("{}{}", tab.project.display(), id.map(|id| format!("\n{id}")).unwrap_or_default()) }
    }
    /// A Claude Code tab (`tab_runs_claude`) with a known conversation can be resumed.
    fn can_resume(&self, claude_bin: &str) -> bool { tab_runs_claude(&self.tab.program, claude_bin) && self.resume_id().is_some() }
}
/// Whether the program of a tab (the words joined by spaces, as the file keeps them) is Claude Code: it starts with
/// `claude_bin` of the settings — the program the owner names, under any file name —, or it came from a run outside
/// the window (`rustam-ctl run`), where the file name `claude` decides (`rustam_client::launch::is_claude`).
pub(super) fn tab_runs_claude(program: &str, claude_bin: &str) -> bool {
    program.strip_prefix(claude_bin).is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
        || program.split(' ').next().is_some_and(rustam_client::launch::is_claude)
}
/// The background job a tab's program attaches (`claude attach <job>`, as the file keeps it: the words joined by spaces).
fn attached_job(program: &str) -> Option<&str> {
    let mut words = program.split(' ');
    words.next();
    words.next().filter(|w| *w == "attach").and_then(|_| words.next())
}
/// The toast of a launch's daemon that did not start: what did not start, that the session runs all the same, and who
/// raises the daemon now.
fn daemon_failed_words(failure: &rustam_client::launch::DaemonFailure) -> String {
    let (daemon, raiser): (std::borrow::Cow<str>, std::borrow::Cow<str>) = if failure.unit == rustam_proto::names::CODEX_DAEMON_UNIT { (tr("Codex daemon"), tr("Codex starts its own server"))
        } else if failure.unit == rustam_proto::names::CLAUDE_DAEMON_UNIT { (tr("Claude Code daemon"), tr("Claude Code starts its own daemon"))
        } else { (failure.unit.as_str().into(), tr("the program starts its own")) };
    trf("The {0} did not start ({1}). The session started anyway: {2}.", &[&daemon, &failure.why, &raiser])
}
fn clock(time: SystemTime) -> String { chrono::DateTime::<chrono::Local>::from(time).format("%d.%m %H:%M:%S").to_string() }
fn reason_words(reason: &str, state: Option<&ProgramState>) -> String {
    match reason {
        "ProgramExited" => match state {
            Some(ProgramState::Exited { code: Some(code), .. }) => trf("the program exited with code {0}", &[code]),
            Some(ProgramState::Exited { code: None, signal: Some(signal) }) => trf("the program was killed by signal {0}", &[signal]),
            _ => tr("the program exited").into_owned(),
        },
        "KilledAll" => tr("ended together with its processes").into_owned(),
        "ViewedAfterExit" => tr("the program exited, the window saw it").into_owned(),
        other => other.into(),
    }
}
/// What the state file and the window's state take from one piece of session news (before the model is shown).
/// `reader`: the reader row of the start that came up or failed (`Waiting::reader`); `toast`: an error to tell.
#[derive(Default)]
/// `started`: a new session (not a resume, a branch or an attach) came up: its folder and name, to be counted.
/// `closed`: the shown tab's session went because the owner closed it; the selection leaves it for a tab beside it
/// (`settle`): the project's other open rows as they stood around it, the ones to its right first (nearest first), then
/// the ones to its left (nearest first). Empty: it was the project's last tab.
/// `up`: the session of the start that came up (its node, made at the click, connects now).
/// `back`: the start failed while its tab was chosen: the project and row chosen before its click.
pub struct Absorbed { changed: bool, came_up: bool, up: Option<String>, back: Option<(u64, Option<u64>)>, failed: bool, reader: Option<u64>, toast: Option<String>, started: Option<(PathBuf, String)>, closed: Option<Vec<u64>> }

/// A tab to select as soon as its row exists. `by_owner`: the owner asked for it (the "+" button), so the
/// terminal takes the focus; otherwise it is the tab of the last run, returned without taking anything.
struct Want { session: String, by_owner: bool, project_id: Option<u64> }
/// Where a project lands when it is opened or comes back at the start (`Ui::landing`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Landing {
    /// This row of the project's column is chosen.
    Row(u64),
    /// The rows of the start are not all in yet: the project's page waits for them (`Link::landing`).
    Wait,
    /// The project's overview.
    Overview,
}
#[derive(Default)]
struct Notes { open: Option<String>, write: Option<String>, launch: Option<String>, command: Option<String> }

#[derive(Default)]
pub struct Link {
    store: Option<Store>,
    pub hooks: Hooks,
    waiting: Option<Waiting>,
    want: Option<Want>,
    /// The project shown (the one of the last run, or one the owner opened) whose page waits for the rows of the start
    /// to say where it lands (`Ui::landing`): it lands once they are in, unless the owner chose something since.
    landing: Option<u64>,
    size: Option<(u16, u16, u16, u16)>,
    notes: Notes,
    dead: Vec<Dead>,
    /// The sessions the window was connected to when it began to watch them; `None` while it does not watch (or cannot).
    live_at_start: Option<Vec<String>>,
    dead_checked: bool,
    /// When the changes in the state's memory are to be written; `None`: nothing waits.
    save_due: Option<Instant>,
    /// A change made in this pass of the loop that has no save time yet: `ask_save_time`, at the end of the pass, gives
    /// it the pass's "now" plus `SAVE_DELAY` (the change itself is made where the pass's time is not at hand).
    save_changed: bool,
    /// The last size of the window that was neither maximized nor fullscreen (the first one is the start's own).
    size_seen: Option<[u32; 2]>,
    /// The message of a reader went into the input box of the tab that runs its conversation and the session has not
    /// answered yet: (that session, the number of the request, the reader's row). Set by the reader's Send, cleared by
    /// the session's `Pasted` of that number (an answer to another paste into the same session is not the reader's), or
    /// when no answer can come any more: the session is `Removed` or this window's connection to it is `Disconnected`.
    reader_sent: Option<(String, u64, u64)>,
    /// The tickets of the starts answered by `hooks.start` (no client: tests, the sample).
    tickets: u64,
    /// The trust writes of Claude starts, made off the window's loop.
    pub(super) trusts: super::trust::Trusts,
    /// The start that waits for the trust of its folder (the number it was asked under, the start itself): it goes when
    /// that answer comes (`take_trusts`). `waiting` is already set for it, so "+" is dimmed meanwhile.
    trusting: Option<(u64, Box<SessionRequest>)>,
    /// The number of the last trust asked.
    trust_asks: u64,
    /// Whether the input-redo plugin is there, as last checked (`Ui::plugin_there`); `None`: not checked yet.
    pub(super) plugin_there: Option<bool>,
    /// A test's hold on the hooks' answers: kept here instead of taken at once, to be given as news when the test likes.
    #[cfg(test)]
    pub deferred: Option<Vec<SessionEvent>>,
    /// A test's window that hears sessions as a real one does: the rows of its start are in only once `Attaching` says
    /// so (`Ui::start_known`).
    #[cfg(test)]
    pub hears_sessions: bool,
}
impl Link {
    /// The size of the last terminal node, for the next session to start with.
    pub fn remember_size(&mut self, size: &Resize) { self.size = Some((size.cols, size.rows, size.cell_w, size.cell_h)); }
    /// The owner chose something himself: the tab of the last run no longer applies.
    pub fn cancel_restore(&mut self) {
        if self.want.as_ref().is_some_and(|w| !w.by_owner) { self.want = None; }
        self.landing = None;
    }
    /// The project just opened lands once the rows of the start are in (`Ui::resolve_landing`).
    pub(super) fn wait_landing(&mut self, project: u64) { self.landing = Some(project); }
    #[cfg(test)]
    pub fn store(&self) -> Option<&Store> { self.store.as_ref() }
    #[cfg(test)]
    pub fn store_mut(&mut self) -> Option<&mut Store> { self.store.as_mut() }
    pub fn is_waiting(&self) -> bool { self.waiting.is_some() }
    /// The session id the tab of the start on its way stands for (its node waits for the session: `Pane::hold`).
    pub(super) fn starting(&self) -> Option<&str> { self.waiting.as_ref().map(Waiting::shown) }
    /// Why nothing can start now: an earlier launch is unresolved, or the window has no state file (the sample).
    pub(super) fn cannot_start(&self) -> Option<&'static str> {
        if self.waiting.is_some() { Some(tr_key("An earlier session is still starting")) } else if self.store.is_none() { Some(tr_key("This window has no state file: sessions cannot be started here")) } else { None }
    }
    /// A launch name that a tab of the state file still has in one of these folders and whose session is not dead.
    pub(super) fn name_in_use(&self, dirs: &[&Path], name: &str) -> bool {
        self.store.as_ref().is_some_and(|s| s.state().tabs.iter().any(|t| t.launch_name == name && dirs.iter().any(|d| t.project == *d) && self.dead.iter().all(|d| d.tab.session != t.session)))
    }
    #[cfg(test)]
    pub fn dead_sessions(&self) -> Vec<&str> { self.dead.iter().map(|d| d.tab.session.as_str()).collect() }
    /// The conversation the dead tab `session` ran (its journal's last, else the file's): what its card's "Rename…" names.
    pub(super) fn dead_conversation(&self, session: &str) -> Option<String> { self.dead.iter().find(|d| d.tab.session == session).and_then(Dead::resume_id) }
}
/// The stored row of a conversation in a project, when the store has its transcript: what the reader of the work area reads.
fn reader_row<'a>(model: &'a Model, project_id: u64, conversation: &str) -> Option<&'a SessionRow> {
    model.sessions.iter().find(|s| s.project_id == project_id && s.terminal.is_none() && s.card.is_none() && s.transcript.is_some() && s.claude.as_deref() == Some(conversation))
}
/// The session id of the reader tab of a conversation (the old hub's tab of kind `reader`): one per transcript. Its
/// owner is the state format, which the import of the old hub's tabs builds with too.
pub use rustam_state::reader_session;
/// The row of the reader tab of a conversation that runs in a tab of this window (the store's row of that conversation
/// stands for the running tab, so its reader is a row of its own).
fn live_reader_row<'a>(model: &'a Model, conversation: &str) -> Option<&'a SessionRow> {
    let id = stable_id(&reader_session(conversation));
    model.sessions.iter().find(|s| s.id == id && s.terminal.is_none() && s.card.is_none())
}
/// A row the dead list made (`inject_dead`), told by its id: a dead tab's card (the id of its session) or the reader of a
/// running conversation (the id of its reader tab). The rows from the data never have these ids.
fn made_by_dead_list(s: &SessionRow) -> bool {
    if s.terminal.is_some() { return false; }
    match (&s.card, &s.claude) {
        (Some(card), _) => s.id == stable_id(&card.session),
        (None, Some(conversation)) => s.id == stable_id(&reader_session(conversation)),
        (None, None) => false,
    }
}

impl Ui {
    /// The node of this session takes the redo key: its program is a `claude` (the tab of the state file says so) and the
    /// input-redo plugin is in the hub's data folder. Worked out again whenever a node is made: the tab keeps nothing.
    pub(super) fn redo_for(&mut self, session: &str) -> bool {
        self.runs_claude(session) && self.plugin_there()
    }
    /// Whether `session` runs Claude Code: its node sends the keys of the input box, and its row has the «Chat» button
    /// from the start. The session's own word decides (`SessionInfo::claude`: its launcher told it, the window or
    /// `rustam-ctl run` alike), so a tab is the same however it was opened. A session older than that word says nothing:
    /// then the window's record of its own launch (`tab_runs_claude`), else the program's file name the session tells.
    pub(super) fn runs_claude(&self, session: &str) -> bool {
        let info = self.data.as_ref().and_then(|d| d.session_info(session));
        if let Some(told) = info.and_then(|i| i.claude) { return told; }
        self.link.store.as_ref().and_then(|s| s.state().tabs.iter().find(|t| t.session == session).map(|t| t.program.clone()))
            .is_some_and(|program| tab_runs_claude(&program, &self.settings.claude_bin))
            || info.and_then(|i| i.program.as_deref()).is_some_and(rustam_client::launch::is_claude)
    }
    /// Whether the input-redo plugin is in the hub's data folder: the last launch's answer (`take_trusts`), else the
    /// answer of its own check. The check compares and writes files, so it is asked of the trust's worker (the first node
    /// of a Claude tab before any launch) and the node is told when it answers (`take_plugin`); until then: not there.
    fn plugin_there(&mut self) -> bool {
        if let Some(there) = self.link.plugin_there { return there; }
        self.link.trusts.ask_plugin(self.link.hooks.plugin.clone());
        // Without the loop (tests, a window whose channel did not come up) the answer is in already.
        if let Some(plugin) = self.link.trusts.take_plugin() { self.link.plugin_there = Some(plugin.is_some()); }
        self.link.plugin_there.unwrap_or(false)
    }
    /// The answer of the plugin's own check: the node of a Claude tab shown meanwhile takes the redo key now.
    pub(super) fn take_plugin(&mut self, cx: &mut Cx) {
        let Some(plugin) = self.link.trusts.take_plugin() else { return };
        self.link.plugin_there = Some(plugin.is_some());
        let Some(session) = self.pane.as_ref().map(|open| open.session.clone()) else { return };
        let redo = self.redo_for(&session);
        self.with_pane(cx, |pane, _| pane.set_redo(redo));
    }
    /// Open the window's state file (live mode only): the sections come back folded as they were left.
    pub fn open_state(&mut self, path: PathBuf) {
        let (store, error) = Store::open(path);
        let saved = store.state();
        self.state.collapsed = saved.collapsed;
        // The folder of projects the owner left chosen; the first model lets it go when it is not there (`folder_follows_model`).
        self.state.folder = saved.selected_folder;
        self.state.folder_reveal = true;
        let defaults = super::view::ViewState::default();
        self.state.set_projects_column(Column::restored(saved.project_width, saved.project_folded, defaults.project_width));
        self.state.set_sessions_column(Column::restored(saved.session_width, saved.session_folded, defaults.session_width));
        self.state.ask_width = saved.ask_width.filter(|w| w.is_finite() && *w >= super::ask::MIN_WIDTH).unwrap_or(super::ask::WIDTH);
        self.drafts.restore(saved.draft_height);
        self.questions.restore_closed(&saved.ask_closed);
        self.state.projects_hidden = saved.projects_hidden;
        self.chat.set_kinds(saved.chat_kinds.as_deref());
        self.link.store = Some(store);
        self.link.notes.open = error;
        self.refresh_note();
        self.check_dead_at_start();
    }
    /// The window began to watch the sessions: `live` are those it is connected to (`None`: it cannot watch, nothing is judged dead).
    pub fn sessions_up(&mut self, live: Option<Vec<String>>) {
        // The questions of sessions that are not running any more go with their folders.
        // (Reports stay: they live until the owner removes them with «×».)
        if let Some(live) = &live { self.ask_live(live); }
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
        for tab in dead {
            let id = tab.session.clone();
            self.link.dead.push(Dead { tab, record: None, ended: false, font_scale: 1.0 });
            self.read_journal(&id);
        }
    }
    /// What the journal holds of a dead tab's session: read by the client's worker (the answer is
    /// `SessionEvent::Journal`); without the window's sessions (tests, the sample) the hook answers at once.
    pub(super) fn read_journal(&mut self, id: &str) {
        match self.data.as_ref().and_then(super::data::Data::sessions) {
            Some(sessions) => sessions.journal(id),
            None => { let record = (self.link.hooks.journal)(id); self.answer_now(SessionEvent::Journal(id.to_owned(), record)); }
        }
    }
    /// A hook's answer, taken as the client's answer would be (a test may keep it for later: `Link::deferred`).
    pub(super) fn answer_now(&mut self, event: SessionEvent) {
        #[cfg(test)]
        if let Some(kept) = self.link.deferred.as_mut() { kept.push(event); return; }
        // The answer of the call just made: the caller draws what it changed.
        let _ = self.absorb(&event);
    }
    /// Stop the unit of a session (systemd's stop): by the client's worker (`SessionEvent::Stopped` answers; the bar's
    /// "Stop unit" is dimmed until then); without the window's sessions the hook answers at once.
    pub(super) fn stop_unit(&mut self, id: &str) {
        self.state.bars.stopping(id, true);
        match self.data.as_ref().and_then(super::data::Data::sessions) {
            Some(sessions) => sessions.stop(id),
            None => { let result = (self.link.hooks.stop)(id); self.answer_now(SessionEvent::Stopped(id.to_owned(), result)); }
        }
    }
    /// The rows and cards of the dead tabs go into a model that came from the data (and replace the ones it had), and the
    /// rows of the tabs take the order of the file. A dead tab whose conversation the store has comes back as that
    /// conversation's reader (the old hub's restored tab); without a transcript it is a card.
    pub fn inject_dead(&self, model: &mut Model) {
        model.sessions.retain(|s| !made_by_dead_list(s));
        // A reader row made before and taken away now is no reader any more.
        let ids: std::collections::HashSet<u64> = model.sessions.iter().map(|s| s.id).collect();
        model.readers.retain(|id| ids.contains(id));
        if model.loading { return; }
        // A tab of this window whose session has no transcript yet (the data's row of a rustam session, named by its
        // title or its program) is shown under the name it was started with (`--name`), the name its row has once the
        // transcript comes: a new tab is not "claude" for its first seconds.
        if let Some(store) = &self.link.store {
            for row in model.sessions.iter_mut().filter(|s| s.own.is_some() && s.transcript.is_none()) {
                let tab = row.terminal.as_deref().and_then(|t| store.state().tabs.iter().find(|tab| tab.session == t));
                if let Some(tab) = tab.filter(|tab| !tab.launch_name.trim().is_empty()) { row.name = tab.launch_name.clone(); }
            }
        }
        // The tab of the start on its way, until its session is up (the model of the data then has its own row).
        if let Some(waiting) = &self.link.waiting && model.projects.iter().any(|p| p.id == waiting.project_id)
            && !model.sessions.iter().any(|s| s.terminal.as_deref() == Some(waiting.shown())) { model.sessions.push(waiting.row()); }
        for dead in &self.link.dead {
            let Some(project) = model.projects.iter().find(|p| p.dir == dead.tab.project) else { continue };
            if model.sessions.iter().any(|s| s.terminal.as_deref() == Some(dead.tab.session.as_str())) { continue; }
            let conversation = dead.resume_id();
            if conversation.as_deref().is_some_and(|c| reader_row(model, project.id, c).is_some()) { continue; }
            // The conversation runs in a tab of this window: the reader reads the running tab's transcript, under its name
            // (the old hub's reader tab of a live session). One row per transcript.
            if let Some(c) = conversation.as_deref() {
                if live_reader_row(model, c).is_some() { continue; }
                let reader = model.sessions.iter().find(|s| s.terminal.is_some() && s.claude.as_deref() == Some(c) && s.transcript.is_some()).map(|live| SessionRow {
                    id: stable_id(&reader_session(c)), project_id: live.project_id, name: live.name.clone(), subtitle: READ_ONLY.into(), live: true, status: Status::Gone,
                    time: String::new(), terminal: None, card: None, own: None, transcript: live.transcript.clone(), claude: Some(c.to_string()), foreign_pid: None });
                if let Some(reader) = reader { model.readers.insert(reader.id); model.sessions.push(reader); continue; }
            }
            // The card of a tab whose program ended is named as its conversation, by the one rule (a "Rename…" of it, a
            // `/rename` in Claude Code), else by the name the tab was started with.
            let name = self.data.as_ref().map_or_else(|| dead.tab.launch_name.clone(), |data| data.tab_name(conversation.as_deref(), &dead.tab.launch_name));
            let card = Card { title: name.clone(), ..dead.card(&self.settings.claude_bin) };
            model.sessions.push(SessionRow { id: stable_id(&dead.tab.session), project_id: project.id, name, subtitle: super::data::ENDED.into(),
                live: true, status: Status::Gone, time: String::new(), terminal: None, card: Some(card), own: None, transcript: None, claude: None, foreign_pid: None });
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
        let starting = self.link.waiting.as_ref().map(Waiting::shown);
        let mut readers = Vec::new();
        let mut keyed: Vec<((usize, u8, u32, usize), SessionRow)> = std::mem::take(&mut model.sessions).into_iter().enumerate().map(|(i, mut row)| {
            let own = row.terminal.as_deref().or(row.card.as_ref().map(|c| c.session.as_str())).and_then(|s| place.get(s).copied())
                // The tab of a start on its way takes the place after the last one, as its tab will (`put_tab`).
                .or_else(|| (starting.is_some() && row.terminal.as_deref() == starting).then_some((u32::MAX, usize::MAX)));
            let read = (row.terminal.is_none() && row.card.is_none() && row.transcript.is_some()).then_some(row.claude.as_ref()).flatten()
                .and_then(|c| reader_place.get(&(row.project_id, c.clone())).copied());
            // The reader of a dead tab is that tab: an open row, "Read-only" under its name (the old hub's reader tab,
            // `workspace.rs:415`).
            if own.is_none() && read.is_some() { row.live = true; row.subtitle = READ_ONLY.into(); readers.push(row.id); }
            let project = rank.get(&row.project_id).copied().unwrap_or(usize::MAX);
            let key = match own.or(read) { Some((position, index)) => (project, 0, position, index), None => (project, 1, 0, i) };
            (key, row)
        }).collect();
        keyed.sort_by_key(|(key, _)| *key);
        model.sessions = keyed.into_iter().map(|(_, row)| row).collect();
        model.readers.extend(readers);
    }
    /// The tab of the file a row stands for: its terminal's or its card's session, or (the reader of a dead tab's
    /// conversation) the first dead tab of that conversation by place. `None` without a state file.
    pub(super) fn row_tab(&self, row: &SessionRow) -> Option<String> {
        let store = self.link.store.as_ref()?;
        let tabs = &store.state().tabs;
        if let Some(session) = row.terminal.as_deref().or(row.card.as_ref().map(|c| c.session.as_str())) {
            return tabs.iter().any(|t| t.session == session).then(|| session.to_string());
        }
        let conversation = row.claude.as_deref().filter(|_| row.transcript.is_some())?;
        let place = |session: &str| tabs.iter().position(|t| t.session == session).map(|i| (tabs[i].position, i));
        self.link.dead.iter().filter(|d| d.resume_id().as_deref() == Some(conversation) && place(&d.tab.session).is_some())
            .min_by_key(|d| place(&d.tab.session)).map(|d| d.tab.session.clone())
    }
    /// An open row whose place in the column can be kept, so it may be dragged to a new one: with a state file, the row
    /// of one of its tabs; without one (the sample) the shown model is the only order there is, so every open row.
    pub(super) fn keeps_place(&self, row: &SessionRow) -> bool { self.link.store.is_none() || self.row_tab(row).is_some() }
    /// The open rows `ids` of the selected project dragged into this order: the shown rows take their slots in the new
    /// order at once, and their tabs take the places those tabs had, in the new order (the places of the other tabs stay);
    /// the file gets them at the save time. True when the order changed.
    pub(super) fn place_open(&mut self, ids: &[u64]) -> bool {
        let project = self.state.selected_project;
        let slots: Vec<usize> = self.model.sessions.iter().enumerate().filter(|(_, s)| s.project_id == project && ids.contains(&s.id)).map(|(i, _)| i).collect();
        let Some(rows) = ids.iter().map(|id| self.model.sessions.iter().find(|s| s.project_id == project && s.id == *id).cloned()).collect::<Option<Vec<_>>>() else { return false };
        if slots.len() != rows.len() || slots.iter().zip(&rows).all(|(&i, r)| self.model.sessions[i].id == r.id) { return false; }
        let tabs: Vec<String> = rows.iter().filter_map(|r| self.row_tab(r)).collect();
        for (slot, row) in slots.into_iter().zip(rows) { self.model.sessions[slot] = row; }
        self.write(|w| {
            let mut places: Vec<u32> = tabs.iter().filter_map(|s| w.tabs.iter().find(|t| t.session == *s).map(|t| t.position)).collect();
            places.sort_unstable();
            for (session, place) in tabs.iter().zip(places) { if let Some(t) = w.tabs.iter_mut().find(|t| t.session == *session) { t.position = place; } }
        });
        true
    }
    /// The row that stands for a tab of the file now: its terminal's, its card's, or the reader of a dead tab's conversation.
    fn tab_row(&self, session: &str) -> Option<&SessionRow> {
        let own = self.model.sessions.iter().find(|s| s.terminal.as_deref() == Some(session) || s.card.as_ref().is_some_and(|c| c.session == session));
        own.or_else(|| {
            let dead = self.link.dead.iter().find(|d| d.tab.session == session)?;
            let conversation = dead.resume_id()?;
            let project = self.model.projects.iter().find(|p| p.dir == dead.tab.project).map(|p| p.id);
            project.and_then(|p| reader_row(&self.model, p, &conversation)).or_else(|| live_reader_row(&self.model, &conversation))
        })
    }
    /// The tab that the selected row stands for: its terminal's session, the dead session of its card, or the dead tab
    /// (the first by place) whose conversation the selected reader reads.
    pub(super) fn selected_tab_session(&self) -> Option<String> {
        if let Some(session) = selected_terminal(&self.model, &self.state).map(str::to_string).or_else(|| selected_card(&self.model, &self.state).map(|c| c.session.clone())) { return Some(session); }
        let id = self.state.selected_session?;
        let row = self.model.sessions.iter().find(|s| s.id == id && s.project_id == self.state.selected_project)?;
        let conversation = row.claude.as_deref().filter(|_| row.transcript.is_some())?;
        let place = |session: &str| self.link.store.as_ref().and_then(|s| s.state().tabs.iter().position(|t| t.session == session).map(|i| (s.state().tabs[i].position, i)));
        self.link.dead.iter().filter(|d| d.resume_id().as_deref() == Some(conversation)).min_by_key(|d| place(&d.tab.session)).map(|d| d.tab.session.clone())
    }
    /// The open rows of the selected project around the selected one, as the column shows them: those to its right
    /// (nearest first), then those to its left (nearest first). Empty when nothing is selected or it is no open row.
    fn tabs_beside_selected(&self) -> Vec<u64> { self.state.selected_session.map(|id| super::selection::beside(&self.model, self.state.selected_project, id)).unwrap_or_default() }
    /// The tab where this conversation runs now: a row with a terminal that continues it (not one whose program ended).
    pub(super) fn live_tab_of(&self, conversation: &str) -> Option<String> {
        let in_file = |session: &str| self.link.store.as_ref().is_some_and(|s| s.state().tabs.iter().any(|t| t.session == session && t.claude_session_id.as_deref() == Some(conversation)));
        self.model.sessions.iter().filter(|r| !super::view::ended(r)).filter_map(|r| r.terminal.as_deref().map(|t| (r, t)))
            .find(|(r, t)| r.claude.as_deref() == Some(conversation) || in_file(t)).map(|(_, t)| t.to_string())
    }
    /// The tab where the background job `job` is attached now (`claude attach <job>`, its program not ended).
    fn live_attach_tab(&self, job: &str) -> Option<String> {
        let attached = |session: &str| self.link.store.as_ref().is_some_and(|s| s.state().tabs.iter().any(|t| t.session == session && t.kind == TabKind::Attach && attached_job(&t.program) == Some(job)));
        self.model.sessions.iter().filter(|r| !super::view::ended(r)).filter_map(|r| r.terminal.as_deref()).find(|t| attached(t)).map(str::to_string)
    }
    /// The dead list changed without a new model: the shown one gets the new rows (a model made again, when the names
    /// of the tabs changed with it: the rows of their conversations are named by them, `sync_tab_names`).
    pub fn reinject_dead(&mut self) {
        let mut model = match (self.sync_tab_names(), self.data.as_ref()) {
            (true, Some(data)) if !self.model.loading => data.model_now(),
            _ => std::mem::take(&mut self.model),
        };
        self.inject_dead(&mut model);
        self.model = model;
    }
    /// The data's copy of the names the tabs of the file were started with, by their conversations
    /// (`World::set_tab_names`): whether it changed. A conversation in several tabs takes the name of the last.
    pub(super) fn sync_tab_names(&mut self) -> bool {
        let names: BTreeMap<String, String> = self.link.store.as_ref().map(|s| s.state().tabs.iter()
            .filter(|t| !t.launch_name.trim().is_empty())
            .filter_map(|t| t.claude_session_id.clone().map(|c| (c, t.launch_name.clone()))).collect()).unwrap_or_default();
        self.data.as_mut().is_some_and(|data| data.set_tab_names(names))
    }
    /// What the last command from another launch could not do (cleared by the next command).
    pub(super) fn set_command_note(&mut self, note: Option<String>) { self.link.notes.command = note; self.refresh_note(); }
    fn refresh_note(&mut self) {
        let n = &self.link.notes;
        let line = [n.open.as_deref(), n.write.as_deref(), n.launch.as_deref(), n.command.as_deref()].into_iter().flatten().collect::<Vec<_>>().join("; ");
        self.state.note = (!line.is_empty()).then_some(line);
    }
    /// The draft of `session` as the state file keeps it (`draft.rs`).
    pub(super) fn saved_draft(&self, session: &str) -> Option<String> { self.link.store.as_ref()?.state().drafts.get(session).cloned() }
    /// The tabs a start replaces, the tab whose draft the new session takes first: the tab the owner resumed (`named`:
    /// a card's, a held screen's), else the first by place — the tab the reader row of their conversation stands for
    /// (`row_tab`), where the draft panel wrote for that row. The drafts of the others go with their tabs.
    fn replaced_in_order(&self, named: Option<String>, mut others: Vec<String>) -> Vec<String> {
        let tabs = self.link.store.as_ref().map(|s| s.state().tabs.as_slice()).unwrap_or_default();
        others.sort_by_key(|session| tabs.iter().position(|t| t.session == *session).map_or((u32::MAX, usize::MAX), |i| (tabs[i].position, i)));
        named.into_iter().chain(others).collect()
    }
    /// Of the tabs a start replaces (`replaced_in_order`), the one whose draft the new session takes. `None`: it
    /// replaces no tab of the file.
    fn draft_tab_of(&self, replaces: &[String]) -> Option<String> {
        let tabs = &self.link.store.as_ref()?.state().tabs;
        replaces.iter().find(|session| tabs.iter().any(|t| t.session == **session)).cloned()
    }
    /// `session` is the session of the start on its way and that start resumes a tab: the tab whose draft it takes
    /// (`draft_tab_of`). Until the session is up the draft is that tab's, and the draft panel writes for it.
    pub(super) fn starting_draft_tab(&self, session: &str) -> Option<String> {
        let waiting = self.link.waiting.as_ref().filter(|w| w.shown() == session)?;
        self.draft_tab_of(&waiting.replaces)
    }
    /// A change of the state: into the memory at once, into the file at the save time (`SAVE_DELAY` after the last
    /// change). True when the state changed.
    pub(super) fn write(&mut self, change: impl FnOnce(&mut WindowState)) -> bool {
        let Some(store) = self.link.store.as_mut() else { return false };
        let before: Vec<String> = store.state().tabs.iter().map(|t| t.session.clone()).collect();
        let changed = store.change(change);
        if !changed { return false; }
        // The save time goes from this change: the earlier one is dropped, the new one is set at the end of the pass.
        self.link.save_due = None; self.link.save_changed = true;
        // A tab that left the file takes its draft with it (`WindowState::remove_tab`), and so the draft's open editor,
        // which is made from that text: a reader tab's session id comes back when its conversation is opened again.
        let tabs = &store.state().tabs;
        let gone: Vec<String> = before.into_iter().filter(|s| !tabs.iter().any(|t| t.session == *s)).collect();
        for session in &gone { self.drafts.session_gone(session); }
        true
    }
    /// The save time came, or the window closes: what the memory has and the file has not is written now. True when the
    /// file was written. A failed write keeps the change in memory and says so in the note; the next change tries again.
    pub fn flush_state(&mut self) -> bool {
        self.link.save_due = None;
        self.link.save_changed = false;
        let Some(store) = self.link.store.as_mut() else { return false };
        match store.flush() {
            Ok(written) => { self.link.notes.write = None; self.refresh_note(); written }
            Err(error) => { self.link.notes.write = Some(trf("Could not write the state file: {0}", &[&error])); self.refresh_note(); false }
        }
    }
    /// The save time, when one waits (one of the times the window reads, `Ui::due`).
    pub(super) fn save_due(&self) -> Option<Instant> { self.link.save_due }
    /// A change of this pass gets its save time here, from the pass's "now".
    pub(super) fn ask_save_time(&mut self, cx: &mut Cx) {
        if std::mem::take(&mut self.link.save_changed) { self.link.save_due = Some(cx.now() + SAVE_DELAY); }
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
        let (ask, folder) = (self.state.ask_width, self.state.folder);
        self.write(|w| {
            w.selected_folder = folder;
            w.project_width = p.width; w.project_folded = p.folded;
            w.session_width = s.width; w.session_folded = s.folded;
            w.projects_hidden = hidden;
            // The questions panel's width is written once the owner has set one.
            if w.ask_width.is_some() || ask != super::ask::WIDTH { w.ask_width = Some(ask); }
        })
    }
    /// The kinds of messages the chat panel shows go to the file (the owner changed them).
    pub(super) fn persist_chat_kinds(&mut self, kinds: Vec<String>) -> bool { self.write(|w| w.chat_kinds = Some(kinds)) }
    /// The chosen tab of the project and whether the project's overview is shown go to the file. The overview keeps the
    /// project's tab (as the old hub keeps `selected` beside `overview_active`); a row that is no tab clears it.
    /// A saved conversation that is no tab (its row only) is kept as the old hub kept it: its reader tab was the selected
    /// tab (`reader_session`), and it is that conversation's row that comes back (`resolve_want`).
    pub fn persist_tab(&mut self) -> bool {
        let Some(dir) = self.selected_dir() else { return false };
        let overview = self.state.selected_session.is_none();
        let tab = self.selected_tab_session().or_else(|| self.selected_conversation().map(|c| reader_session(&c)));
        self.write(|w| {
            w.overview_active = overview;
            match tab {
                Some(session) => { w.selected_tab.insert(dir, session); }
                None if overview => {}
                None => { w.selected_tab.remove(&dir); }
            }
        })
    }
    /// The conversation of the selected row when that row is a saved conversation of the store and no tab (no terminal,
    /// no card, not the reader of a dead tab).
    fn selected_conversation(&self) -> Option<String> {
        let id = self.state.selected_session?;
        let row = self.model.sessions.iter().find(|s| s.id == id && s.project_id == self.state.selected_project)?;
        if row.terminal.is_some() || row.card.is_some() || row.transcript.is_none() || made_by_dead_list(row) { return None; }
        row.claude.clone()
    }
    /// The row a wanted tab stands for: the tab's own (`tab_row`), or, for the reader tab of a saved conversation that is
    /// no tab of the file (`persist_tab`), that conversation's row.
    fn wanted_row(&self, session: &str) -> Option<&SessionRow> {
        self.tab_row(session).or_else(|| {
            let conversation = session.strip_prefix(&reader_session(""))?;
            if self.link.dead.iter().any(|d| d.tab.session == session) { return None; }
            self.model.sessions.iter().find(|s| s.terminal.is_none() && s.card.is_none() && s.transcript.is_some() && s.claude.as_deref() == Some(conversation) && !made_by_dead_list(s))
        })
    }
    /// At the first load: the project of the last run, when it is still there; it lands (`landing`) once the rows of the
    /// start are in, unless the overview was shown.
    pub fn restored_project(&mut self) -> Option<u64> {
        let state = self.link.store.as_ref()?.state();
        let dir = state.selected_project.clone()?;
        let overview = state.overview_active;
        let id = self.model.projects.iter().find(|p| p.dir == dir)?.id;
        self.link.landing = (!overview).then_some(id);
        Some(id)
    }
    /// Where the project `project` lands when it is opened (the owner's word, 2.12), one rule for the start and for every
    /// opening: (1) its remembered tab (`persist_tab`; the overview shown since keeps it) while a row still stands for it
    /// (`wanted_row`: its terminal, the card or reader of a tab whose session ended); (2) else the top row of its column
    /// whose session runs, in the column's order (`view::column_groups`: the open rows as the model, put in the order of
    /// the file, holds them); (3) else its overview. A closed tab is judged only once the rows of the start are in
    /// (`start_known`): until then the remembered tab may still come, and so may a row that runs (`Landing::Wait`).
    pub(super) fn landing(&self, project: u64) -> Landing {
        let remembered = self.model.projects.iter().find(|p| p.id == project).and_then(|p| self.link.store.as_ref()?.state().selected_tab.get(&p.dir));
        if let Some(row) = remembered.and_then(|session| self.wanted_row(session)).filter(|row| row.project_id == project) { return Landing::Row(row.id); }
        if !self.start_known() { return Landing::Wait; }
        let runs = |s: &&SessionRow| s.project_id == project && super::view::is_open(s) && s.terminal.is_some() && !super::view::ended(s);
        self.model.sessions.iter().find(runs).map_or(Landing::Overview, |s| Landing::Row(s.id))
    }
    /// The rows of the start are all in: the first load came and every session found at the start has come or failed
    /// (`Attaching::settled`); a window without sessions to hear (the sample, tests) waits for the load alone.
    fn start_known(&self) -> bool {
        !self.model.loading && (self.attaching.settled() || !self.hears_sessions())
    }
    /// The window has the sessions' client (none in the sample, nor after the bus could not be reached).
    fn hears_sessions(&self) -> bool {
        #[cfg(test)]
        if self.link.hears_sessions { return true; }
        self.data.as_ref().and_then(super::data::Data::sessions).is_some()
    }
    /// The owner chose something himself (a row, the overview, a search result): the tab of the last run no longer
    /// applies, and neither does a start of his that still waits for its project — it would come later, whenever the
    /// project does, and take the keyboard away from what he chose since.
    pub(super) fn owner_chose(&mut self) {
        let waits_for_project = self.link.want.as_ref().is_some_and(|w| w.by_owner && w.project_id.is_some_and(|p| !self.model.projects.iter().any(|q| q.id == p)));
        if waits_for_project { self.link.want = None; } else { self.link.cancel_restore(); }
    }
    /// Select the wanted tab when its row exists. `Some(by_owner)` when it did; the caller connects the node.
    /// The project that waits for its landing (`Link::landing`) lands while the owner still looks at its page and the rows
    /// say where (`landing`); his choice of anything else ends the wait. `Some(false)` when a row was chosen: the caller
    /// connects its node, as for the tab of the last run.
    fn resolve_landing(&mut self, cx: &mut Cx) -> Option<bool> {
        let project = self.link.landing?;
        if self.state.selected_project != project || self.state.selected_session.is_some() { self.link.landing = None; return None; }
        match self.landing(project) {
            Landing::Wait => None,
            Landing::Overview => { self.link.landing = None; None }
            Landing::Row(row) => {
                self.link.landing = None;
                self.reselect(cx, |s| s.session = Some(row));
                Some(false)
            }
        }
    }
    /// The batch of session news that brought the last row of the start may bring no new model (`apply_model` then does
    /// not look): the project waiting for those rows lands here, its tab with the keyboard as at the start.
    fn land_when_known(&mut self, cx: &mut Cx) {
        if self.link.landing.is_none() { return; }
        let Some(by_owner) = self.resolve_landing(cx) else { return };
        self.sync_pane(by_owner);
        if self.keys == super::keyboard::Holder::Window && self.dialog.is_none() { self.give_keys(super::keyboard::Holder::Terminal); }
        self.rebuild(cx);
    }
    pub fn resolve_want(&mut self, cx: &mut Cx) -> Option<bool> {
        if let Some(landed) = self.resolve_landing(cx) { return Some(landed); }
        let want = self.link.want.as_ref()?;
        let row = self.wanted_row(&want.session)?;
        let (row_id, row_project, by_owner, project_id) = (row.id, row.project_id, want.by_owner, want.project_id);
        let project = if by_owner { project_id.unwrap_or(row_project) } else if self.state.selected_project != row_project || self.state.selected_session.is_some() {
            // The owner already looks at something else: nothing is taken from him.
            self.link.want = None;
            return None;
        } else { row_project };
        // The owner's start in a project the model does not hold yet (New project with "Start a session"): the want waits
        // for the project, so that the tab is made as the owner's (it takes the keyboard) and not by a later refresh.
        if by_owner && !self.model.projects.iter().any(|p| p.id == project) { return None; }
        self.reselect(cx, |s| { s.project = project; s.session = Some(row_id); });
        self.link.want = None;
        if by_owner { self.persist_project(); self.persist_tab(); }
        Some(by_owner)
    }
    /// The "+" button. True when something changed on screen. Nothing starts while an earlier launch is unresolved.
    pub fn launch(&mut self, cx: &mut Cx) -> bool {
        let Some(project) = self.model.projects.iter().find(|p| p.id == self.state.selected_project) else { return false };
        if project.dir.as_os_str().is_empty() { return false; }
        let (dir, project_id) = (project.dir.clone(), project.id);
        self.begin(dir, project_id, None, None, None, cx)
    }
    /// "Resume" on the card of the selected dead tab: the same launch as "+", with the tab's name and its conversation.
    pub fn resume_tab(&mut self, cx: &mut Cx) -> bool {
        let Some(session) = selected_card(&self.model, &self.state).filter(|c| c.can_resume).map(|c| c.session.clone()) else { return false };
        self.resume_dead(&session, cx)
    }
    /// Resume a dead tab's conversation in a new tab that replaces it (the card's button, the strip over a held screen).
    fn resume_dead(&mut self, session: &str, cx: &mut Cx) -> bool {
        let Some(dead) = self.link.dead.iter().find(|d| d.tab.session == session).filter(|d| d.can_resume(&self.settings.claude_bin)) else { return false };
        let (dir, name, id, session) = (dead.tab.project.clone(), dead.tab.launch_name.clone(), dead.resume_id(), dead.tab.session.clone());
        let Some(project_id) = self.model.projects.iter().find(|p| p.dir == dir).map(|p| p.id) else { return false };
        self.begin(dir, project_id, Some(name), id, Some(session), cx)
    }
    /// "Discard" on the card of the selected dead tab: the tab leaves the file, the row and the card go, the project summary shows.
    pub fn drop_tab(&mut self, cx: &mut Cx) -> bool {
        let Some(session) = selected_card(&self.model, &self.state).map(|c| c.session.clone()) else { return false };
        self.drop_dead(&session, cx)
    }
    pub(super) fn drop_dead(&mut self, session: &str, cx: &mut Cx) -> bool {
        self.write(|w| w.remove_tab(session));
        self.link.dead.retain(|d| d.tab.session != session);
        if self.state.held.as_ref().is_some_and(|h| h.session == session) { self.state.held = None; }
        self.reselect(cx, |s| s.session = None);
        self.reinject_dead();
        self.persist_tab();
        true
    }
    /// Take away the tabs of a conversation that run nothing (the old hub's `close_nonlive_session`, called after a
    /// deletion and after a move): its dead tabs (a card, a last screen held after the end), its reader tab, and the
    /// sessions of this window whose program ended (they are told to go, `Remove`). `session`: a tab that goes whatever
    /// its conversation (the session just closed for a deletion). A running tab is never touched. The selection is
    /// dropped when it stood for a tab that went. True when a tab went.
    pub(super) fn close_nonlive(&mut self, conversation: Option<&str>, session: Option<&str>, cx: &mut Cx) -> bool {
        let ours = |c: Option<&str>, s: &str| (conversation.is_some() && c == conversation) || Some(s) == session;
        let ended: Vec<String> = self.model.sessions.iter().filter(|r| super::view::ended(r))
            .filter_map(|r| r.terminal.clone().filter(|t| ours(r.claude.as_deref(), t))).collect();
        let dead: Vec<String> = self.link.dead.iter().filter(|d| ours(d.resume_id().as_deref(), &d.tab.session)).map(|d| d.tab.session.clone()).collect();
        if ended.is_empty() && dead.is_empty() { return false; }
        let gone = |s: &String| ended.contains(s) || dead.contains(s);
        let shown_goes = self.selected_tab_session().is_some_and(|s| gone(&s));
        for s in ended.iter().chain(&dead) { self.write(|w| w.remove_tab(s)); }
        for s in &ended { self.let_go(s, cx); }
        self.link.dead.retain(|d| !dead.contains(&d.tab.session));
        if self.state.held.as_ref().is_some_and(|h| gone(&h.session)) { self.state.held = None; }
        if shown_goes { self.reselect(cx, |s| s.session = None); }
        // A stored row made a reader by `order_tabs` goes back to what the data says of it (as `close_reader`).
        let model = self.data.as_ref().map_or_else(|| self.model.clone(), super::data::Data::model_now);
        self.apply_model(model, cx);
        self.persist_tab();
        self.sync_pane(false);
        true
    }
    /// "Read transcript" on the card of the selected dead tab: its row's transcript opens in the reader (dimmed without one).
    pub fn read_tab(&mut self, cx: &mut Cx) -> bool {
        let Some(row) = self.state.selected_session.and_then(|id| self.model.sessions.iter().find(|s| s.id == id && s.project_id == self.state.selected_project)) else { return false };
        if row.card.is_none() || row.transcript.is_none() { return false; }
        let id = row.id;
        self.reselect(cx, |s| s.reading = Some(id));
        self.sync_pane(true);
        true
    }
    /// "Resume" of the bar of a session that does not run. Over a session that keeps its screen after its program ended: its
    /// conversation in a new tab that replaces it. Over a held last screen and over a dead tab's card: the dead tab's resume.
    pub fn resume_selected(&mut self, cx: &mut Cx) -> bool {
        if let Some(session) = self.held_selected() { return self.resume_dead(&session, cx); }
        if selected_card(&self.model, &self.state).is_some() { return self.resume_tab(cx); }
        let Some(row) = self.ended_row() else { return false };
        let (session, project_id, conversation) = (row.terminal.clone().unwrap_or_default(), row.project_id, row.claude.clone());
        let Some(conversation) = conversation else { return false };
        let name = self.link.store.as_ref().and_then(|s| s.state().tabs.iter().find(|t| t.session == session).map(|t| t.launch_name.clone()));
        let Some(dir) = self.project_dir(project_id) else { return false };
        let waiting = self.link.waiting.is_some();
        let changed = self.begin(dir, project_id, name, Some(conversation), Some(session.clone()), cx);
        // The new tab is on its way: the session that keeps the old screen is told to go (its tab stays in the file until
        // the new one is up and replaces it).
        if !waiting && self.link.waiting.is_some() { self.let_go(&session, cx); }
        changed
    }
    /// "Remove" of a session whose program ended: the tab leaves the file (so the session going away leaves no card) and the
    /// session that keeps the screen is told to go (`let_go`); the selection leaves the row when it stood on it.
    pub(super) fn remove_ended(&mut self, session: &str, cx: &mut Cx) {
        let shown = self.selected_tab_session().as_deref() == Some(session);
        self.write(|w| w.remove_tab(session));
        self.let_go(session, cx);
        if shown { self.reselect(cx, |s| s.session = None); }
        self.persist_tab();
        self.sync_pane(false);
    }
    /// The window is done with `session`, whose program ended. An exited one is told to go (`Remove`); one whose program
    /// left processes behind ends them and goes (`End` all: the session closes itself when the last one is gone). Those
    /// processes are the ended program's (its background commands): nothing reads them any more, and `Remove` alone is
    /// refused while they run, so the session stayed with its tab gone.
    fn let_go(&mut self, session: &str, cx: &mut Cx) {
        let leftover = self.model.sessions.iter().any(|r| r.terminal.as_deref() == Some(session) && matches!(r.own.as_ref().and_then(|o| o.state.as_ref()), Some(ProgramState::Leftover)));
        let message = if leftover { Message::End(End { mode: EndMode::All }) } else { Message::Remove };
        self.bar_send(session, message, cx);
    }
    /// The selected row when it is a rustam session whose program ended and whose session keeps the screen.
    fn ended_row(&self) -> Option<&SessionRow> {
        let id = self.state.selected_session?;
        self.model.sessions.iter().find(|s| s.id == id && s.project_id == self.state.selected_project && s.terminal.is_some()).filter(|r| super::view::ended(r))
    }
    /// "Read transcript" of a running tab (the bar's button, the script's `bar read`): the old hub's `open_transcript`. Its
    /// conversation's reader tab is selected when there is one (one per transcript); otherwise a tab of kind `reader` is
    /// made: into the dead list (it never has a session) and the state file (after the last tab, as the old hub appends its
    /// page), and its row ("Read-only", the running tab's transcript) is selected. False when the row is no running tab
    /// with a known conversation and a transcript.
    pub(super) fn read_live(&mut self, id: u64, cx: &mut Cx) -> bool {
        let Some((project_id, name, conversation)) = self.model.sessions.iter().find(|s| s.id == id && s.terminal.is_some() && s.transcript.is_some())
            .and_then(|s| s.claude.clone().map(|c| (s.project_id, s.name.clone(), c))) else { return false };
        let open = self.link.dead.iter().filter(|d| d.resume_id().as_deref() == Some(conversation.as_str())).find_map(|d| self.tab_row(&d.tab.session)).map(|r| r.id);
        let reader = match open {
            Some(reader) => reader,
            None => {
                let dir = self.model.projects.iter().find(|p| p.id == project_id).map(|p| p.dir.clone()).unwrap_or_default();
                let tab = Tab { session: reader_session(&conversation), project: dir, launch_name: name, program: self.settings.claude_bin.clone(),
                    claude_session_id: Some(conversation.clone()), kind: TabKind::Reader, position: 0 };
                self.write(|w| w.put_tab(tab.clone()));
                self.link.dead.retain(|d| d.tab.session != tab.session);
                self.link.dead.push(Dead { tab, record: Some(Ok(None)), ended: false, font_scale: 1.0 });
                self.reinject_dead();
                let Some(reader) = live_reader_row(&self.model, &conversation).map(|r| r.id) else { return false };
                reader
            }
        };
        self.reselect(cx, |s| { s.session = Some(reader); s.reading = None; });
        self.persist_tab();
        self.sync_pane(true);
        true
    }
    /// A saved conversation chosen (a click on its row, "Read transcript" on it) opens as a reader tab, as the old hub's
    /// history row did (`workspace.rs` `Action::History` → `open_transcript`, one tab per transcript): a tab of kind
    /// `reader` goes into the dead list and the state file (after the last tab), and `inject_dead` makes the conversation's
    /// row that tab's open row ("Read-only", closed by Ctrl+W or its menu's "Close"). False when the row is no saved
    /// conversation of the store or is a tab already.
    pub(super) fn read_saved(&mut self, id: u64) -> bool {
        let Some((project_id, name, conversation)) = self.model.sessions.iter()
            .find(|s| s.id == id && s.terminal.is_none() && s.card.is_none() && s.foreign_pid.is_none() && s.transcript.is_some() && !made_by_dead_list(s) && !self.model.readers.contains(&s.id))
            .and_then(|s| s.claude.clone().map(|c| (s.project_id, s.name.clone(), c))) else { return false };
        let dir = self.model.projects.iter().find(|p| p.id == project_id).map(|p| p.dir.clone()).unwrap_or_default();
        let tab = Tab { session: reader_session(&conversation), project: dir, launch_name: name, program: self.settings.claude_bin.clone(),
            claude_session_id: Some(conversation), kind: TabKind::Reader, position: 0 };
        self.write(|w| w.put_tab(tab.clone()));
        self.link.dead.retain(|d| d.tab.session != tab.session);
        self.link.dead.push(Dead { tab, record: Some(Ok(None)), ended: false, font_scale: 1.0 });
        self.reinject_dead();
        true
    }
    /// "Read transcript" over a held last screen whose row is the reader of its conversation: the screen goes and the reader
    /// shows in its place. False when the row holds no screen.
    pub(super) fn read_held(&mut self, id: u64) -> bool {
        if self.state.selected_session != Some(id) || self.held_selected().is_none() { return false; }
        self.state.held = None;
        self.sync_pane(true);
        true
    }
    /// "Close" of a reader tab (its menu, Ctrl+W): the tabs of the file whose conversation the row reads leave the file and
    /// the dead list, and the row goes back to what the data says of it (a saved conversation, or nothing when the
    /// conversation runs in a tab). False when the row reads for no tab.
    pub(super) fn close_reader(&mut self, id: u64, cx: &mut Cx) -> bool {
        let Some(conversation) = self.model.sessions.iter().find(|s| s.id == id && s.terminal.is_none() && s.card.is_none()).and_then(|s| s.claude.clone()) else { return false };
        let tabs: Vec<String> = self.link.dead.iter().filter(|d| d.resume_id().as_deref() == Some(conversation.as_str())).map(|d| d.tab.session.clone()).collect();
        if tabs.is_empty() { return false; }
        for session in &tabs { self.write(|w| w.remove_tab(session)); }
        self.link.dead.retain(|d| !tabs.contains(&d.tab.session));
        if self.state.selected_session == Some(id) { self.reselect(cx, |s| s.session = None); }
        // The shown row of a saved conversation was made a reader ("Read-only", open) by `order_tabs`: the data's own row
        // comes back from the data (the sample has no data: its shown model is all there is).
        let model = self.data.as_ref().map_or_else(|| self.model.clone(), super::data::Data::model_now);
        self.apply_model(model, cx);
        self.persist_tab();
        self.sync_pane(false);
        // The tab is closed: its reader (kept when the selection left it just now) goes, its draft with it.
        self.reader.forget(id);
        true
    }
    /// The selected row, when it is a reader tab: Ctrl+W closes it (the old hub's `close-tab`).
    pub(super) fn close_selected_reader(&mut self, cx: &mut Cx) -> bool {
        let Some(id) = self.state.selected_session.filter(|id| self.model.sessions.iter().any(|s| s.id == *id && s.project_id == self.state.selected_project)) else { return false };
        self.close_reader(id, cx)
    }
    /// The reader's Send when a tab of this window runs its conversation (the old hub's `resume_reader`, its live branch):
    /// the text goes into that session's input box now (`Paste`, refused at once when the box is not there); no second
    /// process starts. `None`: no tab runs the conversation.
    pub(super) fn reader_send_live(&mut self, reader: u64, conversation: &str, text: String, cx: &mut Cx) -> Option<bool> {
        let session = self.live_tab_of(conversation)?;
        if self.link.reader_sent.is_some() { return Some(false); }
        // Its acceptance is told as "Sent to {name — folder}", by `paste_answered`.
        let label = self.live_targets().into_iter().find(|(_, t, _)| *t == session).map(|(.., label)| label).unwrap_or_else(|| session.clone());
        match self.paste_to(&session, &label, text, true) {
            Ok(ask) => { self.reader.compose_sent(); self.link.reader_sent = Some((session, ask, reader)); }
            Err(why) => self.toast_error(why, cx),
        }
        Some(true)
    }
    /// The answer of a session to the reader's message: taken, the reader tab closes and the running tab is selected (the
    /// old hub: "the reader, and the message in it, go only when the message is in claude's input box"); refused, the text
    /// stays in the reader (the refusal is told by `paste_answered`).
    fn reader_sent_answered(&mut self, session: &str, answer: u64, refused: bool, cx: &mut Cx) {
        let Some((_, _, reader)) = self.link.reader_sent.take_if(|(s, ask, _)| s == session && *ask == answer) else { return };
        if refused {
            self.reader.compose_failed(reader);
            return;
        }
        // The message is in the session: the field is empty also when the row stays a kept reader (it reads for no tab).
        self.reader.compose_done(reader);
        self.close_reader(reader, cx);
        self.link.want = Some(Want { session: session.to_string(), by_owner: true, project_id: None });
        if let Some(by_owner) = self.resolve_want(cx) { self.sync_pane(by_owner); }
        self.rebuild(cx);
    }
    /// The reader's message went into the start just asked for (`link.waiting`): its field waits for that start (it
    /// empties when the session comes up, gets its text back when the start fails). False when no start is on its way.
    pub(super) fn reader_start_sent(&mut self, reader: u64) -> bool {
        let Some(waiting) = self.link.waiting.as_mut() else { return false };
        waiting.reader = Some(reader);
        self.reader.compose_sent();
        true
    }
    /// The session `id` can answer nothing more through this window's connection: it went, or the connection closed. The
    /// pastes asked of it wait no more; the reader's message waiting for its answer is let go, its text stays in its field.
    fn answers_lost(&mut self, id: &str, why: &str, out: &mut Absorbed) {
        self.asks_lost(id);
        if let Some((_, _, reader)) = self.link.reader_sent.take_if(|(s, _, _)| s == id) {
            self.reader.compose_failed(reader);
            out.toast = Some(trf("The message may not have reached the session: {0}", &[&why]));
            out.changed = true;
        }
    }
    /// The start the window waited for is over without its session coming up: "+" and the queue of commands go on, the
    /// reason is the launch note (told as a toast by `settle`), and the reader's message of this start gets its text back.
    fn launch_failed(&mut self, waiting: &Waiting, why: String, out: &mut Absorbed) {
        self.state.launching = false;
        // The tab shown for it goes (the model shown next is built without it: `waiting` is over); when it was chosen,
        // what was chosen before the click is chosen again (`settle`).
        if self.state.selected_session == Some(stable_id(waiting.shown())) { out.back = Some(waiting.from); }
        self.model.sessions.retain(|s| s.terminal.as_deref() != Some(waiting.shown()));
        self.link.notes.launch = Some(why);
        self.refresh_note();
        out.changed = true; out.failed = true; out.reader = waiting.reader;
    }
    /// The held session, when the selected row stands for it.
    pub(super) fn held_selected(&self) -> Option<String> {
        let id = self.state.selected_session?;
        let row = self.model.sessions.iter().find(|s| s.id == id && s.project_id == self.state.selected_project)?;
        if row.terminal.is_some() || !super::view::holds(&self.state, row) { return None; }
        self.state.held.as_ref().map(|h| h.session.clone())
    }
    /// What the name of a new session is counted from (`store::next_session_name`): the counters of the window's last
    /// load, and the names that run now by canonical folder: this window's tabs that are not dead (a session just up is
    /// among them before the next load brings its counter) and the live sessions of the last load.
    pub(super) fn naming(&self) -> (std::collections::BTreeMap<PathBuf, u64>, Vec<(PathBuf, String)>) {
        let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let mut running: Vec<(PathBuf, String)> = self.link.store.as_ref().map(|s| s.state().tabs.iter()
            .filter(|t| self.link.dead.iter().all(|d| d.tab.session != t.session))
            .map(|t| (canonical(&t.project), t.launch_name.clone())).collect()).unwrap_or_default();
        if let Some(data) = &self.data {
            running.extend(data.live().iter().filter_map(|s| Some((canonical(&s.cwd), s.name.clone()?))));
            // A saved conversation of the folder keeps its name too (a Fork's copy is `<folder>-<N>`): not offered again.
            running.extend(data.saved_names().iter().cloned());
        }
        (self.data.as_ref().map(|d| d.session_counters().clone()).unwrap_or_default(), running)
    }
    /// An open row of the project `project_id` (folder `dir`) that is not of the conversation `own` shows the name
    /// `name`: its row (by the one rule of a name), or the name a tab of the window was started with while it has no
    /// row yet. The rows of `own` itself (its reader, the reader of its dead tab) are the conversation being resumed,
    /// not another session: their name is its own and the new tab takes it.
    fn other_tab_shows(&self, project_id: u64, dir: &Path, name: &str, own: &str) -> bool {
        self.model.sessions.iter().any(|s| s.project_id == project_id && s.live && s.card.is_none() && s.name == name && s.claude.as_deref() != Some(own)) || self.link.name_in_use(&[dir], name)
    }
    /// The name of a new session in `dir` when none is given: `<folder>-<N>` (`store::next_session_name`).
    pub(super) fn next_launch_name(&self, dir: &Path) -> String {
        let (counters, running) = self.naming();
        rustam_data::store::next_session_name(dir, &counters, |cwd, name| running.iter().any(|(d, n)| d == cwd && n == name))
    }
    /// Start a session: from "+" (`launch_name`, when none is given, is counted from the folder) or to resume a dead tab.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn begin(&mut self, dir: PathBuf, project_id: u64, launch_name: Option<String>, resume: Option<String>, replaces: Option<String>, cx: &mut Cx) -> bool {
        self.begin_program(vec![self.settings.claude_bin.clone()], dir, project_id, launch_name, resume, replaces, cx)
    }
    /// The same start with another program in the terminal (the "Attach" of a background row runs `claude attach <job>`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn begin_program(&mut self, program: Vec<String>, dir: PathBuf, project_id: u64, launch_name: Option<String>, resume: Option<String>, replaces: Option<String>, cx: &mut Cx) -> bool {
        self.launch_program(program, dir, project_id, launch_name, resume, replaces, false, None, cx)
    }
    /// The start just asked for (`link.waiting`) gets `text` for its input box, pasted once the session is up
    /// ("Continue in new session…"). Nothing without a start on its way.
    pub(super) fn paste_when_up(&mut self, text: String) {
        if let Some(waiting) = self.link.waiting.as_mut() { waiting.paste = Some(text); }
    }
    /// The start itself. `fork`: `resume` is the conversation to branch from (`--fork-session`): a new conversation, so the
    /// launch name goes to Claude Code and the tab does not take the old conversation's id. `prompt`: the first message of a
    /// resumed conversation (the reader's composer); it is not used without `resume`.
    ///
    /// Every start goes through here (the "+" button, the menu's Resume and Fork, `--open-resume`, the reader's Send, the
    /// card's "Resume"), so here is where a conversation is not opened twice (the old hub's dedupe, not for Fork):
    /// when a tab runs it, that tab is selected and nothing starts; its dead tabs are replaced by the new one once it is up.
    /// A conversation that runs outside this window (in another terminal, as a background session) is not resumed a second
    /// time: a toast says where it runs (`refuse_running`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn launch_program(&mut self, program: Vec<String>, dir: PathBuf, project_id: u64, launch_name: Option<String>, resume: Option<String>, replaces: Option<String>, fork: bool, prompt: Option<String>, cx: &mut Cx) -> bool {
        let named = replaces;
        let mut replaces: Vec<String> = Vec::new();
        // The reader's Send is the one start with a first message (`prompt`): its reader stays in view (`show_starting`).
        let select = prompt.is_none();
        if let Some(conversation) = resume.as_deref().filter(|_| !fork) {
            if let Some(session) = self.live_tab_of(conversation) {
                self.link.want = Some(Want { session, by_owner: true, project_id: None });
                if let Some(by_owner) = self.resolve_want(cx) { self.sync_pane(by_owner); }
                return true;
            }
            if self.refuse_running(conversation, cx) { return true; }
            for dead in self.link.dead.iter().filter(|d| d.resume_id().as_deref() == Some(conversation)) {
                if !replaces.contains(&dead.tab.session) { replaces.push(dead.tab.session.clone()); }
            }
        }
        // The old hub's dedupe by `bg_id` (`sessions.rs:709-722`): a tab where the background job is attached now IS
        // that session, so it is shown and nothing starts; its dead tabs are replaced by the new one once it is up.
        if let Some(job) = program.get(1).filter(|a| *a == "attach").and_then(|_| program.get(2)) {
            if let Some(session) = self.live_attach_tab(job) {
                self.link.want = Some(Want { session, by_owner: true, project_id: None });
                if let Some(by_owner) = self.resolve_want(cx) { self.sync_pane(by_owner); }
                return true;
            }
            for dead in self.link.dead.iter().filter(|d| d.tab.kind == TabKind::Attach && attached_job(&d.tab.program) == Some(job.as_str())) {
                if !replaces.contains(&dead.tab.session) { replaces.push(dead.tab.session.clone()); }
            }
        }
        if self.link.waiting.is_some() || self.link.store.is_none() { return false; }
        replaces.retain(|session| named.as_ref() != Some(session));
        let replaces = self.replaced_in_order(named, replaces);
        crate::timing::mark(format_args!("launch: begin {program:?}"));
        let ids = match rustam_client::launch::start_ids() {
            Ok(ids) => ids,
            Err(error) => { self.link.notes.launch = Some(trf("Could not start the session: {0}", &[&error])); self.refresh_note(); self.toast_error(trf("Could not start the session: {0}", &[&error]), cx); return true; }
        };
        self.link.notes.launch = None;
        // Claude Code is the program of the settings (`claude_bin`), whatever its file is called.
        let is_claude = program.first().is_some_and(|p| *p == self.settings.claude_bin);
        // A resumed conversation is started by the name the owner gave it last (`Data::given_name`: "Rename…" here, or a
        // `/rename` in Claude Code after it), over the name its dead tab was started by, and Claude Code is given that
        // name (`rename`), else its own older name comes back with it. A new session, a branch and a conversation never named take
        // the given name or the folder's next one. Counted, not spent: the folder's counter goes on only when a new
        // session is up (`record_started`).
        let known = resume.as_deref().filter(|_| !fork).and_then(|id| self.data.as_ref()?.given_name(id));
        let rename = known.is_some();
        // A resume no caller names (`rustam --open-resume`) keeps the name the conversation has (`Data::kept_name`): the
        // name is the conversation's, so its owner finds it here, not each caller.
        // A name another open tab of the folder shows now is not taken (RU-127 C2: that tab ran this conversation and went
        // on to another one by `/resume` or `/clear`, under the same name): two open tabs of a folder never share a name,
        // the resume takes the folder's next one. The conversation's own reader is no other tab (`other_tab_shows`).
        let kept = || resume.as_deref().filter(|_| !fork).and_then(|id| self.data.as_ref()?.kept_name(id).filter(|name| !self.other_tab_shows(project_id, &dir, name, id)));
        let launch_name = known.or(launch_name).or_else(kept).unwrap_or_else(|| self.next_launch_name(&dir));
        let kind = if fork { TabKind::Fork } else if resume.is_some() { TabKind::Resume } else if program.get(1).is_some_and(|a| a == "attach") { TabKind::Attach } else { TabKind::New };
        let (cols, rows, cell_w, cell_h) = self.link.size.unwrap_or(DEFAULT_SIZE);
        // The plugin's folder of a Claude start comes with its trust's answer (`take_trusts`): checked off the loop.
        let plugin_dirs = Vec::new();
        let fullscreen = is_claude && self.settings.fullscreen;
        let request = SessionRequest { program: program.clone(), project_dir: dir.clone(), launch_name: launch_name.clone(), cols, rows, cell_w, cell_h,
            colors: crate::term::palette::hello_colors(), plugin_dirs, fullscreen, resume: resume.clone(), fork, rename, prompt, claude: is_claude };
        // The ticket comes with the start (`send_start`); until then it is 0, which no answer has.
        let from = (self.state.selected_project, self.state.selected_session);
        self.link.waiting = Some(Waiting { ticket: 0, ids, from, session: None, dir: dir.clone(), launch_name, project_id, program, resume: resume.filter(|_| !fork), replaces, kind, paste: None, reader: None });
        self.state.launching = true;
        // The trust of a folder is Claude Code's own setting: another program does not need it. Claude Code reads it when
        // it starts, so the start goes after it: written off the loop (`Trusts`), the start goes when its answer comes
        // (`take_trusts`, in the loop's pass).
        if is_claude {
            self.link.trust_asks += 1;
            let number = self.link.trust_asks;
            self.link.trusting = Some((number, Box::new(request)));
            self.link.trusts.ask(number, &dir, self.link.hooks.plugin.clone());
            self.refresh_note();
            // The answers already in (only before the window joins its loop: then the write is made in `ask`) are taken
            // the way the loop's pass takes them; with the loop the answer is on its way and comes in a later pass.
            self.take_trusts(cx);
            self.show_starting(select, cx);
            return true;
        }
        if let Some(answer) = self.send_start(request) { self.answer_now(answer); }
        self.refresh_note();
        self.show_starting(select, cx);
        true
    }
    /// The tab of the start on its way is shown and chosen now, in the frame of the click: its row (`Waiting::row`, put
    /// in by `inject_dead`) and its terminal node, which waits for the session (`Pane::hold`) and connects when the
    /// session is `Added` (`settle`). A start that is already over (a hook answered it at once) shows nothing.
    /// `select`: false for a start that carries the reader's message: the reader stays in view with its text until the
    /// session takes it (A5a-02), the new tab is only in the list and is chosen when it is up.
    fn show_starting(&mut self, select: bool, cx: &mut Cx) {
        let Some(waiting) = &self.link.waiting else { return };
        if select { self.link.want = Some(Want { session: waiting.shown().to_owned(), by_owner: true, project_id: Some(waiting.project_id) }); }
        self.reinject_dead();
        crate::timing::mark(format_args!("launch: tab shown"));
        if select && let Some(by_owner) = self.resolve_want(cx) { self.sync_pane(by_owner); }
        self.rebuild(cx);
    }
    /// A failed trust write is the launch note; the start goes on (as in the old hub).
    fn trusted(&mut self, dir: &Path, result: io::Result<bool>) {
        if let Err(error) = result { self.link.notes.launch = Some(trf("Could not record folder trust for {0}: {1}", &[&dir.display(), &error])); }
    }
    /// The start of the session the window waits for (`link.waiting` gets its ticket). It goes to the client's worker
    /// over the window's own bus connection and the window's loop goes on; the answer is `SessionEvent::Started` of this
    /// ticket. Without the window's sessions (tests, the sample) the hook answers at once: that answer is returned.
    fn send_start(&mut self, request: SessionRequest) -> Option<SessionEvent> {
        crate::timing::mark(format_args!("launch: start sent"));
        let (ticket, now) = match self.data.as_ref().and_then(super::data::Data::sessions) {
            Some(sessions) => match sessions.start(request, self.link.waiting.as_ref().map(|w| w.ids.clone()).unwrap_or_default()) { Ok(ticket) => (ticket, None), Err(error) => (0, Some(Err(error))) },
            None => { self.link.tickets += 1; (self.link.tickets, Some((self.link.hooks.start)(request))) }
        };
        if let Some(waiting) = self.link.waiting.as_mut() { waiting.ticket = ticket; }
        now.map(|answer| SessionEvent::Started(ticket, answer))
    }
    /// The answers of the trust writes: the start that waited for one goes now (an answer of no start waiting is let go).
    pub(super) fn take_trusts(&mut self, cx: &mut Cx) {
        while let Some(answer) = self.link.trusts.take() {
            let Some((_, mut request)) = self.link.trusting.take_if(|(number, _)| *number == answer.number) else { continue };
            self.link.plugin_there = Some(answer.plugin.is_some());
            request.plugin_dirs = answer.plugin.into_iter().collect();
            crate::timing::mark(format_args!("launch: folder trust answered {:?}", answer.result.as_ref().map_err(ToString::to_string)));
            self.trusted(&answer.dir, answer.result);
            self.refresh_note();
            // A hook's answer (no client: tests, the sample) is taken as at the start itself (`launch_program`).
            if let Some(answer) = self.send_start(*request) { self.answer_now(answer); }
            self.refresh_note();
            self.rebuild(cx);
        }
    }
    /// The old hub's two refusals of Resume (`sessions.rs:724-766`), in its order: the conversation runs in another
    /// terminal (the store's live record of it, the same the card of `foreign.rs` is built from: the row's `foreign_pid`)
    /// — a toast with "Show", the card's "Show its window"; it runs as a background session of Claude Code (the jobs
    /// alive now, `running_bg`) — a toast with the job's id. True when it was refused (nothing starts).
    /// The row's pid is as old as the last load of the store: the process itself is asked whether it still runs, now, as
    /// the old hub asked (`proc::alive` at the press), so a `claude` that has just exited does not block its Resume.
    fn refuse_running(&mut self, conversation: &str, cx: &mut Cx) -> bool {
        let foreign = self.model.sessions.iter().filter(|r| r.terminal.is_none() && r.claude.as_deref() == Some(conversation)).find_map(|r| r.foreign_pid)
            .filter(|pid| rustam_data::sys::proc::alive(*pid, None));
        if let Some(pid) = foreign {
            let show = super::toast::ToastButton { label: tr("Show").into_owned(), action: Box::new(move |ui, _| { ui.show_window_of(pid); }) };
            self.toast_button_with(trf("This conversation is running in another terminal (pid {0})", &[&pid]), false, Some(show), cx);
            return true;
        }
        let bg = self.running_bg().into_iter().find(|b| b.session_id.as_deref() == Some(conversation)).map(|b| b.id);
        if let Some(bg_id) = bg {
            self.toast(trf("This conversation is running as background session {0}", &[&bg_id]), cx);
            return true;
        }
        false
    }
    /// The news of one batch from the session units, in the order the window must take it: the file and the dead list
    /// first (a session may come and go inside one batch), then the model they were built from, then the selection.
    pub fn session_news(&mut self, model: Option<Model>, events: Vec<SessionEvent>, cx: &mut Cx) {
        let before = self.state.note.clone();
        for event in &events { self.attaching.event(event); }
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
        self.land_when_known(cx);
        // A session that ended while its conversation waited for that to be deleted (`delete.rs`).
        self.after_close_news(&events, cx);
        // A close asked where the tab's bar is not seen found more alive: its window (`close_all.rs`).
        self.held_due(cx);
        // The sessions' answers to the texts this window asked them to paste: a message each (`conversation.rs`).
        for event in events {
            if let SessionEvent::Pasted(id, answer) = event {
                let (ask, refused) = (answer.id, answer.refused.is_some());
                self.ask_pasted(&id, &answer, cx);
                self.draft_pasted(&id, &answer, cx);
                self.paste_answered(&id, answer, cx);
                self.reader_sent_answered(&id, ask, refused, cx);
            }
        }
    }
    /// The tab of a session that is not in the file and whose terminal this window shows now: built from its row (its
    /// project and name) and from what the session last said of itself. `None`: not shown here, or no row, or no store.
    /// A node that another window kept out (`Busy`) or took the view from (`Evicted`) is not this window's view of the
    /// session: the window that has the view makes the tab, and a second window (`--instance`) makes no copy of it.
    fn viewed_tab(&self, id: &str, last: Option<&rustam_client::sessions::SessionInfo>) -> Option<Tab> {
        self.link.store.as_ref()?;
        self.pane.as_ref().filter(|open| open.session == id && !matches!(open.pane.state(), crate::term::PaneState::Busy | crate::term::PaneState::Evicted))?;
        let row = self.model.sessions.iter().find(|s| s.terminal.as_deref() == Some(id))?;
        let project = self.model.projects.iter().find(|p| p.id == row.project_id)?.dir.clone();
        Some(Tab { session: id.to_owned(), project, launch_name: row.name.clone(), program: last.and_then(|l| l.program.clone()).unwrap_or_default(),
            claude_session_id: last.and_then(|l| l.claude_session_id.clone()).or_else(|| row.claude.clone()), kind: TabKind::New, position: 0 })
    }
    /// One piece of news on its own (the model is the one already shown).
    #[cfg(test)]
    pub fn session_event(&mut self, event: SessionEvent, cx: &mut Cx) { self.session_news(None, vec![event], cx); }
    /// State changes: no model, no selection, no drawing.
    fn absorb(&mut self, event: &SessionEvent) -> Absorbed {
        let mut out = Absorbed::default();
        match event {
            SessionEvent::Added(id, welcome) => {
                let (changed, failure) = self.bar_state(id, welcome.state.as_ref());
                out.changed |= changed;
                if failure.is_some() { out.toast = failure; }
                // The shown node of this session takes the session's word on its program, which may come after the node.
                let claude = self.runs_claude(id);
                if let Some(open) = self.pane.as_mut().filter(|open| open.session == *id) { open.pane.set_claude(claude); }
                let before = self.link.dead.len();
                self.link.dead.retain(|d| d.tab.session != *id);
                if self.state.held.as_ref().is_some_and(|h| h.session == *id) { self.state.held = None; }
                out.changed |= self.link.dead.len() != before;
                // Attached (again): the bar no longer says "Disconnected".
                out.changed |= self.state.bars.found(id);
                if let Some(waiting) = self.link.waiting.take_if(|w| w.is_session(id)) {
                    crate::timing::mark(format_args!("launch: session {id} added"));
                    self.state.launching = false;
                    out.reader = waiting.reader;
                    if waiting.kind == TabKind::New { out.started = Some((waiting.dir.clone(), waiting.launch_name.clone())); }
                    let tab = Tab { session: id.clone(), project: waiting.dir, launch_name: waiting.launch_name, program: waiting.program.join(" "), claude_session_id: welcome.claude_session_id.clone().or(waiting.resume), kind: waiting.kind, position: 0 };
                    // The draft of the tab it resumes goes over to it (`draft.rs`): the one the panel wrote for while the
                    // session started, then the tabs leave the file (a draft of another of them goes with its tab).
                    if let Some(from) = self.draft_tab_of(&waiting.replaces) { self.draft_carry(&from, id); }
                    for old in &waiting.replaces {
                        self.write(|w| w.remove_tab(old));
                        self.link.dead.retain(|d| d.tab.session != *old);
                    }
                    // A new tab takes the place after the last one (`put_tab`), as the old hub appends its page.
                    self.write(|w| w.put_tab(tab));
                    self.link.want = Some(Want { session: id.clone(), by_owner: true, project_id: Some(waiting.project_id) });
                    // "Continue in new session…": the session is up and connected; it keeps the text until its input box is ready.
                    if let Some(text) = waiting.paste && let Err(why) = self.paste_when_ready(id, text) { self.link.notes.launch = Some(why); }
                    out.changed = true; out.came_up = true; out.up = Some(id.clone());
                }
            }
            SessionEvent::Changed(id, info) => {
                let (changed, failure) = self.bar_state(id, info.program_state.as_ref());
                out.changed |= changed;
                if failure.is_some() { out.toast = failure; }
                let known = self.link.store.as_ref().and_then(|s| s.state().tabs.iter().find(|t| t.session == *id)).cloned();
                if let (Some(tab), Some(claude)) = (known, info.claude_session_id.clone())
                    && tab.claude_session_id.as_deref() != Some(claude.as_str()) {
                    self.write(|w| w.put_tab(Tab { claude_session_id: Some(claude), ..tab }));
                }
            }
            SessionEvent::StartFailed(job) => {
                if let Some(waiting) = self.link.waiting.take_if(|w| w.is_job(*job)) {
                    self.launch_failed(&waiting, trf("Could not start the session: {0}", &[&StartError::JobFailed]), &mut out);
                }
            }
            // The unit is up and its socket did not take this window: a start waited for is over; a session shown says
            // "Disconnected" on its bar and Enter tries once more (`bar_enter`).
            SessionEvent::ConnectFailed(id, reason) => {
                if let Some(waiting) = self.link.waiting.take_if(|w| w.is_session(id)) {
                    // As in the old hub, a session this window started does not run on without its tab (its spawn callback
                    // stops a process whose tab is gone: "do not leave an orphan"): its unit is stopped.
                    self.launch_failed(&waiting, trf("Could not connect to the new session: {0}; its unit is stopped", &[&reason]), &mut out);
                    self.stop_unit(id);
                } else if self.model.sessions.iter().any(|s| s.terminal.as_deref() == Some(id.as_str())) {
                    self.state.bars.lost(id, reason);
                    out.changed = true;
                }
            }
            // This window's connection to the session closed: nothing asked through it is answered. A session that may
            // still run (it did not say `Closing`) says so on its bar until it is attached again; a session that is ending
            // goes with its unit (`Removed`).
            SessionEvent::Disconnected { id, reason, ending } => {
                if self.state.bars.disconnected(id, reason, !*ending) { self.after_close_dropped(id); }
                self.answers_lost(id, &trf("the connection closed ({0})", &[&reason]), &mut out);
                out.changed = true;
            }
            // The session manager left the bus: a line in the window's log; nothing here waits on it (a start on its way
            // comes up through its own connection or the client's comparison of the list when the manager is back).
            SessionEvent::UnitsLost(reason) => eprintln!("rustam: sessions: lost the session manager: {reason}"),
            // The client compares its list itself and sends what changed (`Removed`, `Added`).
            SessionEvent::UnitsBack => {}
            // The sessions' bus is open and its first list compared: the tabs of the file without a live session are the
            // dead ones now (none are judged when the bus could not be reached).
            SessionEvent::UnitsReady(result) => {
                let before = self.link.dead.len();
                self.sessions_up(result.as_ref().ok().cloned());
                out.changed |= self.link.dead.len() != before;
                // The memory budget of rustam: the main window gives the work slice its budget (and starts it), any other
                // window only looks at it.
                self.budget_inputs.bus_up = result.is_ok();
                if result.is_ok() { self.apply_budget(true); }
            }
            // The answer to the budget given: its failure is said (the slice then runs on without it, or not at all).
            SessionEvent::BudgetSet(result) => {
                out.changed |= self.state.memory.set_raising(false);
                if let Err(why) = result { eprintln!("rustam: memory budget: {why}"); out.toast = Some(trf("Could not set the memory budget: {0}", &[&why])); }
            }
            // The work slice's reading: the strip, the list and the rows' marks change when what they show did.
            SessionEvent::Budget(budget) => out.changed |= self.memory_told(*budget, None),
            // The children paused before the fence: one desktop notification each, closed when the pause goes.
            SessionEvent::FencePaused(paused) => self.fence_paused(paused.clone()),
            // The row goes away with the model; a tab of the file becomes a dead one, with what the journal knows of it.
            SessionEvent::Alive(id, alive) => { out.changed = true; if let Some(why) = self.bar_alive(id, alive.clone()) { out.toast = Some(why); } }
            SessionEvent::Removed(id, last) => {
                // A start whose session ended before this window was attached to it (A4-01): the launch is over.
                if let Some(waiting) = self.link.waiting.take_if(|w| w.is_session(id)) {
                    self.launch_failed(&waiting, tr("Could not start the session: it ended before it came up").into_owned(), &mut out);
                }
                self.answers_lost(id, &tr("the session ended"), &mut out);
                // A paste its terminal asked and the board has not answered goes with the session (`Askers::session_gone`).
                if self.pastes.session_gone(id) && out.toast.is_none() {
                    out.toast = Some(super::conversation::paste_not_reached(&self.paste_tab_name(id), &tr("the session ended")));
                }
                let by_owner = self.state.bars.closed_by_owner(id);
                self.state.bars.forget(id);
                self.state.memory.forget_session(id);
                self.ask_session_gone(id);
                self.drafts.session_gone(id);
                // The owner closed it from this window: its tab goes with it, as a closed reader tab goes. No last screen
                // and no card stay; its conversation is in the column's saved ones, read only when the owner picks it.
                if by_owner {
                    let shown = self.selected_tab_session().as_deref() == Some(id.as_str());
                    self.write(|w| w.remove_tab(id));
                    self.link.dead.retain(|d| d.tab.session != *id);
                    if self.state.held.as_ref().is_some_and(|h| h.session == *id) { self.state.held = None; }
                    // The tabs beside it are read now, while the model still has its row where the column showed it.
                    if shown { out.closed = Some(self.tabs_beside_selected()); }
                    out.changed = true;
                    return out;
                }
                let stored = self.link.store.as_ref().and_then(|s| s.state().tabs.iter().find(|t| t.session == *id)).cloned();
                // A session this window did not start (`rustam-ctl run`) has no tab in the file. Ended while this window
                // showed it, it becomes a tab of this window now, so its last screen stays with the strip "Session ended"
                // as the screen of the window's own tab does (and comes back as a card until the owner closes it).
                let tab = stored.or_else(|| {
                    let tab = self.viewed_tab(id, last.as_ref())?;
                    self.write(|w| w.put_tab(tab.clone()));
                    Some(tab)
                });
                if let Some(tab) = tab.filter(|t| self.link.dead.iter().all(|d| d.tab.session != t.session)) {
                    // What the journal says of it comes by `SessionEvent::Journal` (read off the window's loop).
                    // The font scale of the tab is the terminal node's state: it is read here, the one place where the node
                    // that showed the tab and the tab's end meet (a tab that was not open has no node, so its scale is 1).
                    let font_scale = self.pane.as_ref().filter(|open| open.session == *id).map_or(1.0, |open| open.pane.font_scale());
                    let dead = Dead { tab, record: None, ended: true, font_scale };
                    // The terminal node of this session keeps its last screen: the tab shows it with the strip "Session
                    // ended" until another row is chosen, and the row that stands for the tab now is chosen in its place.
                    if self.pane.as_ref().is_some_and(|open| open.session == *id) {
                        self.state.held = Some(Held { session: id.clone(), conversation: dead.resume_id(), can_resume: dead.can_resume(&self.settings.claude_bin) });
                        self.link.want = Some(Want { session: id.clone(), by_owner: false, project_id: None });
                    }
                    self.link.dead.push(dead);
                    self.read_journal(id);
                    out.changed = true;
                }
            }
            // systemd's answer to this window's start: the start now waits for its session (`Added`), or it is over.
            SessionEvent::Started(ticket, result) => {
                crate::timing::mark(format_args!("launch: systemd answered {}", result.is_ok()));
                match result {
                    Ok(pending) => if let Some(waiting) = self.link.waiting.as_mut().filter(|w| w.ticket == *ticket && w.session.is_none()) {
                        let shown = waiting.shown().to_owned();
                        waiting.session = Some(pending.clone());
                        // The first try's name was taken: the tab shown at the click is the one of the try systemd took.
                        if shown != pending.id {
                            self.link.want = Some(Want { session: pending.id.clone(), by_owner: true, project_id: Some(waiting.project_id) });
                            self.model.sessions.retain(|s| s.terminal.as_deref() != Some(shown.as_str()));
                            out.changed = true;
                        }
                    },
                    Err(error) => if let Some(waiting) = self.link.waiting.take_if(|w| w.ticket == *ticket && w.session.is_none()) {
                        self.launch_failed(&waiting, trf("Could not start the session: {0}", &[&error]), &mut out);
                    },
                }
            }
            // The daemon a launch needed did not start; its session comes all the same.
            SessionEvent::DaemonFailed(failure) => out.toast = Some(daemon_failed_words(failure)),
            SessionEvent::Stopped(id, result) => {
                self.state.bars.stopping(id, false);
                if let Err(error) = result { self.set_command_note(Some(trf("Could not stop {0}: {1}", &[&id, &error]))); }
                // A unit of the work slice (`memory.rs` "Stop") leaves the list; the list is read again.
                self.memory_stopped(id, result.is_ok());
                out.changed = true;
            }
            SessionEvent::Focused(result) => self.set_command_note(result.as_ref().err().map(|e| trf("Could not bring the window forward: {0}", &[e]))),
            // The journal's record of a dead tab: its card says it, and the strip over its last screen knows its conversation.
            SessionEvent::Journal(id, record) => {
                // The conversation the session ran, as the session itself journaled it when it learned it: the reader of
                // that conversation finds the session's reports by it (`report.rs`).
                let known = record.as_ref().ok().and_then(Option::as_ref);
                if self.reports.learn(id, known) { out.changed = true; }
                if let Some(dead) = self.link.dead.iter_mut().find(|d| d.tab.session == *id && d.record.is_none()) {
                    dead.record = Some(record.clone());
                    let (conversation, can_resume) = (dead.resume_id(), dead.can_resume(&self.settings.claude_bin));
                    if let Some(held) = self.state.held.as_mut().filter(|h| h.session == *id) { held.conversation = conversation; held.can_resume = can_resume; }
                    out.changed = true;
                }
            }
            SessionEvent::Bell(_) | SessionEvent::NewerPeer(_) | SessionEvent::Pasted(..) => {}
        }
        out
    }
    /// After the model: a launch that came up selects its row.
    fn settle(&mut self, absorbed: Absorbed, cx: &mut Cx, note_before: &Option<String>) {
        if let Some((project, session)) = absorbed.back {
            let from = self.selection();
            self.reselect(cx, |s| { s.project = project; s.session = session; });
            self.tell_moved(from, &self.model, "the start failed: back to what was chosen before it");
            self.sync_pane(false);
            // The file named the failed start's tab as the project's chosen one (`show_starting`): it names this one again.
            self.persist_project();
            self.persist_tab();
        }
        if absorbed.failed { self.reader_start_failed(absorbed.reader, cx); }
        if let Some(why) = absorbed.toast { self.toast_error(why, cx); }
        if let Some((cwd, name)) = absorbed.started { self.record_started(cwd, name, cx); }
        // The closed tab was the shown one (e2-live, 25.11): the tab beside it is chosen as by the owner — its terminal
        // takes the keyboard and the file names it, so the next start comes back to it; the project's overview only when
        // no tab is left.
        if let Some(beside) = absorbed.closed {
            let open: Vec<u64> = super::view::column_groups(&self.model, &self.state).0.iter().map(|s| s.id).collect();
            let next = beside.into_iter().find(|id| open.contains(id));
            self.reselect(cx, |s| s.session = next);
            self.persist_tab();
            self.sync_pane(next.is_some());
            // The model that took the closed tab's row chose the tab beside it already (`Ui::keep_chosen_row`), with its
            // node and without the keyboard, as for a row that went by itself: the owner's close gives it the keyboard.
            if next.is_some() && self.keys == super::keyboard::Holder::Window && self.dialog.is_none() { self.give_keys(super::keyboard::Holder::Terminal); }
        }
        if absorbed.came_up {
            // The message of the composer is on its way into the new session: the field is empty now (only the field
            // whose message this start carries; another start coming up leaves a draft alone).
            if let Some(reader) = absorbed.reader { self.reader.compose_done(reader); }
            self.reinject_dead();
            if let Some(by_owner) = self.resolve_want(cx) { self.sync_pane(by_owner); }
        }
        // The node made at the click is kept (the row has the same id) and connects now, with the redo key of its program.
        if let Some(id) = absorbed.up && self.pane.as_ref().is_some_and(|open| open.session == id && open.pane.is_held()) {
            let redo = self.redo_for(&id);
            let claude = self.runs_claude(&id);
            self.with_pane(cx, |pane, cx| { pane.set_redo(redo); pane.set_claude(claude); pane.release(cx); });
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
    use super::super::foreign::tests::TestDir;

    const P: &str = "/w/p";
    /// A test's own folder; it goes when the test drops this.
    fn dir(name: &str) -> TestDir { TestDir::new("u-s1", name) }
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
    /// and the stored conversations `c-a`, `c-b`, `c-z`. Starts are recorded and answered `n1`, `n2`… The file's folder
    /// (the transcripts are there too) goes when the test drops the file.
    fn window(name: &str, change: impl FnOnce(&mut WindowState)) -> (Ui, Cx, Starts, TestDir) { window_at(name, false, |_| {}, change) }
    /// The same, `hears`: the window hears sessions (its start's rows are in once `Attaching` says so); `first` changes
    /// the first model before it comes.
    fn window_at(name: &str, hears: bool, first: impl FnOnce(&mut Model), change: impl FnOnce(&mut WindowState)) -> (Ui, Cx, Starts, TestDir) {
        let path = dir(name).file("window.json");
        let d = path.parent().unwrap().to_path_buf();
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
        ui.link.hooks.plugin = std::sync::Arc::new(|| None);
        ui.link.trusts.work = Arc::new(|_| Ok(true));
        ui.link.hooks.stop = Box::new(|_| Ok(()));
        ui.link.hooks.start = Box::new(move |request| { log.borrow_mut().push(request); let n = log.borrow().len(); Ok(PendingSession { id: format!("n{n}"), job: n as u32 }) });
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        ui.open_state(path.clone());
        ui.sessions_up(Some(vec!["t-live".into()]));
        ui.link.hears_sessions = hears;
        let mut model = Model { projects: vec![project()], sessions: vec![live_row("t-live", "c-live"), stored_row("c-z", &d), stored_row("c-b", &d), stored_row("c-a", &d)], ..Model::default() };
        first(&mut model);
        ui.apply_model(model, &mut cx);
        (ui, cx, starts, path)
    }
    const Q: &str = "/w/q";
    /// The second project's row and a live rustam session's row in it (`ended`: its program exited, the tab stays).
    fn project_q() -> ProjectRow { ProjectRow { id: stable_id(Q), name: "q".into(), path: Q.into(), dir: Q.into(), ..project() } }
    fn q_row(session: &str, ended: bool) -> SessionRow {
        let state = if ended { ProgramState::Exited { code: Some(0), signal: None } } else { ProgramState::Running };
        SessionRow { project_id: stable_id(Q), own: Some(super::super::model::OwnState { state: Some(state), agents: 0, tasks: 0, shell: None }), ..live_row(session, &format!("c-{session}")) }
    }
    /// `window` with a second project whose column holds `q` (its tabs `q-…`, not in the file), the first project chosen.
    fn two_projects(name: &str, q: Vec<SessionRow>, change: impl FnOnce(&mut WindowState)) -> (Ui, Cx, TestDir) {
        let (ui, cx, _, path) = window_at(name, false, |m| { m.projects.push(project_q()); m.sessions.extend(q); }, change);
        (ui, cx, path)
    }
    /// The project at `n` in the list opened as the owner's click opens it (the script's `select-project`).
    fn open(ui: &mut Ui, cx: &mut Cx, n: u64) { ui.run_script(super::super::ScriptAction::SelectProject(n), cx); }
    fn shown(ui: &Ui) -> (u64, Option<u64>, Option<String>) { (ui.state.selected_project, ui.state.selected_session, ui.pane.as_ref().map(|o| o.session.clone())) }

    /// The owner's word 2.12: a project opened comes back to its remembered tab (A's tab → B → A again = that tab), the
    /// terminal shown with the keyboard; a project with no remembered tab lands on the top running row of its column.
    #[test]
    fn an_opened_project_comes_back_to_its_remembered_tab() {
        let (mut ui, mut cx, path) = two_projects("land-back", vec![q_row("q-1", false), q_row("q-2", false)], |w| { w.selected_tab.insert(P.into(), "t-live".into()); });
        assert_eq!(shown(&ui), (stable_id(P), Some(stable_id("t-live")), Some("t-live".into())), "the start: the tab of the last run");
        open(&mut ui, &mut cx, 1);
        assert_eq!(shown(&ui), (stable_id(Q), Some(stable_id("q-1")), Some("q-1".into())), "nothing remembered: the top running row");
        ui.run_script(super::super::ScriptAction::SelectSession(1), &mut cx);
        assert_eq!(ui.state.selected_session, Some(stable_id("q-2")));
        open(&mut ui, &mut cx, 0);
        assert_eq!(shown(&ui), (stable_id(P), Some(stable_id("t-live")), Some("t-live".into())), "back to the first project: its tab");
        assert!(ui.term_keys(), "the keyboard is in its terminal: the owner types without a click");
        open(&mut ui, &mut cx, 1);
        assert_eq!(shown(&ui), (stable_id(Q), Some(stable_id("q-2")), Some("q-2".into())), "back to the second: the tab chosen in it");
        assert!(ui.term_keys());
        ui.flush_state();
        assert_eq!((saved(&path).overview_active, saved(&path).selected_tab.get(Path::new(Q)).cloned()), (false, Some("q-2".into())), "the next start comes back to it");
    }
    /// The remembered tab is closed: the top row whose session runs (an ended tab is passed over); none runs: the overview.
    /// The overview the owner chose keeps the tab: leaving the project and coming back shows that tab again.
    #[test]
    fn a_closed_remembered_tab_gives_the_top_running_row_then_the_overview() {
        let (mut ui, mut cx, _path) = two_projects("land-closed", vec![q_row("q-1", true), q_row("q-2", false)], |w| { w.selected_tab.insert(Q.into(), "q-gone".into()); });
        open(&mut ui, &mut cx, 1);
        assert_eq!(shown(&ui), (stable_id(Q), Some(stable_id("q-2")), Some("q-2".into())), "the ended q-1 does not run: q-2");
        let (mut ui, mut cx, _path) = two_projects("land-none", vec![q_row("q-1", true)], |w| { w.selected_tab.insert(Q.into(), "q-gone".into()); });
        open(&mut ui, &mut cx, 1);
        assert_eq!(shown(&ui), (stable_id(Q), None, None), "nothing runs: the overview");
        let (mut ui, mut cx, path) = two_projects("land-overview", vec![q_row("q-1", false), q_row("q-2", false)], |_| {});
        assert_eq!(ui.state.selected_session, Some(stable_id("t-live")), "nothing remembered at the start: the top running row");
        ui.click_fixed(super::super::Fixed::Overview, &mut cx);
        ui.sync_pane(false);
        assert_eq!(shown(&ui), (stable_id(P), None, None), "the overview the owner asked for");
        open(&mut ui, &mut cx, 1);
        open(&mut ui, &mut cx, 0);
        assert_eq!(shown(&ui), (stable_id(P), Some(stable_id("t-live")), Some("t-live".into())), "away and back: the tab the overview kept");
        ui.flush_state();
        assert_eq!(saved(&path).selected_tab.get(Path::new(P)).map(String::as_str), Some("t-live"));
    }
    /// The moves that choose a row of another project right after its page (a session of the script, a toast's Show) go
    /// to the page alone first: the project's remembered tab is not chosen on the way.
    #[test]
    fn a_session_opened_in_another_project_is_not_preceded_by_its_remembered_tab() {
        let (mut ui, mut cx, _path) = two_projects("land-open-session", vec![q_row("q-1", false), q_row("q-2", false)], |w| { w.selected_tab.insert(Q.into(), "q-2".into()); });
        assert!(ui.select_project(stable_id(Q), &mut cx));
        assert_eq!(ui.state.selected_session, None, "the move to the page alone");
        assert!(ui.select_project(stable_id(P), &mut cx));
        ui.run_script(super::super::ScriptAction::OpenSession("q-1".into()), &mut cx);
        assert_eq!(shown(&ui), (stable_id(Q), Some(stable_id("q-1")), Some("q-1".into())));
    }
    /// The start lands as an opening does: a remembered tab that is closed gives the top running row; the rows of a window
    /// that hears sessions come only as its sessions do, so the page waits for them (none is judged closed before).
    #[test]
    fn the_start_with_a_closed_remembered_tab_lands_once_its_rows_are_in() {
        let (ui, _, _, _path) = window("land-start", |w| { w.selected_tab.insert(P.into(), "t-gone".into()); });
        assert_eq!(shown(&ui), (stable_id(P), Some(stable_id("t-live")), Some("t-live".into())), "closed: the top running row");
        let (mut ui, mut cx, _, _path) = window_at("land-start-late", true, |m| m.sessions.retain(|s| s.terminal.is_none()), |w| { w.selected_tab.insert(P.into(), "t-gone".into()); });
        assert_eq!(shown(&ui), (stable_id(P), None, None), "the sessions are not in: the page waits");
        ui.session_news(None, vec![SessionEvent::UnitsReady(Ok(vec!["t-live".into()]))], &mut cx);
        assert_eq!(ui.state.selected_session, None, "listed, not come yet");
        let mut model = ui.model.clone();
        model.sessions.retain(|s| !made_by_dead_list(s));
        model.sessions.insert(0, live_row("t-live", "c-live"));
        ui.session_news(Some(model), vec![SessionEvent::Added("t-live".into(), welcome())], &mut cx);
        assert_eq!(shown(&ui), (stable_id(P), Some(stable_id("t-live")), Some("t-live".into())), "in: the top running row");
        assert!(ui.term_keys(), "with the keyboard, as the tab of the last run");
        // The remembered tab itself comes late: it is the one chosen, not the first running row before it.
        let (mut ui, mut cx, _, _path) = window_at("land-start-own", true, |m| m.sessions.retain(|s| s.terminal.is_none()), |w| { w.selected_tab.insert(P.into(), "t-live".into()); });
        let mut model = ui.model.clone();
        model.sessions.retain(|s| !made_by_dead_list(s));
        model.sessions.insert(0, live_row("t-other", "c-other"));
        model.sessions.push(live_row("t-live", "c-live"));
        ui.session_news(Some(model), vec![SessionEvent::UnitsReady(Ok(vec!["t-live".into(), "t-other".into()])), SessionEvent::Added("t-other".into(), welcome()), SessionEvent::Added("t-live".into(), welcome())], &mut cx);
        assert_eq!(shown(&ui), (stable_id(P), Some(stable_id("t-live")), Some("t-live".into())));
    }
    fn names(ui: &Ui) -> Vec<String> { ui.model.sessions.iter().map(|s| s.name.clone()).collect() }
    fn welcome() -> Welcome {
        Welcome { proto: 1, id: None, program_pid: Some(7), program_name: Some("claude".into()), cwd: Some(P.into()), title: None, state: None,
            claude_session_id: None, agents: Agents::default(), stream_status: None, activity: None, cols: None, rows: None, build: None, claude: None }
    }
    fn saved(path: &Path) -> WindowState { Store::open(path.to_path_buf()).0.state().clone() }

    #[test]
    fn tabs_come_back_in_their_places_a_dead_one_with_a_transcript_as_its_reader_without_one_as_a_card() {
        let (ui, _, _, _state) = window("restore", |w| { w.selected_tab.insert(P.into(), "t-read".into()); });
        assert_eq!(names(&ui), ["c-a", "t-card-name", "t-live", "c-b", "c-z"], "places 0..3, then the rows that are no tabs");
        let cards: Vec<_> = ui.model.sessions.iter().filter_map(|s| s.card.as_ref()).map(|c| c.session.as_str()).collect();
        assert_eq!(cards, ["t-card"], "only the dead tab without a transcript is a card");
        assert_eq!(ui.state.selected_session, Some(stable_id("c-a")), "the chosen tab came back as the reader of its conversation");
        assert!(super::super::view::selected_reader(&ui.model, &ui.state).is_some_and(|(_, p)| p.is_file()));
        assert_eq!(ui.tab_row("t-reader").map(|r| r.id), Some(stable_id("c-b")), "a tab opened only to read is the reader again");
    }
    /// The rows the window makes itself keep English words in the model ("Read-only"); the rail says them in the window's
    /// language when it draws them, so a switch to Russian shows "Только чтение" at once.
    #[test]
    fn the_read_only_rows_are_said_in_the_language_of_the_window() {
        fn shown(node: &rustam_tree::Node, out: &mut Vec<String>) {
            if let rustam_tree::Kind::Leaf(rustam_tree::Leaf::Text(spec)) = &node.kind { out.push(spec.spans.iter().map(|s| s.text.as_str()).collect()); }
            for child in &node.children { shown(child, out); }
        }
        let (mut ui, mut cx, _, _state) = window("u-s2-language", |_| {});
        let says = |ui: &Ui, text: &str| { let mut all = Vec::new(); shown(&ui.root, &mut all); all.iter().any(|t| t == text) };
        assert!(says(&ui, READ_ONLY), "English at first");
        ui.set_language(crate::i18n::Lang::Ru, &mut cx);
        let (russian, english_left) = (says(&ui, "Только чтение"), says(&ui, READ_ONLY));
        crate::i18n::set(crate::i18n::Lang::En);
        assert!(russian && !english_left, "the row says it in Russian after the switch");
        assert!(ui.model.sessions.iter().any(|s| s.subtitle == READ_ONLY), "the model keeps the English words");
    }
    /// The live tab of the last run comes back with the keyboard in its terminal (the old hub's `select_page` →
    /// `focus_page`): the owner types without a click first. A reader that comes back has no terminal to give it to.
    #[test]
    fn the_live_tab_of_the_last_run_comes_back_with_the_keyboard() {
        let (ui, _, _, _state) = window("restore-keys", |w| { w.selected_tab.insert(P.into(), "t-live".into()); });
        assert_eq!(ui.state.selected_session, Some(stable_id("t-live")));
        assert!(ui.pane.is_some() && ui.term_keys(), "the returned terminal has the keyboard");
        let (ui, _, _, _state) = window("restore-keys-reader", |w| { w.selected_tab.insert(P.into(), "t-read".into()); });
        assert!(ui.pane.is_none() && !ui.term_keys(), "a reader came back: no terminal, no keyboard for one");
    }
    /// The readers of dead tabs are open rows that say "Read-only"; dragging an open row moves the places of the tabs in
    /// the file (the other tabs' numbers are reused, nothing else changes), Ctrl+Tab follows, and a new model keeps it.
    #[test]
    fn an_open_row_dragged_moves_the_places_of_the_tabs_and_readers_say_read_only() {
        let (mut ui, mut cx, _, path) = window("u-s2-reorder", |_| {});
        let open = |ui: &Ui| super::super::view::column_groups(&ui.model, &ui.state).0.iter().map(|s| s.name.clone()).collect::<Vec<_>>();
        assert_eq!(open(&ui), ["c-a", "t-card-name", "t-live", "c-b"], "the readers of dead tabs stand with the open rows");
        let subtitle = |ui: &Ui, name: &str| ui.model.sessions.iter().find(|s| s.name == name).map(|s| s.subtitle.clone()).unwrap();
        assert_eq!((subtitle(&ui, "c-a"), subtitle(&ui, "c-b")), (READ_ONLY.to_string(), READ_ONLY.to_string()));
        assert_ne!(subtitle(&ui, "c-z"), READ_ONLY, "a stored conversation that is no tab is not a reader tab");
        assert_ne!(subtitle(&ui, "t-live"), READ_ONLY);
        // a live row that is no tab of the file (a conversation in another terminal) has no place to keep
        let foreign = SessionRow { terminal: None, foreign_pid: Some(9), transcript: None, ..live_row("x", "c-x2") };
        assert!(!ui.keeps_place(&foreign) && ui.keeps_place(&ui.model.sessions[0]));
        ui.flush_state();
        ui.run_script(super::super::ScriptAction::DragOpen(0, 2), &mut cx);
        assert_eq!(open(&ui), ["t-card-name", "t-live", "c-a", "c-b"]);
        let ring: Vec<u64> = super::super::view::session_ring(&ui.model, &ui.state);
        assert_eq!(&ring[..3], &[stable_id("t-card"), stable_id("t-live"), stable_id("c-a")], "Ctrl+Tab walks the new order");
        let places = |w: &WindowState| w.tabs.iter().map(|t| (t.session.clone(), t.position)).collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(places(&saved(&path))["t-read"], 0, "not written before the save time");
        assert!(ui.flush_state());
        let file = places(&saved(&path));
        assert_eq!((file["t-card"], file["t-live"], file["t-read"], file["t-reader"]), (0, 1, 2, 3));
        // the next model from the data is put in the order of the file
        let again = ui.model.clone();
        ui.apply_model(again, &mut cx);
        assert_eq!(open(&ui), ["t-card-name", "t-live", "c-a", "c-b"]);
    }
    /// A "Read-only" row takes a draft (owner 3.12: no draft could be written for it): it is kept under the row's dead tab,
    /// which a resume carries to the new session; Send is refused with the reason and the draft stays.
    #[test]
    fn a_reader_row_takes_a_draft_kept_under_its_dead_tab() {
        let (mut ui, mut cx, _, _path) = window("reader-draft", |_| {});
        ui.state.selected_session = Some(stable_id("c-a"));
        let target = ui.draft_target().expect("a reader row has a draft");
        assert_eq!((target.session.as_str(), target.read_only, target.live), ("t-read", true, false));
        ui.draft_field("t-read").paste("later");
        ui.draft_save("t-read");
        assert!(ui.draft_send(true, &mut cx));
        assert_eq!(ui.saved_draft("t-read").as_deref(), Some("later"), "refused, the draft stays");
        assert!(ui.toasts.current().is_some_and(|(t, _)| t.contains("read-only")), "{:?}", ui.toasts.current());
        // Closed, the tab takes its draft with it, the open editor too (critic 3.12: the editor outlived the tab, and the
        // same conversation opened again showed the old draft).
        assert!(ui.close_reader(stable_id("c-a"), &mut cx));
        assert!(!ui.draft_editing("t-read") && ui.saved_draft("t-read").is_none(), "the draft went with its tab");
    }
    /// Owner 5.12: a draft written for a "Read-only" row was gone once the conversation was resumed. With the panel open
    /// the tab of the start on its way is the chosen row, and the layout made its editor: an empty one, under the id of a
    /// session that had no draft yet, which then hid the text the resume carried over. The draft of a start on its way is
    /// the draft of the tab it resumes, and its editor goes over with the text.
    #[test]
    fn a_draft_written_for_a_reader_row_is_in_the_open_editor_of_the_session_that_resumes_it() {
        let (mut ui, mut cx, starts, _path) = window("reader-draft-resume", |_| {});
        ui.state.selected_session = Some(stable_id("c-a"));
        assert!(ui.draft_toggle() && ui.drafts.is_open());
        ui.draft_field("t-read").paste("later");
        ui.draft_save("t-read");
        assert!(ui.begin(P.into(), stable_id(P), None, Some("c-a".into()), None, &mut cx));
        assert_eq!((starts.borrow().len(), ui.state.selected_session), (1, Some(stable_id("n1"))), "the tab of the start is chosen");
        ui.rebuild(&mut cx);
        let during = ui.draft_target().expect("the start on its way has a draft");
        assert_eq!((during.session.as_str(), ui.draft_text(&during.session).as_str()), ("t-read", "later"), "the draft of the tab it resumes");
        // written while the session starts: the same draft
        ui.draft_field(&during.session).paste(" on");
        ui.draft_save(&during.session);
        ui.session_news(None, vec![SessionEvent::Added("n1".into(), welcome())], &mut cx);
        ui.rebuild(&mut cx);
        let target = ui.draft_target().expect("the resumed session has a draft");
        assert_eq!((target.session.as_str(), target.read_only), ("n1", false));
        assert_eq!((ui.draft_text("n1").as_str(), ui.saved_draft("n1").as_deref(), ui.saved_draft("t-read")), ("later on", Some("later on"), None));
        assert!(ui.draft_editing("n1") && !ui.draft_editing("t-read"), "the editor went over with its text");
    }
    /// Critic 5.12: several dead tabs of one conversation, each with a draft. The session takes the draft of the tab the
    /// draft panel wrote for: the one the reader row stands for (the first by place), or the tab the owner resumed by name.
    #[test]
    fn of_several_dead_tabs_the_session_takes_the_draft_of_the_tab_the_panel_wrote_for() {
        let two = |w: &mut WindowState| {
            w.tabs.push(tab("t-read2", "c-a", TabKind::Resume, 5));
            w.set_draft("t-read2", "second");
            w.set_draft("t-read", "first");
        };
        let (mut ui, mut cx, _starts, _path) = window("draft-two-row", two);
        ui.state.selected_session = Some(stable_id("c-a"));
        assert_eq!(ui.draft_target().map(|t| t.session), Some("t-read".to_owned()));
        assert!(ui.begin(P.into(), stable_id(P), None, Some("c-a".into()), None, &mut cx));
        assert_eq!(ui.link.waiting.as_ref().map(|w| w.replaces.clone()), Some(vec!["t-read".to_string(), "t-read2".to_string()]), "by place");
        ui.session_news(None, vec![SessionEvent::Added("n1".into(), welcome())], &mut cx);
        assert_eq!((ui.saved_draft("n1").as_deref(), ui.saved_draft("t-read"), ui.saved_draft("t-read2")), (Some("first"), None, None));
        let (mut ui, mut cx, _starts, _path) = window("draft-two-named", two);
        assert!(ui.begin(P.into(), stable_id(P), None, Some("c-a".into()), Some("t-read2".into()), &mut cx));
        assert_eq!(ui.starting_draft_tab("n1").as_deref(), Some("t-read2"), "the tab resumed by name");
        ui.session_news(None, vec![SessionEvent::Added("n1".into(), welcome())], &mut cx);
        assert_eq!(ui.saved_draft("n1").as_deref(), Some("second"));
    }
    /// A start that fails leaves the draft with the tab it was to resume.
    #[test]
    fn a_resume_that_fails_leaves_the_draft_with_its_tab() {
        let (mut ui, mut cx, _starts, _path) = window("reader-draft-failed", |_| {});
        ui.state.selected_session = Some(stable_id("c-a"));
        assert!(ui.draft_toggle());
        ui.draft_field("t-read").paste("later");
        ui.draft_save("t-read");
        assert!(ui.begin(P.into(), stable_id(P), None, Some("c-a".into()), None, &mut cx));
        ui.rebuild(&mut cx);
        ui.session_news(None, vec![SessionEvent::StartFailed(1)], &mut cx);
        ui.rebuild(&mut cx);
        assert_eq!(ui.saved_draft("t-read").as_deref(), Some("later"));
        assert!(!ui.draft_editing("n1") && ui.saved_draft("n1").is_none(), "nothing is kept under the session that never came");
        ui.state.selected_session = Some(stable_id("c-a"));
        assert_eq!(ui.draft_target().map(|t| t.session), Some("t-read".to_owned()));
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
        next.open_state(path.to_path_buf());
        next.apply_model(Model { projects: vec![project()], ..Model::default() }, &mut cx);
        assert_eq!(next.state.selected_session, None);
    }
    /// A chosen saved conversation that is no tab is written as the old hub wrote it (the selected reader tab of that
    /// conversation) and comes back chosen at the next start; one the store no longer has is a closed tab: the top running
    /// row is chosen (`landing`), nothing is waited for.
    #[test]
    fn a_chosen_saved_conversation_comes_back_and_a_gone_one_gives_the_top_running_row() {
        let (mut ui, _, _, path) = window("plain-save", |_| {});
        ui.state.selected_session = Some(stable_id("c-z"));
        assert!(ui.persist_tab());
        ui.close();
        assert_eq!((saved(&path).overview_active, saved(&path).selected_tab.get(Path::new(P)).cloned()), (false, Some(reader_session("c-z"))));
        let (ui, _, _, _state) = window("plain-back", |w| { w.selected_tab.insert(P.into(), reader_session("c-z")); });
        assert_eq!(ui.state.selected_session, Some(stable_id("c-z")), "the saved conversation is chosen again");
        assert!(ui.link.want.is_none());
        let (ui, _, _, _state) = window("plain-gone", |w| { w.selected_tab.insert(P.into(), reader_session("c-gone")); });
        assert_eq!((ui.state.selected_session, ui.link.want.is_none(), ui.link.landing), (Some(stable_id("t-live")), true, None), "gone: the top running row, nothing waited for");
        assert_eq!(ui.state.selected_project, stable_id(P), "the project of the last run stays");
    }
    /// The old hub's dedupe by `bg_id`: Attach of a job whose dead tab is in the file starts it in a new tab that replaces
    /// the dead one; Attach of a job attached in a live tab selects that tab and starts nothing.
    #[test]
    fn attach_of_an_attached_job_selects_its_tab_and_a_dead_attach_tab_is_replaced() {
        let attach = |job: &str| vec!["claude".to_string(), "attach".to_string(), job.to_string()];
        let (mut ui, mut cx, starts, path) = window("attach-dedupe", |w| {
            w.tabs.push(Tab { session: "t-a9".into(), project: P.into(), launch_name: "t-a9-name".into(), program: "claude attach bg-9".into(), claude_session_id: None, kind: TabKind::Attach, position: 4 });
        });
        assert_eq!(attached_job("claude attach bg-9"), Some("bg-9"));
        assert_eq!(attached_job("claude --resume bg-9"), None);
        assert!(ui.launch_program(attach("bg-9"), P.into(), stable_id(P), None, None, None, false, None, &mut cx));
        assert_eq!(starts.borrow().len(), 1);
        assert_eq!(ui.link.waiting.as_ref().map(|w| w.replaces.clone()), Some(vec!["t-a9".to_string()]), "the dead tab of the job is replaced");
        ui.session_news(None, vec![SessionEvent::Added("n1".into(), welcome())], &mut cx);
        ui.flush_state();
        let file = saved(&path);
        assert!(file.tabs.iter().all(|t| t.session != "t-a9") && file.tabs.iter().any(|t| t.session == "n1" && t.kind == TabKind::Attach), "replaced");
        // The job is attached in the live tab `n1`: a second Attach shows it.
        let mut model = ui.model.clone();
        model.sessions.retain(|s| s.terminal.as_deref() != Some("n1"));
        model.sessions.push(live_row("n1", "c-n1"));
        ui.apply_model(model, &mut cx);
        ui.state.selected_session = Some(stable_id("c-z"));
        assert!(ui.launch_program(attach("bg-9"), P.into(), stable_id(P), None, None, None, false, None, &mut cx));
        assert_eq!(starts.borrow().len(), 1, "nothing more starts");
        assert_eq!(ui.state.selected_session, Some(stable_id("n1")));
        // Another job still starts.
        assert!(ui.launch_program(attach("bg-8"), P.into(), stable_id(P), None, None, None, false, None, &mut cx));
        assert_eq!(starts.borrow().len(), 2);
    }
    #[test]
    fn resume_of_an_open_conversation_selects_its_tab_a_dead_one_is_replaced_and_fork_always_starts() {
        let (mut ui, mut cx, starts, path) = window("dedupe", |_| {});
        ui.state.selected_session = Some(stable_id("c-z"));
        assert!(ui.begin(P.into(), stable_id(P), None, Some("c-live".into()), None, &mut cx));
        assert!(starts.borrow().is_empty() && !ui.link.is_waiting(), "the running conversation starts nothing");
        assert_eq!(ui.state.selected_session, Some(stable_id("t-live")));
        // the reader's Send of the conversation of the dead tab `t-read`: the new tab takes its file entry's place in the list
        assert!(ui.launch_program(vec!["claude".into()], P.into(), stable_id(P), None, Some("c-a".into()), None, false, Some("go on".into()), &mut cx));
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
        ui.fork_conversation(stable_id("t-live"), &mut cx);
        assert_eq!(starts.borrow().len(), 2);
        assert!(starts.borrow()[1].fork);
    }
    type Sent = Rc<RefCell<Vec<(String, Message)>>>;
    /// The window of `window` with the live tab's program ended (its session keeps the screen), that row chosen, and the
    /// messages to the sessions recorded.
    fn ended_window(name: &str) -> (Ui, Cx, Starts, TestDir, Sent) {
        let (mut ui, mut cx, starts, path) = window(name, |_| {});
        let sent: Sent = Rc::default();
        let log = sent.clone();
        ui.link.hooks.send = Some(Box::new(move |id, m| { log.borrow_mut().push((id.to_string(), m)); Ok(()) }));
        let mut model = ui.model.clone();
        model.sessions.retain(|s| s.card.is_none());
        let row = model.sessions.iter_mut().find(|s| s.terminal.as_deref() == Some("t-live")).unwrap();
        row.own = Some(super::super::model::OwnState { state: Some(ProgramState::Exited { code: Some(0), signal: None }), agents: 0, tasks: 0, shell: None });
        ui.apply_model(model, &mut cx);
        ui.state.selected_session = Some(stable_id("t-live"));
        ui.rebuild(&mut cx);
        (ui, cx, starts, path, sent)
    }
    #[test]
    fn resume_and_remove_of_an_ended_program_s_bar_resume_its_conversation_in_a_new_tab_and_remove_the_tab() {
        let (mut ui, mut cx, starts, path, sent) = ended_window("ended-resume");
        assert!(ui.laid.get(super::super::bar::Tool::Resume.key()).is_some() && ui.laid.get(super::super::view::TERM_VIEW).is_some());
        ui.run_script(super::super::ScriptAction::BarTool(super::super::bar::Tool::Resume), &mut cx);
        assert_eq!(starts.borrow().iter().map(|r| (r.resume.clone(), r.launch_name.clone())).collect::<Vec<_>>(), [(Some("c-live".to_string()), "t-live-name".to_string())],
            "the conversation of the ended tab, its name (the ended tab is not taken for a running one)");
        assert_eq!(sent.borrow().as_slice(), [("t-live".to_string(), Message::Remove)], "the session that keeps the old screen is told to go");
        ui.session_news(None, vec![SessionEvent::Removed("t-live".into(), None), SessionEvent::Added("n1".into(), welcome())], &mut cx);
        ui.flush_state();
        let file = saved(&path);
        assert!(file.tabs.iter().all(|t| t.session != "t-live") && file.tabs.iter().any(|t| t.session == "n1" && t.claude_session_id.as_deref() == Some("c-live")), "replaced");
        // Remove: the tab leaves the file and the session is told to go; its going leaves no card.
        let (mut ui, mut cx, starts, path, sent) = ended_window("ended-close");
        ui.run_script(super::super::ScriptAction::Bar(super::super::bar::Act::Remove), &mut cx);
        assert!(starts.borrow().is_empty());
        assert_eq!(sent.borrow().as_slice(), [("t-live".to_string(), Message::Remove)]);
        ui.flush_state();
        assert!(saved(&path).tabs.iter().all(|t| t.session != "t-live"));
        let mut model = ui.model.clone();
        model.sessions.retain(|s| s.terminal.as_deref() != Some("t-live") && s.card.is_none());
        ui.session_news(Some(model), vec![SessionEvent::Removed("t-live".into(), None)], &mut cx);
        assert!(ui.model.sessions.iter().all(|s| s.id != stable_id("t-live")) && ui.link.dead_sessions().iter().all(|s| *s != "t-live"));
        // A tab whose session goes while another row is shown: its card, with the stop mark.
        let (mut ui, mut cx, _, _state) = window("ended-card", |_| {});
        let mut model = ui.model.clone();
        model.sessions.retain(|s| s.terminal.is_none() && s.card.is_none());
        ui.session_news(Some(model), vec![SessionEvent::Removed("t-live".into(), None)], &mut cx);
        let card = ui.model.sessions.iter().find(|s| s.id == stable_id("t-live")).and_then(|s| s.card.clone()).unwrap();
        assert!(card.ended && card.tip == format!("{P}\nc-live"), "{card:?}");
        let dormant = ui.model.sessions.iter().find(|s| s.id == stable_id("t-card")).and_then(|s| s.card.clone()).unwrap();
        assert!(!dormant.ended);
    }
    /// The owner's word 25.11: a live session closed by the owner goes at once from the live ones; its tab leaves no card,
    /// no last screen and no reader. The tab beside it is chosen (the right one, else the left one: e2-live 25.11), its
    /// terminal with the keyboard, and the file names it for the next start. A session that ended by itself keeps its card.
    #[test]
    fn a_session_the_owner_closed_takes_its_tab_with_it() {
        let (mut ui, mut cx, _, path, sent, _) = reading_window("o-misc-owner-close");
        let open = |ui: &Ui| super::super::view::column_groups(&ui.model, &ui.state).0.iter().map(|s| s.id).collect::<Vec<_>>();
        let before = open(&ui);
        let at = before.iter().position(|id| *id == stable_id("t-live")).unwrap();
        let beside = before.get(at + 1).or_else(|| before.get(at.wrapping_sub(1))).copied().expect("another tab");
        assert!(ui.bar_do(super::super::bar::Act::Close, &mut cx));
        let only = rustam_proto::Alive { time: "12:00:00".into(), processes: vec![rustam_proto::Process { pid: 10, comm: "claude".into(), detached: false, ..Default::default() }], agents: Agents::default() };
        ui.session_event(SessionEvent::Alive("t-live".into(), only), &mut cx);
        assert!(matches!(sent.borrow().last(), Some((to, Message::End(_))) if to == "t-live"), "only the program is alive: the close goes");
        let mut model = ui.model.clone();
        model.sessions.retain(|s| s.terminal.as_deref() != Some("t-live") && s.card.is_none());
        ui.session_news(Some(model), vec![SessionEvent::Removed("t-live".into(), None)], &mut cx);
        assert!(ui.link.dead_sessions().iter().all(|s| *s != "t-live") && ui.state.held.is_none(), "no card and no last screen");
        assert!(ui.model.sessions.iter().all(|s| s.id != stable_id("t-live")), "the row is gone from the live ones");
        assert_eq!(ui.state.selected_session, Some(beside), "the tab beside it is chosen, not the overview: {before:?}");
        ui.flush_state();
        let file = saved(&path);
        assert!(file.tabs.iter().all(|t| t.session != "t-live"), "the tab left the file");
        assert!(!file.overview_active && file.selected_tab.get(Path::new(P)).is_some_and(|s| *s != "t-live"), "the next start comes back to the tab beside it");
    }
    /// The tab beside a closed one is the right one, else the left one, and its terminal takes the keyboard; the
    /// project's overview comes only when its last tab is closed.
    #[test]
    fn closing_the_shown_tab_chooses_the_right_tab_then_the_left_one_then_the_overview() {
        let (mut ui, mut cx, _, _path) = window("int3-close-beside", |w| w.tabs.clear());
        let mut model = ui.model.clone();
        model.sessions.retain(|s| s.project_id != stable_id(P) || !s.live);
        model.sessions.extend([live_row("a1", "c-a1"), live_row("a2", "c-a2"), live_row("a3", "c-a3")]);
        ui.apply_model(model, &mut cx);
        let open = |ui: &Ui| super::super::view::column_groups(&ui.model, &ui.state).0.iter().map(|s| s.id).collect::<Vec<_>>();
        assert_eq!(open(&ui), [stable_id("a1"), stable_id("a2"), stable_id("a3")]);
        let close = |ui: &mut Ui, cx: &mut Cx, id: &str| {
            ui.state.bars.closing(id);
            let mut model = ui.model.clone();
            model.sessions.retain(|s| s.terminal.as_deref() != Some(id));
            ui.session_news(Some(model), vec![SessionEvent::Removed(id.into(), None)], cx);
        };
        ui.state.selected_session = Some(stable_id("a2"));
        close(&mut ui, &mut cx, "a2");
        assert_eq!(ui.state.selected_session, Some(stable_id("a3")), "the right one");
        assert!(ui.pane.as_ref().is_some_and(|o| o.session == "a3") && ui.term_keys(), "its terminal has the keyboard");
        close(&mut ui, &mut cx, "a3");
        assert_eq!(ui.state.selected_session, Some(stable_id("a1")), "no right one: the left one");
        close(&mut ui, &mut cx, "a1");
        assert_eq!(ui.state.selected_session, None, "no tab left: the overview");
    }
    /// e2-live (25.11): a new tab was "claude · running" for its first seconds — the data's row of its session (no
    /// transcript yet) was named by its program. It has its launch name from the frame of the click on; its second line
    /// says "starting" until the session comes (lead w9-dot).
    #[test]
    fn a_new_tab_has_its_launch_name_before_its_transcript_comes() {
        let (mut ui, mut cx, starts, _path) = window("int3-new-name", |_| {});
        let row = |ui: &Ui, id: &str| ui.model.sessions.iter().find(|s| s.terminal.as_deref() == Some(id)).map(|s| (s.name.clone(), s.subtitle.clone()));
        assert!(ui.launch_program(vec!["claude".into()], P.into(), stable_id(P), Some("p1-5".into()), None, None, false, None, &mut cx));
        assert_eq!(starts.borrow().len(), 1);
        let shown = ui.link.starting().expect("the start's tab").to_owned();
        assert_eq!(row(&ui, &shown), Some(("p1-5".into(), "starting".into())), "the frame of the click: starting, not yet running");
        ui.session_news(None, vec![SessionEvent::Added("n1".into(), welcome())], &mut cx);
        let mut model = ui.model.clone();
        model.sessions.retain(|s| s.terminal.as_deref() != Some("n1"));
        model.sessions.push(SessionRow { name: "claude".into(), subtitle: "running".into(), claude: None,
            own: Some(super::super::model::OwnState { state: Some(ProgramState::Running), agents: 0, tasks: 0, shell: None }), ..live_row("n1", "") });
        ui.apply_model(model, &mut cx);
        assert_eq!(row(&ui, "n1"), Some(("p1-5".into(), "running".into())), "the session is up, its transcript not yet");
    }
    /// The window of `window` whose live tab `t-live` (conversation `c-live`) has the transcript the store found, that tab
    /// chosen; sends to the sessions recorded. (u-t4)
    fn reading_window(name: &str) -> (Ui, Cx, Starts, TestDir, Sent, PathBuf) {
        let (mut ui, mut cx, starts, path) = window(name, |_| {});
        let file = path.with_file_name("c-live.jsonl");
        std::fs::write(&file, "{}\n").unwrap();
        let sent: Sent = Rc::default();
        let log = sent.clone();
        ui.link.hooks.send = Some(Box::new(move |id, m| { log.borrow_mut().push((id.to_string(), m)); Ok(()) }));
        let mut model = ui.model.clone();
        let live = model.sessions.iter_mut().find(|s| s.terminal.as_deref() == Some("t-live")).unwrap();
        live.transcript = Some(file.clone());
        live.own = Some(super::super::model::OwnState { state: Some(ProgramState::Running), agents: 0, tasks: 0, shell: None });
        ui.apply_model(model, &mut cx);
        ui.state.selected_session = Some(stable_id("t-live"));
        ui.rebuild(&mut cx);
        (ui, cx, starts, path, sent, file)
    }
    fn node(n: &rustam_tree::Node, key: rustam_tree::Key) -> Option<&rustam_tree::Node> { if n.key == key { Some(n) } else { n.children.iter().find_map(|c| node(c, key)) } }
    fn readers(w: &WindowState) -> Vec<(String, u32)> { w.tabs.iter().filter(|t| t.kind == TabKind::Reader && t.claude_session_id.as_deref() == Some("c-live")).map(|t| (t.session.clone(), t.position)).collect() }
    /// Ctrl+Tab and Ctrl+Shift+Tab go round every tab of the project, as the old hub's `cycle` round its TabView pages
    /// (`sessions.rs:1212`, `entries_for` lists the reader pages with the terminals): a reader tab is a stop, with
    /// "Sessions" folded, and the reader takes the keyboard there as a terminal does on its tab.
    #[test]
    fn ctrl_tab_goes_round_the_reader_tabs_with_the_terminals() {
        use super::super::bar::Tool;
        let (mut ui, mut cx, ..) = reading_window("w11-ring");
        ui.run_script(super::super::ScriptAction::BarTool(Tool::Read), &mut cx);
        let reader = stable_id(&reader_session("c-live"));
        assert!(!ui.state.sessions_open, "the saved conversations are folded");
        let ring = super::super::view::session_ring(&ui.model, &ui.state);
        assert!(ring.contains(&reader) && ring.contains(&stable_id("t-live")), "the reader tab is in the ring with the terminals: {ring:?}");
        let tab = |ui: &mut Ui, cx: &mut Cx, shift: bool| {
            let mods = crate::wl::input::Modifiers { ctrl: true, shift, ..crate::wl::input::Modifiers::default() };
            let keysym = if shift { 0xfe20 } else { 0xff09 };
            for pressed in [true, false] { ui.event(crate::wl::input::InputEvent::Key { raw: 23, keysym, unshifted: keysym, base: keysym, keypad: false, text: None, mods, pressed, repeat: false }, cx); }
        };
        ui.state.selected_session = Some(stable_id("t-live"));
        ui.rebuild(&mut cx);
        let mut walked = Vec::new();
        for _ in 0..ring.len() { tab(&mut ui, &mut cx, false); walked.push(ui.state.selected_session.unwrap()); }
        assert!(walked.contains(&reader), "Ctrl+Tab came to the reader tab: {walked:?}");
        assert_eq!(walked.last(), Some(&stable_id("t-live")), "and round to where it began");
        while ui.state.selected_session != Some(reader) { tab(&mut ui, &mut cx, true); }
        assert_eq!(super::super::view::selected_reader(&ui.model, &ui.state).map(|(id, _)| id), Some(reader), "Ctrl+Shift+Tab: the reader shows");
        ui.reader_holds();
    }
    /// A click on a saved conversation opens it as its reader tab, as the old hub's history row (`workspace.rs`
    /// `Action::History` → `open_transcript`): its row becomes an open "Read-only" row, a tab of the state file and a stop
    /// of Ctrl+Tab with "Sessions" folded; a second click opens no second tab (one per transcript).
    #[test]
    fn a_click_on_a_saved_conversation_opens_its_reader_tab() {
        let (mut ui, mut cx, _, path, _, file) = reading_window("w12-saved");
        let old = file.with_file_name("c-old.jsonl");
        std::fs::write(&old, "{}\n").unwrap();
        let mut model = ui.model.clone();
        let project_id = model.sessions.iter().find(|s| s.terminal.as_deref() == Some("t-live")).unwrap().project_id;
        let id = 777_001;
        model.sessions.push(SessionRow { id, project_id, name: "old talk".into(), subtitle: "Conversation".into(), live: false, status: Status::Idle, time: String::new(),
            terminal: None, card: None, own: None, claude: Some("c-old".into()), transcript: Some(old), foreign_pid: None });
        ui.apply_model(model, &mut cx);
        assert!(!ui.model.readers.contains(&id), "a saved conversation, no tab");
        let key = super::super::view::session_key(id);
        ui.click_session(key, &mut cx).expect("its row");
        assert_eq!(ui.state.selected_session, Some(id));
        assert!(ui.model.readers.contains(&id), "its row is now a reader tab's");
        let row = ui.model.sessions.iter().find(|s| s.id == id).unwrap();
        assert_eq!((row.subtitle.as_str(), row.live), (READ_ONLY, true));
        assert!(!ui.state.sessions_open && super::super::view::session_ring(&ui.model, &ui.state).contains(&id), "a stop of Ctrl+Tab with the saved ones folded");
        let count = |path: &TestDir| saved(path).tabs.iter().filter(|t| t.kind == TabKind::Reader && t.claude_session_id.as_deref() == Some("c-old")).count();
        ui.flush_state();
        assert_eq!(count(&path), 1, "a tab of the state file");
        ui.click_session(key, &mut cx);
        ui.flush_state();
        assert_eq!(count(&path), 1, "one tab per transcript");
    }
    #[test]
    fn read_transcript_of_a_running_tab_opens_one_reader_tab_that_comes_back_at_the_start_and_close_and_ctrl_w_remove_it() {
        use super::super::bar::Tool;
        use super::super::menu::{self, Target};
        let (mut ui, mut cx, starts, path, _, file) = reading_window("u-t4-read");
        for tool in [Tool::Read, Tool::ShowLocation, Tool::CopyReference] { assert!(!node(&ui.root, tool.key()).unwrap().behave.disabled, "{tool:?} works for an open session with a transcript"); }
        ui.run_script(super::super::ScriptAction::BarTool(Tool::Read), &mut cx);
        let reader = stable_id(&reader_session("c-live"));
        assert_eq!(ui.state.selected_session, Some(reader));
        assert_eq!(super::super::view::selected_reader(&ui.model, &ui.state), Some((reader, file.as_path())), "the reader reads the running tab's transcript");
        let row = ui.model.sessions.iter().find(|s| s.id == reader).unwrap();
        assert_eq!((row.subtitle.as_str(), row.live, row.name.as_str()), (READ_ONLY, true, "t-live"));
        let open = |ui: &Ui| super::super::view::column_groups(&ui.model, &ui.state).0.iter().map(|s| s.id).collect::<Vec<_>>();
        assert_eq!(open(&ui).last(), Some(&reader), "after the last tab, as the old hub appends its page");
        let items = menu::items_of(&ui.model, Target::Session(reader), menu::Rights { write: false, delete: false }).unwrap();
        assert_eq!(items[0].label, "Close");
        // "Close" goes by the mark of the data (`Model::readers`), not by what the row says.
        let mut renamed = ui.model.clone();
        if let Some(row) = renamed.sessions.iter_mut().find(|s| s.id == reader) { row.subtitle = "Read only".into(); }
        assert_eq!(menu::items_of(&renamed, Target::Session(reader), menu::Rights { write: false, delete: false }).unwrap()[0].label, "Close", "another text under the name");
        renamed.readers.clear();
        assert_ne!(menu::items_of(&renamed, Target::Session(reader), menu::Rights { write: false, delete: false }).unwrap()[0].label, "Close", "no reader mark: no Close");
        assert!(starts.borrow().is_empty(), "nothing starts");
        ui.flush_state();
        assert_eq!(readers(&saved(&path)), [(reader_session("c-live"), 4)]);
        assert_eq!(saved(&path).selected_tab.get(Path::new(P)).map(String::as_str), Some(reader_session("c-live").as_str()));
        // Again from the running tab: the same reader is chosen, no second one.
        ui.state.selected_session = Some(stable_id("t-live"));
        ui.rebuild(&mut cx);
        ui.run_script(super::super::ScriptAction::BarTool(Tool::Read), &mut cx);
        assert_eq!(ui.state.selected_session, Some(reader));
        assert_eq!(ui.model.sessions.iter().filter(|s| s.id == reader).count(), 1);
        ui.flush_state();
        assert_eq!(readers(&saved(&path)).len(), 1);
        // The next start: the reader tab comes back as the reader, chosen. The earlier window has ended first: one owner of the file.
        drop(ui);
        let kept = path.with_file_name("window.kept");
        std::fs::copy(&path, &kept).unwrap();
        let mut next = Ui::new(Model::loading(), Arc::default(), Arc::default(), Vec::new());
        next.link.hooks.journal = Box::new(|_| Ok(None));
        next.open_state(path.clone());
        next.sessions_up(Some(vec!["t-live".into()]));
        let d = path.parent().unwrap().to_path_buf();
        let live = SessionRow { transcript: Some(file.clone()), ..live_row("t-live", "c-live") };
        next.apply_model(Model { projects: vec![project()], sessions: vec![live, stored_row("c-z", &d), stored_row("c-b", &d), stored_row("c-a", &d)], ..Model::default() }, &mut cx);
        assert_eq!(next.state.selected_session, Some(reader));
        assert!(super::super::view::selected_reader(&next.model, &next.state).is_some_and(|(id, p)| id == reader && p == file));
        // Ctrl+W closes it there: out of the file, the row gone.
        next.run_chord(super::super::Chord::CloseSession, &mut cx);
        assert!(next.model.sessions.iter().all(|s| s.id != reader) && next.state.selected_session.is_none());
        next.flush_state();
        assert!(readers(&saved(&path)).is_empty());
        drop(next);
        // The menu's Close the same, in a start from the file as it was before.
        std::fs::copy(&kept, &path).unwrap();
        let mut ui = Ui::new(Model::loading(), Arc::default(), Arc::default(), Vec::new());
        ui.link.hooks.journal = Box::new(|_| Ok(None));
        ui.open_state(path.clone());
        ui.sessions_up(Some(vec!["t-live".into()]));
        let live = SessionRow { transcript: Some(file.clone()), ..live_row("t-live", "c-live") };
        ui.apply_model(Model { projects: vec![project()], sessions: vec![live, stored_row("c-z", &d), stored_row("c-b", &d), stored_row("c-a", &d)], ..Model::default() }, &mut cx);
        assert!(ui.model.sessions.iter().any(|s| s.id == reader));
        ui.run_act(menu::Act::Close, Target::Session(reader), &mut cx);
        assert!(ui.model.sessions.iter().all(|s| s.id != reader) && ui.link.dead_sessions().iter().all(|s| *s != reader_session("c-live")));
        ui.flush_state();
        assert!(readers(&saved(&path)).is_empty());
    }
    #[test]
    fn send_from_the_reader_of_a_running_conversation_goes_into_its_input_box_and_starts_no_second_process() {
        use super::super::bar::Tool;
        let (mut ui, mut cx, starts, path, sent, _) = reading_window("u-t4-send");
        ui.run_script(super::super::ScriptAction::BarTool(Tool::Read), &mut cx);
        let reader = stable_id(&reader_session("c-live"));
        assert!(ui.reader.compose_type("go on"));
        assert!(ui.reader_send(&mut cx));
        assert!(starts.borrow().is_empty() && !ui.link.is_waiting(), "no `--resume` of a second process");
        let ask = match sent.borrow().as_slice() {
            [(to, Message::Paste(p))] if to == "t-live" && p.text == "go on" && !p.wait => p.id,
            other => panic!("{other:?}"),
        };
        assert_eq!(ui.state.selected_session, Some(reader), "the reader waits for the answer");
        // The answer to another paste into the same session (another number) is not the reader's: it stays and waits.
        ui.session_news(None, vec![SessionEvent::Pasted("t-live".into(), rustam_proto::Pasted { id: ask + 100, refused: None })], &mut cx);
        assert!(ui.state.selected_session == Some(reader) && ui.model.sessions.iter().any(|s| s.id == reader), "another request's answer closed the reader");
        // Refused: the text stays in the reader.
        ui.session_news(None, vec![SessionEvent::Pasted("t-live".into(), rustam_proto::Pasted { id: ask, refused: Some("not at the input box".into()) })], &mut cx);
        assert_eq!((ui.state.selected_session, ui.reader.compose_value().as_deref()), (Some(reader), Some("go on")));
        // Taken: the reader tab closes and the running tab is chosen.
        assert!(ui.toasts.dismiss(std::time::Instant::now()), "the refusal was told");
        assert!(ui.reader_send(&mut cx));
        let ask = match sent.borrow().last() { Some((_, Message::Paste(p))) => p.id, other => panic!("{other:?}") };
        ui.session_news(None, vec![SessionEvent::Pasted("t-live".into(), rustam_proto::Pasted { id: ask, refused: None })], &mut cx);
        assert_eq!(ui.state.selected_session, Some(stable_id("t-live")));
        assert!(ui.model.sessions.iter().all(|s| s.id != reader) && starts.borrow().is_empty());
        // One message tells it: "Sent to {name — folder}".
        let label = ui.live_targets().into_iter().find(|(_, t, _)| t == "t-live").map(|(.., label)| label).unwrap();
        assert!(label.contains(" — "), "{label}");
        assert_eq!(ui.toasts.current(), Some((format!("Sent to {label}").as_str(), false)));
        ui.flush_state();
        assert!(readers(&saved(&path)).is_empty());
    }
    #[test]
    fn the_hint_of_the_composer_says_where_the_message_goes() {
        use super::super::bar::Tool;
        let (mut ui, mut cx, _, _, _, _) = reading_window("qf9-hint");
        ui.run_script(super::super::ScriptAction::BarTool(Tool::Read), &mut cx);
        assert!(has_text(&ui.root, "Message — goes to the running session's input"), "a tab runs the conversation");
        assert!(!has_text(&ui.root, "Message — sending resumes this session"));
    }
    /// A session this window did not start (`rustam-ctl run`: no tab in the file) that ends while its terminal is shown
    /// here stays as a tab: the last screen under the strip "Session ended", its card, its tab in the file. One that is
    /// not shown goes as before.
    #[test]
    fn a_session_without_a_tab_that_ends_while_shown_stays_as_a_tab_with_its_last_screen() {
        use super::super::model::OwnState;
        let (mut ui, mut cx, _, path) = window("ctl-run-ended", |_| {});
        let mut model = ui.model.clone();
        model.sessions.retain(|s| s.card.is_none());
        model.sessions.push(SessionRow { own: Some(OwnState { state: Some(ProgramState::Running), agents: 0, tasks: 0, shell: None }), claude: None, ..live_row("x-run", "") });
        ui.apply_model(model.clone(), &mut cx);
        ui.state.selected_session = Some(stable_id("x-run"));
        ui.sync_pane(true);
        ui.rebuild(&mut cx);
        assert!(ui.pane.as_ref().is_some_and(|open| open.session == "x-run"), "the terminal shows it");
        ui.session_event(SessionEvent::Removed("x-other".into(), None), &mut cx);
        assert!(ui.state.held.is_none() && ui.link.dead_sessions().iter().all(|s| *s != "x-other"), "a session not shown here leaves nothing");
        let last = rustam_client::sessions::SessionInfo { program_state: None, stream_status: None, agents: Agents::default(), title: None,
            program: Some("sh".into()), cwd: Some(P.into()), pid: Some(7), claude_session_id: None, activity: None, build: None, claude: None };
        model.sessions.retain(|s| s.terminal.as_deref() != Some("x-run"));
        ui.session_news(Some(model), vec![SessionEvent::Removed("x-run".into(), Some(last))], &mut cx);
        assert!(ui.state.held.as_ref().is_some_and(|h| h.session == "x-run" && !h.can_resume), "{:?}", ui.state.held.as_ref().map(|h| &h.session));
        assert!(ui.laid.get(super::super::bar::Tool::Resume.key()).is_some() && ui.laid.get(super::super::view::TERM_VIEW).is_some(), "the last screen stays under the bar");
        assert!(ui.model.sessions.iter().find(|s| s.id == stable_id("x-run")).and_then(|s| s.card.clone()).is_some_and(|c| c.ended));
        ui.flush_state();
        assert!(saved(&path).tabs.iter().any(|t| t.session == "x-run" && t.program == "sh" && t.project == Path::new(P)), "it is a tab of the file now");
    }
    /// The same session shown by a second window that is not its view (another window has it: `Busy`, or took it:
    /// `Evicted`): at its end this window makes no tab and holds no screen; the window that had the view keeps the card.
    #[test]
    fn a_session_another_window_views_leaves_no_tab_here_when_it_ends() {
        use super::super::model::OwnState;
        for (name, told) in [("busy", rustam_proto::frame::Message::Busy), ("evicted", rustam_proto::frame::Message::Evicted)] {
            let (mut ui, mut cx, _, path) = window(&format!("ctl-run-{name}"), |_| {});
            let mut model = ui.model.clone();
            model.sessions.retain(|s| s.card.is_none());
            model.sessions.push(SessionRow { own: Some(OwnState { state: Some(ProgramState::Running), agents: 0, tasks: 0, shell: None }), claude: None, ..live_row("x-run", "") });
            ui.apply_model(model.clone(), &mut cx);
            ui.state.selected_session = Some(stable_id("x-run"));
            ui.sync_pane(true);
            ui.rebuild(&mut cx);
            ui.pane.as_mut().expect("the terminal shows it").pane.test_receive(told, &mut cx);
            let last = rustam_client::sessions::SessionInfo { program_state: None, stream_status: None, agents: Agents::default(), title: None,
                program: Some("sh".into()), cwd: Some(P.into()), pid: Some(7), claude_session_id: None, activity: None, build: None, claude: None };
            model.sessions.retain(|s| s.terminal.as_deref() != Some("x-run"));
            ui.session_news(Some(model), vec![SessionEvent::Removed("x-run".into(), Some(last))], &mut cx);
            assert!(ui.state.held.is_none(), "{name}: no last screen held");
            assert!(ui.link.dead_sessions().iter().all(|s| *s != "x-run"), "{name}: no card");
            ui.flush_state();
            assert!(saved(&path).tabs.iter().all(|t| t.session != "x-run"), "{name}: no tab in this window's file");
        }
    }
    /// The last screen held after its session ended keeps the bar with the name and the four icon buttons (rules of the row
    /// that stands for the tab now); its "Read transcript" shows the reader in the screen's place.
    #[test]
    fn a_held_last_screen_has_the_bar_with_the_four_buttons() {
        use super::super::bar::{Act, Tool};
        let (mut ui, mut cx, _, _state) = window("u-t4-held", |_| {});
        ui.state.selected_session = Some(stable_id("c-a"));
        ui.state.held = Some(Held { session: "t-read".into(), conversation: Some("c-a".into()), can_resume: true });
        ui.rebuild(&mut cx);
        let (bar, term) = (ui.laid.get(rustam_tree::Key::from_text("bar")).unwrap().rect, ui.laid.get(super::super::view::TERM_VIEW).unwrap().rect);
        assert!(bar.h == 28 && term.y == bar.bottom() && ui.laid.get(Tool::Resume.key()).is_some() && ui.laid.get(Act::Remove.key()).is_some(), "the bar over the held screen, Resume and Remove in it");
        for tool in Tool::ICONS { assert!(!node(&ui.root, tool.key()).unwrap().behave.disabled, "{tool:?}: the saved conversation has an id and a transcript"); }
        assert!(ui.bar_tool(Tool::Read, &mut cx));
        assert!(ui.state.held.is_none());
        assert_eq!(super::super::view::selected_reader(&ui.model, &ui.state).map(|(id, _)| id), Some(stable_id("c-a")));
    }
    #[test]
    fn a_run_of_resizes_is_written_once_after_the_delay_a_close_writes_at_once_and_the_start_takes_the_size() {
        let (mut ui, mut cx, _, path) = window("size", |_| {});
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();
        ui.floating_size(Size { w: 1405, h: 942 }, &mut cx);
        assert!(ui.save_due().is_none(), "the size the window started with is not a change");
        let t0 = cx.now();
        for (w, h) in [(1300, 900), (1200, 850), (1100, 700)] { ui.floating_size(Size { w, h }, &mut cx); }
        let due = ui.save_due().expect("one save time");
        assert!(due >= t0 + SAVE_DELAY && ui.due().is_some_and(|at| at <= due), "the loop is told it");
        ui.timer(t0, &mut cx);
        assert_eq!(saved(&path).window_size, None, "not before the time");
        ui.timer(due, &mut cx);
        assert_eq!(saved(&path).window_size, Some([1100, 700]));
        assert!(ui.save_due().is_none() && !ui.flush_state(), "written once: nothing is left");
        assert_ne!(std::fs::metadata(&path).unwrap().modified().unwrap(), before);
        ui.floating_size(Size { w: 1000, h: 600 }, &mut cx);
        ui.close();
        assert_eq!(saved(&path).window_size, Some([1000, 600]), "the close does not wait for the time");
        drop(ui);
        let mut next = Ui::new(Model::loading(), Arc::default(), Arc::default(), Vec::new());
        next.open_state(path.clone());
        assert_eq!(Content::initial_size(&next), Some(Size { w: 1000, h: 600 }));
        drop(next);
        let (mut store, _) = Store::open(path.clone());
        store.update(|w| w.window_size = Some([10, 10])).unwrap();
        drop(store);
        let mut next = Ui::new(Model::loading(), Arc::default(), Arc::default(), Vec::new());
        next.open_state(path.to_path_buf());
        assert_eq!(next.saved_window_size(), Some((200, 300)), "not below the window's minimum");
    }

    // ---- W6-1a: the window's answer to the client's events of connections (A4-01, A4-08, A5a-02, A4-20) ----
    fn has_text(node: &rustam_tree::Node, wanted: &str) -> bool {
        use rustam_tree::{Kind, Leaf};
        matches!(&node.kind, Kind::Leaf(Leaf::Text(spec)) if spec.spans.iter().any(|s| s.text.contains(wanted))) || node.children.iter().any(|c| has_text(c, wanted))
    }
    fn error_toast(ui: &Ui, wanted: &str) -> bool { ui.toasts.current().is_some_and(|(text, error)| error && text.contains(wanted)) }
    fn enter(ui: &mut Ui, cx: &mut Cx, repeat: bool) {
        use crate::wl::input::InputEvent;
        for pressed in [true, false] {
            ui.event(InputEvent::Key { raw: 28, keysym: 0xff0d, unshifted: 0xff0d, base: 0xff0d, keypad: false, text: None, mods: Default::default(), pressed, repeat: repeat && pressed }, cx);
        }
    }
    /// The sessions' bus opens off the loop: the dead tabs are judged when its first list is in (`UnitsReady`), once, and
    /// none when the bus could not be reached.
    #[test]
    fn the_dead_tabs_are_judged_when_the_sessions_bus_is_ready_and_not_before() {
        for (name, ready, dead) in [("w85-ready", Ok(vec!["t-live".to_string()]), vec!["t-dead"]), ("w85-no-bus", Err("no bus".to_string()), vec![])] {
            let path = dir(name).file("window.json");
            let (mut store, _) = Store::open(path.to_path_buf());
            store.update(|w| w.tabs = vec![tab("t-live", "c-live", TabKind::New, 0), tab("t-dead", "c-x", TabKind::Resume, 1)]).unwrap();
            let mut ui = Ui::new(Model::loading(), Arc::default(), Arc::default(), Vec::new());
            ui.link.hooks.journal = Box::new(|_| Ok(None));
            let mut cx = Cx::default();
            ui.open_state(path.to_path_buf());
            assert!(ui.link.dead.is_empty(), "{name}: the bus is not open yet, nothing is judged");
            ui.session_event(SessionEvent::UnitsReady(ready), &mut cx);
            let ids: Vec<&str> = ui.link.dead.iter().map(|d| d.tab.session.as_str()).collect();
            assert_eq!(ids, dead, "{name}");
            if !dead.is_empty() {
                ui.session_event(SessionEvent::UnitsReady(Ok(Vec::new())), &mut cx);
                assert_eq!(ui.link.dead.len(), dead.len(), "{name}: judged once");
            }
        }
    }
    /// A Claude start writes the trust of its folder on a worker and goes when the answer is back ("+" dimmed meanwhile);
    /// a failed write is the launch note and the start still goes.
    #[test]
    fn a_claude_start_waits_for_its_folder_trust_written_off_the_loop() {
        let (mut ui, mut cx, starts, _path) = window("w85-trust", |_| {});
        let mut loop_ = calloop::EventLoop::<()>::try_new().unwrap();
        ui.link.trusts.attach(&loop_.handle());
        let written = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = written.clone();
        ui.link.trusts.work = Arc::new(move |dir| { seen.lock().unwrap().push(dir.to_path_buf()); Err(io::Error::other("read-only file")) });
        assert!(ui.begin(P.into(), stable_id(P), None, None, None, &mut cx));
        assert!(ui.link.is_waiting() && ui.state.launching, "\"+\" is dimmed while the trust is written");
        assert!(starts.borrow().is_empty(), "the start waits for the trust: Claude Code reads it when it starts");
        assert!(!ui.begin(P.into(), stable_id(P), None, None, None, &mut cx), "no second start meanwhile");
        loop_.dispatch(Some(Duration::from_secs(10)), &mut ()).unwrap();
        ui.take_trusts(&mut cx);
        assert_eq!(*written.lock().unwrap(), [PathBuf::from(P)]);
        assert_eq!(starts.borrow().len(), 1, "the start went after the answer");
        assert!(ui.state.note.as_deref().is_some_and(|n| n.contains("Could not record folder trust for /w/p: read-only file")), "{:?}", ui.state.note);
        ui.session_event(SessionEvent::Added("n1".into(), welcome()), &mut cx);
        assert!(!ui.link.is_waiting() && !ui.state.launching, "the start answered by its ticket came up");
    }
    /// The start waits for the answer of its own trust: a stray answer (another number) is let go, and the start goes
    /// only with its own; a Codex start asks no trust and goes at once.
    #[test]
    fn a_claude_start_goes_only_with_the_answer_of_its_own_trust() {
        let (mut ui, mut cx, starts, _path) = window("w85-trust-number", |_| {});
        let mut loop_ = calloop::EventLoop::<()>::try_new().unwrap();
        ui.link.trusts.attach(&loop_.handle());
        assert!(ui.begin(P.into(), stable_id(P), None, None, None, &mut cx));
        loop_.dispatch(Some(Duration::from_secs(10)), &mut ()).unwrap();
        let own = ui.link.trusts.take().expect("the trust was answered");
        ui.take_trusts(&mut cx);
        assert!(starts.borrow().is_empty() && ui.link.is_waiting(), "no answer taken: the start waits");
        ui.link.trusts.hand_in(super::super::trust::Answer { number: own.number + 7, dir: own.dir.clone(), result: Ok(true), plugin: None });
        ui.take_trusts(&mut cx);
        assert!(starts.borrow().is_empty() && ui.link.is_waiting(), "an answer of another number is not this start's");
        ui.link.trusts.hand_in(own);
        ui.take_trusts(&mut cx);
        assert_eq!(starts.borrow().len(), 1, "its own answer lets it go");
        assert!(ui.state.note.is_none(), "{:?}", ui.state.note);
        ui.session_event(SessionEvent::Added("n1".into(), welcome()), &mut cx);
        ui.link.trusts.work = Arc::new(|_| panic!("Codex needs no trust of Claude Code"));
        assert!(ui.begin_program(vec!["codex".into()], P.into(), stable_id(P), None, None, None, &mut cx));
        assert_eq!(starts.borrow().len(), 2, "not Claude Code: no trust to wait for");
    }
    /// A4-01: a start whose session ends before this window is attached to it, or whose socket does not take the window,
    /// is over: "+" works again, the reason is told, and the next start goes.
    #[test]
    fn a_start_that_ends_or_cannot_be_attached_before_it_comes_up_is_over_and_the_next_one_starts() {
        let (mut ui, mut cx, starts, path) = window("w61a-gone-early", |_| {});
        assert!(ui.begin(P.into(), stable_id(P), None, None, None, &mut cx));
        assert!(ui.link.is_waiting() && ui.state.launching);
        ui.session_event(SessionEvent::Removed("other".into(), None), &mut cx);
        assert!(ui.link.is_waiting(), "another session's end is not this start's");
        ui.session_event(SessionEvent::Removed("n1".into(), None), &mut cx);
        assert!(!ui.link.is_waiting() && !ui.state.launching && ui.link.cannot_start().is_none(), "the start is over");
        assert!(error_toast(&ui, "ended before it came up"), "{:?}", ui.toasts.current());
        assert!(ui.begin(P.into(), stable_id(P), None, None, None, &mut cx));
        assert_eq!(starts.borrow().len(), 2, "the next start goes");
        ui.session_event(SessionEvent::ConnectFailed("n2".into(), "connection refused".into()), &mut cx);
        assert!(!ui.link.is_waiting() && !ui.state.launching);
        assert!(ui.state.note.as_deref().is_some_and(|n| n.contains("connection refused")), "{:?}", ui.state.note);
        assert!(ui.begin(P.into(), stable_id(P), None, None, None, &mut cx));
        assert_eq!(starts.borrow().len(), 3);
        // The session manager lost and back: nothing here changes (the start goes on waiting for its own session).
        ui.session_event(SessionEvent::UnitsLost("bus closed".into()), &mut cx);
        ui.session_event(SessionEvent::UnitsBack, &mut cx);
        assert!(ui.link.is_waiting());
        ui.session_event(SessionEvent::Added("n3".into(), welcome()), &mut cx);
        ui.flush_state();
        assert!(!ui.link.is_waiting() && saved(&path).tabs.iter().any(|t| t.session == "n3"));
    }
    /// A3b-03/A4-06: the start does not hold the window: "+" waits for systemd's answer, the news meanwhile is taken (the
    /// dead tab's journal is asked, not read here), the answers come as news. w61a (c): a start whose unit is up and cannot
    /// be attached has its unit stopped, as the old hub stops a process without its tab.
    #[test]
    fn a_start_waits_for_its_answer_as_news_and_a_start_that_cannot_be_attached_is_stopped() {
        let (mut ui, mut cx, starts, path) = window("w61b-answer", |_| {});
        let stops: Rc<RefCell<Vec<String>>> = Rc::default();
        let log = stops.clone();
        ui.link.hooks.stop = Box::new(move |id| { log.borrow_mut().push(id.to_string()); Ok(()) });
        ui.link.deferred = Some(Vec::new());
        assert!(ui.begin(P.into(), stable_id(P), None, None, None, &mut cx));
        assert_eq!(starts.borrow().len(), 1);
        assert!(ui.link.is_waiting() && ui.state.launching && ui.link.cannot_start().is_some(), "\"+\" waits for the answer");
        // The window goes on: the running tab ends meanwhile and becomes a dead one whose journal is on its way.
        ui.session_event(SessionEvent::Removed("t-live".into(), None), &mut cx);
        let dead = ui.link.dead.iter().find(|d| d.tab.session == "t-live").expect("the ended tab is dead");
        assert!(dead.record.is_none() && dead.card("claude").lines.iter().any(|l| l == "reading the journal…"));
        // The card carries the last screen of the journal's record, and none when the record has none.
        let mut with = Dead { tab: dead.tab.clone(), record: None, ended: true, font_scale: 1.5 };
        assert!(with.card("claude").screen.is_none(), "no record yet");
        let record = SessionRecord { id: "t-live".into(), started: None, program: None, cwd: None, launch_name: None, pid: None, claude_session_id: None, claude_sessions: Vec::new(), state: None, alive: None, ended: None, last_screen: Some(rustam_client::journal::LastScreen { cols: 80, rows: 24, bytes: b"boom".to_vec() }) };
        with.record = Some(Ok(Some(record.clone())));
        let named = with.card("claude").screen.expect("the card names the screen");
        assert_eq!((named.screen.cols, named.screen.rows, &named.screen.bytes[..]), (80, 24, &b"boom"[..]));
        assert_eq!(named.font_scale, 1.5, "the card carries the font scale the tab ended with");
        with.record = Some(Ok(Some(SessionRecord { last_screen: None, ..record })));
        assert!(with.card("claude").screen.is_none(), "a record without a screen gives none");
        // Before its answer the start's job number is nobody's: a failed job of that number is not this start's.
        ui.session_event(SessionEvent::StartFailed(1), &mut cx);
        assert!(ui.link.is_waiting());
        let answers = ui.link.deferred.replace(Vec::new()).unwrap();
        assert!(matches!(&answers[..], [SessionEvent::Started(1, Ok(p)), SessionEvent::Journal(id, Ok(None))] if p.id == "n1" && id == "t-live"), "{answers:?}");
        ui.session_news(None, answers, &mut cx);
        let dead = ui.link.dead.iter().find(|d| d.tab.session == "t-live").unwrap();
        assert!(dead.card("claude").lines.iter().any(|l| l == "no records in the journal"), "the answer filled the card");
        assert!(ui.link.waiting.as_ref().is_some_and(|w| w.is_session("n1") && w.is_job(1)));
        // Its unit is up and its socket does not take the window: the start is over and the unit is stopped.
        ui.session_event(SessionEvent::ConnectFailed("n1".into(), "refused".into()), &mut cx);
        assert!(!ui.link.is_waiting() && !ui.state.launching);
        assert!(ui.state.note.as_deref().is_some_and(|n| n.contains("refused") && n.contains("its unit is stopped")), "{:?}", ui.state.note);
        assert_eq!(*stops.borrow(), ["n1"]);
        let answers = ui.link.deferred.replace(Vec::new()).unwrap();
        assert!(matches!(&answers[..], [SessionEvent::Stopped(id, Ok(()))] if id == "n1"), "{answers:?}");
        ui.session_news(None, answers, &mut cx);
        // A start systemd refuses: its answer ends the wait and says why.
        assert!(ui.begin(P.into(), stable_id(P), None, None, None, &mut cx));
        ui.link.deferred.replace(Vec::new());
        ui.session_event(SessionEvent::Started(2, Err(StartError::from("no bus"))), &mut cx);
        assert!(!ui.link.is_waiting() && !ui.state.launching && ui.state.note.as_deref().is_some_and(|n| n.contains("Could not start the session: no bus")), "{:?}", ui.state.note);
        ui.flush_state();
        assert!(!saved(&path).tabs.iter().any(|t| t.session.starts_with('n')), "no tab of a start that never came up");
    }
    /// A4-08: the connection of a running tab closes while a close waits for its answer: the bar stops waiting, says
    /// "Disconnected", dims what sends, and Enter tries once per press to attach again.
    #[test]
    fn a_closed_connection_stops_the_bar_waiting_says_disconnected_and_enter_reconnects_once_per_press() {
        let (mut ui, mut cx, _, _, sent, _) = reading_window("w61a-disconnected");
        let tries: Rc<RefCell<Vec<String>>> = Rc::default();
        let log = tries.clone();
        let answer: Rc<RefCell<Result<(), String>>> = Rc::new(RefCell::new(Err("no socket".into())));
        let given = answer.clone();
        ui.link.hooks.reconnect = Some(Box::new(move |id| { log.borrow_mut().push(id.to_string()); given.borrow().clone() }));
        assert!(ui.bar_do(super::super::bar::Act::Close, &mut cx));
        assert!(matches!(sent.borrow().last(), Some((_, Message::WhoIsAlive))) && ui.state.bars.get("t-live").is_some_and(|e| e.inflight));
        ui.session_event(SessionEvent::Disconnected { id: "t-live".into(), reason: "eof".into(), ending: false }, &mut cx);
        assert!(ui.state.bars.get("t-live").is_some_and(|e| !e.inflight), "the close waits no more");
        assert!(has_text(&ui.root, "Disconnected: eof. Press Enter to reconnect"));
        assert!(node(&ui.root, super::super::bar::Act::Close.key()).is_some_and(|b| b.behave.disabled), "nothing can be sent now");
        // Enter: one try; it failed, so the mark stays with the reason and a toast says why.
        enter(&mut ui, &mut cx, false);
        assert_eq!(tries.borrow().as_slice(), ["t-live"]);
        assert!(error_toast(&ui, "no socket") && has_text(&ui.root, "Disconnected: no socket"));
        enter(&mut ui, &mut cx, true);
        assert_eq!(tries.borrow().len(), 1, "a key's repeat is no new try");
        *answer.borrow_mut() = Ok(());
        enter(&mut ui, &mut cx, false);
        assert_eq!(tries.borrow().len(), 2, "one try per press");
        assert!(!has_text(&ui.root, "Disconnected") && ui.state.bars.get("t-live").is_some_and(|e| e.lost.is_none()));
        assert!(ui.swallowed.is_empty(), "the releases were taken with the presses");
        enter(&mut ui, &mut cx, false);
        assert_eq!(tries.borrow().len(), 2, "a tab that is not cut off: Enter is not the window's");
        // A connection lost again, then the session's `Added` (attached again): the mark goes.
        ui.session_event(SessionEvent::Disconnected { id: "t-live".into(), reason: "eof".into(), ending: false }, &mut cx);
        ui.session_event(SessionEvent::Added("t-live".into(), welcome()), &mut cx);
        assert!(ui.state.bars.get("t-live").is_some_and(|e| e.lost.is_none()));
        // A session that is ending: no mark (its unit goes next).
        ui.session_event(SessionEvent::Disconnected { id: "t-live".into(), reason: "eof".into(), ending: true }, &mut cx);
        assert!(!has_text(&ui.root, "Disconnected"));
    }
    /// A5a-02, A4-20: the reader's message into a running tab waits for that session's answer; the session gone, or the
    /// connection closed, ends the wait: the text stays, Send works again, the owner is told; the pastes asked of it go.
    #[test]
    fn a_session_gone_or_cut_off_ends_the_wait_for_the_readers_message_and_its_pastes() {
        use super::super::bar::Tool;
        let (mut ui, mut cx, _, _, sent, _) = reading_window("w61a-send-lost");
        ui.run_script(super::super::ScriptAction::BarTool(Tool::Read), &mut cx);
        assert!(ui.reader.compose_type("go on") && ui.reader_send(&mut cx));
        assert!(ui.link.reader_sent.is_some() && ui.reader.compose_sending() == Some(true) && ui.asks_of("t-live") == 1);
        ui.session_event(SessionEvent::Disconnected { id: "other".into(), reason: "eof".into(), ending: false }, &mut cx);
        assert!(ui.link.reader_sent.is_some() && ui.asks_of("t-live") == 1, "another session's connection is not this one's");
        ui.session_event(SessionEvent::Disconnected { id: "t-live".into(), reason: "eof".into(), ending: false }, &mut cx);
        assert!(ui.link.reader_sent.is_none() && ui.asks_of("t-live") == 0);
        assert_eq!((ui.reader.compose_value().as_deref(), ui.reader.compose_sending()), (Some("go on"), Some(false)), "the text stays and can go again");
        assert!(error_toast(&ui, "may not have reached the session"));
        let before = sent.borrow().len();
        assert!(ui.reader_send(&mut cx));
        assert_eq!(sent.borrow().len(), before + 1, "Send works again");
        assert!(matches!(sent.borrow().last(), Some((to, Message::Paste(p))) if to == "t-live" && p.text == "go on"));
        // The session ends before it answers: the same.
        ui.session_event(SessionEvent::Removed("t-live".into(), None), &mut cx);
        assert!(ui.link.reader_sent.is_none() && ui.asks_of("t-live") == 0);
    }
    /// A5a-02 (c2): another start coming up or failing leaves the reader's field alone; the reader's own start empties it
    /// or gives its text back.
    #[test]
    fn another_start_coming_up_or_failing_leaves_the_readers_draft_alone() {
        use super::super::bar::Tool;
        let (mut ui, mut cx, _, _, _, _) = reading_window("w61a-other-start");
        ui.run_script(super::super::ScriptAction::BarTool(Tool::Read), &mut cx);
        let reader = ui.reader.row().unwrap();
        assert!(ui.reader.compose_type("go on") && ui.reader_send(&mut cx));
        assert!(ui.begin(P.into(), stable_id(P), None, None, None, &mut cx));
        ui.session_event(SessionEvent::StartFailed(1), &mut cx);
        assert_eq!(ui.reader.compose_sending(), Some(true), "another start's failure is not the reader's answer");
        assert!(ui.begin(P.into(), stable_id(P), None, None, None, &mut cx));
        ui.session_event(SessionEvent::Added("n2".into(), welcome()), &mut cx);
        // The start's tab is chosen from the click; the reader is kept with its field.
        assert_eq!(ui.reader.compose_of(reader), Some(("go on".to_owned(), true)), "another start came up: the draft stays");
    }
    /// Owner's item 4 of 25.11 (the old hub showed the page at once and started the process behind it): after "New
    /// session" the frame of the click has the new tab, chosen, while nothing answered the start (here its folder trust
    /// never comes, so systemd is not even asked): its row says "starting" (not yet "running", lead w9-dot) under its
    /// launch name after the last tab, and its node does not
    /// connect and says nothing over its empty grid.
    #[test]
    fn a_new_sessions_tab_is_chosen_in_the_frame_of_the_click_before_anything_answers_its_start() {
        let (mut ui, mut cx, starts, _path) = window("o4-tab-at-once", |_| {});
        let loop_ = calloop::EventLoop::<()>::try_new().unwrap();
        ui.link.trusts.attach(&loop_.handle());
        assert!(ui.begin(P.into(), stable_id(P), None, None, None, &mut cx));
        assert!(starts.borrow().is_empty() && ui.link.is_waiting(), "nothing answered: no start was sent yet");
        let id = ui.link.starting().expect("the id of the first try").to_owned();
        let row = ui.model.sessions.iter().find(|s| s.terminal.as_deref() == Some(id.as_str())).expect("the tab's row is in the model").clone();
        assert_eq!((row.subtitle.as_str(), row.status, ui.state.selected_session), ("starting", Status::Working, Some(row.id)));
        let at = ui.model.sessions.iter().position(|s| s.id == row.id).unwrap();
        // The last tab is the reader tab of place 3 (c-b); the rows that are no tabs come after it.
        assert_eq!((names(&ui)[at - 1].as_str(), names(&ui)[at + 1].as_str()), ("c-b", "c-z"), "after the last tab: {:?}", names(&ui));
        assert!(has_text(&ui.root, &row.name), "the frame of the click shows it");
        assert!(ui.pane.as_ref().is_some_and(|open| open.session == id && open.pane.is_held()), "its node waits for the session");
        assert!(ui.term_keys(), "chosen as by the owner: the keyboard goes to it");
    }
    /// New project with "Start a session" starts in a project the model does not hold yet: the owner's choice of the tab
    /// waits for the project, so the tab takes the keyboard when the project comes (it was made by the refresh as no one's).
    #[test]
    fn a_start_in_a_project_not_yet_in_the_model_takes_the_keyboard_when_the_project_comes() {
        const Q: &str = "/w/new";
        let (mut ui, mut cx, _, _path) = window("o4-new-project-focus", |_| {});
        // As `submit_new_project`: the project is wanted, then its session starts.
        ui.new_project.want = Some(super::super::new_project::Want { dir: Q.into(), from: ui.state.selected_project });
        assert!(ui.begin(Q.into(), stable_id(Q), None, None, None, &mut cx));
        // The data's row of the session in its project (`data::own_row`) comes before the registry's watch brings the
        // project, and the session is up in between.
        let mut model = ui.model.clone();
        model.sessions.push(crate::ui::model::SessionRow { id: stable_id("n1"), project_id: stable_id(Q), name: "new-1".into(), subtitle: String::new(), live: true,
            status: Status::Idle, time: String::new(), terminal: Some("n1".into()), card: None, own: None, claude: None, transcript: None, foreign_pid: None });
        ui.apply_model(model.clone(), &mut cx);
        ui.session_event(SessionEvent::Added("n1".into(), welcome()), &mut cx);
        model.projects.push(ProjectRow { id: stable_id(Q), name: "new".into(), path: Q.into(), dir: Q.into(), ..project() });
        ui.apply_model(model, &mut cx);
        assert_eq!((ui.state.selected_project, ui.state.selected_session), (stable_id(Q), Some(stable_id("n1"))));
        assert!(ui.pane.as_ref().is_some_and(|open| open.session == "n1"), "its node is made");
        assert!(ui.term_keys(), "chosen by the owner: the keyboard goes to it");
    }
    /// The start waits for a project that does not come (its registration failed, a folder outside the roots), and the
    /// owner goes on to another row: the wait ends there. A project that comes later takes nothing from him.
    #[test]
    fn a_start_that_waits_for_its_project_is_given_up_when_the_owner_chooses_something_else() {
        const Q: &str = "/w/late";
        let (mut ui, mut cx, _, _path) = window("o4-new-project-given-up", |_| {});
        assert!(ui.begin(Q.into(), stable_id(Q), None, None, None, &mut cx));
        let mut model = ui.model.clone();
        model.sessions.push(crate::ui::model::SessionRow { id: stable_id("n1"), project_id: stable_id(Q), name: "late-1".into(), subtitle: String::new(), live: true,
            status: Status::Idle, time: String::new(), terminal: Some("n1".into()), card: None, own: None, claude: None, transcript: None, foreign_pid: None });
        ui.apply_model(model.clone(), &mut cx);
        ui.session_event(SessionEvent::Added("n1".into(), welcome()), &mut cx);
        assert!(ui.link.want.is_some(), "the start waits for its project");
        // the owner chooses a row of the project he is in
        let (here, before) = (ui.state.selected_project, stable_id("t-live"));
        ui.owner_chose();
        ui.reselect(&mut cx, |s| s.session = Some(before));
        assert!(ui.link.want.is_none(), "his later choice ends the wait");
        model.projects.push(ProjectRow { id: stable_id(Q), name: "late".into(), path: Q.into(), dir: Q.into(), ..project() });
        ui.apply_model(model, &mut cx);
        assert_eq!((ui.state.selected_project, ui.state.selected_session), (here, Some(before)), "the project that came later took nothing");
    }
    /// The tab shown at the click is the session's own tab once it is up: the same row and the same node, which connects
    /// now; a start that fails takes its tab away and the row chosen before the click is chosen again.
    #[test]
    fn the_tab_shown_at_the_click_is_kept_when_the_session_is_up_and_goes_when_its_start_fails() {
        let (mut ui, mut cx, _, _path) = window("o4-tab-kept", |_| {});
        let before = stable_id("t-live");
        ui.reselect(&mut cx, |s| s.session = Some(before));
        ui.sync_pane(false);
        assert!(ui.begin(P.into(), stable_id(P), None, None, None, &mut cx));
        assert_eq!(ui.state.selected_session, Some(stable_id("n1")), "the hook answered n1 at once");
        assert!(ui.pane.as_ref().is_some_and(|open| open.session == "n1" && open.pane.is_held()));
        ui.session_event(SessionEvent::Added("n1".into(), welcome()), &mut cx);
        assert_eq!(ui.state.selected_session, Some(stable_id("n1")));
        assert!(ui.pane.as_ref().is_some_and(|open| open.session == "n1" && !open.pane.is_held()), "the node connects now");
        // A second start fails: its row goes, the tab chosen before its click is chosen again.
        assert!(ui.begin(P.into(), stable_id(P), None, None, None, &mut cx));
        assert_eq!(ui.state.selected_session, Some(stable_id("n2")));
        ui.session_event(SessionEvent::StartFailed(2), &mut cx);
        assert!(ui.model.sessions.iter().all(|s| s.terminal.as_deref() != Some("n2")), "its row went: {:?}", names(&ui));
        assert_eq!(ui.state.selected_session, Some(stable_id("n1")), "the row chosen before the click");
        assert!(ui.pane.as_ref().is_some_and(|open| open.session == "n1"));
        assert_eq!(ui.link.store().unwrap().state().selected_tab.get(Path::new(P)).map(String::as_str), Some("n1"), "the file names it again");
        assert!(error_toast(&ui, "Could not start the session"));
    }
    /// The Codex daemon (its app server) that a Codex launch starts first did not start: the window says so in a toast (it was told
    /// on stderr alone), and the session the launch started comes up as any other.
    #[test]
    fn a_daemon_that_did_not_start_is_told_in_a_toast_and_the_session_comes_all_the_same() {
        let (mut ui, mut cx, _, _path) = window("codexd-toast", |_| {});
        assert!(ui.begin(P.into(), stable_id(P), None, None, None, &mut cx));
        let failure = rustam_client::launch::DaemonFailure { unit: rustam_proto::names::CODEX_DAEMON_UNIT.into(), why: "systemd ended its start: timeout".into() };
        ui.session_event(SessionEvent::DaemonFailed(failure), &mut cx);
        let told = "The Codex daemon did not start (systemd ended its start: timeout). The session started anyway: Codex starts its own server.";
        assert_eq!(ui.toasts.current(), Some((told, true)));
        ui.session_event(SessionEvent::Added("n1".into(), welcome()), &mut cx);
        assert!(ui.pane.as_ref().is_some_and(|open| open.session == "n1" && !open.pane.is_held()), "the session came up");
    }
    /// The input-redo plugin's files (compared and written at every Claude start) are checked by the trust's worker, not
    /// on the window's thread; their folder goes with the start.
    #[test]
    fn the_plugin_files_of_a_claude_start_are_checked_off_the_window_thread() {
        let (mut ui, mut cx, starts, _path) = window("o4-plugin", |_| {});
        let mut loop_ = calloop::EventLoop::<()>::try_new().unwrap();
        ui.link.trusts.attach(&loop_.handle());
        let seen = Arc::new(std::sync::Mutex::new(None));
        let on = seen.clone();
        ui.link.hooks.plugin = Arc::new(move || { *on.lock().unwrap() = Some(std::thread::current().id()); Some(PathBuf::from("/p")) });
        assert!(ui.begin(P.into(), stable_id(P), None, None, None, &mut cx));
        loop_.dispatch(Some(Duration::from_secs(10)), &mut ()).unwrap();
        ui.take_trusts(&mut cx);
        assert_ne!(*seen.lock().unwrap(), Some(std::thread::current().id()), "checked by the worker");
        assert!(seen.lock().unwrap().is_some());
        assert_eq!(starts.borrow()[0].plugin_dirs, [PathBuf::from("/p")]);
    }
    /// The node of a Claude tab shown before any start (the window's first frames) does not check the plugin's files on
    /// the window's thread: the trust's worker checks them once, and the node takes the redo key when it answers.
    #[test]
    fn the_node_of_a_claude_tab_before_any_start_gets_the_plugin_from_the_worker() {
        let (mut ui, mut cx, _starts, _path) = window("p-perf-plugin", |w| { w.selected_tab.insert(P.into(), "t-live".into()); });
        let mut loop_ = calloop::EventLoop::<()>::try_new().unwrap();
        ui.link.trusts.attach(&loop_.handle());
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let on = seen.clone();
        ui.link.hooks.plugin = Arc::new(move || { on.lock().unwrap().push(std::thread::current().id()); Some(PathBuf::from("/p")) });
        // the node is made again as at the start: nothing checked yet
        ui.link.plugin_there = None;
        if let Some(open) = ui.pane.as_mut() { open.pane.set_redo(false); }
        assert!(ui.pane.as_ref().is_some_and(|open| open.session == "t-live"), "the live Claude tab is shown");
        assert!(!ui.redo_for("t-live") && !ui.redo_for("t-live"), "not known yet: no redo key meanwhile");
        loop_.dispatch(Some(Duration::from_secs(10)), &mut ()).unwrap();
        ui.take_plugin(&mut cx);
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "checked once: {seen:?}");
        assert_ne!(seen[0], std::thread::current().id(), "checked by the worker");
        assert_eq!(ui.link.plugin_there, Some(true));
        assert!(ui.pane.as_ref().is_some_and(|open| open.pane.redo()), "the shown node takes the redo key with the answer");
        assert!(ui.redo_for("t-live"));
    }
}
