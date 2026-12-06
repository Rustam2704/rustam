//! The window's link to the hub's data. `World` is the plain data and turns it into `Model` rows (pure, tested);
//! `Data` owns the sources in the window's event loop: one load on a worker thread, `Watch` for the rest.
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use calloop::{LoopHandle, channel};
use rustam_client::sessions::{SessionEvent, SessionInfo, Sessions};
use rustam_proto::ProgramState;
use rustam_proto::osc7501::{StreamState, StreamStatus};
use chrono::{DateTime, Datelike, Utc};
#[cfg(test)]
use rustam_data::load::Paths;
use rustam_data::load::{Loaded, load_with};
use rustam_data::store::{BgSession, LiveSession, Project, SessionMeta, read_live_with_tasks};
use rustam_data::watch::{Event, Watch};
use crate::wl::Win;
use super::UiStats;
use crate::i18n::{tr, tr_key, trf};
use super::model::{BgRow, Model, OwnState, PermissionAsk, ProjectRow, SessionRow, Status};
use super::search::{Index, ProjectText, SessionText};

/// FNV-1a over the text: a row id that survives reloads.
pub fn stable_id(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}
fn path_id(path: &Path) -> u64 { stable_id(&path.display().to_string()) }

/// How long ago, as the old hub's `relative`: "now", "{m}m", "{h}h", "{d}d", and from 7 days on the date ("Nov 3").
pub fn ago(now: DateTime<Utc>, then: DateTime<Utc>) -> String {
    let s = (now - then).num_seconds();
    match s {
        i64::MIN..=59 => tr("now").into_owned(),
        60..=3599 => trf("{0}m", &[&(s / 60)]),
        3600..=86_399 => trf("{0}h", &[&(s / 3600)]),
        86_400..=604_799 => trf("{0}d", &[&(s / 86_400)]),
        // The month's short name in the window's language (chrono says it in English only).
        _ => trf(MONTHS[then.month0() as usize], &[&then.day()]),
    }
}
/// A day of each month as `ago` says it ("Nov 3"; "3 ноя" in Russian).
const MONTHS: [&str; 12] = [tr_key("Jan {0}"), tr_key("Feb {0}"), tr_key("Mar {0}"), tr_key("Apr {0}"), tr_key("May {0}"), tr_key("Jun {0}"), tr_key("Jul {0}"), tr_key("Aug {0}"), tr_key("Sep {0}"), tr_key("Oct {0}"), tr_key("Nov {0}"), tr_key("Dec {0}")];
fn clip(text: &str, max: usize) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    line.chars().take(max).collect()
}
/// The second line of a project's row (the old hub's `add_project`, `sidebar.rs:721`): the home folder's project shows its
/// path, a project without a summary says how to get one, any other its summary.
fn project_subtitle(path: &Path, summary: &str, home: Option<&str>) -> String {
    if home.is_some_and(|h| !h.is_empty() && path == Path::new(h)) { path.display().to_string() }
    else if summary.trim().is_empty() { tr("No summary yet — Regenerate with Claude").into_owned() }
    else { clip(summary, 120) }
}
fn home_short(path: &Path) -> String {
    let shown = path.display().to_string();
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && shown.starts_with(&home) => format!("~{}", &shown[home.len()..]),
        _ => shown,
    }
}

/// Status of one session's row from its live record: busy works, idle rests, any other text waits for the owner.
pub fn session_status(live: Option<&LiveSession>) -> (Status, Option<String>) {
    match live {
        None => (Status::Gone, None),
        Some(l) => match l.status.as_str() {
            "busy" => (Status::Working, None),
            // Its turn ended but its background tasks or agents run on (the old hub's blinking agents dot).
            "idle" | "" if l.agents => (Status::Working, None),
            "idle" | "" => (Status::Idle, None),
            other => (Status::Blocked, Some(other.to_string())),
        },
    }
}
/// How loud a status is on a project's dot: waiting for the owner over working over resting over nothing (the old hub's
/// order of `Dot`: blocked, busy, agents, live, background, quiet).
fn loudness(s: Status) -> u8 {
    match s { Status::Blocked => 4, Status::Working => 3, Status::Idle => 2, Status::Done => 1, Status::Gone => 0 }
}
fn bg_status(b: &BgSession) -> Status {
    if b.waiting_for.is_some() { Status::Blocked }
    else if b.status == "busy" || b.state == "running" || b.state == "busy" { Status::Working }
    else { Status::Idle }
}
/// The name the hub keeps for a conversation (the registry's `session_names`) and when the owner gave it
/// (`session_named_at`; `None` for a name without a time).
type HubName<'a> = (&'a str, Option<i64>);
/// The name of a conversation's row — live, saved, of a tab whose program ended, of a closed tab — by the one rule of
/// a conversation's name (`rustam_data::store::Naming`): the owner's last action ("Rename…" here, `/rename` in Claude
/// Code), else the name of the window's tab it ran in (`launch`), else Claude Code's own, else its title; else the
/// first request.
fn session_name(meta: &SessionMeta, live: Option<&LiveSession>, hub: Option<HubName<'_>>, launch: Option<&str>) -> String {
    let named = meta.naming(hub, live, launch).name().unwrap_or("");
    // the index gives a conversation with no title and no request its id for a title: that is no name to show whole
    if !named.is_empty() && named != meta.id { return clip(named, 80); }
    let prompt = clip(&meta.first_prompt, 80);
    if prompt.is_empty() { meta.id.chars().take(8).collect() } else { prompt }
}

/// The grey line under a row's name, as the old hub's (`history_spec` and its open rows): a row that shows a name says
/// Claude's title of the conversation there (rows named `rustam-7`, `rustam-8` are told apart by it); a row whose first
/// line is the title already, or a conversation with nothing but its id for a title, says the last reply.
fn second_line(meta: &SessionMeta, name: &str) -> String {
    let title = clip(&meta.title, 120);
    if title.is_empty() || meta.title == meta.id || clip(&meta.title, 80) == name { clip(&meta.last_text, 120) } else { title }
}

/// What of a live record the rows show: a change of any of it is a change of the model (`name_since` decides whether
/// the program's name or the hub's is shown, `session_name`).
type LiveKey = (String, u32, String, Option<String>, Option<i64>, Option<String>, bool);
fn live_key(l: &LiveSession) -> LiveKey { (l.session_id.clone(), l.pid, l.status.clone(), l.name.clone(), l.name_since, l.name_source.clone(), l.agents) }

/// `ended`: a session of the last records is live no more — its program ended, so its transcript holds its last word (the
/// name a `/rename` gave it, its last reply) and the list is read again (`Data::poll`).
pub struct RecordsOutcome { pub changed: bool, pub unknown: bool, pub ended: bool }

#[derive(Default)]
pub struct World {
    projects: Vec<Project>,
    live: Vec<LiveSession>,
    bg: Vec<BgSession>,
    note: Option<String>,
    /// Why the registry file of the last load could not be read (the parser's text), or `None`: the owner may set it aside.
    registry_unreadable: Option<String>,
    /// The hub's config of the last load, and whether the window has not yet taken it (`take_config`).
    config: Option<(rustam_data::store::projects::Config, bool)>,
    /// A problem of `config.toml` the window has not said yet: the first load's, and a later load's that differs from
    /// the load before it (the old hub's rule); said once, as a toast (`take_config_problem`).
    config_problem: Option<String>,
    loaded: bool,
    /// Status of every live session at the previous read, to tell a new or changed unknown session from a repeat.
    seen: HashMap<String, String>,
    pub stream_status: Option<HashMap<String, Status>>,
    /// Sessions run by rustam (systemd units), by their id. The session units are the source of truth; this is the window's copy.
    rustam: BTreeMap<String, SessionInfo>,
    /// When each rustam session last changed as the window saw it, the old hub's `last_change` of a tab: set when the
    /// session is first announced, when its title changes and when its program changes state (it ends); the time of
    /// its row. Dropped with the session.
    changed: HashMap<String, DateTime<Utc>>,
    /// The session bus could not be reached: shown as a note, the window works without rustam sessions.
    sessions_error: Option<String>,
    /// The hub's names of conversations of the last load (the registry's `session_names`).
    session_names: BTreeMap<String, String>,
    /// When the hub gave each of `session_names` (the registry's `session_named_at`).
    session_named_at: BTreeMap<String, i64>,
    /// The owner's folders of projects of the last load (the registry's `folders`).
    folders: Vec<rustam_data::store::Folder>,
    /// The place of "All" among the folders' tabs of the last load.
    all_at: usize,
    /// The names this window wrote ("Rename…": name, time, and the registry's write number once it was written), until
    /// a load that began after a later write brings them from the file: a load that began before the write does not
    /// take them back.
    written_names: BTreeMap<String, (String, i64, u64)>,
    /// The last record of each Claude Code that ended since the load before (by its conversation), with the number of
    /// loads begun when it went: what the program last said of its name (a `/rename` since the last load is only in
    /// the record) until a load that began after the end has read the transcript (`replace`). Without it the name fell
    /// back to the older one of the last load for the seconds of the load, and a Resume then gave Claude Code that
    /// older name (RU-112 B3). A new record of the same conversation replaces it (`records`).
    ended: BTreeMap<String, (LiveSession, u64)>,
    /// The number of loads begun (`load_begins`): one load runs at a time, so the load that arrives is the last begun.
    loads: u64,
    /// The names the window's tabs were started with, by the conversation each runs or ran (the tabs file's
    /// `launch_name` by `claude_session_id`): the name of a conversation the owner never named (`Naming::launch`).
    /// The window's copy of its tabs file (`set_tab_names`).
    tab_names: BTreeMap<String, String>,
    /// The counters of the names of new sessions of the last load (the registry's `session_counter`, by canonical
    /// folder): a start written to the registry comes back with the next load (`store::next_session_name`).
    session_counters: BTreeMap<PathBuf, u64>,
    /// The (canonical folder, name) pairs of the saved conversations of the last load, made by the load itself
    /// (`Loaded::saved_names`): the window reads them, it never asks the file system for the folders.
    saved_names: Vec<(PathBuf, String)>,
    /// The conversations whose transcript the last load read (`Loaded::read`).
    read: HashSet<String>,
    /// The rustam sessions that wait for the owner to allow a tool (`permission_ask`), kept from one state of a session to
    /// the next, so an ask keeps its place (`PermissionAsk::order`) while it lasts; `ask_count` gives the places.
    asking: BTreeMap<String, PermissionAsk>,
    ask_count: u64,
    /// The number of loads taken (`replace`): the registry's owner compares its copy with a new load once per load.
    generation: u64,
}
fn stream_to_status(s: &StreamStatus) -> Status {
    match s.state { StreamState::Working => Status::Working, StreamState::Done => Status::Done, StreamState::Blocked | StreamState::Error => Status::Blocked, StreamState::Idle | StreamState::Clear | StreamState::Other(_) => Status::Idle }
}
/// The dot of a rustam session, the one rule behind its row, the narrow column, its project's dot and the tray: the
/// state of its main turn (`turn`, its stream status), except that while the session still has work in flight — agents
/// or background tasks (shells, monitors, workflows) — a turn that is over or never told reads Working until the set is
/// empty. A turn that waits for the owner stays Blocked: that is the louder news. `None`: nothing is known.
pub fn session_dot(turn: Option<Status>, agents: &rustam_proto::Agents) -> Option<Status> {
    let busy = !agents.by_id.is_empty() || !agents.tasks.is_empty();
    match turn {
        Some(Status::Blocked) => Some(Status::Blocked),
        _ if busy => Some(Status::Working),
        turn => turn,
    }
}
/// What a running program asks the owner to allow, when it waits for that (Claude Code's OSC 7501 `state=blocked:
/// kind=permission`, its `msg` "approve Bash: kill $(pgrep x)"): the request in words, a command alone for Bash
/// ("kill $(pgrep x)"), "Tool: what" for any other tool, one line. `None`: it does not wait for a permission — a question
/// (`kind=question`) or a turn over is no permission. Claude Code tells no severity of the request (no colour, no level in
/// OSC 7501 or in its hooks), so every ask is one.
pub fn permission_ask(info: &SessionInfo) -> Option<String> {
    if info.program_state != Some(ProgramState::Running) { return None; }
    let status = info.stream_status.as_ref().filter(|s| s.state == StreamState::Blocked && s.kind.as_deref() == Some("permission"))?;
    Some(permission_words(status.msg.as_deref().or(status.title.as_deref()).unwrap_or("")))
}
pub(super) fn permission_words(msg: &str) -> String {
    let line = msg.split_whitespace().collect::<Vec<_>>().join(" ");
    let asked = line.strip_prefix("approve ").unwrap_or(&line);
    let asked = asked.strip_prefix("Bash: ").unwrap_or(asked);
    if asked.is_empty() { tr("a tool").into_owned() } else { clip(asked, 300) }
}
fn rustam_dot(info: &SessionInfo) -> Option<Status> { session_dot(program_turn(info), &info.agents) }
/// The work of a running program, one rule for every program (lead's decision w9-dot, owner 26.11, TASK.md 39: blue
/// only while work is known to go on): what the program tells itself (OSC 7501: Claude Code, Codex) when it says it
/// works or waits for the owner; else what the session sees (`SessionInfo::activity`: a shell's command holds the
/// terminal, another program writes output). Anything else — a turn over, a program at its prompt, at rest, or a
/// session too old to tell — reads Done, as one that waits for the owner. A program that is not running keeps what
/// it told.
fn program_turn(info: &SessionInfo) -> Option<Status> {
    let told = info.stream_status.as_ref().map(stream_to_status);
    if info.program_state != Some(ProgramState::Running) { return told; }
    match told {
        Some(Status::Working | Status::Blocked) => told,
        None if info.activity.as_ref().is_some_and(|a| a.working) => Some(Status::Working),
        _ => Some(Status::Done),
    }
}
/// What the second line of a fresh Claude Code session says while it waits for its first prompt.
pub const FIRST_PROMPT: &str = tr_key("waiting for a prompt");
/// What the second line of a running program says when nothing more is known; a shell's command follows it by name.
pub const RUNNING: &str = tr_key("running");
/// What the second line of a shell says while the shell holds its terminal.
pub const AT_THE_PROMPT: &str = tr_key("at the prompt");
/// What a rustam session's program does, in words: the one source of the row's second line and of the bar above the
/// terminal (p-crit4 B2: the bar said "running" while the row said "at the prompt"). A running shell says what its session
/// sees of its terminal (`shell_words`), any other program its state (`program_words`).
pub fn own_words(own: &OwnState) -> String {
    shell_words(own).unwrap_or_else(|| program_words(own.state.as_ref()))
}
/// The words of a running shell, as its session sees the terminal: at its prompt, or running its command (by name when
/// it is known). `None` for any other program and from a session too old to tell.
fn shell_words(own: &OwnState) -> Option<String> {
    if own.state != Some(ProgramState::Running) { return None; }
    let activity = own.shell.as_ref()?;
    // The name follows who holds the terminal, the work follows the output (w10-dot2): "running cat" with no work is
    // cat waiting for input.
    Some(match (activity.working, &activity.command) {
        (_, Some(command)) => trf("running {0}", &[command]),
        (true, None) => tr(RUNNING).into_owned(),
        (false, None) => tr(AT_THE_PROMPT).into_owned(),
    })
}
/// The second line of a tab that is starting, until its session comes (`launch.rs` `Waiting::row`).
pub const STARTING: &str = tr_key("starting");
/// A running Claude Code at rest — no stream status, or one that says no turn runs, waits or is done (its "idle" at the
/// start) — waits for the owner, as one whose turn is over does (lead's decision B1, w7-livefix): neither must read as
/// the blue of work (owner 26.11, TASK.md 39: blue is a turn or background work). Claude Code is known by its session id
/// (its hooks tell it at the start) or by the program's name.
fn waits_for_first_prompt(info: &SessionInfo) -> bool {
    let at_rest = info.stream_status.as_ref().is_none_or(|s| stream_to_status(s) == Status::Idle);
    at_rest && info.program_state == Some(ProgramState::Running)
        && (info.claude_session_id.is_some() || info.program.as_deref() == Some("claude"))
}
/// The one word of a row whose program ended (the old hub's "Session ended" of the strip, in a subtitle).
pub const ENDED: &str = tr_key("ended");
/// What the program of a rustam session is doing, in words.
pub fn program_words(state: Option<&ProgramState>) -> String {
    match state {
        Some(ProgramState::Running) => tr(RUNNING).into_owned(),
        Some(ProgramState::CloseRequested) => tr("asked to close").into_owned(),
        Some(ProgramState::Leftover) => tr("processes left").into_owned(),
        Some(ProgramState::Exited { code: Some(code), .. }) => trf("exited with code {0}", &[code]),
        Some(ProgramState::Exited { code: None, signal: Some(signal) }) => trf("killed by signal {0}", &[signal]),
        Some(ProgramState::Exited { code: None, signal: None }) => tr(ENDED).into_owned(),
        None => tr("state unknown").into_owned(),
    }
}
impl World {
    /// One news item from the sessions; whether the window's copy changed.
    pub fn session_event(&mut self, event: SessionEvent) -> bool { self.session_event_at(event, Utc::now()) }
    /// `session_event`, the news arriving at `now`.
    pub fn session_event_at(&mut self, event: SessionEvent, now: DateTime<Utc>) -> bool {
        match event {
            SessionEvent::Added(id, welcome) => { let info = SessionInfo::from(&welcome); self.store_info(id, info, now) }
            SessionEvent::Changed(id, info) => self.store_info(id, info, now),
            SessionEvent::Removed(id, _) => { self.changed.remove(&id); self.asking.remove(&id); self.rustam.remove(&id).is_some() }
            SessionEvent::Bell(_) | SessionEvent::NewerPeer(_) | SessionEvent::StartFailed(_) | SessionEvent::Alive(..) | SessionEvent::Pasted(..) => false,
            // The copy keeps what the session said last: a closed connection or a failed one is the window's to show
            // (`launch.rs` `absorb`, the bar's "Disconnected"); the session's end comes as `Removed`, a new list of the
            // units as `Removed` and `Added`.
            SessionEvent::ConnectFailed(..) | SessionEvent::Disconnected { .. } | SessionEvent::UnitsLost(_) | SessionEvent::UnitsBack => false,
            // The session bus could not be reached at the start (the opening is off the window's loop): the note says so.
            SessionEvent::UnitsReady(Err(error)) => { self.sessions_failed(&error); true }
            SessionEvent::UnitsReady(Ok(_)) => false,
            // The answers to the window's own calls (`launch.rs` `absorb`).
            SessionEvent::Started(..) | SessionEvent::Stopped(..) | SessionEvent::Journal(..) | SessionEvent::Focused(_)
            // A launch's daemon that could not be started: the window's toast (`launch.rs` `absorb`).
            | SessionEvent::DaemonFailed(_)
            // The memory budget of rustam is the window's view state (`memory.rs`, `launch.rs` `absorb`), not a row of the model.
            | SessionEvent::Budget(_) | SessionEvent::BudgetSet(_) | SessionEvent::FencePaused(_) => false,
        }
    }
    /// Keep the session's new state; its time of change moves when it is new, renamed or its program changed state (as
    /// the old hub's `last_change`: opened, retitled, ended). Whether the window's copy changed.
    fn store_info(&mut self, id: String, info: SessionInfo, now: DateTime<Utc>) -> bool {
        let old = self.rustam.get(&id);
        if old.is_none_or(|o| o.title != info.title || o.program_state != info.program_state) { self.changed.insert(id.clone(), now); }
        match permission_ask(&info) {
            Some(what) => {
                let order = match self.asking.get(&id) { Some(ask) => ask.order, None => { self.ask_count += 1; self.ask_count } };
                self.asking.insert(id.clone(), PermissionAsk { what, order });
            }
            None => { self.asking.remove(&id); }
        }
        self.rustam.insert(id, info.clone()) != Some(info)
    }
    /// The time of the row of the rustam session `id`: how long ago it last changed.
    fn changed_ago(&self, id: &str, now: DateTime<Utc>) -> String { self.changed.get(id).map(|t| ago(now, *t)).unwrap_or_default() }
    pub fn sessions_failed(&mut self, error: &str) { self.sessions_error = Some(trf("rustam sessions are unavailable: {0}", &[&error])); }
    pub fn replace(&mut self, l: Loaded) {
        self.seen = l.live.iter().map(|s| (s.session_id.clone(), s.status.clone())).collect();
        self.note = l.registry_unreadable.as_ref().map(|e| trf("Could not read the registry: {0}", &[e]));
        self.registry_unreadable = l.registry_unreadable;
        let before = self.config.as_ref().and_then(|(c, _)| c.load_error.as_ref());
        if let Some(problem) = l.config.load_error.as_ref().filter(|p| before != Some(*p)) { self.config_problem = Some(problem.clone()); }
        self.config = Some((l.config, true));
        self.projects = l.projects;
        // The load reads the records only; what the transcripts say (running tasks, the generated title) is the last
        // read's of the same session until the next one (the old hub's `refresh_live`).
        let mut live = l.live;
        for s in &mut live {
            if let Some(old) = self.live.iter().find(|o| o.session_id == s.session_id) { s.agents = old.agents; s.title.clone_from(&old.title); }
        }
        self.live = live;
        self.session_names = l.session_names;
        self.session_named_at = l.session_named_at;
        self.folders = l.folders;
        self.all_at = l.all_at;
        // A program that ended before this load began has its last word in the transcripts the load read.
        let loads = self.loads;
        self.ended.retain(|_, (_, at)| *at >= loads);
        // A name written after this load began is newer than what the load read: it stays until a later load has it.
        // The number goes up before the file is written (`registry::save`), so a load that began at the very number
        // of the write may still have read the file before it: only a load that began after a later write is sure.
        self.written_names.retain(|_, &mut (_, _, written)| written >= l.registry_writes);
        for (id, (name, at, _)) in &self.written_names {
            self.session_names.insert(id.clone(), name.clone());
            self.session_named_at.insert(id.clone(), *at);
        }
        self.session_counters = l.session_counters;
        self.saved_names = l.saved_names;
        self.read = l.read;
        self.generation += 1;
        self.loaded = true;
    }
    /// The projects of the last load, with their conversations, as the store lists them.
    pub fn projects(&self) -> &[Project] { &self.projects }
    /// The hub's names of conversations of the last load (the window takes each by `hub_name`).
    #[cfg(test)]
    pub fn session_names(&self) -> &BTreeMap<String, String> { &self.session_names }
    /// The hub's name of the conversation `id` and when it was given (`Naming::hub`).
    pub fn hub_name(&self, id: &str) -> Option<HubName<'_>> { self.session_names.get(id).map(|n| (n.as_str(), self.session_named_at.get(id).copied())) }
    /// The name the row of the conversation `id` shows, by the one rule of the rows (`session_name`: the hub's name, a
    /// `/rename` in its running Claude Code, its tab's name, its own, its title, else its first request). `None`: the
    /// last load has no such conversation.
    pub fn row_name(&self, id: &str) -> Option<String> {
        let meta = self.projects.iter().flat_map(|p| p.sessions.iter()).find(|s| s.id == id)?;
        Some(session_name(meta, self.naming_record(id), self.hub_name(id), self.tab_names.get(id).map(String::as_str)))
    }
    /// The names the window's tabs were started with, by conversation (`tab_names`); whether they changed.
    pub fn set_tab_names(&mut self, names: BTreeMap<String, String>) -> bool {
        let changed = names != self.tab_names;
        self.tab_names = names;
        changed
    }
    /// What the name of the conversation `id` is chosen from: what the store and its running Claude Code know of it, the
    /// hub's name and the name of its tab (`launch`, else the tabs file's); a conversation the store has no transcript
    /// of has only the hub's name and the tab's.
    fn naming<'a>(&'a self, id: &'a str, launch: Option<&'a str>) -> rustam_data::store::Naming<'a> {
        let launch = launch.or_else(|| self.tab_names.get(id).map(String::as_str));
        let meta = self.projects.iter().flat_map(|p| p.sessions.iter()).find(|s| s.id == id);
        match meta {
            Some(meta) => meta.naming(self.hub_name(id), self.naming_record(id), launch),
            None => rustam_data::store::Naming { hub: self.hub_name(id).filter(|(n, _)| !n.trim().is_empty()), launch: launch.filter(|n| !n.trim().is_empty()), ..Default::default() },
        }
    }
    /// The record of Claude Code a name of the conversation `id` is chosen with: its running program's, else the last
    /// one of a program that ended since the last load (`ended`).
    fn naming_record(&self, id: &str) -> Option<&LiveSession> {
        self.live.iter().find(|l| l.session_id == id).or_else(|| self.ended.get(id).map(|(l, _)| l))
    }
    /// A load begins: an end seen from now on is not in what it reads (`ended`).
    pub fn load_begins(&mut self) { self.loads += 1; }
    /// The records `gone` are of programs that ended: each is kept for the name until a later load (`ended`).
    fn keep_ended(&mut self, gone: Vec<LiveSession>) {
        for l in gone { self.ended.insert(l.session_id.clone(), (l, self.loads)); }
    }
    /// The name the owner gave the conversation `id` by his last action (`Naming::given`): the name a resume hands
    /// Claude Code. `None`: he never named it.
    pub fn given_name(&self, id: &str) -> Option<String> { self.naming(id, None).given().map(str::to_owned) }
    /// The name the conversation `id` has without its title, when nobody starts it by a name: the given one, else the name
    /// of the window's tab it ran in, else Claude Code's own (`rustam --open-resume` of a conversation whose tab ended
    /// or was closed keeps its name instead of taking the folder's next one).
    pub fn kept_name(&self, id: &str) -> Option<String> {
        let naming = self.naming(id, None);
        naming.given().or(naming.launch).or(naming.program.map(|(name, _)| name)).map(str::to_owned)
    }
    /// The name of a tab started as `launch` whose conversation is `id` (`None`: not known yet), by the one rule.
    pub fn tab_name(&self, id: Option<&str>, launch: &str) -> String {
        id.and_then(|id| self.naming(id, Some(launch)).name().map(str::to_owned)).unwrap_or_else(|| launch.to_owned())
    }
    /// The name `name` the window has just written to the registry for the conversation `id` ("Rename…"), at `at`, as
    /// the registry's write number `written` (`registry::writes` after the write): the copy holds what the registry
    /// holds now, so every place the model feeds shows it in the frame of the rename; a load that began before the
    /// write keeps it (`replace`), a later one brings the same name from the file.
    pub fn named(&mut self, id: &str, name: &str, at: i64, written: u64) {
        self.session_names.insert(id.to_owned(), name.to_owned());
        self.session_named_at.insert(id.to_owned(), at);
        self.written_names.insert(id.to_owned(), (name.to_owned(), at, written));
    }
    /// The counters of the names of new sessions of the last load.
    pub fn session_counters(&self) -> &BTreeMap<PathBuf, u64> { &self.session_counters }
    /// The (canonical folder, name) pairs of the saved conversations of the last load: names a new session passes over.
    pub fn saved_names(&self) -> &[(PathBuf, String)] { &self.saved_names }
    /// The config of a load the window has not seen yet.
    pub fn take_config(&mut self) -> Option<rustam_data::store::projects::Config> {
        self.config.as_mut().filter(|(_, fresh)| *fresh).map(|(config, fresh)| { *fresh = false; config.clone() })
    }
    /// The problem of `config.toml` not said yet, once.
    pub fn take_config_problem(&mut self) -> Option<String> { self.config_problem.take() }
    pub fn failed(&mut self, error: &str) { self.note = Some(trf("Could not load: {0}", &[&error])); self.loaded = true; }
    pub fn loaded(&self) -> bool { self.loaded }
    pub fn live(&self) -> &[LiveSession] { &self.live }
    /// The folder a conversation (Claude Code's id) was held in, as the store's list says (`SessionMeta::cwd`).
    pub fn conversation_cwd(&self, id: &str) -> Option<std::path::PathBuf> { self.projects.iter().flat_map(|p| p.sessions.iter()).find(|s| s.id == id).map(|s| s.cwd.clone()) }
    /// The live sessions whose transcript the list does not have and the last load did not read: a session writes its
    /// file with its first message, after its record said `busy`, so the load that record started may find none. Their
    /// files are waited for (`sync_watch`), and the list is read again when one appears.
    pub fn awaited(&self) -> Vec<&LiveSession> {
        let known = self.known_ids();
        self.live.iter().filter(|l| !known.contains(l.session_id.as_str()) && !self.read.contains(&l.session_id)).collect()
    }
    fn known_ids(&self) -> HashSet<&str> { self.projects.iter().flat_map(|p| p.sessions.iter().map(|s| s.id.as_str())).collect() }
    /// New records of live sessions. `unknown`: a live session the loaded transcripts do not have appeared or changed.
    pub fn records(&mut self, fresh: Vec<LiveSession>) -> RecordsOutcome {
        let changed = fresh.iter().map(live_key).collect::<Vec<_>>() != self.live.iter().map(live_key).collect::<Vec<_>>();
        let known = self.known_ids();
        let unknown = fresh.iter().any(|l| !known.contains(l.session_id.as_str()) && self.seen.get(&l.session_id) != Some(&l.status));
        self.seen = fresh.iter().map(|s| (s.session_id.clone(), s.status.clone())).collect();
        let gone: Vec<LiveSession> = self.live.iter().filter(|l| !fresh.iter().any(|f| f.session_id == l.session_id)).cloned().collect();
        let ended = !gone.is_empty();
        for f in &fresh { self.ended.remove(&f.session_id); }
        self.keep_ended(gone);
        self.live = fresh;
        RecordsOutcome { changed, unknown, ended }
    }
    pub fn gone(&mut self, pid: u32) -> bool {
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.live).into_iter().partition(|l| l.pid == pid);
        self.live = kept;
        let ended = !gone.is_empty();
        self.keep_ended(gone);
        ended
    }
    pub fn set_bg(&mut self, list: Vec<BgSession>) -> bool {
        let key = |b: &BgSession| (b.id.clone(), b.state.clone(), b.status.clone(), b.waiting_for.clone(), b.name.clone(), b.cwd.clone());
        let changed = list.iter().map(key).collect::<Vec<_>>() != self.bg.iter().map(key).collect::<Vec<_>>();
        self.bg = list;
        changed
    }
    /// The folders of the rustam sessions with the time each was first seen: the load makes a project of each, as of a
    /// running Claude Code session (`load_with`), so a session started in a new folder brings its project.
    pub fn running_folders(&self) -> Vec<rustam_data::store::projects::LiveFolder> {
        self.rustam.iter().filter_map(|(id, info)| Some((PathBuf::from(info.cwd.as_deref()?), self.changed.get(id).copied()?))).collect()
    }
    /// What the rustam session `id` last said of itself (`None`: not seen, or gone).
    pub fn session_info(&self, id: &str) -> Option<&SessionInfo> { self.rustam.get(id) }
    /// The rustam session `id` runs in a folder no project of the last load holds: a load makes its project.
    pub fn homeless(&self, id: &str) -> bool {
        self.loaded && self.rustam.get(id).and_then(|info| info.cwd.as_deref()).is_some_and(|cwd| self.project_of_cwd(Path::new(cwd)).is_none())
    }
    /// Project whose folder holds `cwd` (the deepest one).
    fn project_of_cwd(&self, cwd: &Path) -> Option<usize> {
        self.projects.iter().enumerate().filter(|(_, p)| cwd.starts_with(&p.path)).max_by_key(|(_, p)| p.path.as_os_str().len()).map(|(i, _)| i)
    }
    pub fn model(&self, now: DateTime<Utc>) -> Model {
        if !self.loaded { return Model { background_total: 0, ..Model::loading() }; }
        let live_by_id: HashMap<&str, &LiveSession> = self.live.iter().map(|l| (l.session_id.as_str(), l)).collect();
        // The row of a rustam session is keyed by the id of that session, always. When the store knows its Claude
        // session, that stored row is not shown on its own: it lends its name and second line to the live row.
        let known = self.known_ids();
        let mut lent: HashMap<&str, &str> = HashMap::new();
        for (id, info) in &self.rustam {
            if let Some(claude) = info.claude_session_id.as_deref().filter(|c| known.contains(c)) { lent.insert(claude, id); }
        }
        let owners: HashSet<&str> = lent.values().copied().collect();
        let own: Vec<(usize, &String, &SessionInfo)> = self.rustam.iter()
            .filter(|(id, _)| !owners.contains(id.as_str()))
            .filter_map(|(id, info)| info.cwd.as_deref().and_then(|cwd| self.project_of_cwd(Path::new(cwd))).map(|i| (i, id, info))).collect();
        let mut stream = self.stream_status.clone();
        for info in self.rustam.values() {
            if let (Some(claude), Some(s)) = (&info.claude_session_id, rustam_dot(info)) { stream.get_or_insert_with(HashMap::new).insert(claude.clone(), s); }
        }
        // The dot of a project is the loudest status among its live sessions (the old hub's `project_dot`; its background
        // jobs are the background rows' own news and do not move it), each session counted with the status its own row shows (the stream's word over the live record's).
        let mut loudest: HashMap<usize, Status> = HashMap::new();
        let mut note_status = |i: usize, s: Status| { let top = loudest.entry(i).or_insert(Status::Gone); if loudness(s) > loudness(*top) { *top = s; } };
        for l in &self.live {
            let by_session = self.projects.iter().position(|p| p.sessions.iter().any(|s| s.id == l.session_id));
            let Some(i) = by_session.or_else(|| self.project_of_cwd(&l.cwd)) else { continue };
            note_status(i, stream.as_ref().and_then(|m| m.get(&l.session_id)).copied().unwrap_or_else(|| session_status(Some(l)).0));
        }
        let mut projects = Vec::with_capacity(self.projects.len());
        let mut sessions = Vec::new();
        let mut index = Index::default();
        let mut delegates = std::collections::HashSet::new();
        let mut titles = HashMap::new();
        for (i, p) in self.projects.iter().enumerate() {
            let id = path_id(&p.path);
            let first_row = sessions.len();
            index.projects.push(ProjectText { id, name: p.name.clone(), path: p.path.display().to_string(), title: p.title.clone().unwrap_or_default(), summary: p.summary.clone(), tags: p.tags.clone() });
            projects.push(ProjectRow {
                id,
                name: clip(p.title.as_deref().filter(|t| !t.trim().is_empty()).unwrap_or(&p.name), 80),
                path: home_short(&p.path),
                dir: p.path.clone(),
                subtitle: project_subtitle(&p.path, &p.summary, std::env::var("HOME").ok().as_deref()),
                summary: p.summary.clone(),
                key_files: p.key_files.clone(),
                pinned: p.pinned,
                archived: p.archived,
                status: loudest.get(&i).copied().unwrap_or(Status::Gone),
                // written once the rustam sessions under it are known (below)
                time: String::new(),
                icon: p.icon.clone(),
            });
            let row = |s: &SessionMeta, owner: Option<&str>| {
                let live = live_by_id.get(s.id.as_str()).copied();
                let hub = self.session_names.get(&s.id).map(|n| (n.as_str(), self.session_named_at.get(&s.id).copied()));
                let (mut status, wait_text) = session_status(live);
                if let Some(over) = stream.as_ref().and_then(|m| m.get(&s.id)) { status = *over; }
                let name = session_name(s, self.naming_record(&s.id), hub, self.tab_names.get(&s.id).map(String::as_str));
                let subtitle = wait_text.unwrap_or_else(|| second_line(s, &name));
                match owner {
                    Some(rid) => {
                        let info = self.rustam.get(rid);
                        let subtitle = match info { Some(i) => with_marks(Some(subtitle), i), None => subtitle };
                        // The tab runs a conversation of the store: its transcript is the store's (read and shown by "Read transcript").
                        SessionRow { id: stable_id(rid), project_id: id, name: name.clone(), subtitle, live: true, status, time: self.changed_ago(rid, now), terminal: Some(rid.to_string()), card: None, own: info.map(own_state), transcript: Some(s.path.clone()), claude: Some(s.id.clone()), foreign_pid: None }
                    }
                    None => SessionRow { id: stable_id(&s.id), project_id: id, name, subtitle, live: live.is_some(), status,
                        time: ago(now, s.last_activity), terminal: None, card: None, own: None, transcript: Some(s.path.clone()), claude: Some(s.id.clone()), foreign_pid: live.map(|l| l.pid) },
                }
            };
            let (open, closed): (Vec<_>, Vec<_>) = p.sessions.iter().filter(|s| !lent.contains_key(s.id.as_str())).partition(|s| live_by_id.contains_key(s.id.as_str()));
            // The rows of rustam sessions come first, in the order of their ids.
            let mut running = None;
            for (rid, info) in &self.rustam {
                if let Some(meta) = info.claude_session_id.as_deref().filter(|c| lent.get(c) == Some(&rid.as_str())).and_then(|c| p.sessions.iter().find(|s| s.id == c)) { sessions.push(row(meta, Some(rid))); }
                else if let Some((_, _, info)) = own.iter().find(|(pi, oid, _)| *pi == i && *oid == rid) { sessions.push(own_row(rid, info, id, self.changed_ago(rid, now))); }
                else { continue; }
                running = running.max(self.changed.get(rid).copied());
            }
            // The time of the row is when the project was last worked in, as the old hub's `recency` counts it for the
            // Recent section (and `project_order` here): its files and conversations, else the moment it was opened or
            // created, and no older than a rustam session under it (it may not have written a line yet; the load counts
            // only the sessions running when it began).
            if let Some(project) = projects.last_mut() { project.time = p.last_activity.or(p.last_opened).max(running).map(|t| ago(now, t)).unwrap_or_default(); }
            sessions.extend(open.into_iter().chain(closed).map(|s| row(s, None)));
            // A row that works or waits speaks for its project too, whoever told it (a tab of rustam that Claude Code's
            // list does not hold yet, a session that is not Claude Code's): the dot of the project never says less than a row under it.
            let busiest = sessions[first_row..].iter().filter(|r| r.live && matches!(r.status, Status::Working | Status::Blocked)).map(|r| r.status).max_by_key(|s| loudness(*s));
            if let (Some(row), Some(project)) = (busiest, projects.last_mut()) && loudness(row) > loudness(project.status) { project.status = row; }
            // The search looks through the conversations of the store, the delegates' runs too (they are shown apart, under
            // "Delegate runs (N)"); a row that stands for one is found by the conversation's own title and first message.
            for row in &sessions[first_row..] {
                let Some(meta) = row.claude.as_deref().and_then(|c| p.sessions.iter().find(|s| s.id == c)) else { continue };
                if meta.is_delegate { delegates.insert(row.id); }
                if let Some(title) = meta.titled(&row.name) { titles.insert(row.id, title.to_owned()); }
                index.sessions.push(SessionText { id: row.id, project_id: id, name: row.name.clone(), title: meta.title.clone(), first_prompt: meta.first_prompt.clone() });
            }
        }
        let mut background = Vec::new();
        for b in &self.bg {
            let Some(i) = self.project_of_cwd(&b.cwd) else { continue };
            let name = b.name.as_deref().map(str::trim).filter(|n| !n.is_empty()).map_or_else(|| b.id.chars().take(8).collect(), |n| clip(n, 80));
            let subtitle = b.waiting_for.clone().unwrap_or_else(|| if b.status.is_empty() { b.state.clone() } else { b.status.clone() });
            background.push(BgRow { id: stable_id(&b.id), project_id: path_id(&self.projects[i].path), name, subtitle, status: bg_status(b), time: ago(now, b.started_at), job: b.id.clone() });
        }
        let note = [self.note.as_deref(), self.sessions_error.as_deref()].into_iter().flatten().collect::<Vec<_>>().join("; ");
        Model { projects, folders: self.folders.clone(), all_at: self.all_at, sessions, background, background_total: self.bg.len(), loading: false, note: (!note.is_empty()).then_some(note), registry_unreadable: self.registry_unreadable.clone(), stream_status: stream, index, delegates, readers: Default::default(), titles, permission: self.asking.clone() }
    }
}

/// The row of a rustam session that has no transcript in the store (yet): its name is the title, else the program.
fn own_row(id: &str, info: &SessionInfo, project_id: u64, time: String) -> SessionRow {
    let name = info.title.as_deref().map(str::trim).filter(|t| !t.is_empty()).or(info.program.as_deref()).map_or_else(|| tr("session").into_owned(), |n| clip(n, 80));
    let status = match (rustam_dot(info), &info.program_state) {
        (Some(s), _) => s,
        (None, Some(ProgramState::Exited { .. })) => Status::Gone,
        _ => Status::Idle,
    };
    let subtitle = with_marks(waits_for_first_prompt(info).then(|| tr(FIRST_PROMPT).into_owned()), info);
    SessionRow { id: stable_id(id), project_id, name, subtitle, live: true, status, time, terminal: Some(id.to_string()), card: None, own: Some(own_state(info)), transcript: None, claude: None, foreign_pid: None }
}
fn own_state(info: &SessionInfo) -> OwnState {
    let shell = info.program.as_deref().is_some_and(rustam_proto::is_shell).then(|| info.activity.clone()).flatten();
    OwnState { state: info.program_state.clone(), agents: info.agents.by_id.len(), tasks: info.agents.tasks.len(), shell }
}
/// The second line of a rustam session's row: its state (the words of the program; with the transcript's text the state
/// is named only when it is not "running"), then "agents: N" and "tasks: N" when there are any.
fn with_marks(text: Option<String>, info: &SessionInfo) -> String {
    let mut parts: Vec<String> = Vec::new();
    match text {
        None => parts.push(own_words(&own_state(info))),
        Some(text) => {
            if info.program_state.as_ref().is_some_and(|s| *s != ProgramState::Running) { parts.push(program_words(info.program_state.as_ref())); }
            if !text.is_empty() { parts.push(text); }
        }
    }
    if !info.agents.by_id.is_empty() { parts.push(trf("agents: {0}", &[&info.agents.by_id.len()])); }
    if !info.agents.tasks.is_empty() { parts.push(trf("tasks: {0}", &[&info.agents.tasks.len()])); }
    parts.join(" · ")
}

/// The project to select at start: the one whose folder is the launch directory, else the first.
pub fn initial_selection(model: &Model, cwd: &Path) -> Option<u64> {
    let ids = [Some(path_id(cwd)), cwd.canonicalize().ok().map(|c| path_id(&c))];
    ids.into_iter().flatten().find(|id| model.projects.iter().any(|p| p.id == *id)).or_else(|| model.projects.first().map(|p| p.id))
}

/// User and system CPU time of a process, in milliseconds, from the text of /proc/<pid>/stat.
pub fn cpu_ms_from_stat(stat: &str, ticks_per_second: u64) -> Option<u64> {
    let rest = stat.get(stat.rfind(')')? + 1..)?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // After the command name: state is field 3, utime 14, stime 15.
    let (user, system): (u64, u64) = (fields.get(11)?.parse().ok()?, fields.get(12)?.parse().ok()?);
    Some((user + system) * 1000 / ticks_per_second.max(1))
}
pub fn cpu_ms() -> Option<u64> {
    // SAFETY: sysconf only reads a system constant.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    cpu_ms_from_stat(&std::fs::read_to_string("/proc/self/stat").ok()?, u64::try_from(hz).ok()?)
}

enum Inbound { Loaded(Box<Result<Loaded, String>>), Watch(Event), Session(Box<SessionEvent>), Live(Option<Vec<LiveSession>>) }

/// The read of what the Claude Code sessions do (the records, and from each transcript its running tasks and title,
/// `read_live_with_tasks`) on a worker thread, as the old hub's `live_refresh`: one runs, at most one more waits.
#[derive(Default)]
struct LiveRead { sender: Option<channel::Sender<Option<Vec<LiveSession>>>>, running: bool, pending: bool }

pub struct Data {
    places: Arc<rustam_data::load::Places>,
    /// The window has the right to write (`write::access`): each load brings the index cache up to date (`load`).
    write_cache: bool,
    stats: Arc<UiStats>,
    inbox: Rc<RefCell<VecDeque<Inbound>>>,
    world: World,
    watch: Option<Watch<'static, Win>>,
    sender: Option<channel::Sender<Result<Loaded, String>>>,
    sessions: Option<Sessions<'static, Win>>,
    running: bool,
    pending: bool,
    live_read: LiveRead,
    /// The session news the window acts on itself (its own launches, the tab it returns to), in arrival order.
    events: Vec<SessionEvent>,
}
impl Data {
    pub fn new(places: Arc<rustam_data::load::Places>, write_cache: bool, stats: Arc<UiStats>) -> Self {
        Self { places, write_cache, stats, inbox: Rc::default(), world: World::default(), watch: None, sender: None, sessions: None, running: false, pending: false, live_read: LiveRead::default(), events: Vec::new() }
    }
    /// A test's data over the folders `paths` of a test directory (the rest of the places is under a root that does not exist).
    #[cfg(test)]
    pub fn for_paths(paths: Paths, write_cache: bool, stats: Arc<UiStats>) -> Self {
        let places = rustam_data::load::Places { paths, ..rustam_data::load::Places::under(std::path::Path::new("/nonexistent/rustam-test")) };
        Self::new(Arc::new(places), write_cache, stats)
    }
    /// The conversations a running background agent holds (the original's `running_bg_ids`: the list keeps only the jobs
    /// that are alive, `set_bg`).
    pub fn running_bg_ids(&self) -> Vec<String> { self.world.bg.iter().filter_map(|b| b.session_id.clone()).collect() }
    /// The folder of a conversation as the store's list says (`World::conversation_cwd`).
    pub fn conversation_cwd(&self, id: &str) -> Option<std::path::PathBuf> { self.world.conversation_cwd(id) }
    /// The background jobs alive now (the original's `store.bg`): the store's rules of deleting are given this list.
    pub fn running_bg(&self) -> Vec<BgSession> { self.world.bg.clone() }
    /// The projects of the last load (`World::projects`): the references are made from them, and the registry's copy is
    /// compared with them.
    pub fn projects(&self) -> &[Project] { self.world.projects() }
    /// The hub's names of conversations of the last load.
    #[cfg(test)]
    pub fn session_names(&self) -> &BTreeMap<String, String> { self.world.session_names() }
    /// `World::hub_name`, `World::set_tab_names`, `World::given_name`, `World::tab_name`.
    pub fn hub_name(&self, id: &str) -> Option<HubName<'_>> { self.world.hub_name(id) }
    /// `World::row_name`.
    pub fn row_name(&self, id: &str) -> Option<String> { self.world.row_name(id) }
    pub fn set_tab_names(&mut self, names: BTreeMap<String, String>) -> bool { self.world.set_tab_names(names) }
    pub fn given_name(&self, id: &str) -> Option<String> { self.world.given_name(id) }
    pub fn kept_name(&self, id: &str) -> Option<String> { self.world.kept_name(id) }
    pub fn tab_name(&self, id: Option<&str>, launch: &str) -> String { self.world.tab_name(id, launch) }
    /// Where the running Claude Code of the conversation `id` takes messages (`rustam_data::peer`): its socket, the
    /// folder of its session records (its key file is there) and its pid. `None`: no running Claude Code of it says one.
    pub fn live_peer(&self, id: &str) -> Option<(PathBuf, PathBuf, u32)> {
        let live = self.world.live().iter().find(|l| l.session_id == id)?;
        Some((live.messaging_socket_path.clone()?, rustam_data::store::sessions_dir(&self.places), live.pid))
    }
    /// A name the window has just written to the registry (`World::named`).
    pub fn named(&mut self, id: &str, name: &str, at: i64) { self.world.named(id, name, at, rustam_data::store::registry::writes()); }
    pub fn session_counters(&self) -> &BTreeMap<PathBuf, u64> { self.world.session_counters() }
    pub fn saved_names(&self) -> &[(PathBuf, String)] { self.world.saved_names() }
    /// The live sessions of the last load.
    pub fn live(&self) -> &[LiveSession] { self.world.live() }
    /// See `World::session_info`.
    pub fn session_info(&self, id: &str) -> Option<&SessionInfo> { self.world.session_info(id) }
    /// The number of loads taken so far.
    pub fn generation(&self) -> u64 { self.world.generation }
    /// Send a message to a session through the window's observer connection.
    pub fn send(&self, id: &str, message: rustam_proto::frame::Message) -> Result<(), String> {
        self.sessions.as_ref().ok_or_else(|| tr("sessions are unavailable").into_owned())?.send(id, message)
    }
    /// Attach the window's observer to a session once more (after `Disconnected` or `ConnectFailed`): one try.
    pub fn reconnect(&self, id: &str) -> Result<(), String> {
        self.sessions.as_ref().ok_or_else(|| tr("sessions are unavailable").into_owned())?.reconnect(id)
    }
    /// The window's connection to the sessions, for the calls that must not wait (start, stop, journal, focus: the
    /// answers come as session news); `None` when the session bus could not be reached.
    pub fn sessions(&self) -> Option<&Sessions<'static, Win>> { self.sessions.as_ref() }
    /// The config of the last load, once (`None`: no new load since the last call).
    pub fn take_config(&mut self) -> Option<rustam_data::store::projects::Config> { self.world.take_config() }
    /// The problem of `config.toml` the window has not said yet (a toast with "OK"), once.
    pub fn take_config_problem(&mut self) -> Option<String> { self.world.take_config_problem() }
    /// The model of what the data holds now (the one `pump` gives when the data changes).
    pub fn model_now(&self) -> Model { self.world.model(Utc::now()) }
    /// The session news taken by `pump` since the last call.
    pub fn take_events(&mut self) -> Vec<SessionEvent> { std::mem::take(&mut self.events) }
    /// Join the window's loop: the load result and every watch event land in the inbox and wake the loop.
    pub fn attach(&mut self, handle: &LoopHandle<'static, Win>) {
        let (sender, receiver) = channel::channel();
        let inbox = self.inbox.clone();
        let source = handle.insert_source(receiver, move |event, _, _| {
            if let channel::Event::Msg(result) = event { inbox.borrow_mut().push_back(Inbound::Loaded(Box::new(result))); }
        });
        if let Err(error) = source { eprintln!("rustam: load channel: {error}"); return; }
        self.sender = Some(sender);
        let (sender, receiver) = channel::channel();
        let inbox = self.inbox.clone();
        let source = handle.insert_source(receiver, move |event, _, _| {
            if let channel::Event::Msg(live) = event { inbox.borrow_mut().push_back(Inbound::Live(live)); }
        });
        match source { Ok(_) => self.live_read.sender = Some(sender), Err(error) => eprintln!("rustam: live channel: {error}") }
        let inbox = self.inbox.clone();
        match Watch::new(handle, &self.places.paths, move |event| inbox.borrow_mut().push_back(Inbound::Watch(event))) {
            Ok(watch) => self.watch = Some(watch),
            Err(error) => eprintln!("rustam: watch: {error}"),
        }
        let inbox = self.inbox.clone();
        match Sessions::new(handle, move |event| inbox.borrow_mut().push_back(Inbound::Session(Box::new(event)))) {
            Ok(sessions) => self.sessions = Some(sessions),
            Err(error) => { eprintln!("rustam: sessions: {error}"); self.world.sessions_failed(&error); }
        }
        self.start_load();
    }
    /// The window itself changed the set of transcripts (a conversation went to the trash or to another project's
    /// folder): the lists are read again, as the old hub's `reload()` after its delete and its move. No watch tells
    /// this: a folder of transcripts is watched only for the file of a live session the list has not read yet
    /// (`World::awaited`).
    pub fn transcripts_changed(&mut self) { self.start_load(); }
    /// One load runs, at most one more waits.
    fn start_load(&mut self) {
        if self.running { self.pending = true; return; }
        let Some(sender) = self.sender.clone() else { return };
        self.running = true;
        self.world.load_begins();
        self.stats.loads.fetch_add(1, Ordering::Relaxed);
        let (paths, write_cache, running) = (self.places.paths.clone(), self.write_cache, self.world.running_folders());
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(|| load_with(&paths, write_cache, &running)).map_err(|_| "worker panicked".to_string());
            let _ = sender.send(result);
        });
    }
    /// Read the live sessions again: after the records changed, a task file of an idle session changed, or a load.
    fn start_live(&mut self) {
        if self.live_read.running { self.live_read.pending = true; return; }
        let Some(sender) = self.live_read.sender.clone() else { return };
        self.live_read.running = true;
        let dir = self.places.paths.claude.join("sessions");
        let places = self.places.clone();
        std::thread::spawn(move || {
            // `None`: the read panicked; the sessions stay as last read and the next change reads again.
            let _ = sender.send(std::panic::catch_unwind(|| read_live_with_tasks(&places, &dir)).ok());
        });
    }
    fn sync_watch(&mut self) {
        if let Some(watch) = &mut self.watch { watch.sync(self.world.live()); watch.await_transcripts(&self.world.awaited()); }
    }
    /// Take everything that arrived; the new model when the data changed.
    pub fn pump(&mut self) -> Option<Model> {
        let mut changed = false;
        loop {
            let item = self.inbox.borrow_mut().pop_front();
            let Some(item) = item else { break };
            match item {
                Inbound::Loaded(result) => {
                    self.running = false;
                    match *result { Ok(l) => self.world.replace(l), Err(e) => { eprintln!("rustam: load: {e}"); self.world.failed(&e); } }
                    changed = true;
                    self.sync_watch();
                    if std::mem::take(&mut self.pending) { self.start_load(); }
                    self.start_live();
                }
                Inbound::Watch(Event::Records) => {
                    self.stats.records.fetch_add(1, Ordering::Relaxed);
                    if !self.world.loaded() { continue; }
                    self.start_live();
                }
                Inbound::Live(fresh) => {
                    self.live_read.running = false;
                    match fresh {
                        Some(fresh) if self.world.loaded() => {
                            let out = self.world.records(fresh);
                            changed |= out.changed;
                            self.sync_watch();
                            // w7-livefix A1: the list was read last before the end (at Rename…, say): a `/rename` after it
                            // was seen only in the live record, and the tab fell back to the older name when it went.
                            if out.unknown || out.ended { self.start_load(); }
                        }
                        Some(_) => {}
                        None => eprintln!("rustam: live read: worker panicked"),
                    }
                    if std::mem::take(&mut self.live_read.pending) { self.start_live(); }
                }
                // The registry changed (here or in the old hub): a full load; one running load keeps one more waiting.
                Inbound::Watch(Event::Registry) => self.start_load(),
                // The transcript of a live session the list does not have appeared or was written: the list is read
                // with it (until a load has read it, `World::awaited`).
                Inbound::Watch(Event::Transcript) => self.start_load(),
                Inbound::Watch(Event::Gone(pid)) => {
                    self.stats.gone.fetch_add(1, Ordering::Relaxed);
                    // a live Claude Code ended: its transcript is read again, as when its record goes (`RecordsOutcome::ended`)
                    if self.world.gone(pid) { changed = true; self.start_load(); }
                }
                Inbound::Watch(Event::BgChanged) => { self.stats.bg_changed.fetch_add(1, Ordering::Relaxed); }
                Inbound::Watch(Event::Bg(list)) => {
                    self.stats.bg.fetch_add(1, Ordering::Relaxed);
                    changed |= self.world.set_bg(list.into_iter().filter(BgSession::alive).collect());
                }
                Inbound::Session(event) => {
                    // The bus could not be reached: the window goes on without its sessions, as when they cannot be had
                    // at all (the hooks answer then); what was asked meanwhile has had its answer before this.
                    if matches!(*event, SessionEvent::UnitsReady(Err(_))) { self.sessions = None; }
                    changed |= self.world.session_event((*event).clone());
                    // A session announced in a folder that is no project yet (`rustam-ctl run --project NEW`, a start in a
                    // folder made outside the window): the list is read again with it, so its project appears now. Once per
                    // session (its announcement): a folder the load keeps out (a temp dir, a hidden one) is not asked again.
                    if let SessionEvent::Added(id, _) = &*event && self.world.homeless(id) { self.start_load(); }
                    if matches!(*event, SessionEvent::Added(..) | SessionEvent::Changed(..) | SessionEvent::Removed(..) | SessionEvent::StartFailed(_) | SessionEvent::Alive(..) | SessionEvent::Pasted(..)
                        | SessionEvent::ConnectFailed(..) | SessionEvent::Disconnected { .. } | SessionEvent::UnitsLost(_) | SessionEvent::UnitsBack | SessionEvent::UnitsReady(_)
                        | SessionEvent::Started(..) | SessionEvent::Stopped(..) | SessionEvent::Journal(..) | SessionEvent::Focused(_)
                        | SessionEvent::DaemonFailed(_)
                        | SessionEvent::Budget(_) | SessionEvent::BudgetSet(_) | SessionEvent::FencePaused(_)) { self.events.push(*event); }
                }
                // A task file of an idle session changed: whether its tasks still run is read again.
                Inbound::Watch(Event::Tasks(_)) => { self.stats.tasks.fetch_add(1, Ordering::Relaxed); self.start_live(); }
            }
        }
        changed.then(|| self.world.model(Utc::now()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use chrono::TimeZone;

    pub(super) fn at(h: u32) -> DateTime<Utc> { Utc.with_ymd_and_hms(2026, 11, 18, h, 0, 0).unwrap() }
    /// The old hub's second line of a project row: the home folder's path, the hint when there is no summary, the summary.
    #[test]
    fn a_project_rows_second_line_is_the_old_hubs() {
        let home = Some("/home/someone");
        assert_eq!(project_subtitle(Path::new("/home/someone"), "my home", home), "/home/someone");
        assert_eq!(project_subtitle(Path::new("/home/someone/p"), "  ", home), "No summary yet — Regenerate with Claude");
        assert_eq!(project_subtitle(Path::new("/home/someone/p"), "Window shell", home), "Window shell");
        assert_eq!(project_subtitle(Path::new("/home/someone"), "my home", None), "my home");
    }
    /// The old hub's second line: under a name stands the conversation's title (Claude's, or the first request the index
    /// gives for one), and a row that is its title already says the last reply.
    #[test]
    fn a_named_rows_second_line_is_the_title_and_a_titled_rows_is_the_last_reply() {
        let m = meta("a", "/w", 1);
        assert_eq!(second_line(&m, "rustam-7"), "title a", "rows named rustam-7, rustam-8 are told apart by the title");
        assert_eq!(second_line(&m, "title a"), "last a", "the title is the first line already");
        let bare = SessionMeta { title: "a".into(), ..meta("a", "/w", 1) };
        assert_eq!(second_line(&bare, "rustam-7"), "last a", "an id is no title");
        let none = SessionMeta { title: "  ".into(), ..meta("a", "/w", 1) };
        assert_eq!(second_line(&none, "rustam-7"), "last a");
    }
    fn meta(id: &str, cwd: &str, hour: u32) -> SessionMeta {
        SessionMeta { id: id.into(), path: PathBuf::new(), cwd: cwd.into(), title: format!("title {id}"), name: String::new(), renamed_at: None, first_prompt: String::new(), last_text: format!("last {id}"),
            last_activity: at(hour), started: at(hour), git_branch: None, msg_count: 1, bytes: 1, is_delegate: false, headless: false }
    }
    fn project(path: &str, pinned: bool, archived: bool, sessions: Vec<SessionMeta>) -> Project {
        Project { path: path.into(), name: path.rsplit('/').next().unwrap().into(), source: rustam_data::store::Source::Roots, summary: format!("about {path}"), title: None, icon: None,
            tags: Vec::new(), pinned, pin_order: None, archived, last_activity: sessions.first().map(|s| s.last_activity), last_opened: None, key_files: Vec::new(), sessions }
    }
    pub(super) fn live(id: &str, pid: u32, status: &str, cwd: &str) -> LiveSession {
        LiveSession { session_id: id.into(), pid, status: status.into(), cwd: cwd.into(), ..LiveSession::default() }
    }
    pub(super) fn bg(id: &str, cwd: &str) -> BgSession {
        BgSession { id: id.into(), state: "running".into(), status: String::new(), cwd: cwd.into(), name: Some(format!("job {id}")), session_id: None, waiting_for: None, pid: None, started_at: at(10) }
    }
    pub(super) fn loaded(live: Vec<LiveSession>, note: Option<&str>) -> Loaded {
        Loaded {
            config: Default::default(),
            projects: vec![
                project("/w/pinned", true, false, vec![meta("a1", "/w/pinned", 9), meta("a2", "/w/pinned", 8), meta("a3", "/w/pinned", 7)]),
                project("/w/plain", false, false, vec![meta("b1", "/w/plain", 6)]),
                project("/w/old", false, true, vec![]),
            ],
            live, registry_unreadable: note.map(String::from), session_names: Default::default(), session_named_at: Default::default(), folders: Vec::new(), all_at: 0, registry_writes: 0, session_counters: Default::default(), saved_names: Default::default(), read: Default::default(),
        }
    }
    pub(super) fn world(live: Vec<LiveSession>) -> World { let mut w = World::default(); w.replace(loaded(live, None)); w }
    const NOW: u32 = 12;

    #[test]
    fn a_conversations_folder_is_the_stores_cwd() {
        let mut l = loaded(Vec::new(), None);
        l.projects[0].sessions[1].cwd = "/w/pinned/sub".into();
        let mut w = World::default();
        w.replace(l);
        assert_eq!(w.conversation_cwd("a1"), Some(PathBuf::from("/w/pinned")));
        assert_eq!(w.conversation_cwd("a2"), Some(PathBuf::from("/w/pinned/sub")), "a subfolder stays as the store has it");
        assert_eq!(w.conversation_cwd("zz"), None);
    }
    /// A conversation the hub has a name for ("Rename…", the old hub's names) shows that name on its row; a live
    /// session's own name still comes first, and a conversation without one keeps Claude Code's title.
    #[test]
    fn the_hubs_name_of_a_conversation_is_the_name_of_its_row() {
        let mut l = loaded(vec![{ let mut s = live("a2", 1, "idle", "/w/pinned"); s.name = Some("running-name".into()); s }], None);
        l.session_names.insert("a1".into(), "Mine".into());
        l.session_names.insert("a2".into(), "Hub name of a2".into());
        let mut w = World::default(); w.replace(l);
        let m = w.model(at(NOW));
        let name = |title: &str| m.sessions.iter().map(|s| s.name.as_str()).any(|n| n == title);
        assert!(name("Mine") && !name("title a1"), "the hub's name replaces the title: {:?}", m.sessions.iter().map(|s| &s.name).collect::<Vec<_>>());
        // p-names: a name the program took at its start is no action of the owner's: the hub's name, even one of an
        // older registry without a time, stays over it
        assert!(name("Hub name of a2") && !name("running-name"), "the owner's name over the program's own");
        assert!(name("title a3"), "no name of the hub: the title");
    }
    /// o-rename: of a running Claude Code's own name and the hub's ("Rename…") the newer one is the row's: the hub's
    /// once the owner gave it after the program took its own (`claude --name` at the start), the program's again once
    /// it renames itself later (`/rename`, its `nameSince`); a hub name without a time stays over the program's (no
    /// rename of it is known to be later), and a program that says no time stays behind a hub name that has one.
    #[test]
    fn of_a_running_programs_name_and_the_hubs_the_newer_is_shown() {
        let ms = |h: u32| at(h).timestamp_millis();
        let row = |since: Option<i64>, hub: Option<(&str, Option<i64>)>| {
            let mut l = live("a2", 1, "idle", "/w/pinned");
            (l.name, l.name_since) = (Some("pinned-8".into()), since);
            session_name(&meta("a2", "/w/pinned", 8), Some(&l), hub, None)
        };
        assert_eq!(row(Some(ms(9)), Some(("Owner", Some(ms(10))))), "Owner", "renamed in the hub after the program's start");
        assert_eq!(row(Some(ms(11)), Some(("Owner", Some(ms(10))))), "pinned-8", "the program renamed itself after the hub");
        assert_eq!(row(Some(ms(9)), Some(("Owner", None))), "Owner", "p-names: a hub name without a time is known after no rename of the program's");
        assert_eq!(row(None, Some(("Owner", Some(ms(10))))), "Owner", "a program that says no time: the hub's, which is known newer");
        assert_eq!(row(Some(ms(9)), None), "pinned-8", "no hub name: the program's");
    }
    /// A conversation Claude Code knows by a name (`claude --name a-7`, which the window gives every session, or
    /// `/rename`) is shown by that name, and its generated title stays: on the tooltip's and the reader's second line
    /// (`Model::titles`) and in the search, which finds it by either. The hub's own name goes before Claude Code's; a
    /// conversation without a name is as before (its title, nothing on a second line).
    #[test]
    fn a_named_conversation_is_shown_by_its_name_and_keeps_its_title() {
        let mut l = loaded(Vec::new(), None);
        l.projects[0].sessions[0].name = "pinned-7".into();
        l.projects[0].sessions[1].name = "pinned-8".into();
        l.session_names.insert("a2".into(), "Renamed in the hub".into());
        let mut w = World::default(); w.replace(l);
        let m = w.model(at(NOW));
        let row = |name: &str| m.sessions.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("no row {name}: {:?}", m.sessions.iter().map(|s| &s.name).collect::<Vec<_>>()));
        let (a1, a2, a3) = (row("pinned-7"), row("Renamed in the hub"), row("title a3"));
        assert_eq!(m.titles.get(&a1.id).map(String::as_str), Some("title a1"), "the name is the first line, the title is kept");
        assert_eq!(m.titles.get(&a2.id).map(String::as_str), Some("title a2"), "the hub's name goes before Claude Code's");
        assert_eq!(m.titles.get(&a3.id), None, "without a name: the title is the first line, no second");
        let found = |q: &str| m.index.find(q).sessions.iter().map(|&(id, _)| id).collect::<Vec<_>>();
        assert_eq!(found("pinned-7"), [a1.id], "found by its name");
        assert_eq!(found("title a1"), [a1.id], "and by its title");
        assert_eq!(found("Renamed in"), [a2.id]);
    }
    /// A named conversation that has neither a generated title nor a request (only `/rename`): its title is its id, and
    /// the id is not shown beside the name — the reader's head and the tooltip say nothing of it.
    #[test]
    fn a_named_conversation_whose_title_is_its_id_has_no_title_beside_the_name() {
        let mut l = loaded(Vec::new(), None);
        let id = l.projects[0].sessions[0].id.clone();
        l.projects[0].sessions[0].name = "e3-renamed".into();
        l.projects[0].sessions[0].title = id;
        let mut w = World::default(); w.replace(l);
        let m = w.model(at(NOW));
        let row = m.sessions.iter().find(|s| s.name == "e3-renamed").expect("the named row");
        assert_eq!(m.titles.get(&row.id), None, "the id is no title");
    }
    /// The name a conversation's row has — the one the column shows and the reader's tab takes (`Ui::reader_head`): the
    /// title; without one the first request; without text the short id.
    #[test]
    fn a_conversation_without_a_title_is_named_by_its_text_and_by_its_short_id_only_without_text() {
        let mut meta = loaded(Vec::new(), None).projects[0].sessions[0].clone();
        meta.id = "37e73434-aaaa-bbbb-cccc-111122223333".into();
        meta.title = "A title".into();
        meta.first_prompt = "first words".into();
        assert_eq!(session_name(&meta, None, None, None), "A title");
        meta.title = String::new();
        assert_eq!(session_name(&meta, None, None, None), "first words");
        meta.first_prompt = String::new();
        assert_eq!(session_name(&meta, None, None, None), "37e73434");
        // as the index writes such a conversation: its id stands for the title
        meta.title = meta.id.clone();
        assert_eq!(session_name(&meta, None, None, None), "37e73434", "the id is not shown whole as a name");
    }
    /// p-names, the one name of a conversation: the owner's last action wins, "Rename…" in the window or `/rename` in
    /// Claude Code; the times the programs stamp without him are none; never named, the tab's name, then the title.
    #[test]
    fn the_owners_last_action_names_the_conversation_wherever_he_took_it() {
        let ms = |h: u32| at(h).timestamp_millis();
        let world = |live: Vec<LiveSession>, name: &str, renamed_at: Option<i64>, hub: Option<i64>| {
            let mut l = loaded(live, None);
            (l.projects[0].sessions[1].name, l.projects[0].sessions[1].renamed_at) = (name.into(), renamed_at);
            if let Some(at) = hub { l.session_names.insert("a2".into(), "Owner".into()); l.session_named_at.insert("a2".into(), at); }
            let mut w = World::default(); w.replace(l); w
        };
        let name_of = |w: &World| w.model(at(NOW)).sessions.iter().find(|s| s.claude.as_deref() == Some("a2")).map(|s| s.name.clone()).unwrap();
        let running = |name: &str, since: i64, source: Option<&str>| { let mut s = live("a2", 1, "idle", "/w/pinned"); (s.name, s.name_since, s.name_source) = (Some(name.into()), Some(since), source.map(String::from)); s };
        // (a) an outside `claude --resume` without `--name`: the program takes the transcript's old name and stamps a new
        // `nameSince` at its start (`nameSource: auto`) — no action, the owner's "Rename…" before it stays
        let w = world(vec![running("pinned-8", ms(12), Some("auto"))], "pinned-8", None, Some(ms(10)));
        assert_eq!((name_of(&w), w.given_name("a2").as_deref()), ("Owner".to_string(), Some("Owner")), "(a) the start of a resume is no rename");
        let w = world(vec![running("pinned-8", ms(12), None)], "pinned-8", None, Some(ms(10)));
        assert_eq!(name_of(&w), "Owner", "(a) of an older Claude Code without a source: the transcript's name has its time, none");
        // (b) `/rename` in Claude Code after "Rename…": its name, live and once the program ended, and the resume gives it
        let w = world(vec![running("mine", ms(11), Some("user"))], "mine", Some(ms(11)), Some(ms(10)));
        assert_eq!(name_of(&w), "mine", "(b) renamed in the program after the window: live");
        let w = world(vec![running("mine", ms(9), Some("user"))], "mine", Some(ms(9)), Some(ms(10)));
        assert_eq!(name_of(&w), "Owner", "(b) \"Rename…\" after the /rename, live");
        let w = world(Vec::new(), "mine", Some(ms(11)), Some(ms(10)));
        assert_eq!((name_of(&w), w.given_name("a2").as_deref()), ("mine".to_string(), Some("mine")), "(b) and after its end: no flip back to the window's name");
        let w = world(Vec::new(), "mine", Some(ms(9)), Some(ms(10)));
        assert_eq!((name_of(&w), w.given_name("a2").as_deref()), ("Owner".to_string(), Some("Owner")), "(b) \"Rename…\" after the /rename: the window's");
        // a /rename the transcript has not been read for yet: the running program's `nameSince`
        let w = world(vec![running("fresh", ms(11), Some("user"))], "pinned-8", None, Some(ms(10)));
        assert_eq!(name_of(&w), "fresh", "a fresh /rename of the running program");
        // (d) RU-101: the conversation of a tab whose program ended, never named: the tab's name, not its first request
        let mut w = world(Vec::new(), "", None, None);
        assert_eq!(name_of(&w), "title a2", "no tab: the title");
        assert!(w.set_tab_names([("a2".to_string(), "rustam-10".to_string())].into()), "the names of the tabs changed");
        assert!(!w.set_tab_names([("a2".to_string(), "rustam-10".to_string())].into()), "the same names are no change");
        assert_eq!((name_of(&w), w.given_name("a2")), ("rustam-10".to_string(), None), "(d) the tab's name; given by no one");
        assert_eq!(w.kept_name("a2").as_deref(), Some("rustam-10"), "(d) and a resume nobody names keeps it");
        let found = w.model(at(NOW)).index.find("rustam-10").sessions.len();
        assert_eq!(found, 1, "the search finds it by the tab's name");
        // (c) the card of a tab whose conversation has no transcript: "Rename…" names it, else the tab's name
        let mut w = world(Vec::new(), "", None, None);
        assert_eq!(w.tab_name(Some("gone"), "pinned-r4"), "pinned-r4", "(c) never named: the name of the start");
        w.named("gone", "Owner card", ms(10), 0);
        assert_eq!((w.tab_name(Some("gone"), "pinned-r4"), w.tab_name(None, "pinned-r4")), ("Owner card".to_string(), "pinned-r4".to_string()), "(c) named: the owner's");
    }
    /// The dot of a project is the loudest of its sessions: waiting over working over resting (the old hub's `project_dot`).
    /// The names a new session passes over besides the live ones: the title and the hub's name of the saved
    /// conversations, each with the folder of its conversation (what the New session dialog counts from).
    #[test]
    fn the_saved_conversations_hand_their_names_to_the_new_sessions_rule() {
        let mut l = loaded(Vec::new(), None);
        l.projects[0].sessions[0].title = "pinned-4".into();
        l.session_names.insert("a2".into(), "pinned-5".into());
        // What the load makes (`rustam_data::load`), the folders of this test not being there: each stays as it is.
        l.saved_names = rustam_data::store::saved_names(&l.projects, &l.session_names);
        let mut w = World::default(); w.replace(l);
        let saved = w.saved_names();
        let taken = |cwd: &str, name: &str| saved.iter().any(|(d, n)| d == Path::new(cwd) && n == name);
        assert!(taken("/w/pinned", "pinned-4") && taken("/w/pinned", "pinned-5"));
        assert!(!taken("/w/plain", "pinned-4"), "another folder's conversation does not take the name");
        let counters: BTreeMap<PathBuf, u64> = [(PathBuf::from("/w/pinned"), 3)].into();
        assert_eq!(rustam_data::store::next_session_name(Path::new("/w/pinned"), &counters, |cwd, name| taken(&cwd.display().to_string(), name)), "pinned-6");
    }
    /// A live session the list does not have is waited for (`World::awaited`) until a load has read its transcript:
    /// taken into the list, or read and kept out of it.
    #[test]
    fn a_live_session_is_waited_for_until_a_load_has_read_its_transcript() {
        let awaited = |w: &World| w.awaited().iter().map(|l| l.session_id.clone()).collect::<Vec<_>>();
        let lives = || vec![live("a1", 5, "busy", "/w/pinned"), live("new", 9, "busy", "/w/pinned"), live("kept-out", 10, "busy", "/tmp/x")];
        let mut l = loaded(lives(), None);
        l.read = ["a1", "kept-out"].map(String::from).into();
        let mut w = World::default(); w.replace(l);
        assert_eq!(awaited(&w), ["new"], "the list has a1; kept-out was read and the list will not take it; new has no transcript yet");
        let mut fresh = lives(); fresh.push(live("later", 11, "idle", "/w/plain"));
        w.records(fresh.clone());
        assert_eq!(awaited(&w), ["new", "later"], "a session that came after the load");
        let mut l = loaded(fresh, None);
        l.projects[0].sessions.push(meta("new", "/w/pinned", 5));
        l.read = ["a1", "kept-out", "new"].map(String::from).into();
        w.replace(l);
        assert_eq!(awaited(&w), ["later"]);
    }
    /// The window only reads the names of the saved conversations the load made: a link as the folder of a conversation is
    /// not looked at again (its canonical folder came with the load), whatever the conversations and names now say.
    #[test]
    fn the_window_reads_the_saved_names_of_the_load_and_does_not_make_them_again() {
        let dir = crate::ui::test_dir::TestDir::new("data", "saved-names-of-the-load");
        let (real, link) = (dir.join("real"), dir.join("link"));
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let mut l = loaded(Vec::new(), None);
        l.projects[0].sessions[0].cwd = link.clone();
        l.session_names.insert("a1".into(), "real-2".into());
        l.saved_names = vec![(PathBuf::from("/made/by/the/load"), "real-2".into())];
        let mut w = World::default(); w.replace(l);
        assert_eq!(w.saved_names(), [(PathBuf::from("/made/by/the/load"), "real-2".to_string())], "the load's pairs as they are");
    }
    #[test]
    fn a_projects_dot_is_the_loudest_status_of_its_sessions() {
        let top = |live: Vec<LiveSession>| world(live).model(at(NOW)).projects[0].status;
        assert_eq!(top(vec![live("a1", 1, "idle", "/w/pinned")]), Status::Idle);
        assert_eq!(top(vec![live("a1", 1, "idle", "/w/pinned"), live("a2", 2, "busy", "/w/pinned")]), Status::Working);
        assert_eq!(top(vec![live("a2", 2, "busy", "/w/pinned"), live("a3", 3, "waiting", "/w/pinned")]), Status::Blocked);
        assert_eq!(top(vec![live("x", 4, "waiting", "/w/plain")]), Status::Gone, "another project's session does not count");
        assert_eq!(top(Vec::new()), Status::Gone);
    }
    #[test]
    fn loaded_data_becomes_rows_in_store_order_with_statuses() {
        let w = world(vec![live("a2", 1, "busy", "/w/pinned"), live("a3", 2, "idle", "/w/pinned"), live("b1", 3, "needs-input", "/w/plain")]);
        let m = w.model(at(NOW));
        assert!(!m.loading && m.note.is_none());
        assert_eq!(m.projects.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["pinned", "plain", "old"]);
        assert!(m.projects[0].pinned && m.projects[2].archived);
        assert_eq!(m.projects[0].status, Status::Working);
        assert_eq!(m.projects[1].status, Status::Blocked, "a session waiting for the owner marks its project");
        assert_eq!(m.projects[2].status, Status::Gone, "no live session: the time, not a dot");
        assert_eq!(m.projects[0].time, "3h");
        let of = |p: usize| m.sessions.iter().filter(|s| s.project_id == m.projects[p].id).collect::<Vec<_>>();
        let first = of(0);
        assert_eq!(first.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["title a2", "title a3", "title a1"], "live first, then by activity");
        assert_eq!(first.iter().map(|s| s.status).collect::<Vec<_>>(), [Status::Working, Status::Idle, Status::Gone]);
        assert!(first[0].live && !first[2].live);
        assert_eq!(first[2].time, "3h");
        assert_eq!(first[0].time, "4h", "a conversation alive in another terminal shows its transcript's time (`history_spec`)");
        let waiting = of(1);
        assert_eq!(waiting[0].status, Status::Blocked);
        assert_eq!(waiting[0].subtitle, "needs-input");
    }
    #[test]
    fn status_mapping() {
        assert_eq!(session_status(None).0, Status::Gone);
        assert_eq!(session_status(Some(&live("x", 1, "busy", ""))).0, Status::Working);
        assert_eq!(session_status(Some(&live("x", 1, "idle", ""))).0, Status::Idle);
        assert_eq!(session_status(Some(&live("x", 1, "waiting", ""))), (Status::Blocked, Some("waiting".into())));
        let tasks = LiveSession { agents: true, ..live("x", 1, "idle", "") };
        assert_eq!(session_status(Some(&tasks)).0, Status::Working, "idle with running tasks: the old hub's agents dot");
    }
    #[test]
    fn records_with_changed_status_change_only_that_session_and_its_project() {
        let mut w = world(vec![live("a2", 1, "idle", "/w/pinned"), live("b1", 3, "idle", "/w/plain")]);
        let before = w.model(at(NOW));
        let out = w.records(vec![live("a2", 1, "busy", "/w/pinned"), live("b1", 3, "idle", "/w/plain")]);
        assert!(out.changed && !out.unknown && !out.ended);
        let after = w.model(at(NOW));
        let changed: Vec<_> = before.sessions.iter().zip(&after.sessions).filter(|(a, b)| a != b).map(|(a, _)| a.name.as_str()).collect();
        assert_eq!(changed, ["title a2"]);
        let projects: Vec<_> = before.projects.iter().zip(&after.projects).filter(|(a, b)| a != b).map(|(a, _)| a.name.as_str()).collect();
        assert_eq!(projects, ["pinned"]);
        assert_eq!(before.background, after.background);
    }
    /// w7-livefix A1 (rig w7live1: after `/exit` the tab showed the name of Rename… although `/rename` came later): the
    /// list was read last at Rename…; the record of the session goes with its program, and that asks for a new read of
    /// the list, whose transcript now holds the `/rename`. A pid that leaves (`gone`) is the same news.
    #[test]
    fn a_live_session_whose_record_goes_asks_for_a_new_read_of_the_list() {
        let mut w = world(vec![live("a2", 1, "idle", "/w/pinned"), live("b1", 3, "idle", "/w/plain")]);
        let out = w.records(vec![live("b1", 3, "idle", "/w/plain")]);
        assert!(out.changed && out.ended, "a2's program ended");
        let out = w.records(vec![live("b1", 3, "idle", "/w/plain"), live("c1", 4, "idle", "/w/plain")]);
        assert!(!out.ended, "a new one ends nothing");
        assert!(w.gone(4) && !w.gone(4), "the pid went once");
    }
    #[test]
    fn repeated_records_change_nothing() {
        let mut w = world(vec![live("a2", 1, "busy", "/w/pinned")]);
        let before = w.model(at(NOW));
        let out = w.records(vec![live("a2", 1, "busy", "/w/pinned")]);
        assert!(!out.changed && !out.unknown);
        assert_eq!(w.model(at(NOW)), before);
    }
    /// o-rename C1: a running Claude Code that renames itself (`/rename`) under the same name it had (only `nameSince`
    /// moves) is a change: its name may now go before the hub's.
    #[test]
    fn a_new_name_since_is_a_change_of_the_records() {
        let since = |ms: i64| { let mut s = live("a2", 1, "idle", "/w/pinned"); (s.name, s.name_since) = (Some("pinned-8".into()), Some(ms)); s };
        let mut l = loaded(vec![since(1)], None);
        l.session_names.insert("a2".into(), "Owner".into());
        l.session_named_at.insert("a2".into(), 5);
        let mut w = World::default(); w.replace(l);
        let name = |w: &World| w.model(at(NOW)).sessions.iter().find(|s| s.claude.as_deref() == Some("a2")).unwrap().name.clone();
        assert_eq!(name(&w), "Owner");
        assert!(!w.records(vec![since(1)]).changed, "the same record");
        assert!(w.records(vec![since(9)]).changed, "only its nameSince moved");
        assert_eq!(name(&w), "pinned-8");
    }
    /// o-rename B1: a load that began before "Rename…" wrote the registry read the old name; it does not take the new
    /// one back (the row would show the old name for a whole load). A load that began after a later write is the
    /// file's word again, whatever it says.
    #[test]
    fn a_load_that_began_before_a_rename_keeps_the_new_name() {
        let shown = |w: &World| w.model(at(NOW)).sessions.iter().find(|s| s.claude.as_deref() == Some("a1")).unwrap().name.clone();
        let read_at = |writes: u64, name: Option<&str>| { let mut l = loaded(Vec::new(), None); l.registry_writes = writes; if let Some(n) = name { l.session_names.insert("a1".into(), n.into()); } l };
        let mut w = World::default();
        w.replace(read_at(3, Some("Old")));
        w.named("a1", "New", 100, 4);
        assert_eq!(shown(&w), "New");
        w.replace(read_at(3, Some("Old")));
        assert_eq!(shown(&w), "New", "the load began before the write");
        w.replace(read_at(4, Some("New")));
        assert_eq!(shown(&w), "New", "a load that began at the write's own number may have read the file before it");
        w.replace(read_at(5, Some("Elsewhere")));
        assert_eq!(shown(&w), "Elsewhere", "a load after a later write: the file's name");
        w.replace(read_at(3, None));
        assert_eq!(shown(&w), "title a1", "the written name is not kept past the load that had it");
    }
    #[test]
    fn unknown_session_asks_for_a_load_once_per_status() {
        let mut w = world(vec![]);
        assert!(w.records(vec![live("new", 9, "idle", "/w/pinned")]).unknown, "appeared");
        assert!(!w.records(vec![live("new", 9, "idle", "/w/pinned")]).unknown, "same again");
        assert!(w.records(vec![live("new", 9, "busy", "/w/pinned")]).unknown, "its status changed: a transcript may exist now");
        assert!(!w.records(vec![live("a1", 5, "busy", "/w/pinned")]).unknown, "known session");
    }
    #[test]
    fn gone_ends_the_live_session() {
        let mut w = world(vec![live("a2", 1, "busy", "/w/pinned"), live("a3", 2, "idle", "/w/pinned")]);
        assert!(w.gone(1));
        assert!(!w.gone(1));
        let m = w.model(at(NOW));
        let a2 = m.sessions.iter().find(|s| s.name == "title a2").unwrap();
        assert!(!a2.live && a2.status == Status::Gone);
        assert_eq!(m.projects[0].status, Status::Idle, "the busy one is gone, the resting one is left");
        assert!(m.sessions.iter().find(|s| s.name == "title a3").unwrap().live);
    }
    #[test]
    fn background_changes_only_the_background_rows() {
        let mut w = world(vec![live("a2", 1, "busy", "/w/pinned")]);
        let before = w.model(at(NOW));
        assert!(w.set_bg(vec![bg("j1", "/w/pinned/sub"), bg("j2", "/w/plain"), bg("j3", "/elsewhere")]));
        let after = w.model(at(NOW));
        assert_eq!((&before.projects, &before.sessions), (&after.projects, &after.sessions));
        assert_eq!(after.background.len(), 2, "a job outside every project has no row");
        assert_eq!(after.background_total, 3);
        assert_eq!(after.background[0].project_id, after.projects[0].id);
        assert_eq!(after.background[0].status, Status::Working);
        assert!(!w.set_bg(vec![bg("j1", "/w/pinned/sub"), bg("j2", "/w/plain"), bg("j3", "/elsewhere")]), "same list: no change");
    }
    #[test]
    fn unreadable_registry_gives_a_note_and_still_shows_projects() {
        let mut w = World::default();
        assert!(w.model(at(NOW)).loading);
        w.replace(loaded(vec![], Some("bad json")));
        let m = w.model(at(NOW));
        assert_eq!(m.note.as_deref(), Some("Could not read the registry: bad json"));
        assert_eq!(m.registry_unreadable.as_deref(), Some("bad json"), "the model carries the parser's text for the Set aside… question");
        assert_eq!(m.projects.len(), 3);
    }
    #[test]
    fn stream_status_overrides_the_row() {
        let mut w = world(vec![]);
        w.stream_status = Some(HashMap::from([("a1".to_string(), Status::Working)]));
        let m = w.model(at(NOW));
        assert_eq!(m.sessions.iter().find(|s| s.name == "title a1").unwrap().status, Status::Working);
    }
    #[test]
    fn start_selection_prefers_launch_directory() {
        let m = world(vec![]).model(at(NOW));
        assert_eq!(initial_selection(&m, Path::new("/w/plain")), Some(m.projects[1].id));
        assert_eq!(initial_selection(&m, Path::new("/nowhere")), Some(m.projects[0].id));
        assert_eq!(initial_selection(&Model::default(), Path::new("/w")), None);
    }
    #[test]
    fn ago_and_cpu_parse() {
        assert_eq!(ago(at(12), at(12)), "now");
        assert_eq!(ago(at(12), at(11)), "1h");
        assert_eq!(ago(at(12), Utc.with_ymd_and_hms(2026, 11, 10, 12, 0, 0).unwrap()), "Nov 10");
        // the bounds of the old hub's `relative`: now / m / h / d, and from 7 days on the date of `then`
        let back = |s: i64| ago(at(12), at(12) - chrono::Duration::seconds(s));
        let bounds = [(-5, "now"), (59, "now"), (60, "1m"), (3599, "59m"), (3600, "1h"), (86_399, "23h"), (86_400, "1d"), (604_799, "6d"), (604_800, "Nov 11"), (400 * 86_400, "Oct 14")];
        for (s, want) in bounds { assert_eq!(back(s), want, "{s} s"); }
        let stat = "123 (a b) c) S 1 2 3 4 5 6 7 8 9 10 250 150 0 0";
        assert_eq!(cpu_ms_from_stat(stat, 100), Some(4000));
        assert_eq!(cpu_ms_from_stat("garbage", 100), None);
    }
}

#[cfg(test)]
mod registry_tests {
    use super::*;

    /// The data over a folder of its own, removed when the test drops the third value.
    fn data() -> (Data, channel::Channel<Result<Loaded, String>>, super::super::foreign::tests::TestDir) {
        let root = super::super::foreign::tests::TestDir::new("t34-data", "registry");
        let paths = Paths { config: root.join("config"), cache: root.join("cache"), claude: root.join("claude") };
        let (sender, receiver) = channel::channel();
        let mut data = Data::for_paths(paths, false, Arc::new(UiStats::default()));
        data.sender = Some(sender);
        (data, receiver, root)
    }
    fn finished(data: &Data) { data.inbox.borrow_mut().push_back(Inbound::Loaded(Box::new(Ok(Loaded { config: Default::default(), projects: Vec::new(), live: Vec::new(), registry_unreadable: None, session_names: Default::default(), session_named_at: Default::default(), folders: Vec::new(), all_at: 0, registry_writes: 0, session_counters: Default::default(), saved_names: Default::default(), read: Default::default() })))); }
    fn loads(data: &Data) -> u64 { data.stats.loads.load(Ordering::Relaxed) }

    /// The transcript of a live session the list does not have appeared (`Watch::await_transcripts`): the list is read.
    #[test]
    fn a_transcript_waited_for_starts_a_load() {
        let (mut data, _receiver, _root) = data();
        data.inbox.borrow_mut().push_back(Inbound::Watch(Event::Transcript));
        data.pump();
        assert_eq!((loads(&data), data.running), (1, true));
    }
    #[test]
    fn a_change_of_the_transcripts_made_by_the_window_starts_a_load() {
        let (mut data, _receiver, _root) = data();
        data.transcripts_changed();
        assert_eq!((loads(&data), data.running, data.pending), (1, true, false));
        data.transcripts_changed();
        assert_eq!((loads(&data), data.pending), (1, true), "a load runs: one more waits");
    }
    /// A rustam session announced in a folder no project holds (`rustam-ctl run --project NEW`) makes the window read
    /// the list again, with that folder among the running ones, so its project appears at once; a session inside a
    /// known project asks for nothing.
    #[test]
    fn a_session_announced_in_a_new_folder_starts_a_load_that_carries_its_folder() {
        let (mut data, _receiver, _root) = data();
        data.world.replace(super::tests::loaded(Vec::new(), None));
        let welcome = |cwd: &str| rustam_proto::Welcome { proto: 1, id: None, program_pid: Some(7), program_name: Some("sh".into()), cwd: Some(cwd.into()), title: None, state: None,
            claude_session_id: None, agents: rustam_proto::Agents::default(), stream_status: None, activity: None, cols: None, rows: None, build: None, claude: None };
        data.inbox.borrow_mut().push_back(Inbound::Session(Box::new(SessionEvent::Added("inside".into(), welcome("/w/plain/sub")))));
        data.pump();
        assert_eq!(loads(&data), 0, "a session in a known project asks for no load");
        data.inbox.borrow_mut().push_back(Inbound::Session(Box::new(SessionEvent::Added("fresh".into(), welcome("/w/fresh")))));
        data.pump();
        assert_eq!(loads(&data), 1, "a session in a new folder starts a load");
        let folders: Vec<PathBuf> = data.world.running_folders().into_iter().map(|(dir, _)| dir).collect();
        assert!(folders.contains(&PathBuf::from("/w/fresh")), "the load is given the session's folder: {folders:?}");
    }
    #[test]
    fn a_registry_event_starts_a_load_and_a_second_one_during_it_gives_exactly_one_more() {
        let (mut data, _receiver, _root) = data();
        data.inbox.borrow_mut().push_back(Inbound::Watch(Event::Registry));
        data.pump();
        assert_eq!((loads(&data), data.running, data.pending), (1, true, false));
        for _ in 0..3 { data.inbox.borrow_mut().push_back(Inbound::Watch(Event::Registry)); }
        data.pump();
        assert_eq!((loads(&data), data.pending), (1, true), "the load runs: one more waits");
        finished(&data);
        data.pump();
        assert_eq!((loads(&data), data.running, data.pending), (2, true, false), "the waiting load started");
        finished(&data);
        data.pump();
        assert_eq!((loads(&data), data.running, data.pending), (2, false, false), "nothing more");
    }

    /// The live sessions are read with their running tasks on a worker: after a load, on a change of the records and
    /// on a change of a task file; one read runs, one more waits. What it says becomes the rows.
    #[test]
    fn the_running_tasks_of_an_idle_session_are_read_and_a_task_change_reads_them_again() {
        let (mut data, _receiver, _root) = data();
        let (sender, _live) = channel::channel();
        data.live_read.sender = Some(sender);
        finished(&data);
        data.pump();
        assert!(data.live_read.running, "a load is followed by the read of the tasks");
        data.inbox.borrow_mut().push_back(Inbound::Watch(Event::Tasks(std::path::PathBuf::from("/t/a1/tasks/x.output"))));
        data.inbox.borrow_mut().push_back(Inbound::Watch(Event::Records));
        data.pump();
        assert_eq!((data.live_read.running, data.live_read.pending), (true, true), "the task file and the records wait for one more read");
        let mut idle = super::tests::live("a1", 7, "idle", "/w");
        idle.agents = true;
        data.inbox.borrow_mut().push_back(Inbound::Live(Some(vec![idle.clone()])));
        data.pump();
        assert!(data.world.live().iter().any(|l| l.session_id == "a1" && l.agents), "the read's tasks are the world's");
        assert_eq!((data.live_read.running, data.live_read.pending), (true, false), "the waiting read started");
        // A load reads the records only: the tasks stay the last read's until the next one.
        data.inbox.borrow_mut().push_back(Inbound::Loaded(Box::new(Ok(Loaded { config: Default::default(), projects: Vec::new(), live: vec![super::tests::live("a1", 7, "idle", "/w")], registry_unreadable: None, session_names: Default::default(), session_named_at: Default::default(), folders: Vec::new(), all_at: 0, registry_writes: 0, session_counters: Default::default(), saved_names: Default::default(), read: Default::default() }))));
        data.pump();
        assert!(data.world.live().iter().any(|l| l.session_id == "a1" && l.agents));
    }
}

#[cfg(test)]
mod ui_tests {
    use super::*;
    use super::tests::{at, bg, live, loaded, world};
    use crate::app::{Cx, Rect, Size, Content};
    use crate::ui::view::{project_all_key, project_key, session_key, background_key};
    use crate::ui::painter::app_rect;
    use crate::ui::Ui;
    use rustam_tree::{Key, anim_rects};
    use std::time::Instant;

    fn ui_for(w: &World) -> (Ui, Arc<UiStats>, Cx) {
        let stats = Arc::new(UiStats::default());
        let mut ui = Ui::new(w.model(now()), stats.clone(), Arc::default(), Vec::new());
        ui.state.selected_project = ui.model.projects[0].id;
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        cx.take_marks(FULL);
        (ui, stats, cx)
    }
    fn now() -> DateTime<Utc> { at(12) }
    const FULL: Rect = Rect { x0: 0, y0: 0, x1: 1405, y1: 942 };
    fn inside(m: Rect, r: Rect) -> bool { m.x0 >= r.x0 && m.y0 >= r.y0 && m.x1 <= r.x1 && m.y1 <= r.y1 }

    #[test]
    fn idle_to_busy_marks_the_session_row_and_its_project_row_and_starts_one_animation() {
        let mut w = world(vec![live("a2", 1, "idle", "/w/pinned"), live("b1", 3, "idle", "/w/plain")]);
        let (mut ui, stats, mut cx) = ui_for(&w);
        assert_eq!(anim_rects(&ui.laid).len(), 0);
        cx.take_deadline();
        w.records(vec![live("a2", 1, "busy", "/w/pinned"), live("b1", 3, "idle", "/w/plain")]);
        let before = stats.counts().0;
        assert!(ui.apply_model(w.model(now()), &mut cx));
        assert_eq!(stats.counts().0, before + 1);
        assert_eq!(anim_rects(&ui.laid).len(), 3, "the session's dot and its project's, in Pinned and in All projects");
        assert!(cx.take_deadline().is_some(), "the animation clock is armed");
        let project_row = app_rect(ui.laid.get(project_key(ui.model.projects[0].id)).unwrap().rect);
        let all_row = app_rect(ui.laid.get(project_all_key(ui.model.projects[0].id)).unwrap().rect);
        let session_row = app_rect(ui.laid.get(session_key(stable_id("a2"))).unwrap().rect);
        let marks = cx.take_marks(FULL);
        assert!(!marks.is_empty());
        assert!(marks.iter().all(|m| inside(*m, project_row) || inside(*m, all_row) || inside(*m, session_row)), "{marks:?} vs {project_row:?} {all_row:?} {session_row:?}");
        assert!(marks.iter().any(|m| inside(*m, project_row)) && marks.iter().any(|m| inside(*m, session_row)));
    }
    #[test]
    fn busy_to_idle_leaves_no_animation_and_no_clock() {
        let mut w = world(vec![live("a2", 1, "busy", "/w/pinned")]);
        let (mut ui, _, mut cx) = ui_for(&w);
        assert_eq!(anim_rects(&ui.laid).len(), 3, "the session's dot and its project's two");
        cx.take_deadline();
        w.records(vec![live("a2", 1, "idle", "/w/pinned")]);
        assert!(ui.apply_model(w.model(now()), &mut cx));
        assert_eq!(anim_rects(&ui.laid).len(), 0);
        assert!(cx.take_deadline().is_none(), "no animation: no clock");
        assert!(!cx.take_marks(FULL).is_empty());
    }
    #[test]
    fn frozen_animation_draws_the_dot_without_arming_the_clock() {
        let w = world(vec![live("a2", 1, "idle", "/w/pinned")]);
        let (mut ui, _, mut cx) = ui_for(&w);
        ui.freeze_anim = true;
        let mut busy = world(vec![live("a2", 1, "busy", "/w/pinned")]);
        busy.stream_status = None;
        cx.take_deadline();
        ui.apply_model(busy.model(now()), &mut cx);
        assert_eq!(anim_rects(&ui.laid).len(), 3, "the dots are there");
        assert!(cx.take_deadline().is_none(), "but nothing ticks");
    }
    #[test]
    fn an_event_that_changes_nothing_gives_no_rebuild_and_no_marks() {
        let mut w = world(vec![live("a2", 1, "busy", "/w/pinned")]);
        let (mut ui, stats, mut cx) = ui_for(&w);
        let before = stats.counts();
        assert!(!w.records(vec![live("a2", 1, "busy", "/w/pinned")]).changed);
        assert!(!ui.apply_model(w.model(now()), &mut cx));
        assert_eq!(stats.counts(), before);
        assert!(cx.take_marks(FULL).is_empty());
    }
    #[test]
    fn background_news_marks_only_the_background_rows_of_the_sessions_column() {
        let mut w = world(vec![]);
        let (mut ui, _, mut cx) = ui_for(&w);
        assert!(w.set_bg(vec![bg("j1", "/w/pinned")]));
        assert!(ui.apply_model(w.model(now()), &mut cx));
        let id = ui.model.background[0].id;
        let sessions_panel = app_rect(ui.laid.get(Key::from_text("sessions-panel")).unwrap().rect);
        let row = app_rect(ui.laid.get(background_key(id)).unwrap().rect);
        let marks = cx.take_marks(FULL);
        assert!(!marks.is_empty() && marks.iter().all(|m| inside(*m, sessions_panel)), "{marks:?}");
        assert!(marks.iter().any(|m| inside(*m, row) || m.y1 >= row.y1));
        assert!(marks.iter().all(|m| m.y0 >= row.y0), "nothing above the background row: {marks:?}");
    }
    #[test]
    fn gone_pid_turns_the_row_off() {
        let mut w = world(vec![live("a2", 1, "busy", "/w/pinned")]);
        let (mut ui, _, mut cx) = ui_for(&w);
        assert!(w.gone(1));
        assert!(ui.apply_model(w.model(now()), &mut cx));
        assert_eq!(anim_rects(&ui.laid).len(), 0);
    }
    #[test]
    fn loading_note_and_first_selection() {
        let stats = Arc::new(UiStats::default());
        let mut ui = Ui::new(Model::loading(), stats, Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        assert!(ui.laid.get(Key::from_text("loading")).is_some());
        let mut w = World::default();
        w.replace(loaded(vec![], Some("bad json")));
        assert!(ui.apply_model(w.model(now()), &mut cx));
        assert!(ui.laid.get(Key::from_text("loading")).is_none());
        assert!(ui.laid.get(Key::from_text("registry-note")).is_some(), "the line about the registry is shown");
        assert_eq!(ui.state.selected_project, ui.model.projects[0].id, "no project is the launch folder: the first");
        assert!(ui.laid.get(project_key(ui.model.projects[0].id)).is_some());
        assert!(ui.laid.get(Key::from_text("section").child_number(3)).is_some(), "the archive header is there, folded");
        assert!(ui.state.collapsed[3]);
    }

    // ---- sessions run by rustam ----
    use rustam_proto::{Agents, Welcome};
    use crate::ui::view::TERM_VIEW;
    use crate::ui::{ScriptAction, parse_script};

    fn welcome(cwd: &str, claude: Option<&str>, title: Option<&str>, state: Option<ProgramState>) -> Welcome {
        Welcome { proto: 1, id: None, program_pid: Some(7), program_name: Some("sh".into()), cwd: Some(cwd.into()), title: title.map(String::from), state,
            claude_session_id: claude.map(String::from), agents: Agents::default(), stream_status: None, activity: None, cols: None, rows: None, build: None, claude: None }
    }
    fn working() -> StreamStatus {
        StreamStatus { state: StreamState::Working, kind: None, app: None, id: None, progress: None, title: None, msg: None, extra: Default::default() }
    }
    fn added(w: &mut World, id: &str, welcome: Welcome) -> bool { w.session_event(SessionEvent::Added(id.into(), welcome)) }
    fn sessions_of(m: &Model, path: &str) -> Vec<crate::ui::model::SessionRow> {
        let id = m.projects.iter().find(|p| p.path.ends_with(path)).unwrap().id;
        m.sessions.iter().filter(|s| s.project_id == id).cloned().collect()
    }

    #[test]
    fn a_project_without_activity_has_the_time_it_was_opened_or_of_a_rustam_session_under_it() {
        let time = |w: &World| w.model(now()).projects.iter().find(|p| p.path.ends_with("old")).unwrap().time.clone();
        let l = loaded(Vec::new(), None);
        assert!(l.projects[2].last_activity.is_none() && l.projects[2].sessions.is_empty());
        let mut w = World::default(); w.replace(l);
        assert_eq!(time(&w), "", "never worked in nor opened: no time, as the old hub");
        let mut l = loaded(Vec::new(), None);
        l.projects[2].last_opened = Some(at(5));
        w.replace(l);
        assert_eq!(time(&w), "7h", "opened or created at 5: the moment its place in Recent counts");
        w.session_event_at(SessionEvent::Added("r1".into(), welcome("/w/old", None, Some("T"), Some(ProgramState::Running))), at(10));
        assert_eq!(time(&w), "2h", "a rustam session started there at 10, before any load counted it");
        assert_eq!(w.model(now()).projects.iter().find(|p| p.path.ends_with("plain")).unwrap().time, "6h", "a project with conversations keeps their time");
    }
    #[test]
    fn a_session_in_a_project_folder_gets_a_row_at_the_start_of_its_column() {
        let mut w = world(vec![]);
        let base = sessions_of(&w.model(now()), "plain");
        assert!(added(&mut w, "r1", welcome("/w/plain/sub", None, Some("Work"), Some(ProgramState::Running))));
        let rows = sessions_of(&w.model(now()), "plain");
        assert_eq!(rows.len(), base.len() + 1);
        assert_eq!((rows[0].name.as_str(), rows[0].subtitle.as_str(), rows[0].terminal.as_deref(), rows[0].live), ("Work", "running", Some("r1"), true));
        assert_eq!(rows[0].id, stable_id("r1"));
        assert_eq!(&rows[1..], &base[..], "the store rows are as they were");
        let mut w2 = world(vec![]);
        added(&mut w2, "r2", welcome("/w/plain", None, None, Some(ProgramState::Exited { code: Some(3), signal: None })));
        let row = sessions_of(&w2.model(now()), "plain").remove(0);
        assert_eq!((row.name.as_str(), row.subtitle.as_str(), row.status), ("sh", "exited with code 3", Status::Gone), "no title: the program name");
        for (state, words) in [(ProgramState::CloseRequested, "asked to close"), (ProgramState::Leftover, "processes left")] {
            assert!(w2.session_event(SessionEvent::Changed("r2".into(), SessionInfo::from(&welcome("/w/plain", None, None, Some(state))))));
            assert_eq!(sessions_of(&w2.model(now()), "plain")[0].subtitle, words);
        }
    }
    #[test]
    fn a_session_with_the_claude_id_of_a_stored_row_gives_that_row_its_terminal() {
        let mut w = world(vec![]);
        let base = w.model(now());
        assert!(added(&mut w, "r1", welcome("/w/pinned", Some("a2"), Some("x"), Some(ProgramState::Running))));
        let m = w.model(now());
        assert_eq!(m.sessions.len(), base.sessions.len(), "no new row");
        let terminals: Vec<_> = m.sessions.iter().filter(|s| s.terminal.is_some()).collect();
        assert_eq!(terminals.len(), 1);
        assert_eq!((terminals[0].id, terminals[0].terminal.as_deref(), terminals[0].name.as_str()), (stable_id("r1"), Some("r1"), "title a2"), "the key is the session's, the name is the stored row's");
        let stored = base.sessions.iter().find(|s| s.claude.as_deref() == Some("a2")).and_then(|s| s.transcript.clone());
        assert!(stored.is_some() && terminals[0].transcript == stored, "the transcript of the conversation is the tab's (u-t4)");
    }
    #[test]
    fn an_open_row_shows_how_long_ago_its_session_was_opened_retitled_or_ended() {
        const NOW: u32 = 12;
        let mut w = world(vec![]);
        let time = |w: &World, h: u32, id: &str| w.model(at(h)).sessions.iter().find(|s| s.id == stable_id(id)).map(|s| s.time.clone()).unwrap();
        let running = |title: &str, state: ProgramState| SessionInfo::from(&welcome("/w/plain", None, Some(title), Some(state)));
        w.session_event_at(SessionEvent::Added("r1".into(), welcome("/w/plain", None, Some("T"), Some(ProgramState::Running))), at(9));
        w.session_event_at(SessionEvent::Added("r2".into(), welcome("/w/pinned", Some("a2"), Some("x"), Some(ProgramState::Running))), at(8));
        assert_eq!((time(&w, NOW, "r1"), time(&w, NOW, "r2")), ("3h".to_string(), "4h".to_string()), "a tab of its own and a tab of a stored conversation");
        // A stream status is not a change of the tab; a new title and the end of the program are.
        let mut busy = running("T", ProgramState::Running);
        busy.stream_status = Some(working());
        w.session_event_at(SessionEvent::Changed("r1".into(), busy), at(10));
        assert_eq!(time(&w, NOW, "r1"), "3h");
        w.session_event_at(SessionEvent::Changed("r1".into(), running("T2", ProgramState::Running)), at(10));
        assert_eq!(time(&w, NOW, "r1"), "2h");
        w.session_event_at(SessionEvent::Changed("r1".into(), running("T2", ProgramState::Exited { code: Some(0), signal: None })), at(11));
        assert_eq!(time(&w, NOW, "r1"), "1h");
        // A conversation alive in another terminal shows its transcript's time, as a stored row.
        let w = world(vec![live("b1", 5, "busy", "/w/plain")]);
        assert_eq!(time(&w, NOW, "b1"), "6h");
    }
    #[test]
    fn a_session_outside_every_project_gives_no_row() {
        let mut w = world(vec![]);
        let base = w.model(now());
        added(&mut w, "r1", welcome("/elsewhere", None, None, Some(ProgramState::Running)));
        added(&mut w, "r2", SessionInfoless::none());
        assert_eq!(w.model(now()).sessions, base.sessions);
    }
    /// A session that did not say where it runs.
    struct SessionInfoless;
    impl SessionInfoless { fn none() -> Welcome { Welcome { cwd: None, ..welcome("", None, None, None) } } }

    #[test]
    fn a_stream_status_changes_only_the_row_of_its_session() {
        let mut w = world(vec![]);
        added(&mut w, "r1", welcome("/w/pinned", Some("a2"), None, Some(ProgramState::Running)));
        let (mut ui, _, mut cx) = ui_for(&w);
        let before = ui.model.clone();
        let mut info = SessionInfo::from(&welcome("/w/pinned", Some("a2"), None, Some(ProgramState::Running)));
        info.stream_status = Some(working());
        assert!(w.session_event(SessionEvent::Changed("r1".into(), info)));
        assert!(ui.apply_model(w.model(now()), &mut cx));
        let changed: Vec<_> = ui.model.sessions.iter().zip(&before.sessions).filter(|(a, b)| a != b).map(|(a, _)| a.id).collect();
        assert_eq!(changed, [stable_id("r1")]);
        assert_eq!(ui.model.sessions.iter().find(|s| s.id == stable_id("r1")).unwrap().status, Status::Working);
        assert_eq!(ui.model.projects[0].status, Status::Working, "the working tab speaks for its project, though Claude Code's list does not hold it");
        let row = app_rect(ui.laid.get(session_key(stable_id("r1"))).unwrap().rect);
        let project = app_rect(ui.laid.get(project_key(ui.model.projects[0].id)).unwrap().rect);
        let all_row = app_rect(ui.laid.get(project_all_key(ui.model.projects[0].id)).unwrap().rect);
        let marks = cx.take_marks(FULL);
        assert!(marks.iter().any(|m| inside(*m, row)) && marks.iter().all(|m| inside(*m, row) || inside(*m, project) || inside(*m, all_row)), "only the row and the dots of its project: {marks:?} vs {row:?}, {project:?}, {all_row:?}");
    }
    #[test]
    fn the_dot_is_the_main_turn_and_the_work_left_in_flight() {
        use rustam_proto::{Agent, BackgroundTask, frame::Message};
        let line = |state: StreamState, id: Option<&str>| Message::StreamStatus(StreamStatus { state, id: id.map(String::from), app: Some("claude-code".into()), ..working() });
        let agents = |ids: &[(&str, bool)], tasks: &[&str]| Message::Agents(Agents {
            by_id: ids.iter().map(|(id, background)| (id.to_string(), Agent { background: *background })).collect(),
            tasks: tasks.iter().map(|id| BackgroundTask { id: id.to_string(), kind: "shell".into() }).collect() });
        // Both kinds of row: a tab whose conversation the store knows ("a2"), and one it does not.
        for claude in [Some("a2"), None] {
            let mut w = world(vec![]);
            let start = welcome("/w/pinned", claude, None, Some(ProgramState::Running));
            added(&mut w, "r1", start.clone());
            let mut info = SessionInfo::from(&start);
            let mut dot = |message: Message| {
                info.apply(&message);
                w.session_event(SessionEvent::Changed("r1".into(), info.clone()));
                let m = w.model(now());
                let row = m.sessions.iter().find(|s| s.id == stable_id("r1")).unwrap().status;
                if matches!(row, Status::Working | Status::Blocked) { assert_eq!(m.projects[0].status, row, "the project's dot follows the row ({claude:?})"); }
                row
            };
            // rustam-11, 26.11 00:21: a subagent ends while the turn goes on; its status line is cleared.
            assert_eq!(dot(line(StreamState::Working, None)), Status::Working);
            assert_eq!(dot(agents(&[("a7468a4da2444390c", false)], &[])), Status::Working);
            assert_eq!(dot(line(StreamState::Working, Some("a7468a4da2444390c"))), Status::Working);
            assert_eq!(dot(line(StreamState::Clear, Some("a7468a4da2444390c"))), Status::Working, "a subagent's line is not the turn ({claude:?})");
            assert_eq!(dot(agents(&[], &[])), Status::Working);
            // star-time-30: the turn is over with one shell still running ("shell · tasks: 1").
            assert_eq!(dot(line(StreamState::Done, None)), Status::Done);
            assert_eq!(dot(agents(&[], &["b3"])), Status::Working, "a shell in the background is work ({claude:?})");
            assert_eq!(dot(agents(&[("a9", true)], &[])), Status::Working, "so is a background agent");
            // The owner is asked: that is louder than the work in flight.
            assert_eq!(dot(line(StreamState::Blocked, None)), Status::Blocked);
            assert_eq!(dot(line(StreamState::Done, None)), Status::Working);
            // The set is empty (SubagentStop / Stop with an empty list): the turn's own word again.
            assert_eq!(dot(agents(&[], &[])), Status::Done);
        }
        // The rule alone: a turn never told, with work in flight, is Working; with none, nothing is known.
        let busy = Agents { by_id: Default::default(), tasks: vec![BackgroundTask { id: "m".into(), kind: "monitor".into() }] };
        assert_eq!(session_dot(None, &busy), Some(Status::Working));
        assert_eq!(session_dot(None, &Agents::default()), None);
        assert_eq!(session_dot(Some(Status::Idle), &busy), Some(Status::Working));
        assert_eq!(session_dot(Some(Status::Idle), &Agents::default()), Some(Status::Idle));
    }
    /// w7-livefix B1 (live w6, p2-1 blue and "running" for 40 s at its prompt): a fresh Claude Code has told no turn
    /// before its first prompt; it waits for the owner as one whose turn is over does, not blue. Its first turn's line
    /// makes it work. Another program (a shell) with nothing told stays as it was.
    #[test]
    fn a_fresh_claude_code_waits_for_its_first_prompt_and_is_not_working() {
        use rustam_proto::frame::Message;
        let line = |state: StreamState| Message::StreamStatus(StreamStatus { state, app: Some("claude-code".into()), ..working() });
        for (claude, program) in [(Some("a2"), "sh"), (None, "claude")] {
            let mut w = world(vec![]);
            let start = Welcome { program_name: Some(program.into()), ..welcome("/w/pinned", claude, None, Some(ProgramState::Running)) };
            added(&mut w, "r1", start.clone());
            let row = |w: &World| w.model(now()).sessions.into_iter().find(|s| s.id == stable_id("r1")).unwrap();
            assert_eq!(row(&w).status, Status::Done, "waits for the owner ({claude:?}, {program})");
            if claude.is_none() { assert_eq!(row(&w).subtitle, FIRST_PROMPT, "not \"running\""); }
            let mut info = SessionInfo::from(&start);
            // rig w7live1: Claude Code says "idle" at its start; still waiting for the owner
            info.apply(&line(StreamState::Idle));
            w.session_event(SessionEvent::Changed("r1".into(), info.clone()));
            assert_eq!(row(&w).status, Status::Done, "idle Claude Code waits ({claude:?})");
            info.apply(&line(StreamState::Working));
            w.session_event(SessionEvent::Changed("r1".into(), info));
            assert_eq!(row(&w).status, Status::Working, "the first turn works ({claude:?})");
        }
        let mut w = world(vec![]);
        added(&mut w, "s1", welcome("/w/pinned", None, None, Some(ProgramState::Running)));
        let shell = w.model(now()).sessions.into_iter().find(|s| s.id == stable_id("s1")).unwrap();
        assert_eq!((shell.status, shell.subtitle.as_str()), (Status::Done, "running"), "a shell of an older session tells nothing: at rest, not blue");
    }
    /// Lead w9-dot (owner 26.11, TASK.md 39: blue is work): one rule of the dot for every program of a session. A shell
    /// works while its command runs and waits at its prompt; Codex is what it tells; a program that tells nothing works
    /// while the session sees its output; at rest each one waits for the owner, never the blue disc of Idle.
    #[test]
    fn every_program_is_blue_only_while_its_work_is_known_and_waits_for_the_owner_at_rest() {
        use rustam_proto::{Activity, frame::Message};
        let row = |w: &World, id: &str| w.model(now()).sessions.into_iter().find(|s| s.id == stable_id(id)).unwrap();
        let change = |w: &mut World, id: &str, info: &mut SessionInfo, message: Message| {
            info.apply(&message);
            w.session_event(SessionEvent::Changed(id.into(), info.clone()));
        };
        let mut w = world(vec![]);
        // A shell of a new session: at its prompt, `sleep 5`, the prompt again.
        let rest = || Some(Activity { working: false, command: None });
        let busy = |command: Option<&str>| Some(Activity { working: true, command: command.map(String::from) });
        let start = Welcome { activity: rest(), ..welcome("/w/pinned", None, None, Some(ProgramState::Running)) };
        added(&mut w, "sh1", start.clone());
        assert_eq!((row(&w, "sh1").status, row(&w, "sh1").subtitle), (Status::Done, AT_THE_PROMPT.to_string()), "at the prompt");
        let mut info = SessionInfo::from(&start);
        change(&mut w, "sh1", &mut info, Message::Activity(busy(Some("sleep")).unwrap()));
        assert_eq!((row(&w, "sh1").status, row(&w, "sh1").subtitle.as_str()), (Status::Working, "running sleep"), "a command runs");
        change(&mut w, "sh1", &mut info, Message::Activity(busy(None).unwrap()));
        assert_eq!(row(&w, "sh1").subtitle, RUNNING, "a command whose name is not known");
        change(&mut w, "sh1", &mut info, Message::Activity(rest().unwrap()));
        assert_eq!((row(&w, "sh1").status, row(&w, "sh1").subtitle), (Status::Done, AT_THE_PROMPT.to_string()), "the prompt again");
        // w10-dot2: the name follows who holds the terminal, the dot the output — `cat` waiting for input rests.
        change(&mut w, "sh1", &mut info, Message::Activity(Activity { working: false, command: Some("cat".into()) }));
        assert_eq!((row(&w, "sh1").status, row(&w, "sh1").subtitle.as_str()), (Status::Done, "running cat"), "a command waiting for input");
        // hour-crit-05 B3: `claude` run by hand in the shell said "idle" and left; the session clears its word when the
        // shell has its terminal back, and the shell's own work shows again.
        change(&mut w, "sh1", &mut info, Message::StreamStatus(StreamStatus { state: StreamState::Idle, ..working() }));
        change(&mut w, "sh1", &mut info, Message::Activity(busy(Some("make")).unwrap()));
        assert_eq!(row(&w, "sh1").status, Status::Done, "the word of a program is taken while it stands");
        change(&mut w, "sh1", &mut info, Message::StreamStatus(StreamStatus { state: StreamState::Clear, ..working() }));
        assert_eq!(row(&w, "sh1").status, Status::Working, "cleared, the shell's work shows");
        // A session that comes up while its command runs says so in its welcome, with the command's name.
        added(&mut w, "sh2", Welcome { activity: busy(Some("make")), ..start.clone() });
        assert_eq!((row(&w, "sh2").status, row(&w, "sh2").subtitle.as_str()), (Status::Working, "running make"));
        // A login shell is a shell too.
        added(&mut w, "sh3", Welcome { program_name: Some("-bash".into()), activity: rest(), ..start.clone() });
        assert_eq!(row(&w, "sh3").subtitle, AT_THE_PROMPT);
        // Codex tells its own status: working, idle; its word comes before the output the session sees.
        let codex = |state: StreamState| Message::StreamStatus(StreamStatus { state, app: Some("codex".into()), ..working() });
        let start = Welcome { program_name: Some("codex".into()), activity: rest(), ..welcome("/w/pinned", None, None, Some(ProgramState::Running)) };
        added(&mut w, "cx", start.clone());
        assert_eq!(row(&w, "cx").status, Status::Done, "Codex before its first word");
        let mut info = SessionInfo::from(&start);
        change(&mut w, "cx", &mut info, codex(StreamState::Working));
        assert_eq!(row(&w, "cx").status, Status::Working);
        change(&mut w, "cx", &mut info, codex(StreamState::Idle));
        change(&mut w, "cx", &mut info, Message::Activity(busy(None).unwrap()));
        assert_eq!(row(&w, "cx").status, Status::Done, "idle Codex waits for the owner, whatever it writes");
        change(&mut w, "cx", &mut info, codex(StreamState::Blocked));
        assert_eq!(row(&w, "cx").status, Status::Blocked);
        // A program that tells nothing: its output is work, its quiet is rest.
        let start = Welcome { program_name: Some("htop".into()), activity: busy(None), ..welcome("/w/pinned", None, None, Some(ProgramState::Running)) };
        added(&mut w, "u1", start.clone());
        assert_eq!((row(&w, "u1").status, row(&w, "u1").subtitle.as_str()), (Status::Working, "running"), "it writes; not a shell: the words of before");
        let mut info = SessionInfo::from(&start);
        change(&mut w, "u1", &mut info, Message::Activity(rest().unwrap()));
        assert_eq!((row(&w, "u1").status, row(&w, "u1").subtitle.as_str()), (Status::Done, "running"), "quiet, and never \"at the prompt\"");
        // An ended program is not at rest: it is gone, whatever was seen last.
        change(&mut w, "u1", &mut info, Message::ProgramState(ProgramState::Exited { code: Some(0), signal: None }));
        assert_eq!(row(&w, "u1").status, Status::Gone);
    }
    #[test]
    fn removed_takes_the_row_and_the_terminal_away() {
        let mut w = world(vec![]);
        let base = w.model(now());
        added(&mut w, "r1", welcome("/w/plain", None, Some("T"), Some(ProgramState::Running)));
        let (mut ui, _, mut cx) = ui_for(&w);
        ui.run_script(ScriptAction::SelectProject(1), &mut cx);
        assert_eq!(ui.state.selected_project, ui.model.projects[1].id);
        ui.run_script(ScriptAction::SelectSession(0), &mut cx);
        assert_eq!(ui.state.selected_session, Some(stable_id("r1")));
        assert!(ui.pane.is_some() && ui.term_keys(), "the owner chose the row: a node, and the keyboard goes to it");
        assert!(w.session_event(SessionEvent::Removed("r1".into(), None)));
        assert!(!w.session_event(SessionEvent::Removed("r1".into(), None)), "a second news item changes nothing");
        assert!(ui.apply_model(w.model(now()), &mut cx));
        assert_eq!(ui.model.sessions, base.sessions);
        assert!(ui.pane.is_none() && !ui.term_keys() && ui.state.selected_session.is_none());
        assert!(ui.laid.get(TERM_VIEW).is_none() && ui.laid.get(super::super::overview::title_key()).is_some());
    }
    #[test]
    fn a_selected_terminal_row_fills_the_work_area_and_without_it_the_summary_stays() {
        let mut w = world(vec![]);
        added(&mut w, "r1", welcome("/w/pinned", None, Some("T"), Some(ProgramState::Running)));
        let (mut ui, _, mut cx) = ui_for(&w);
        assert!(ui.laid.get(TERM_VIEW).is_none() && ui.laid.get(super::super::overview::title_key()).is_some());
        ui.run_script(ScriptAction::SelectSession(1), &mut cx);
        assert!(ui.pane.is_none(), "a stored row has no terminal");
        ui.run_script(ScriptAction::SelectSession(0), &mut cx);
        let term = ui.laid.get(TERM_VIEW).expect("the terminal leaf").rect;
        let divider = ui.laid.get(Key::from_text("session-divider")).unwrap().rect;
        // The notice lane (28 high) and under it the bar of a live rustam session (28 high) are over the terminal; the
        // terminal has the rest, down to the draft strip (28 high) at the window's bottom.
        assert_eq!((term.x, term.y, term.right(), term.bottom()), (divider.right(), 56, ui.state.viewport.w, ui.state.viewport.h - 28));
        assert_eq!(ui.laid.get(Key::from_text("bar")).unwrap().rect.h, 28);
        assert!(ui.laid.get(super::super::overview::title_key()).is_none());
        assert_eq!(ui.pane.as_ref().map(|o| o.tree_id), Some(stable_id("r1")));
        assert!(!cx.take_marks(FULL).is_empty());
    }
    #[test]
    fn the_scripts_time_and_the_nodes_time_both_arrive() {
        let mut w = world(vec![]);
        added(&mut w, "r1", welcome("/w/pinned", None, None, Some(ProgramState::Running)));
        let stats = Arc::new(UiStats::default());
        let script = parse_script("wait 300;hover 5,5").unwrap();
        let mut ui = Ui::new(w.model(now()), stats, Arc::default(), script);
        ui.state.selected_project = ui.model.projects[0].id;
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        ui.run_script(ScriptAction::SelectSession(0), &mut cx);
        assert!(ui.pane.is_some());
        ui.initial(&mut cx);
        ui.timer(Instant::now(), &mut cx);
        let script_due = ui.due().expect("the next script action is asked for");
        let node_due = script_due - std::time::Duration::from_millis(200);
        ui.pane_due = Some(node_due);
        ui.timer(node_due, &mut cx);
        assert_eq!(ui.pane_due, None, "the node's time was served");
        assert_eq!(ui.schedule.done(), 1, "the script's time had not come");
        assert_eq!(ui.due(), Some(script_due), "and it is asked for again");
        let node_next = script_due + std::time::Duration::from_millis(400);
        ui.pane_due = Some(node_next);
        ui.timer(script_due, &mut cx);
        assert_eq!(ui.schedule.done(), 2, "the script's action ran");
        assert_eq!(ui.pane_due, Some(node_next), "the node's later time stays");
        assert_eq!(ui.due(), Some(node_next));
        assert!(ui.pane.is_some());
    }
    #[test]
    fn type_goes_to_the_terminal_only_when_it_has_the_focus() {
        assert!(matches!(parse_script("type echo hi\\n;wait 5").unwrap().as_slice(), [ScriptAction::Type(t), ScriptAction::Wait(5)] if t == "echo hi\n"));
        let w = world(vec![]);
        let (mut ui, _, mut cx) = ui_for(&w);
        assert_eq!(ui.run_script(ScriptAction::Type("x".into()), &mut cx), (0, 0), "no terminal: nothing to type into");
    }

    #[test]
    fn the_row_of_a_rustam_session_shows_agents_and_tasks_only_when_there_are_any() {
        use rustam_proto::{Agent, BackgroundTask};
        let mut w = world(vec![]);
        added(&mut w, "r1", welcome("/w/pinned", None, None, Some(ProgramState::Running)));
        let subtitle = |w: &World| w.model(now()).sessions.iter().find(|s| s.terminal.as_deref() == Some("r1")).unwrap().subtitle.clone();
        assert_eq!(subtitle(&w), "running");
        let mut info = SessionInfo::from(&welcome("/w/pinned", None, None, Some(ProgramState::Running)));
        info.agents.by_id.insert("a".into(), Agent { background: false });
        info.agents.by_id.insert("b".into(), Agent { background: true });
        info.agents.tasks.push(BackgroundTask { id: "t".into(), kind: "bash".into() });
        assert!(w.session_event(SessionEvent::Changed("r1".into(), info.clone())));
        assert_eq!(subtitle(&w), "running · agents: 2 · tasks: 1");
        info.agents.tasks.clear();
        assert!(w.session_event(SessionEvent::Changed("r1".into(), info.clone())));
        assert_eq!(subtitle(&w), "running · agents: 2");
        info.agents = Agents::default();
        assert!(w.session_event(SessionEvent::Changed("r1".into(), info)));
        assert_eq!(subtitle(&w), "running");
        let own = w.model(now()).sessions.iter().find(|s| s.terminal.as_deref() == Some("r1")).unwrap().own.clone().unwrap();
        assert_eq!((own.agents, own.tasks), (0, 0));
    }

    // ---- the state file and the launch from "+" ----
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::os::unix::fs::MetadataExt;
    use rustam_client::launch::{PendingSession, SessionRequest, StartError};
    use rustam_state::Store;
    use super::super::foreign::tests::TestDir;

    type Requests = Rc<RefCell<Vec<SessionRequest>>>;
    /// `window.json` in a test's own folder, which goes when the test drops this.
    fn state_file(name: &str) -> TestDir { TestDir::new("t7c", name).file("window.json") }
    /// The file as the next start reads it, once the window's save time has come (the window writes it then).
    fn stored(ui: &mut Ui, path: &Path) -> rustam_state::WindowState { ui.flush_state(); Store::open(path.to_path_buf()).0.state().clone() }
    /// The folders whose trust a test's window wrote (`Trusts::work`, which may run on a worker).
    type Trusted = Arc<std::sync::Mutex<Vec<PathBuf>>>;
    /// A window with a state file, whose launches are recorded and answered `n1`, `n2`… (or with an error).
    fn ui_with_state(w: &World, name: &str) -> (Ui, Cx, Requests, Trusted, TestDir) {
        let (mut ui, _, cx) = ui_for(w);
        let path = state_file(name);
        ui.open_state(path.clone());
        let requests: Requests = Rc::default();
        let trusted: Trusted = Arc::default();
        let log = requests.clone();
        ui.link.hooks.plugin = std::sync::Arc::new(|| None);
        // A start that cannot be attached has its unit stopped (`launch.rs`): never the real systemd here.
        ui.link.hooks.stop = Box::new(|_| Ok(()));
        ui.link.hooks.start = Box::new(move |request| {
            log.borrow_mut().push(request);
            let n = log.borrow().len();
            Ok(PendingSession { id: format!("n{n}"), job: n as u32 })
        });
        let seen = trusted.clone();
        ui.link.trusts.work = Arc::new(move |dir| { seen.lock().unwrap().push(dir.to_path_buf()); Ok(true) });
        (ui, cx, requests, trusted, path)
    }
    fn click(ui: &mut Ui, cx: &mut Cx, key: Key) {
        let r = ui.laid.get(key).unwrap().rect;
        let (x, y) = (f64::from(r.x + r.w / 2), f64::from(r.y + r.h / 2));
        ui.event(InputEvent::PointerMove { x, y }, cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, cx);
    }
    use crate::wl::input::InputEvent;
    use std::path::Path;
    /// The window gets the news the way `wake` gives it: the model first, then the event.
    fn news(ui: &mut Ui, cx: &mut Cx, w: &mut World, event: SessionEvent) {
        w.session_event(event.clone());
        ui.session_news(Some(w.model(now())), vec![event], cx);
    }
    fn find(node: &rustam_tree::Node, key: Key) -> Option<&rustam_tree::Node> {
        if node.key == key { return Some(node); }
        node.children.iter().find_map(|c| find(c, key))
    }

    #[test]
    fn choosing_a_project_and_folding_a_section_write_the_file_once() {
        let w = world(vec![]);
        let (mut ui, mut cx, _, _, path) = ui_with_state(&w, "choose");
        assert!(!path.exists(), "nothing is written for opening");
        ui.run_script(ScriptAction::SelectProject(1), &mut cx);
        assert_eq!(stored(&mut ui, &path).selected_project, Some(PathBuf::from("/w/plain")));
        let ino = std::fs::metadata(&path).unwrap().ino();
        ui.run_script(ScriptAction::SelectProject(1), &mut cx);
        assert!(!ui.persist_project(), "the same choice again writes nothing");
        assert_eq!(std::fs::metadata(&path).unwrap().ino(), ino);
        click(&mut ui, &mut cx, Key::from_text("section").child_number(0));
        assert_eq!(stored(&mut ui, &path).collapsed, [true, false, false, true]);
        assert!(ui.state.collapsed[0]);
        assert!(!ui.persist_collapsed(), "nothing changed since the write");
        // The next start has the sections as they were left.
        let (mut next, _, _) = ui_for(&w);
        next.open_state(path.clone());
        assert_eq!(next.state.collapsed, [true, false, false, true]);
    }
    #[test]
    fn the_plus_button_starts_a_session_named_by_the_counter_and_waits_for_its_own() {
        let mut w = world(vec![]);
        let (mut ui, mut cx, requests, trusted, _path) = ui_with_state(&w, "plus");
        let counted = counting(&mut ui);
        // The "+" button now opens the dialog (see `new_session.rs`); the start without it is the script's `new-session`.
        ui.run_script(crate::ui::ScriptAction::NewSession, &mut cx);
        // The start goes with the answer of its folder's trust, in the loop's pass.
        ui.take_trusts(&mut cx);
        {
            let log = requests.borrow();
            assert_eq!(log.len(), 1);
            let r = &log[0];
            assert_eq!((r.launch_name.as_str(), r.project_dir.as_path(), r.program.as_slice()), ("pinned-1", Path::new("/w/pinned"), ["claude".to_string()].as_slice()), "a folder without a counter: the first");
            assert_eq!((r.cols, r.rows, r.cell_w, r.cell_h), (138, 53, 10, 20), "no terminal was shown yet");
            assert!(r.plugin_dirs.is_empty() && r.colors["foreground"].starts_with('#') && r.colors.contains_key("color15") && r.colors.contains_key("cursor") && r.colors.contains_key("background"));
        }
        assert_eq!(*trusted.lock().unwrap(), [PathBuf::from("/w/pinned")]);
        assert!(ui.link.is_waiting() && ui.state.launching);
        let plus = find(&ui.root, Key::from_text("new-session")).unwrap();
        assert!(plus.behave.disabled && !plus.behave.click, "the button is dimmed");
        click(&mut ui, &mut cx, Key::from_text("new-session"));
        ui.run_script(ScriptAction::NewSession, &mut cx);
        assert_eq!(requests.borrow().len(), 1, "a second press before the first session is up starts nothing");
        assert!(counted.lock().unwrap().is_empty(), "nothing is counted before the session is up");
        news(&mut ui, &mut cx, &mut w, SessionEvent::Added("n1".into(), welcome("/w/pinned", None, None, Some(ProgramState::Running))));
        assert!(!ui.link.is_waiting() && !ui.state.launching);
        assert_eq!(*counted.lock().unwrap(), ["count /w/pinned pinned-1"], "the new session's start is written to the registry");
        assert!(!find(&ui.root, Key::from_text("new-session")).unwrap().behave.disabled);
        ui.run_script(ScriptAction::NewSession, &mut cx);
        assert_eq!(requests.borrow().len(), 2);
        assert_eq!(requests.borrow()[1].launch_name, "pinned-2", "before the next load the running tab's name is passed over");
    }
    /// The registry's records of the names (a test's registry that writes nothing: its calls are a log).
    fn counting(ui: &mut Ui) -> crate::ui::registry::tests::Log {
        use crate::ui::registry::{Gate, tests::SendRec};
        let log = crate::ui::registry::tests::Log::default();
        let calls = log.clone();
        ui.registry = Gate::granted(Box::new(move || Ok(Box::new(SendRec { log: calls.clone(), behind: Arc::default() }))));
        log
    }
    /// The name is counted from the load's counters (the registry's `session_counter`); a start that failed and a name
    /// of the owner's own are as the old hub's: nothing is spent by a failure, the own name is handed on as it is.
    #[test]
    fn the_name_is_the_counter_of_the_load_and_only_a_start_that_came_up_is_counted() {
        let mut w = world(vec![]);
        let (mut ui, mut cx, requests, _, path) = ui_with_state(&w, "counted");
        // The window's data as a load left it: the registry's counter of the folder is 7.
        let root = path.parent().unwrap().join("data");
        let mut data = Data::for_paths(rustam_data::load::Paths { config: root.join("config"), cache: root.join("cache"), claude: root.join("claude") }, false, Arc::new(UiStats::default()));
        let mut l = loaded(Vec::new(), None);
        l.session_counters.insert(PathBuf::from("/w/pinned"), 7);
        data.world.replace(l);
        ui.data = Some(data);
        let counted = counting(&mut ui);
        ui.run_script(ScriptAction::NewSession, &mut cx);
        ui.take_trusts(&mut cx);
        assert_eq!(requests.borrow()[0].launch_name, "pinned-8", "the counter 7 of the registry");
        ui.session_event(SessionEvent::StartFailed(1), &mut cx);
        assert!(counted.lock().unwrap().is_empty(), "a failed start counts nothing");
        let id = ui.model.projects.iter().find(|p| p.dir == Path::new("/w/pinned")).unwrap().id;
        assert!(ui.begin(PathBuf::from("/w/pinned"), id, Some("pinned-20".into()), None, None, &mut cx));
        ui.take_trusts(&mut cx);
        news(&mut ui, &mut cx, &mut w, SessionEvent::Added("n2".into(), welcome("/w/pinned", None, None, Some(ProgramState::Running))));
        assert_eq!(*counted.lock().unwrap(), ["count /w/pinned pinned-20"], "the owner's own name goes to the registry's rule as it is");
    }
    /// A window without the right to write names its new sessions by the same rule and writes nothing.
    #[test]
    fn a_window_without_the_right_names_by_the_rule_and_counts_nothing() {
        let mut w = world(vec![]);
        let (mut ui, mut cx, requests, _, _path) = ui_with_state(&w, "no-right");
        assert!(!ui.registry.may_write());
        ui.run_script(ScriptAction::NewSession, &mut cx);
        ui.take_trusts(&mut cx);
        news(&mut ui, &mut cx, &mut w, SessionEvent::Added("n1".into(), welcome("/w/pinned", None, None, Some(ProgramState::Running))));
        assert_eq!(requests.borrow()[0].launch_name, "pinned-1");
        assert!(ui.toasts.current().is_none_or(|(t, _)| !t.contains("session counter")), "nothing was tried");
    }
    #[test]
    fn a_launched_session_that_comes_up_is_a_tab_and_the_selected_row() {
        let mut w = world(vec![]);
        let (mut ui, mut cx, _, _, path) = ui_with_state(&w, "added");
        ui.run_script(ScriptAction::NewSession, &mut cx);
        // The tab is chosen at the click (owner's item 4 of 25.11); its node waits for the session.
        assert_eq!(ui.state.selected_session, Some(stable_id("n1")));
        assert!(ui.pane.as_ref().is_some_and(|open| open.pane.is_held()));
        news(&mut ui, &mut cx, &mut w, SessionEvent::Added("n1".into(), welcome("/w/pinned", Some("c-1"), Some("T"), Some(ProgramState::Running))));
        assert_eq!(ui.state.selected_session, Some(stable_id("n1")));
        assert!(ui.pane.is_some() && ui.term_keys(), "chosen as by the owner: the node is taken and the keyboard goes to it");
        let file = stored(&mut ui, &path);
        assert_eq!(file.tabs.len(), 1);
        let tab = &file.tabs[0];
        assert_eq!((tab.session.as_str(), tab.project.as_path(), tab.launch_name.as_str(), tab.program.as_str(), tab.claude_session_id.as_deref()), ("n1", Path::new("/w/pinned"), "pinned-1", "claude", Some("c-1")));
        assert_eq!(file.selected_tab.get(Path::new("/w/pinned")).map(String::as_str), Some("n1"));
        assert_eq!(file.selected_project, Some(PathBuf::from("/w/pinned")));
        // The Claude id learned later goes into the tab.
        let mut info = SessionInfo::from(&welcome("/w/pinned", Some("c-2"), Some("T"), Some(ProgramState::Running)));
        info.title = Some("T".into());
        ui.session_event(SessionEvent::Changed("n1".into(), info), &mut cx);
        assert_eq!(stored(&mut ui, &path).tabs[0].claude_session_id.as_deref(), Some("c-2"));
        // The session going away turns the row into the dead one (the selection stays); the entry of the file stays.
        news(&mut ui, &mut cx, &mut w, SessionEvent::Removed("n1".into(), None));
        assert_eq!(ui.state.selected_session, Some(stable_id("n1")));
        assert_eq!(ui.link.dead_sessions(), ["n1"]);
        assert_eq!(stored(&mut ui, &path).tabs.len(), 1);
    }
    #[test]
    fn a_failed_start_gives_a_note_and_the_button_works_again() {
        let mut w = world(vec![]);
        let (mut ui, mut cx, requests, _, _state) = ui_with_state(&w, "failed");
        ui.run_script(ScriptAction::NewSession, &mut cx);
        assert!(ui.state.launching);
        ui.session_event(SessionEvent::StartFailed(99), &mut cx);
        assert!(ui.state.launching, "the news of another job is not ours");
        ui.session_event(SessionEvent::StartFailed(1), &mut cx);
        assert!(!ui.state.launching && !ui.link.is_waiting());
        assert!(ui.state.note.as_deref().is_some_and(|n| n.contains("Could not start the session")), "{:?}", ui.state.note);
        assert!(ui.laid.get(Key::from_text("registry-note")).is_some(), "the line is on the screen");
        ui.run_script(ScriptAction::NewSession, &mut cx);
        assert_eq!(requests.borrow().len(), 2, "the button works again");
        // An error from the call itself: the same line, nothing is waited for.
        ui.link.hooks.start = Box::new(|_| Err(StartError::from("no bus")));
        news(&mut ui, &mut cx, &mut w, SessionEvent::Added("n2".into(), welcome("/w/pinned", None, None, None)));
        ui.run_script(ScriptAction::NewSession, &mut cx);
        assert!(!ui.link.is_waiting() && ui.state.note.as_deref().is_some_and(|n| n.contains("no bus")));
    }
    #[test]
    fn a_session_started_from_outside_is_a_row_and_never_a_tab() {
        let mut w = world(vec![]);
        let (mut ui, mut cx, _, _, path) = ui_with_state(&w, "outside");
        news(&mut ui, &mut cx, &mut w, SessionEvent::Added("x1".into(), welcome("/w/pinned", None, None, Some(ProgramState::Running))));
        assert!(ui.model.sessions.iter().any(|s| s.terminal.as_deref() == Some("x1")), "the row is there");
        assert!(ui.state.selected_session.is_none() && ui.pane.is_none(), "and nobody selected it");
        assert!(ui.link.store().unwrap().state().tabs.is_empty() && !path.exists());
    }
    #[test]
    fn the_window_returns_the_project_and_the_tab_of_the_last_run_without_taking_the_view() {
        let path = state_file("restore");
        let (mut store, _) = Store::open(path.clone());
        store.update(|s| { s.selected_project = Some(PathBuf::from("/w/plain")); s.selected_tab.insert(PathBuf::from("/w/plain"), "r1".into()); }).unwrap();
        drop(store);
        let build = || {
            let stats = Arc::new(UiStats::default());
            let mut ui = Ui::new(Model::loading(), stats, Arc::default(), Vec::new());
            ui.open_state(path.clone());
            // A window of the owner hears its sessions: the rows of the start come as they do (`Ui::start_known`).
            ui.link.hears_sessions = true;
            let mut cx = Cx::default();
            ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
            (ui, cx)
        };
        let mut w = world(vec![]);
        let (mut ui, mut cx) = build();
        assert!(ui.apply_model(w.model(now()), &mut cx));
        assert_eq!(ui.state.selected_project, ui.model.projects[1].id, "the project of the file, not the first");
        assert!(ui.state.selected_session.is_none() && ui.pane.is_none(), "its session is not up yet");
        news(&mut ui, &mut cx, &mut w, SessionEvent::Added("other".into(), welcome("/w/plain", None, None, Some(ProgramState::Running))));
        assert!(ui.state.selected_session.is_none(), "another session is not the tab");
        news(&mut ui, &mut cx, &mut w, SessionEvent::Added("r1".into(), welcome("/w/plain", None, None, Some(ProgramState::Running))));
        assert_eq!(ui.state.selected_session, Some(stable_id("r1")));
        assert!(ui.pane.is_some(), "the node shows the tab");
        // No action of the owner: the node is not taken from another view; the keyboard, which nothing held, goes to the
        // returned terminal as the old hub's selected page took it (`select_page` → `focus_page`).
        assert!(ui.term_keys(), "the returned tab's terminal has the keyboard");
        // The owner chose something before the tab came up: nothing is taken from him.
        drop(ui);
        let mut w = world(vec![]);
        let (mut ui, mut cx) = build();
        ui.apply_model(w.model(now()), &mut cx);
        ui.run_script(ScriptAction::SelectProject(0), &mut cx);
        news(&mut ui, &mut cx, &mut w, SessionEvent::Added("r1".into(), welcome("/w/plain", None, None, Some(ProgramState::Running))));
        assert_eq!((ui.state.selected_project, ui.state.selected_session), (ui.model.projects[0].id, None));
        // A project that is gone: the launch folder rule applies as before.
        drop(ui);
        let (mut store, _) = Store::open(path.clone());
        store.update(|s| s.selected_project = Some(PathBuf::from("/w/gone"))).unwrap();
        let (mut ui, mut cx) = build();
        ui.apply_model(world(vec![]).model(now()), &mut cx);
        assert_eq!(ui.state.selected_project, ui.model.projects[0].id);
    }
    #[test]
    fn without_a_state_file_the_plus_button_does_nothing() {
        let w = world(vec![]);
        let (mut ui, _, mut cx) = ui_for(&w);
        let launched = Rc::new(RefCell::new(0));
        let count = launched.clone();
        ui.link.hooks.start = Box::new(move |_| { *count.borrow_mut() += 1; Err(StartError::from("x")) });
        assert_eq!(ui.run_script(ScriptAction::NewSession, &mut cx), (0, 0));
        assert_eq!(*launched.borrow(), 0);
        assert!(parse_script("select-project 1;new-session").is_ok());
    }
    #[test]
    fn a_broken_state_file_shows_a_note() {
        let w = world(vec![]);
        let path = state_file("broken");
        std::fs::write(&path, "{ not json").unwrap();
        let (mut ui, _, mut cx) = ui_for(&w);
        ui.open_state(path.clone());
        assert!(ui.state.note.as_deref().is_some_and(|n| n.contains("could not be parsed")), "{:?}", ui.state.note);
        ui.run_script(ScriptAction::SelectProject(1), &mut cx);
        assert_eq!(stored(&mut ui, &path).selected_project, Some(PathBuf::from("/w/plain")), "the next write makes a fresh file");
    }

    // ---- the key of a live row, and the dead tabs ----
    use rustam_client::journal::SessionRecord;
    use rustam_proto::{Alive, Process};
    use std::time::{Duration as StdDuration, SystemTime};
    use rustam_state::Tab;

    fn row_of(ui: &Ui, id: u64) -> Option<&crate::ui::model::SessionRow> { ui.model.sessions.iter().find(|s| s.id == id) }
    fn record(claude: Option<&str>, ended: Option<&str>, code: Option<i32>, alive: &[&str]) -> SessionRecord {
        SessionRecord { id: "n1".into(), started: Some(SystemTime::UNIX_EPOCH + StdDuration::from_secs(1000)), program: Some("claude".into()), cwd: None, launch_name: None, pid: Some(5),
            claude_session_id: claude.map(String::from), claude_sessions: claude.map(|c| (SystemTime::UNIX_EPOCH + StdDuration::from_secs(1000), c.to_owned())).into_iter().collect(),
            state: code.map(|c| ProgramState::Exited { code: Some(c), signal: None }),
            alive: (!alive.is_empty()).then(|| (SystemTime::UNIX_EPOCH + StdDuration::from_secs(1500), Alive { time: "t".into(), processes: alive.iter().map(|n| Process { pid: 9, comm: (*n).into(), detached: false, ..Default::default() }).collect(), agents: Agents::default() })),
            ended: ended.map(|r| (SystemTime::UNIX_EPOCH + StdDuration::from_secs(2000), r.to_string())),
            last_screen: None }
    }
    type Reads = Rc<RefCell<Vec<String>>>;
    /// A window with a state file whose journal answers `answer` (and remembers which sessions it was asked about).
    fn ui_with_journal(w: &World, name: &str, answer: Result<Option<SessionRecord>, String>) -> (Ui, Cx, Requests, Reads, TestDir) {
        let (mut ui, mut cx, requests, _, path) = ui_with_state(w, name);
        let reads: Reads = Rc::default();
        let log = reads.clone();
        ui.link.hooks.journal = Box::new(move |id| { log.borrow_mut().push(id.to_string()); answer.clone() });
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        (ui, cx, requests, reads, path)
    }
    fn card_lines(ui: &Ui, session: &str) -> Vec<String> { row_of(ui, stable_id(session)).and_then(|r| r.card.as_ref()).map(|c| c.lines.clone()).unwrap_or_default() }
    /// A launched tab `n1` of /w/pinned that is up and selected, as after "+".
    fn tab_up(ui: &mut Ui, cx: &mut Cx, w: &mut World) {
        ui.run_script(ScriptAction::NewSession, cx);
        news(ui, cx, w, SessionEvent::Added("n1".into(), welcome("/w/pinned", Some("c-1"), Some("T"), Some(ProgramState::Running))));
    }

    #[test]
    fn the_key_of_a_live_row_does_not_change_when_its_conversation_reaches_the_store() {
        let mut w = world(vec![]);
        let (mut ui, mut cx, _, _, _state) = ui_with_state(&w, "key");
        news(&mut ui, &mut cx, &mut w, SessionEvent::Added("r1".into(), welcome("/w/pinned", None, Some("T"), Some(ProgramState::Running))));
        ui.run_script(ScriptAction::SelectSession(0), &mut cx);
        assert_eq!(ui.state.selected_session, Some(stable_id("r1")));
        assert!(ui.pane.is_some());
        let marker = Instant::now() + std::time::Duration::from_secs(3600);
        ui.pane_due = Some(marker);
        let own_rows = ui.model.sessions.len();
        let mut info = SessionInfo::from(&welcome("/w/pinned", Some("a2"), Some("T"), Some(ProgramState::Running)));
        info.title = Some("T".into());
        news(&mut ui, &mut cx, &mut w, SessionEvent::Changed("r1".into(), info));
        assert_eq!(ui.state.selected_session, Some(stable_id("r1")), "the selection is kept");
        assert_eq!(ui.pane_due, Some(marker), "the node was not made again");
        assert_eq!(ui.pane.as_ref().map(|o| o.tree_id), Some(stable_id("r1")));
        assert_eq!(ui.model.sessions.len(), own_rows - 1, "the own row and the stored row became one");
        assert!(row_of(&ui, stable_id("a2")).is_none());
        let row = row_of(&ui, stable_id("r1")).unwrap();
        assert_eq!((row.name.as_str(), row.subtitle.as_str(), row.terminal.as_deref(), row.live), ("title a2", "last a2", Some("r1"), true), "the stored row lends its name and second line");
        news(&mut ui, &mut cx, &mut w, SessionEvent::Removed("r1".into(), None));
        // It ended while its terminal was shown here: it stays as a tab of this window (it had none in the file), its
        // last screen held under the bar of a session that does not run, and the stored row of its conversation stands for it.
        assert!(ui.state.held.as_ref().is_some_and(|h| h.session == "r1" && h.conversation.as_deref() == Some("a2")));
        assert_eq!(ui.state.selected_session, Some(stable_id("a2")));
        assert!(ui.laid.get(super::super::bar::Tool::Resume.key()).is_some(), "Resume in the bar over the held screen");
        assert!(row_of(&ui, stable_id("a2")).is_some_and(|r| r.terminal.is_none()), "the stored row shows itself again");
        assert!(row_of(&ui, stable_id("r1")).is_none());
    }
    /// p-names: the tabs whose programs ended are named by the one rule. (c) The card of a tab whose conversation has no
    /// transcript takes the name "Rename…" gave that conversation, else the tab's; (d) RU-101: the stored row that
    /// stands for an ended tab's conversation, never named, has the tab's name (`rustam-10`), not its title or request.
    #[test]
    fn the_rows_of_ended_tabs_are_named_by_the_owner_else_by_their_tabs() {
        let w = world(vec![]);
        let path = state_file("dead-names");
        let (mut store, _) = Store::open(path.clone());
        store.update(|s| s.tabs.push(Tab { session: "d1".into(), project: "/w/pinned".into(), launch_name: "pinned-r4".into(), program: "claude".into(), claude_session_id: Some("c-9".into()), ..Tab::default() })).unwrap();
        store.update(|s| s.tabs.push(Tab { session: "d2".into(), project: "/w/pinned".into(), launch_name: "rustam-10".into(), program: "claude".into(), claude_session_id: Some("a2".into()), ..Tab::default() })).unwrap();
        drop(store);
        let (mut ui, mut cx, _, _, _state) = ui_with_journal(&w, "dead-names-ui", Ok(None));
        let mut data = Data::for_paths(rustam_data::load::Paths { config: "/nonexistent/p-names/config".into(), cache: "/nonexistent/p-names/cache".into(), claude: "/nonexistent/p-names/claude".into() }, false, Arc::new(UiStats::default()));
        data.world = w;
        ui.data = Some(data);
        ui.open_state(path.clone());
        ui.sessions_up(Some(Vec::new()));
        assert_eq!(ui.link.dead_sessions(), ["d1", "d2"]);
        let model = ui.data.as_ref().unwrap().model_now();
        ui.apply_model(model, &mut cx);
        let name = |ui: &Ui, id: &str| row_of(ui, stable_id(id)).map(|r| r.name.clone());
        assert_eq!(name(&ui, "d1").as_deref(), Some("pinned-r4"), "(c) never named: the tab's name");
        assert_eq!(name(&ui, "a2").as_deref(), Some("rustam-10"), "(d) the ended tab's conversation: the tab's name, not \"title a2\"");
        assert!(ui.model.index.find("rustam-10").sessions.iter().any(|&(id, _)| id == stable_id("a2")), "(d) and the search finds it by it");
        // "Rename…" of the card names the conversation its tab ran; the card's row and its head show it
        let log = super::super::registry::tests::Log::default();
        let sink_log = log.clone();
        ui.registry = crate::ui::registry::Gate::granted(Box::new(move || Ok(Box::new(crate::ui::registry::tests::SendRec { log: sink_log.clone(), behind: Arc::default() }))));
        ui.rename_conversation(crate::ui::menu::Target::Session(stable_id("d1")), "Owner card".into(), &mut cx);
        assert_eq!(name(&ui, "d1").as_deref(), Some("Owner card"), "(c) the card shows the name \"Rename…\" gave its conversation");
        assert_eq!(row_of(&ui, stable_id("d1")).and_then(|r| r.card.as_ref().map(|c| c.title.clone())).as_deref(), Some("Owner card"), "(c) and its head");
        assert_eq!(ui.data.as_ref().unwrap().hub_name("c-9").map(|(n, _)| n), Some("Owner card"), "written for the conversation of the tab");
    }
    #[test]
    fn a_tab_without_a_live_session_at_the_start_is_a_dead_row_with_a_card() {
        let w = world(vec![]);
        let path = state_file("dead-start");
        let (mut store, _) = Store::open(path.clone());
        store.update(|s| s.tabs.push(Tab { session: "d1".into(), project: "/w/pinned".into(), launch_name: "pinned-r4".into(), program: "claude".into(), claude_session_id: Some("c-9".into()), ..Tab::default() })).unwrap();
        store.update(|s| s.tabs.push(Tab { session: "l1".into(), project: "/w/pinned".into(), launch_name: "pinned-r5".into(), program: "claude".into(), claude_session_id: None, ..Tab::default() })).unwrap();
        drop(store);
        let (mut ui, mut cx, _, reads, _state) = ui_with_journal(&w, "dead-start-ui", Ok(None));
        ui.open_state(path.clone());
        assert!(ui.link.dead_sessions().is_empty(), "the sessions are not known yet");
        ui.sessions_up(None);
        assert!(ui.link.dead_sessions().is_empty(), "no bus: nothing is judged");
        ui.sessions_up(Some(vec!["l1".into()]));
        assert_eq!(ui.link.dead_sessions(), ["d1"]);
        assert_eq!(*reads.borrow(), ["d1"], "the journal is read once, for the dead one");
        assert!(ui.apply_model(w.model(now()), &mut cx));
        let row = row_of(&ui, stable_id("d1")).expect("the row");
        assert_eq!((row.name.as_str(), row.subtitle.as_str(), row.live, row.status, row.terminal.as_deref()), ("pinned-r4", super::ENDED, true, Status::Gone, None));
        assert_eq!(row.project_id, ui.model.projects[0].id);
        let n = ui.model.sessions.iter().filter(|s| s.project_id == row.project_id).position(|s| s.id == row.id).unwrap() as u64;
        ui.run_script(ScriptAction::SelectSession(n), &mut cx);
        assert_eq!(ui.state.selected_session, Some(stable_id("d1")));
        assert!(ui.pane.is_none());
        for key in ["dead-card", "dead-title"] { assert!(ui.laid.get(Key::from_text(key)).is_some(), "{key}"); }
        // The card's buttons are the bar's: Resume and Remove; the card has none of its own.
        for key in [super::super::bar::Tool::Resume.key(), super::super::bar::Act::Remove.key()] { assert!(ui.laid.get(key).is_some(), "{key:?}"); }
        for key in ["resume-tab", "read-tab", "drop-tab"] { assert!(ui.laid.get(Key::from_text(key)).is_none(), "{key}"); }
        // The dimmed "Read transcript" of the bar says why it is dimmed.
        assert!(row_of(&ui, stable_id("d1")).is_some_and(|row| row.transcript.is_none()));
        fn find(n: &rustam_tree::Node, key: Key) -> Option<&rustam_tree::Node> { if n.key == key { Some(n) } else { n.children.iter().find_map(|c| find(c, key)) } }
        assert_eq!(find(&ui.root, super::super::bar::Tool::Read.key()).and_then(|n| n.behave.tooltip.as_deref()), Some("Read transcript\nTranscript is not available yet"));
        assert!(ui.laid.get(TERM_VIEW).is_none() && ui.laid.get(super::super::overview::title_key()).is_none());
        let lines = card_lines(&ui, "d1");
        assert!(lines.contains(&"program: claude".to_string()) && lines.contains(&"folder: /w/pinned".to_string()) && lines.iter().any(|l| l.starts_with("no records in the journal")), "{lines:?}");
        assert_eq!(stored(&mut ui, &path).selected_tab.get(Path::new("/w/pinned")).map(String::as_str), Some("d1"), "the dead tab is the chosen one in the file");
    }
    #[test]
    fn a_selected_live_tab_that_is_removed_becomes_the_dead_row_in_place_and_comes_back_with_added() {
        let mut w = world(vec![]);
        let rec = record(Some("c-7"), Some("ProgramExited"), Some(3), &["node", "sh"]);
        let (mut ui, mut cx, _, reads, path) = ui_with_journal(&w, "removed", Ok(Some(rec)));
        tab_up(&mut ui, &mut cx, &mut w);
        assert_eq!(ui.state.selected_session, Some(stable_id("n1")));
        assert!(ui.pane.is_some() && ui.term_keys());
        news(&mut ui, &mut cx, &mut w, SessionEvent::Removed("n1".into(), None));
        assert_eq!(ui.state.selected_session, Some(stable_id("n1")), "the selection stays on the row");
        assert!(ui.pane.is_some(), "the node keeps the last screen (u-t3: the old hub's ended tab)");
        let row = row_of(&ui, stable_id("n1")).unwrap();
        assert_eq!((row.subtitle.as_str(), row.terminal.as_deref()), (super::ENDED, None));
        assert!(ui.laid.get(super::super::bar::Tool::Resume.key()).is_some() && ui.laid.get(TERM_VIEW).is_some() && ui.laid.get(Key::from_text("dead-card")).is_none());
        // Another row and back: the node is gone with its screen, the tab is its card.
        click(&mut ui, &mut cx, Key::from_text("overview"));
        click(&mut ui, &mut cx, session_key(stable_id("n1")));
        assert!(ui.pane.is_none() && !ui.term_keys(), "the node is gone");
        assert!(ui.laid.get(Key::from_text("dead-card")).is_some() && ui.laid.get(TERM_VIEW).is_none());
        assert_eq!(*reads.borrow(), ["n1"]);
        assert_eq!(stored(&mut ui, &path).tabs.len(), 1, "the tab stays in the file");
        // The card with an end record: the reason in words with the exit code, the last process list.
        let lines = card_lines(&ui, "n1");
        assert!(lines.iter().any(|l| l.ends_with("the program exited with code 3")), "{lines:?}");
        assert!(lines.iter().any(|l| l.starts_with("last process list") && l.ends_with("node, sh")), "{lines:?}");
        // The unit was only coming up: its Added makes the row live again, the selection still on it.
        news(&mut ui, &mut cx, &mut w, SessionEvent::Added("n1".into(), welcome("/w/pinned", Some("c-1"), Some("T"), Some(ProgramState::Running))));
        assert!(ui.link.dead_sessions().is_empty());
        let row = row_of(&ui, stable_id("n1")).unwrap();
        assert_eq!((row.terminal.as_deref(), row.card.is_none()), (Some("n1"), true));
        assert_eq!(ui.state.selected_session, Some(stable_id("n1")));
        assert!(ui.pane.is_some() && ui.laid.get(Key::from_text("dead-card")).is_none());
    }
    #[test]
    fn the_card_says_how_it_ended_in_words() {
        let mut w = world(vec![]);
        for (rec, wanted) in [
            (record(None, None, None, &[]), "cut off with no end record (a reboot or a crash)"),
            (record(None, Some("KilledAll"), None, &[]), "ended together with its processes"),
            (record(None, Some("ViewedAfterExit"), None, &[]), "the program exited, the window saw it"),
            (record(None, Some("ProgramExited"), None, &[]), "the program exited"),
            (record(None, Some("Strange"), None, &[]), "Strange"),
        ] {
            let (mut ui, mut cx, _, _, _state) = ui_with_journal(&w, "words", Ok(Some(rec)));
            tab_up(&mut ui, &mut cx, &mut w);
            news(&mut ui, &mut cx, &mut w, SessionEvent::Removed("n1".into(), None));
            assert!(card_lines(&ui, "n1").iter().any(|l| l.ends_with(wanted)), "{wanted}: {:?}", card_lines(&ui, "n1"));
            news(&mut ui, &mut cx, &mut w, SessionEvent::Added("n1".into(), welcome("/w/pinned", None, None, None)));
            news(&mut ui, &mut cx, &mut w, SessionEvent::Removed("n1".into(), None));
            w = world(vec![]);
        }
        let (mut ui, mut cx, _, _, _state) = ui_with_journal(&w, "no-journal", Err("no journal".into()));
        tab_up(&mut ui, &mut cx, &mut w);
        news(&mut ui, &mut cx, &mut w, SessionEvent::Removed("n1".into(), None));
        let lines = card_lines(&ui, "n1");
        assert!(lines.iter().any(|l| l.starts_with("no records in the journal")) && lines.contains(&"program: claude".to_string()), "{lines:?}");
    }
    #[test]
    fn resume_starts_the_same_launch_with_the_conversation_and_replaces_the_dead_tab_when_it_is_up() {
        let mut w = world(vec![]);
        let (mut ui, mut cx, requests, _, path) = ui_with_journal(&w, "resume", Ok(Some(record(Some("c-7"), Some("KilledAll"), None, &[]))));
        tab_up(&mut ui, &mut cx, &mut w);
        news(&mut ui, &mut cx, &mut w, SessionEvent::Removed("n1".into(), None));
        assert!(row_of(&ui, stable_id("n1")).is_some_and(|r| r.card.as_ref().is_some_and(|c| c.can_resume)));
        let counted = counting(&mut ui);
        ui.run_script(ScriptAction::ResumeTab, &mut cx);
        {
            let log = requests.borrow();
            assert_eq!(log.len(), 2);
            let r = &log[1];
            assert_eq!((r.launch_name.as_str(), r.resume.as_deref(), r.project_dir.as_path(), r.program.as_slice()), ("pinned-1", Some("c-7"), Path::new("/w/pinned"), ["claude".to_string()].as_slice()), "the last conversation of the journal, the old name");
            assert_eq!(log[0].resume, None, "the plain launch continues nothing");
        }
        assert!(ui.link.is_waiting() && ui.state.launching);
        assert_eq!(stored(&mut ui, &path).tabs.iter().map(|t| t.session.as_str()).collect::<Vec<_>>(), ["n1"], "the dead tab stays until the new one is up");
        news(&mut ui, &mut cx, &mut w, SessionEvent::Added("n2".into(), welcome("/w/pinned", None, None, Some(ProgramState::Running))));
        assert!(counted.lock().unwrap().is_empty(), "a resume that came up spends no counter");
        let file = stored(&mut ui, &path);
        assert_eq!(file.tabs.iter().map(|t| (t.session.as_str(), t.launch_name.as_str(), t.claude_session_id.as_deref())).collect::<Vec<_>>(), [("n2", "pinned-1", Some("c-7"))]);
        assert_eq!(file.selected_tab.get(Path::new("/w/pinned")).map(String::as_str), Some("n2"));
        assert_eq!(ui.state.selected_session, Some(stable_id("n2")));
        assert!(ui.pane.is_some() && row_of(&ui, stable_id("n1")).is_none() && ui.link.dead_sessions().is_empty());
        // Only `claude` with a known conversation can be resumed: otherwise the button is dimmed and does nothing.
        let (mut ui, mut cx, requests, _, _state) = ui_with_journal(&world(vec![]), "resume-none", Ok(None));
        let mut w = world(vec![]);
        ui.run_script(ScriptAction::NewSession, &mut cx);
        news(&mut ui, &mut cx, &mut w, SessionEvent::Added("n1".into(), welcome("/w/pinned", None, None, Some(ProgramState::Running))));
        news(&mut ui, &mut cx, &mut w, SessionEvent::Removed("n1".into(), None));
        assert!(row_of(&ui, stable_id("n1")).is_some_and(|r| r.card.as_ref().is_some_and(|c| !c.can_resume)));
        assert!(find(&ui.root, super::super::bar::Tool::Resume.key()).unwrap().behave.disabled, "the held screen's bar: Resume dimmed");
        assert_eq!(ui.run_script(ScriptAction::ResumeTab, &mut cx), (0, 0));
        assert_eq!(requests.borrow().len(), 1);
    }
    #[test]
    fn drop_removes_the_tab_the_row_and_the_card_and_shows_the_project() {
        let mut w = world(vec![]);
        let (mut ui, mut cx, _, _, path) = ui_with_journal(&w, "drop", Ok(None));
        tab_up(&mut ui, &mut cx, &mut w);
        news(&mut ui, &mut cx, &mut w, SessionEvent::Removed("n1".into(), None));
        assert_eq!(ui.state.selected_session, Some(stable_id("n1")));
        // The last screen is held: the bar's Remove is the card's one.
        click(&mut ui, &mut cx, super::super::bar::Act::Remove.key());
        assert!(ui.pane.is_none());
        assert!(stored(&mut ui, &path).tabs.is_empty());
        assert!(stored(&mut ui, &path).selected_tab.is_empty());
        assert_eq!(ui.state.selected_session, None);
        assert!(row_of(&ui, stable_id("n1")).is_none() && ui.link.dead_sessions().is_empty());
        assert!(ui.laid.get(Key::from_text("dead-card")).is_none() && ui.laid.get(super::super::overview::title_key()).is_some());
        assert_eq!(ui.run_script(ScriptAction::DropTab, &mut cx), (0, 0), "nothing selected: nothing to drop");
        assert!(parse_script("resume-tab;drop-tab").is_ok());
    }
    #[test]
    fn close_tab_takes_away_a_tab_that_runs_nothing_as_discard_does() {
        let mut w = world(vec![]);
        let (mut ui, mut cx, _, _, path) = ui_with_journal(&w, "close-tab-dead", Ok(None));
        tab_up(&mut ui, &mut cx, &mut w);
        news(&mut ui, &mut cx, &mut w, SessionEvent::Removed("n1".into(), None));
        assert_eq!(stored(&mut ui, &path).tabs.len(), 1);
        ui.submit(Request { commands: vec![Command::CloseTab("n1".into())], activation_token: None });
        ui.run_commands(&mut cx);
        assert!(stored(&mut ui, &path).tabs.is_empty(), "the tab left the file");
        assert!(ui.pane.is_none() && ui.link.dead_sessions().is_empty() && row_of(&ui, stable_id("n1")).is_none());
        assert_eq!(ui.state.selected_session, None);
        assert!(!ui.toasts.is_shown(), "a tab that existed is no error");
        // The same id again: the tab is gone, so it is the unknown id's toast.
        ui.submit(Request { commands: vec![Command::CloseTab("n1".into())], activation_token: None });
        ui.run_commands(&mut cx);
        assert_eq!(ui.toasts.current(), Some(("No tab with id n1", true)));
        assert!(parse_script("close-tab n1").is_ok() && parse_script("close-tab").is_err());
    }
    #[test]
    fn a_session_started_from_outside_leaves_no_card_when_it_ends() {
        let mut w = world(vec![]);
        let (mut ui, mut cx, _, reads, _state) = ui_with_journal(&w, "outside-gone", Ok(None));
        news(&mut ui, &mut cx, &mut w, SessionEvent::Added("x1".into(), welcome("/w/pinned", None, None, Some(ProgramState::Running))));
        news(&mut ui, &mut cx, &mut w, SessionEvent::Removed("x1".into(), None));
        assert!(ui.link.dead_sessions().is_empty() && reads.borrow().is_empty());
        assert!(ui.model.sessions.iter().all(|s| s.card.is_none() && s.terminal.is_none()));
    }

    // ---- commands from another launch ----
    use rustam_instance::{Command, Request};
    fn project_id(ui: &Ui, dir: &str) -> u64 { ui.model.projects.iter().find(|p| p.dir == Path::new(dir)).unwrap().id }
    fn request(commands: Vec<Command>, token: Option<&str>) -> Request { Request { commands, activation_token: token.map(String::from) } }
    #[test]
    fn select_takes_a_known_project_and_notes_an_unknown_one() {
        let w = world(vec![]);
        let (mut ui, mut cx, requests, _, path) = ui_with_state(&w, "cmd-select");
        ui.submit(request(vec![Command::Select("/w/plain".into())], None));
        ui.run_commands(&mut cx);
        assert_eq!(ui.state.selected_project, project_id(&ui, "/w/plain"));
        assert_eq!(stored(&mut ui, &path).selected_project, Some(PathBuf::from("/w/plain")));
        assert!(requests.borrow().is_empty() && ui.commands.is_empty(), "choosing starts nothing");
        ui.submit(request(vec![Command::Select("/w/nope".into())], None));
        ui.run_commands(&mut cx);
        assert_eq!(ui.state.selected_project, project_id(&ui, "/w/plain"), "an unknown folder changes nothing");
        assert!(ui.state.note.as_deref().is_some_and(|n| n.contains("Project not found: /w/nope")), "{:?}", ui.state.note);
        ui.submit(request(vec![Command::Select("/w/pinned".into())], None));
        ui.run_commands(&mut cx);
        assert_eq!(ui.state.selected_project, project_id(&ui, "/w/pinned"));
        assert!(ui.state.note.is_none(), "the next command clears the note: {:?}", ui.state.note);
    }
    #[test]
    fn open_new_selects_the_project_and_starts_like_the_plus_button() {
        let w = world(vec![]);
        let (mut ui, mut cx, requests, trusted, _state) = ui_with_state(&w, "cmd-new");
        ui.submit(request(vec![Command::OpenNew("/w/plain".into())], None));
        ui.run_commands(&mut cx);
        ui.take_trusts(&mut cx);
        assert_eq!(ui.state.selected_project, project_id(&ui, "/w/plain"));
        let log = requests.borrow();
        assert_eq!(log.len(), 1);
        assert_eq!((log[0].launch_name.as_str(), log[0].project_dir.as_path(), log[0].resume.as_deref()), ("plain-1", Path::new("/w/plain"), None));
        assert_eq!(*trusted.lock().unwrap(), [PathBuf::from("/w/plain")]);
        assert!(ui.state.launching && ui.link.is_waiting());
    }
    #[test]
    fn open_resume_starts_with_the_conversation_id_and_the_counted_name() {
        let w = world(vec![]);
        let (mut ui, mut cx, requests, _, _state) = ui_with_state(&w, "cmd-resume");
        ui.submit(request(vec![Command::OpenResume("/w/pinned".into(), "c-9".into())], None));
        ui.run_commands(&mut cx);
        let log = requests.borrow();
        assert_eq!(log.len(), 1);
        assert_eq!((log[0].launch_name.as_str(), log[0].project_dir.as_path(), log[0].resume.as_deref()), ("pinned-1", Path::new("/w/pinned"), Some("c-9")));
    }
    /// A resumed conversation keeps the name the hub knows it by (it took the folder's next name before, so every resume
    /// showed a number no new session had); a branch of it is a new session and takes the next name.
    #[test]
    fn a_resumed_conversation_keeps_its_name_and_a_branch_takes_the_next_one() {
        let w = world(vec![]);
        let (mut ui, mut cx, requests, _, path) = ui_with_state(&w, "resume-name");
        let root = path.parent().unwrap().join("data");
        let mut data = Data::for_paths(rustam_data::load::Paths { config: root.join("config"), cache: root.join("cache"), claude: root.join("claude") }, false, Arc::new(UiStats::default()));
        let mut l = loaded(Vec::new(), None);
        l.session_names.insert("c-9".into(), "pinned-4".into());
        l.session_counters.insert(PathBuf::from("/w/pinned"), 7);
        data.world.replace(l);
        ui.data = Some(data);
        ui.submit(request(vec![Command::OpenResume("/w/pinned".into(), "c-9".into())], None));
        ui.run_commands(&mut cx);
        assert_eq!((requests.borrow()[0].launch_name.as_str(), requests.borrow()[0].resume.as_deref(), requests.borrow()[0].rename), ("pinned-4", Some("c-9"), true));
        ui.session_event(SessionEvent::StartFailed(1), &mut cx);
        let id = stable_id("/w/pinned");
        assert!(ui.launch_program(vec!["claude".into()], "/w/pinned".into(), id, None, Some("c-9".into()), None, true, None, &mut cx));
        assert_eq!((requests.borrow()[1].launch_name.as_str(), requests.borrow()[1].rename), ("pinned-8", false), "a branch is a new session: the folder's next name");
        ui.session_event(SessionEvent::StartFailed(2), &mut cx);
        // "Rename…" over the transcript of a dead tab, then its "Resume": the tab was started as "pinned-1", the hub now
        // knows the conversation as "pinned-4"; the hub's name goes, and to Claude Code too.
        assert!(ui.begin("/w/pinned".into(), id, Some("pinned-1".into()), Some("c-9".into()), None, &mut cx));
        assert_eq!((requests.borrow()[2].launch_name.as_str(), requests.borrow()[2].rename), ("pinned-4", true));
        ui.session_event(SessionEvent::StartFailed(3), &mut cx);
        // A conversation the hub has no name for keeps its own: the tab's name, and Claude Code is not renamed.
        assert!(ui.begin("/w/pinned".into(), id, Some("pinned-1".into()), Some("c-other".into()), None, &mut cx));
        assert_eq!((requests.borrow()[3].launch_name.as_str(), requests.borrow()[3].rename), ("pinned-1", false));
        ui.session_event(SessionEvent::StartFailed(4), &mut cx);
        // RU-119: `--open-resume` of a conversation never named whose tab ended as "pinned-2" (the resume was counted as
        // "pinned-8"): the tab's name stays, and Claude Code, which was not renamed, is not told one.
        ui.data.as_mut().unwrap().set_tab_names([("c-tab".to_string(), "pinned-2".to_string())].into());
        ui.submit(request(vec![Command::OpenResume("/w/pinned".into(), "c-tab".into())], None));
        ui.run_commands(&mut cx);
        assert_eq!((requests.borrow()[4].launch_name.as_str(), requests.borrow()[4].rename), ("pinned-2", false));
    }
    /// RU-112 B3 and the ended tab: `/rename` in Claude Code → its end → Resume → the row. The `/rename` after the last
    /// load is only in the program's record; when the program ends, its record goes and the load it starts takes
    /// seconds. The window keeps the ended record for the name until a load that began after the end, so neither the
    /// tab (its row, the card of a tab whose program ended) nor a Resume in those seconds falls back to the older name
    /// — the window's "Rename…" before the `/rename`, or the name the tab was started with.
    #[test]
    fn a_rename_in_the_program_survives_its_end_and_the_resume() {
        let ms = |h: u32| at(h).timestamp_millis();
        let renamed = || { let mut s = live("a2", 2, "idle", "/w/pinned"); (s.name, s.name_since, s.name_source) = (Some("mine".into()), Some(ms(11)), Some("user".into())); s };
        // the last load read the transcript before the /rename: the name of the start, no time
        let made = |lives: Vec<LiveSession>, hub: bool| {
            let mut l = loaded(lives, None);
            l.projects[0].sessions[1].name = "pinned-1".into();
            if hub { l.session_names.insert("a2".into(), "Owner".into()); l.session_named_at.insert("a2".into(), ms(10)); }
            l
        };
        let name_of = |w: &World| w.model(now()).sessions.iter().find(|s| s.claude.as_deref() == Some("a2")).map(|s| s.name.clone()).unwrap();
        for hub in [false, true] {
            let mut w = World::default();
            w.load_begins();
            w.replace(made(vec![renamed()], hub));
            w.set_tab_names([("a2".to_string(), "pinned-1".to_string())].into());
            assert_eq!(name_of(&w), "mine", "hub {hub}: the running program renamed itself after everything");
            // its record goes (`records`), or its process is seen gone first (`gone`)
            assert!(if hub { w.gone(2) } else { w.records(Vec::new()).ended }, "the program ended");
            assert_eq!((name_of(&w), w.given_name("a2").as_deref(), w.kept_name("a2").as_deref()), ("mine".into(), Some("mine"), Some("mine")),
                "hub {hub}: no flip back to {} at the end", if hub { "the window's Rename…" } else { "the tab's start name" });
            assert_eq!(w.tab_name(Some("a2"), "pinned-1"), "mine", "hub {hub}: the card of the ended tab");
            // a load that began before the end knows nothing newer: the ended record stays
            w.replace(made(Vec::new(), hub));
            assert_eq!(name_of(&w), "mine", "hub {hub}: a load begun before the end");
            // a load begun after it read the transcript: the /rename with its own time; the ended record is let go
            w.load_begins();
            let mut after = made(Vec::new(), hub);
            (after.projects[0].sessions[1].name, after.projects[0].sessions[1].renamed_at) = ("mine".into(), Some(ms(11)));
            w.replace(after);
            assert!(w.ended.is_empty(), "the transcript has the last word now");
            assert_eq!((name_of(&w), w.given_name("a2").as_deref()), ("mine".into(), Some("mine")), "hub {hub}: after the load");
        }
        // Resume in the seconds before the load: Claude Code is given the /rename's name, not the window's older one.
        let mut w = World::default();
        w.replace(made(vec![renamed()], true));
        let (mut ui, mut cx, requests, _, path) = ui_with_state(&w, "rename-end-resume");
        let root = path.parent().unwrap().join("data");
        let mut data = Data::for_paths(rustam_data::load::Paths { config: root.join("config"), cache: root.join("cache"), claude: root.join("claude") }, false, Arc::new(UiStats::default()));
        data.world = w;
        assert!(data.world.records(Vec::new()).ended);
        let model = data.model_now();
        ui.data = Some(data);
        ui.apply_model(model, &mut cx);
        assert_eq!(ui.model.sessions.iter().find(|s| s.claude.as_deref() == Some("a2")).map(|s| (s.name.as_str(), s.live)), Some(("mine", false)), "the row of the ended program");
        ui.submit(request(vec![Command::OpenResume("/w/pinned".into(), "a2".into())], None));
        ui.run_commands(&mut cx);
        assert_eq!((requests.borrow()[0].launch_name.as_str(), requests.borrow()[0].resume.as_deref(), requests.borrow()[0].rename), ("mine", Some("a2"), true));
        // the resumed program takes that name (`--name`): its record replaces the ended one, the row stays
        let data = ui.data.as_mut().unwrap();
        let resumed = { let mut s = renamed(); (s.pid, s.name_since) = (3, Some(ms(12))); s };
        data.world.records(vec![resumed]);
        assert!(data.world.ended.is_empty(), "a new record of the conversation replaces the ended one");
        assert_eq!(name_of(&data.world), "mine");
    }
    /// RU-127 C2: a resume nobody names keeps the conversation's name (`Data::kept_name`) unless an open session of the
    /// folder shows that name now — a tab that ran this conversation and went on to another by `/resume` or `/clear`
    /// under the same name. Two open tabs of a folder never share a name: the resume takes the folder's next one.
    #[test]
    fn a_kept_name_another_open_session_of_the_folder_shows_is_not_taken() {
        // a2 is known by its own name "pinned-2" (Claude Code's, never given); a1 runs under the same name
        let made = |a1_name: &str| {
            let mut l = loaded(vec![{ let mut s = live("a1", 1, "idle", "/w/pinned"); s.name = Some(a1_name.into()); s }], None);
            l.projects[0].sessions[1].name = "pinned-2".into();
            l.session_counters.insert(PathBuf::from("/w/pinned"), 7);
            let mut w = World::default(); w.replace(l); w
        };
        for (a1_name, want) in [("pinned-2", "pinned-8"), ("pinned-5", "pinned-2")] {
            let w = made(a1_name);
            assert_eq!(w.kept_name("a2").as_deref(), Some("pinned-2"));
            let (mut ui, mut cx, requests, _, path) = ui_with_state(&w, &format!("kept-taken-{a1_name}"));
            let root = path.parent().unwrap().join("data");
            let mut data = Data::for_paths(rustam_data::load::Paths { config: root.join("config"), cache: root.join("cache"), claude: root.join("claude") }, false, Arc::new(UiStats::default()));
            data.world = w;
            ui.data = Some(data);
            ui.submit(request(vec![Command::OpenResume("/w/pinned".into(), "a2".into())], None));
            ui.run_commands(&mut cx);
            assert_eq!((requests.borrow()[0].launch_name.as_str(), requests.borrow()[0].rename), (want, false), "the open session shows {a1_name}");
        }
    }
    /// The reader of a conversation is that conversation's own open row, not another session that shows its name: a
    /// resume of a conversation open in its reader keeps the name (owner 5.12: the resumed tab came up under the folder's
    /// next number and took its own name seconds later).
    #[test]
    fn a_resume_of_a_conversation_open_in_its_reader_keeps_its_name() {
        let mut l = loaded(Vec::new(), None);
        l.projects[0].sessions[1].name = "pinned-2".into();
        l.session_counters.insert(PathBuf::from("/w/pinned"), 7);
        let mut w = World::default();
        w.replace(l);
        assert_eq!(w.kept_name("a2").as_deref(), Some("pinned-2"));
        let (mut ui, mut cx, requests, _, path) = ui_with_state(&w, "kept-reader");
        let root = path.parent().unwrap().join("data");
        let mut data = Data::for_paths(rustam_data::load::Paths { config: root.join("config"), cache: root.join("cache"), claude: root.join("claude") }, false, Arc::new(UiStats::default()));
        data.world = w;
        ui.data = Some(data);
        let row = ui.model.sessions.iter().find(|s| s.claude.as_deref() == Some("a2")).map(|s| s.id).expect("the saved conversation's row");
        assert!(ui.read_saved(row), "its reader opens");
        assert!(ui.model.sessions.iter().any(|s| s.id == row && s.live && s.name == "pinned-2"), "the reader is an open row under the conversation's name");
        ui.submit(request(vec![Command::OpenResume("/w/pinned".into(), "a2".into())], None));
        ui.run_commands(&mut cx);
        assert_eq!((requests.borrow()[0].launch_name.as_str(), requests.borrow()[0].resume.as_deref()), ("pinned-2", Some("a2")));
    }
    /// o-rename (owner 26.11: "after the rename there is no refresh that would pull the new name"): "Rename…" is the
    /// conversation's name in the frame of the rename, without a load, a restart or a Resume, on every kind of row —
    /// the window's tab where Claude Code runs under the name it was started with, a Claude Code running outside the
    /// window, a saved conversation open in the reader — and everywhere the model feeds: the row, the tab's head, the
    /// reader's head, the search. A later `/rename` of the program itself (a load with its newer `nameSince`) is
    /// shown again.
    #[test]
    fn a_rename_is_shown_in_its_own_frame_on_every_kind_of_row() {
        use crate::ui::menu::{Act, Target};
        use crate::ui::registry::{Gate, tests::SendRec};
        let transcript = TestDir::new("o-rename", "frame").file("a3.jsonl");
        std::fs::write(&*transcript, "{}\n").unwrap();
        let started = |id: &str, pid: u32, name: &str| { let mut s = live(id, pid, "idle", "/w/pinned"); (s.name, s.name_since) = (Some(name.into()), Some(at(9).timestamp_millis())); s };
        let made = |lives: Vec<LiveSession>| { let mut l = loaded(lives, None); l.projects[0].sessions[2].path = transcript.to_path_buf(); l };
        let mut w = World::default();
        let outside = { let mut s = started("a2", 2, "pinned-8"); s.messaging_socket_path = Some("/run/test/cc-socks/2.sock".into()); s };
        w.replace(made(vec![started("a1", 1, "pinned-1"), outside]));
        w.session_event_at(SessionEvent::Added("r1".into(), welcome("/w/pinned", Some("a1"), None, Some(ProgramState::Running))), now());
        let (mut ui, _, mut cx) = ui_for(&w);
        // p-names (RU-98): "Rename…" of a running Claude Code that has a messaging socket reaches it there
        type Told = Rc<RefCell<Vec<(PathBuf, PathBuf, u32, String)>>>;
        let told: Told = Rc::default();
        let tell = told.clone();
        ui.link.hooks.rename_live = Box::new(move |socket, sessions, pid, name| tell.borrow_mut().push((socket, sessions, pid, name)));
        let mut data = Data::for_paths(rustam_data::load::Paths { config: "/nonexistent/o-rename/config".into(), cache: "/nonexistent/o-rename/cache".into(), claude: "/nonexistent/o-rename/claude".into() }, false, Arc::new(UiStats::default()));
        data.world = w;
        ui.data = Some(data);
        let log = super::super::registry::tests::Log::default();
        let sink_log = log.clone();
        ui.registry = Gate::granted(Box::new(move || Ok(Box::new(SendRec { log: sink_log.clone(), behind: Arc::default() }))));
        let (tab, foreign, saved) = (stable_id("r1"), stable_id("a2"), stable_id("a3"));
        let name = |ui: &Ui, id: u64| ui.model.sessions.iter().find(|s| s.id == id).map(|s| s.name.clone()).unwrap_or_default();
        let found = |ui: &Ui, q: &str| ui.model.index.find(q).sessions.iter().map(|&(id, _)| id).collect::<Vec<_>>();
        assert_eq!((name(&ui, tab), name(&ui, foreign), name(&ui, saved)), ("pinned-1".into(), "pinned-8".into(), "title a3".into()));
        // The window's tab: its row, its head over the terminal and the search have the new name at once.
        ui.reselect(&mut cx, |s| s.session = Some(tab));
        ui.rename_conversation(Target::Session(tab), "Owner tab".into(), &mut cx);
        ui.rebuild(&mut cx);
        assert_eq!(name(&ui, tab), "Owner tab", "the tab's row, over the program's name it was started with");
        fn texts(node: &rustam_tree::Node, out: &mut Vec<String>) {
            if let rustam_tree::Kind::Leaf(rustam_tree::Leaf::Text(spec)) = &node.kind { out.push(spec.spans.iter().map(|s| s.text.as_str()).collect()); }
            for child in &node.children { texts(child, out); }
        }
        let mut shown = Vec::new();
        texts(&ui.root, &mut shown);
        assert!(shown.iter().any(|t| t.starts_with("Owner tab · ")), "the tab's head: {shown:?}");
        assert!(found(&ui, "Owner tab").contains(&tab), "the search");
        // A Claude Code running outside the window.
        assert!(told.borrow().is_empty(), "the tab's Claude Code says no socket: nothing is sent");
        ui.rename_conversation(Target::Session(foreign), "Owner foreign".into(), &mut cx);
        assert_eq!(name(&ui, foreign), "Owner foreign");
        assert_eq!(*told.borrow(), [(PathBuf::from("/run/test/cc-socks/2.sock"), PathBuf::from("/nonexistent/o-rename/claude/sessions"), 2, "Owner foreign".to_string())], "the running Claude Code is told its new name");
        // A saved conversation open in the reader: the reader's head.
        ui.run_act(Act::Read, Target::Session(saved), &mut cx);
        assert!(ui.reader_head().is_some(), "the saved conversation is open in the reader");
        ui.rename_conversation(Target::Session(saved), "Owner saved".into(), &mut cx);
        ui.rebuild(&mut cx);
        assert_eq!(name(&ui, saved), "Owner saved");
        let mut shown = Vec::new();
        texts(&ui.root, &mut shown);
        let head = shown.iter().position(|t| t == "Owner saved").unwrap_or_else(|| panic!("the reader's head: {shown:?}"));
        assert!(shown[head + 1].starts_with("title a3 · "), "the title beside the name in the reader's head: {shown:?}");
        assert!(found(&ui, "Owner saved").contains(&saved) && found(&ui, "title a3").contains(&saved), "found by the name and by the title");
        // The next load brings the same names from the registry; then the outside program renames itself (`/rename`).
        let at_rename = ui.data.as_ref().unwrap().world.session_named_at.clone();
        let reload = |lives: Vec<LiveSession>| { let mut l = made(lives); l.session_names = ui.data.as_ref().unwrap().session_names().clone(); l.session_named_at = at_rename.clone(); l };
        let later = { let mut s = started("a2", 2, "renamed-by-program"); s.name_since = Some(Utc::now().timestamp_millis() + 60_000); s };
        let (same, renamed) = (reload(vec![started("a1", 1, "pinned-1"), started("a2", 2, "pinned-8")]), reload(vec![started("a1", 1, "pinned-1"), later]));
        let data = ui.data.as_mut().unwrap();
        data.world.replace(same);
        let model = data.model_now();
        ui.apply_model(model, &mut cx);
        assert_eq!((name(&ui, tab), name(&ui, foreign), name(&ui, saved)), ("Owner tab".into(), "Owner foreign".into(), "Owner saved".into()), "the load keeps what the frame showed");
        let data = ui.data.as_mut().unwrap();
        data.world.replace(renamed);
        let model = data.model_now();
        ui.apply_model(model, &mut cx);
        assert_eq!(name(&ui, foreign), "renamed-by-program", "the program's own later name");
    }
    #[test]
    fn the_second_start_waits_for_the_first_session_and_is_not_lost() {
        let mut w = world(vec![]);
        let (mut ui, mut cx, requests, _, _state) = ui_with_state(&w, "cmd-two");
        ui.submit(request(vec![Command::OpenNew("/w/pinned".into()), Command::OpenResume("/w/plain".into(), "c-2".into()), Command::Select("/w/pinned".into())], None));
        ui.run_commands(&mut cx);
        assert_eq!(requests.borrow().len(), 1, "the second start waits while the first is unresolved");
        assert_eq!(ui.commands.len(), 2, "it and what follows it stay in the queue");
        ui.run_commands(&mut cx);
        assert_eq!((requests.borrow().len(), ui.commands.len()), (1, 2), "asking again changes nothing");
        news(&mut ui, &mut cx, &mut w, SessionEvent::Added("n1".into(), welcome("/w/pinned", None, None, Some(ProgramState::Running))));
        ui.run_commands(&mut cx);
        {
            let log = requests.borrow();
            assert_eq!(log.len(), 2);
            assert_eq!((log[1].project_dir.as_path(), log[1].resume.as_deref(), log[1].launch_name.as_str()), (Path::new("/w/plain"), Some("c-2"), "plain-1"));
        }
        assert!(ui.commands.is_empty(), "the select behind it ran at once: choosing does not wait for a start");
        assert_eq!(ui.state.selected_project, project_id(&ui, "/w/pinned"));
        assert!(ui.state.launching, "the second start is the one unresolved now");
        news(&mut ui, &mut cx, &mut w, SessionEvent::StartFailed(2));
        assert!(!ui.state.launching);
    }
    #[test]
    fn commands_before_the_first_load_run_after_it_in_order() {
        let w = world(vec![]);
        let (mut ui, mut cx, requests, _, _state) = ui_with_state(&w, "cmd-early");
        let ready = ui.model.clone();
        ui.model = Model::loading();
        ui.submit(request(vec![Command::OpenNew("/w/plain".into()), Command::Select("/w/pinned".into())], Some("tok")));
        ui.run_commands(&mut cx);
        assert!(requests.borrow().is_empty() && ui.commands.len() == 2, "no projects yet: everything waits");
        ui.session_news(Some(ready), Vec::new(), &mut cx);
        ui.run_commands(&mut cx);
        assert_eq!(requests.borrow().len(), 1);
        assert_eq!(requests.borrow()[0].project_dir, Path::new("/w/plain"), "the first command ran first");
        assert_eq!(ui.state.selected_project, project_id(&ui, "/w/pinned"), "the second ran after it");
        assert_eq!(ui.take_activation().as_deref(), Some("tok"));
        assert_eq!(ui.take_activation(), None, "a token is given to the window once");
    }
    #[test]
    fn wake_takes_requests_from_the_inbox() {
        let w = world(vec![]);
        let (mut ui, mut cx, _, _, _state) = ui_with_state(&w, "cmd-inbox");
        let inbox: crate::ui::Inbox = Rc::default();
        ui.set_inbox(inbox.clone());
        inbox.borrow_mut().push((request(vec![Command::Select("/w/plain".into())], Some("t1")), Default::default()));
        inbox.borrow_mut().push((request(Vec::new(), None), Default::default()));
        ui.wake(&mut cx);
        assert!(inbox.borrow().is_empty());
        assert_eq!(ui.state.selected_project, project_id(&ui, "/w/plain"));
        assert_eq!(ui.take_activation().as_deref(), Some("t1"), "a request without a token keeps the one that came");
    }

    // ---- the hub's config, the redo plugin ----
    fn config_with(font: &str, lines: i64, bin: &str, fullscreen: bool) -> rustam_data::store::projects::Config {
        rustam_data::store::projects::Config { font: font.into(), scrollback_lines: lines, claude_bin: bin.into(), claude_fullscreen: fullscreen, ..Default::default() }
    }
    #[test]
    fn the_request_carries_the_program_the_renderer_and_the_plugin_folder_when_it_exists() {
        let w = world(vec![]);
        let (mut ui, mut cx, requests, _, _state) = ui_with_state(&w, "cfg-launch");
        ui.settings = crate::ui::settings::Settings::from_config(&config_with("monospace 11", 100, "/opt/claude/bin/claude", true));
        let plugin = PathBuf::from("/data/rustam/mods/input-redo");
        let there = plugin.clone();
        ui.link.hooks.plugin = std::sync::Arc::new(move || Some(there.clone()));
        ui.run_script(crate::ui::ScriptAction::NewSession, &mut cx);
        // The start goes with the answer of its folder's trust, in the loop's pass.
        ui.take_trusts(&mut cx);
        {
            let log = requests.borrow();
            let r = &log[0];
            assert_eq!(r.program, ["/opt/claude/bin/claude".to_string()]);
            assert!(r.fullscreen);
            assert_eq!(r.plugin_dirs, [plugin]);
        }
    }
    #[test]
    fn the_program_of_the_settings_is_claude_code_under_any_file_name() {
        let w = world(vec![]);
        let (mut ui, mut cx, requests, trusted, _state) = ui_with_state(&w, "cfg-wrapper");
        ui.settings = crate::ui::settings::Settings::from_config(&config_with("monospace 11", 100, "/opt/x/cc-wrapper", true));
        ui.link.hooks.plugin = std::sync::Arc::new(|| Some(PathBuf::from("/p")));
        ui.run_script(crate::ui::ScriptAction::NewSession, &mut cx);
        ui.take_trusts(&mut cx);
        let log = requests.borrow();
        let r = &log[0];
        assert_eq!((r.program.as_slice(), r.claude, r.fullscreen), (["/opt/x/cc-wrapper".to_string()].as_slice(), true, true));
        assert_eq!(r.plugin_dirs, [PathBuf::from("/p")]);
        assert_eq!(trusted.lock().unwrap().len(), 1, "the folder is trusted for Claude Code");
        // a tab of that program resumes and takes the redo key like a `claude` tab
        assert!(super::super::launch::tab_runs_claude("/opt/x/cc-wrapper attach j", "/opt/x/cc-wrapper"));
        assert!(super::super::launch::tab_runs_claude("/usr/bin/claude", "/opt/x/cc-wrapper"), "a run outside the window: the name decides");
        assert!(!super::super::launch::tab_runs_claude("/opt/x/cc-wrapper2", "/opt/x/cc-wrapper") && !super::super::launch::tab_runs_claude("sh", "/opt/x/cc-wrapper"));
    }
    #[test]
    fn without_the_plugin_folder_the_request_has_none_and_the_default_program() {
        let w = world(vec![]);
        let (mut ui, mut cx, requests, _, _state) = ui_with_state(&w, "cfg-noplugin");
        ui.run_script(crate::ui::ScriptAction::NewSession, &mut cx);
        let log = requests.borrow();
        assert_eq!((log[0].program.as_slice(), log[0].fullscreen, log[0].plugin_dirs.is_empty()), (["claude".to_string()].as_slice(), false, true));
    }
    #[test]
    fn another_program_gets_neither_the_plugin_nor_the_renderer() {
        let w = world(vec![]);
        let (mut ui, mut cx, requests, _, _state) = ui_with_state(&w, "cfg-sh");
        ui.settings = crate::ui::settings::Settings::from_config(&config_with("monospace 11", 100, "claude", true));
        ui.link.hooks.plugin = std::sync::Arc::new(|| Some(PathBuf::from("/p")));
        let id = ui.model.projects[0].id;
        ui.begin_program(vec!["sh".into()], PathBuf::from("/w/pinned"), id, None, None, None, &mut cx);
        let log = requests.borrow();
        assert_eq!((log[0].fullscreen, log[0].plugin_dirs.is_empty()), (false, true));
    }
    #[test]
    fn a_node_takes_the_redo_key_only_for_a_claude_tab_and_an_existing_plugin() {
        let w = world(vec![]);
        let path = state_file("cfg-redo");
        let (mut store, _) = Store::open(path.clone());
        let tab = |session: &str, program: &str| Tab { session: session.into(), project: PathBuf::from("/w/pinned"), launch_name: session.into(), program: program.into(), claude_session_id: None, ..Tab::default() };
        store.put_tab(tab("c1", "claude")).unwrap();
        store.put_tab(tab("c2", "/opt/claude/bin/claude attach j")).unwrap();
        store.put_tab(tab("s1", "sh")).unwrap();
        let (mut ui, _, _) = ui_for(&w);
        ui.open_state(path.to_path_buf());
        ui.link.hooks.plugin = std::sync::Arc::new(|| Some(PathBuf::from("/p")));
        assert!(ui.redo_for("c1") && ui.redo_for("c2"));
        assert!(!ui.redo_for("s1") && !ui.redo_for("unknown"), "a shell and a session without a tab take no redo key");
        // Another window, whose plugin folder is not there: what was checked is checked again.
        ui.link.hooks.plugin = std::sync::Arc::new(|| None);
        ui.link.plugin_there = None;
        assert!(!ui.redo_for("c1"), "no plugin folder: no redo");
        // the keys of the input box go by the program alone, plugin or not (RU-130(1))
        assert!(ui.runs_claude("c1") && ui.runs_claude("c2"));
        assert!(!ui.runs_claude("s1") && !ui.runs_claude("unknown"), "a shell and a session without a tab have no input box");
    }
    /// Critic 1.12 (C2): a tab started by `rustam-ctl run … claude` has no tab record of the window, and its «Chat» button
    /// waited for the first message. The session's own word (its launcher's `--claude`, in its welcome) makes it a Claude
    /// Code tab from its start under any file name, and wins over the name; a session older than that word goes by the
    /// file name it tells.
    #[test]
    fn a_session_says_itself_whether_it_runs_claude_however_its_tab_was_opened() {
        let w = world(vec![]);
        let (mut ui, _, _) = ui_for(&w);
        let mut data = Data::for_paths(Paths { config: "/nonexistent/c".into(), cache: "/nonexistent/k".into(), claude: "/nonexistent/l".into() }, false, Arc::new(UiStats::default()));
        let said = |program: &str, claude: Option<bool>| Welcome { program_name: Some(program.into()), claude, ..welcome("/w/pinned", None, None, Some(ProgramState::Running)) };
        for (id, welcome) in [("ctl", said("cc-wrapper", Some(true))), ("named", said("claude", Some(false))), ("old", said("claude", None)), ("old-sh", said("sh", None))] {
            data.world.session_event(SessionEvent::Added(id.into(), welcome));
        }
        ui.data = Some(data);
        assert!(ui.runs_claude("ctl"), "the session's word, whatever the file is called");
        assert!(!ui.runs_claude("named"), "the session's word wins over the file name");
        assert!(ui.runs_claude("old") && !ui.runs_claude("old-sh"), "an older session: the file name it tells");
    }
    #[test]
    fn the_config_of_a_load_reaches_the_settings_once_and_its_error_a_toast_once() {
        let mut w = World::default();
        let with_error = |e: Option<&str>| { let mut l = loaded(vec![], None); l.config = config_with("Iosevka 13", 5, "claude", false); l.config.load_error = e.map(String::from); l };
        w.replace(with_error(Some("line 2: bad")));
        assert!(w.model(now()).note.is_none(), "the problem is no longer a note");
        assert_eq!(w.take_config_problem().as_deref(), Some("line 2: bad"), "the first load's problem is said");
        assert!(w.take_config_problem().is_none(), "once");
        let config = w.take_config().unwrap();
        assert_eq!(crate::ui::settings::Settings::from_config(&config).look.scrollback, 5);
        assert!(w.take_config().is_none(), "the same load is not taken twice");
        w.replace(with_error(Some("line 2: bad")));
        assert!(w.take_config_problem().is_none(), "the same problem again is not said again");
        w.replace(with_error(Some("line 3: worse")));
        w.replace(with_error(Some("line 3: worse")));
        assert_eq!(w.take_config_problem().as_deref(), Some("line 3: worse"), "a new one is said, and a repeat before the window took it does not lose it");
        w.replace(with_error(None));
        w.replace(with_error(Some("line 3: worse")));
        assert_eq!(w.take_config_problem().as_deref(), Some("line 3: worse"), "back after a good load: said again");
        w.replace(loaded(vec![], Some("bad json")));
        assert_eq!(w.model(now()).note.as_deref(), Some("Could not read the registry: bad json"));
        assert!(w.take_config().is_some());
    }

    // ---- W6-1a ----
    /// A4-01: the queue of `--open-new`/`--open-resume` goes on when the start it waited for ends before it came up.
    #[test]
    fn the_queue_of_starts_goes_on_when_the_first_session_ends_before_it_came_up() {
        let mut w = world(vec![]);
        let (mut ui, mut cx, requests, _, _) = ui_with_state(&w, "w61a-cmd-gone");
        ui.submit(request(vec![Command::OpenNew("/w/pinned".into()), Command::OpenResume("/w/plain".into(), "c-2".into())], None));
        ui.run_commands(&mut cx);
        assert_eq!((requests.borrow().len(), ui.commands.len()), (1, 1));
        news(&mut ui, &mut cx, &mut w, SessionEvent::Removed("n1".into(), None));
        ui.run_commands(&mut cx);
        assert_eq!((requests.borrow().len(), ui.commands.len()), (2, 0), "the second start went");
        news(&mut ui, &mut cx, &mut w, SessionEvent::ConnectFailed("n2".into(), "refused".into()));
        assert!(!ui.state.launching && !ui.link.is_waiting());
    }
    /// The client's events of connections reach the window (`take_events`); the copy of the data does not change.
    #[test]
    fn the_events_of_connections_reach_the_window_and_leave_the_copy_alone() {
        let root = crate::ui::test_dir::TestDir::new("data", "pump");
        let mut data = Data::for_paths(Paths { config: root.join("config"), cache: root.join("cache"), claude: root.join("claude") }, false, Arc::new(UiStats::default()));
        let events = [SessionEvent::ConnectFailed("a".into(), "refused".into()), SessionEvent::Disconnected { id: "a".into(), reason: "eof".into(), ending: false },
            SessionEvent::UnitsLost("bus".into()), SessionEvent::UnitsBack];
        for event in &events { data.inbox.borrow_mut().push_back(Inbound::Session(Box::new(event.clone()))); }
        assert!(data.pump().is_none(), "nothing in the copy changed");
        let taken = data.take_events();
        assert!(matches!(taken.as_slice(), [SessionEvent::ConnectFailed(..), SessionEvent::Disconnected { ending: false, .. }, SessionEvent::UnitsLost(_), SessionEvent::UnitsBack]), "{taken:?}");
    }
    /// The sessions' bus opens off the loop: when it cannot be reached, the note says so (as when the sessions could not
    /// be had at all) and the window gets the news to judge its tabs; a bus that opened changes nothing in the copy.
    #[test]
    fn a_sessions_bus_that_cannot_be_reached_is_the_note_and_reaches_the_window() {
        let root = crate::ui::test_dir::TestDir::new("data", "ready");
        let mut data = Data::for_paths(Paths { config: root.join("config"), cache: root.join("cache"), claude: root.join("claude") }, false, Arc::new(UiStats::default()));
        data.inbox.borrow_mut().push_back(Inbound::Session(Box::new(SessionEvent::UnitsReady(Ok(vec!["a".into()])))));
        assert!(data.pump().is_none(), "nothing in the copy changed");
        data.inbox.borrow_mut().push_back(Inbound::Session(Box::new(SessionEvent::UnitsReady(Err("no bus".into())))));
        assert!(data.pump().is_some(), "the note changed");
        assert_eq!(data.world.sessions_error.as_deref(), Some("rustam sessions are unavailable: no bus"));
        assert!(data.sessions().is_none());
        assert!(matches!(data.take_events().as_slice(), [SessionEvent::UnitsReady(Ok(_)), SessionEvent::UnitsReady(Err(_))]));
    }

    /// Owner 26.11 (p-perm): a session whose Claude Code waits for a permission is in `Model::permission` with the request
    /// in words, from the moment its OSC 7501 says `state=blocked:kind=permission` until its next state, whatever ended the
    /// prompt; each ask keeps the place it came at, so "Show" goes to the one that waits longest. A question, a program that
    /// ended or a session that went asks nothing.
    #[test]
    fn a_permission_prompt_is_an_ask_from_its_osc_until_the_next_state() {
        use rustam_proto::frame::Message;
        let change = |w: &mut World, id: &str, info: &mut SessionInfo, message: Message| {
            info.apply(&message);
            w.session_event(SessionEvent::Changed(id.into(), info.clone()));
        };
        let blocked = |kind: &str, msg: &str| Message::StreamStatus(StreamStatus { state: StreamState::Blocked, kind: Some(kind.into()), app: Some("claude-code".into()), msg: Some(msg.into()), ..working() });
        let mut w = world(vec![]);
        let start = welcome("/w/pinned", None, None, Some(ProgramState::Running));
        added(&mut w, "a", start.clone());
        added(&mut w, "b", start.clone());
        let (mut a, mut b) = (SessionInfo::from(&start), SessionInfo::from(&start));
        assert!(w.model(now()).permission.is_empty());
        change(&mut w, "a", &mut a, blocked("permission", "approve Bash: kill $(pgrep zzq)"));
        change(&mut w, "b", &mut b, blocked("permission", "approve Write: /etc/hosts"));
        let asks = w.model(now()).permission;
        assert_eq!(asks.get("a").map(|x| x.what.as_str()), Some("kill $(pgrep zzq)"), "a Bash request is its command");
        assert_eq!(asks.get("b").map(|x| x.what.as_str()), Some("Write: /etc/hosts"), "another tool is named");
        assert!(asks["a"].order < asks["b"].order, "the first to ask waits longest");
        // A new request of the same prompt keeps its place; the end of the prompt (allowed: working; refused or Esc: idle) ends the ask.
        change(&mut w, "a", &mut a, blocked("permission", "approve Bash: kill $(pgrep zzq2)"));
        let again = w.model(now()).permission;
        assert_eq!((again["a"].order, again["a"].what.as_str()), (asks["a"].order, "kill $(pgrep zzq2)"));
        change(&mut w, "a", &mut a, Message::StreamStatus(StreamStatus { state: StreamState::Idle, ..working() }));
        assert!(!w.model(now()).permission.contains_key("a"), "Esc or No: idle ends it");
        change(&mut w, "a", &mut a, blocked("permission", "approve Bash: ls"));
        assert!(w.model(now()).permission["a"].order > asks["b"].order, "a new ask is newer than the one that waits");
        change(&mut w, "a", &mut a, Message::StreamStatus(StreamStatus { state: StreamState::Working, ..working() }));
        assert!(!w.model(now()).permission.contains_key("a"), "allowed: working ends it");
        // A question is no permission; nor is a request of a program that ended; a session that went takes its ask along.
        change(&mut w, "a", &mut a, blocked("question", "which one?"));
        assert!(!w.model(now()).permission.contains_key("a"));
        change(&mut w, "b", &mut b, Message::ProgramState(ProgramState::Exited { code: Some(0), signal: None }));
        assert!(w.model(now()).permission.is_empty(), "an ended program asks nothing");
        change(&mut w, "a", &mut a, blocked("permission", "approve Bash: ls"));
        w.session_event(SessionEvent::Removed("a".into(), None));
        assert!(w.model(now()).permission.is_empty());
        // The words: one line, the "approve" of Claude Code's message left out, an empty one still says something.
        assert_eq!(permission_words("approve Bash: printf 'a\\nb'\n  | wc -l"), "printf 'a\\nb' | wc -l");
        assert_eq!(permission_words(""), "a tool");
    }
}
