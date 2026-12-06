mod activity;
mod agents;
mod cgroup;
mod conn;
mod core;
mod journal;
mod paste;
mod program;
mod pty;
mod rules;
mod rundir;
mod session;
mod snapshot;
#[cfg(test)]
mod snapshot_tests;

use calloop::{EventLoop, Interest, Mode, PostAction, RegistrationToken, generic::Generic, timer::{Timer, TimeoutAction}};
use core::{Action as CoreAction, Core};
use conn::Connections;
use rustam_proto::{Resize, Role, frame::Message, names::valid_id};
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, FromRawFd};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;

#[derive(Debug, PartialEq, Eq)]
struct Args {
    id: String,
    name: String,
    size: Resize,
    no_cgroup: bool,
    fg: String,
    bg: String,
    scrollback: usize,
    /// `--journal`: the socket the journal records go to; `None` — the user's journal (`journal::SYSTEM`).
    journal: Option<std::path::PathBuf>,
    /// `--claude`: the program is Claude Code (its launcher says so, whatever the file is called): the session takes
    /// the events of its plugin.
    claude: bool,
    /// `--claude-session`: the Claude Code conversation the program is started to continue (its launcher gives the very
    /// id it puts after `--resume`; a branch, `--fork-session`, is a new conversation and has none). The session says it
    /// from its start: Claude Code itself names its conversation only with its first event, a second or more later.
    claude_session: Option<String>,
    /// `--env-hex` (repeatable): variables for the program whose name or value is not UTF-8, which the unit's own
    /// environment cannot carry. The session's own environment is not changed.
    env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    /// `--env-file` (no value): more such variables are in the file `env` of the runtime directory, which the window
    /// wrote for this session alone (private, unlike a command line); `run` reads it and removes it. Given by the windows
    /// of older builds.
    env_file: bool,
    /// `--env-credential` (no value): more such variables are in the unit's credential `names::ENV_CREDENTIAL`, which
    /// systemd shows in `$CREDENTIALS_DIRECTORY` and removes with the unit; `run` reads it.
    env_credential: bool,
    /// `--view-limit <bytes>`: how far a view may fall behind the live stream before it is told `TooSlow`
    /// (`conn::MAX_PENDING` when not given; the window never gives it, the tests give a smaller one).
    view_limit: usize,
    command: Vec<String>,
}
/// The variables of the file `--env-file` names: one `hex(name)=hex(value)` line each. The error text never holds a
/// value.
fn parse_env_file(text: &str) -> Result<Vec<(std::ffi::OsString, std::ffi::OsString)>, String> {
    text.lines()
        .enumerate()
        .map(|(n, line)| {
            rustam_proto::names::parse_env_hex(line).map_err(|_| format!("line {} of the env file is not a valid hex(name)=hex(value)", n + 1))
        })
        .collect()
}
/// Reads the file `env` of the runtime directory and removes it: its values are the program's alone.
fn take_env_file(runtime: &Path) -> io::Result<Vec<(std::ffi::OsString, std::ffi::OsString)>> {
    let file = runtime.join(rustam_proto::names::ENV_FILE);
    let text = std::fs::read_to_string(&file)
        .map_err(|e| io::Error::new(e.kind(), format!("--env-file: cannot read {}: {e}", file.display())))?;
    std::fs::remove_file(&file)?;
    parse_env_file(&text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("--env-file: {e}")))
}
/// Reads the variables of the unit's credential (`--env-credential`) from `$CREDENTIALS_DIRECTORY`. The credential is the
/// unit's: systemd made it from the call that started the unit and removes it when the unit stops, so it is not removed
/// here. No folder or no credential is a failed start, not a program without its variables.
fn read_env_credential(credentials: Option<&std::ffi::OsStr>) -> io::Result<Vec<(std::ffi::OsString, std::ffi::OsString)>> {
    let folder = credentials.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "--env-credential: CREDENTIALS_DIRECTORY missing"))?;
    let file = Path::new(folder).join(rustam_proto::names::ENV_CREDENTIAL);
    let text = std::fs::read_to_string(&file)
        .map_err(|e| io::Error::new(e.kind(), format!("--env-credential: cannot read {}: {e}", file.display())))?;
    parse_env_file(&text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("--env-credential: {e}")))
}
fn parse_args(args: &[String]) -> Result<Args, String> {
    let split = args
        .iter()
        .position(|s| s == "--")
        .ok_or("missing -- before program")?;
    let command = args[split + 1..].to_vec();
    if command.is_empty() {
        return Err("missing program".into());
    }
    let mut id = None;
    let mut name = None;
    let mut cols = None;
    let mut rows = None;
    let mut cell_w = None;
    let mut cell_h = None;
    let mut no_cgroup = false;
    let mut fg = "cdd6f4".to_owned();
    let mut bg = "1e1e2e".to_owned();
    let mut scrollback = 10_000;
    let mut journal = None;
    let mut claude = false;
    let mut claude_session = None;
    let mut env = Vec::new();
    let mut env_file = false;
    let mut env_credential = false;
    let mut view_limit = conn::MAX_PENDING;
    let mut i = 0;
    while i < split {
        let key = args[i].as_str();
        if key == "--no-cgroup" {
            no_cgroup = true;
            i += 1;
            continue;
        }
        if key == "--claude" {
            claude = true;
            i += 1;
            continue;
        }
        if key == "--env-file" {
            env_file = true;
            i += 1;
            continue;
        }
        if key == "--env-credential" {
            env_credential = true;
            i += 1;
            continue;
        }
        let value = args
            .get(i + 1)
            .ok_or_else(|| format!("missing value for {key}"))?;
        match key {
            "--id" => id = Some(value.clone()),
            "--name" => name = Some(value.clone()),
            "--cols" => cols = Some(value.parse::<u16>().map_err(|_| "invalid cols")?),
            "--rows" => rows = Some(value.parse::<u16>().map_err(|_| "invalid rows")?),
            "--cell-w" => cell_w = Some(value.parse::<u16>().map_err(|_| "invalid cell-w")?),
            "--cell-h" => cell_h = Some(value.parse::<u16>().map_err(|_| "invalid cell-h")?),
            "--fg" | "--bg" => {
                if value.len() != 6 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(format!("invalid {key}"));
                }
                if key == "--fg" { fg = value.clone(); } else { bg = value.clone(); }
            }
            "--scrollback" => {
                scrollback = value.parse::<usize>().map_err(|_| "invalid scrollback")?;
            }
            "--journal" => journal = Some(value.into()),
            "--claude-session" => {
                if value.is_empty() { return Err("empty claude-session".into()); }
                claude_session = Some(value.clone());
            }
            "--view-limit" => {
                view_limit = value.parse::<usize>().ok().filter(|&n| n > 0).ok_or("invalid view-limit")?;
            }
            "--env-hex" => env.push(rustam_proto::names::parse_env_hex(value)?),
            _ => return Err(format!("unknown option: {key}")),
        }
        i += 2;
    }
    let id = id.ok_or("missing id")?;
    if !valid_id(&id) {
        return Err("invalid id".into());
    }
    let name = name.ok_or("missing name")?;
    if name.is_empty() {
        return Err("empty name".into());
    }
    let size = Resize {
        cols: cols.ok_or("missing cols")?,
        rows: rows.ok_or("missing rows")?,
        cell_w: cell_w.ok_or("missing cell-w")?,
        cell_h: cell_h.ok_or("missing cell-h")?,
    };
    if [size.cols, size.rows, size.cell_w, size.cell_h].contains(&0) {
        return Err("zero dimension".into());
    }
    // Only Claude Code has conversations: the id without `--claude` is a launcher's mistake, not a thing to keep.
    if claude_session.is_some() && !claude {
        return Err("--claude-session without --claude".into());
    }
    Ok(Args {
        id,
        name,
        size,
        no_cgroup,
        fg,
        bg,
        scrollback,
        journal,
        claude,
        claude_session,
        env,
        env_file,
        env_credential,
        view_limit,
        command,
    })
}

#[derive(Clone, Copy)]
enum Event {
    Listener,
    Pty,
    Pidfd,
    Job,
    Term,
    Peer(u64),
    Sync,
    /// The settle time of a text waiting for Claude Code's input box (`paste::Pastes`).
    Paste,
    /// The end of the grace period after SIGTERM to the group (`rules::Event::GraceExpired`).
    Grace,
    /// A process an observer asked to stop is gone (its pidfd became readable).
    Stopped(u32),
    /// The time to look again whether the program is at work (`activity::Activity::deadline`).
    Activity,
    /// The nearest time a closing connection runs out of the time it gets to take its queue (`conn::drain_round`).
    Drain,
}

/// How long the group gets to leave on SIGTERM before SIGKILL (the old hub's `GRACE`).
const GRACE: std::time::Duration = std::time::Duration::from_secs(3);

struct App {
    job: cgroup::Job,
    pty: pty::Pty,
    program: program::Program,
    conns: Connections,
    session: session::Session,
    core: Core,
    journal: journal::Journal,
    pending: Vec<Event>,
    pid_token: Option<RegistrationToken>,
    /// The processes of the job an observer asked to stop (`StopProcess`): their pidfds wait to be watched (`watch_stops`),
    /// then their watches until each is gone (`Event::Stopped`), when the observers get a fresh list.
    stops: Vec<(u32, std::os::fd::OwnedFd)>,
    stop_tokens: std::collections::HashMap<u32, RegistrationToken>,
    pty_token: Option<RegistrationToken>,
    sync_token: Option<RegistrationToken>,
    sync_deadline: Option<std::time::Instant>,
    /// Texts for the input box: their owner, and the one-shot timer of the nearest settle time.
    pastes: paste::Pastes,
    paste_token: Option<RegistrationToken>,
    paste_deadline: Option<std::time::Instant>,
    /// The end of a grace period `TermAll` has asked for and `grace_timer` has not yet armed.
    grace_due: Option<std::time::Instant>,
    /// The one-shot timer of the nearest term of a closing connection that does not progress, and the time it is armed
    /// for (`drain_timer`).
    drain_token: Option<RegistrationToken>,
    drain_deadline: Option<std::time::Instant>,
    /// The one-shot timer of the program's activity deadline, and the time it is armed for (`activity_timer`).
    activity_token: Option<RegistrationToken>,
    activity_deadline: Option<std::time::Instant>,
    clipboard_loads: std::collections::VecDeque<core::ClipboardFormatter>,
    term: File,
    /// The end is decided (`finish`): nothing new is started, every connection writes out its queue and closes.
    ended: bool,
    /// The process exits now, whatever is still queued: SIGTERM, after or without an end.
    done: bool,
    to_remove: Vec<RegistrationToken>,
}

fn register<'l, F: AsFd + 'l>(
    handle: &calloop::LoopHandle<'l, App>,
    file: F,
    interest: Interest,
    event: Event,
) -> io::Result<RegistrationToken> {
    handle
        .insert_source(
            Generic::new(file, interest, Mode::Edge),
            move |_, _, app| {
                app.pending.push(event);
                Ok(PostAction::Continue)
            },
        )
        .map_err(|e| io::Error::other(format!("calloop: {}", e.error)))
}

impl App {
    fn send(&mut self, id: u64, message: Message) {
        let mut told_too_slow = false;
        let keep = self.conns.peers.get_mut(&id).is_some_and(|conn| {
            let was_closing = conn.closing;
            let keep = conn.enqueue(message).unwrap_or(false);
            // `enqueue` begins to close a connection only when it queues `TooSlow`.
            told_too_slow = !was_closing && conn.closing;
            keep
        });
        if told_too_slow {
            // The moment a client fell behind is the session's to tell: the client learns it only at the end of its
            // queue.
            self.journal.record("too-slow", "A client fell behind the live stream by more than the limit", &[]);
        }
        if !keep {
            self.disconnect(id);
        }
    }
    fn disconnect(&mut self, id: u64) {
        if let Some(conn) = self.conns.peers.remove(&id)
            && let Some(token) = conn.token
        {
            self.handle_remove(token);
        }
        // A text that waited for the box on this connection's behalf goes with it; `paste_timer` re-arms after the round.
        self.pastes.asker_gone(id);
        if self.session.view == Some(id) {
            self.session.disconnected(id);
            self.focus_changed(false);
            // A program waiting for a clipboard answer gets an empty one instead of waiting forever.
            for formatter in std::mem::take(&mut self.clipboard_loads) {
                let _ = self.pty.queue(formatter("").into_bytes());
            }
            let _ = self.session.apply(rules::Event::ViewDisconnected);
        }
    }
    fn handle_remove(&mut self, token: RegistrationToken) {
        // Tokens are removed after dispatch in run(), where the loop handle is available.
        self.to_remove.push(token);
    }
    fn audience(&self) -> Vec<u64> {
        self.conns
            .peers
            .iter()
            .filter_map(|(&id, conn)| {
                matches!(conn.role, Some(Role::Observer | Role::View)).then_some(id)
            })
            .collect()
    }
    fn broadcast_closing(&mut self) {
        for id in self.audience() {
            self.send(id, Message::Closing);
        }
    }
    /// A change of the agent set: journal lines, and the new set to every observer.
    fn publish(&mut self, update: session::Update) {
        for note in update.notes {
            self.journal.record(note.event, note.message, &note.fields);
        }
        if let Some(agents) = update.agents {
            for id in self.observers() {
                self.send(id, Message::Agents(agents.clone()));
            }
        }
        if let Some(id) = update.claude_session {
            for peer in self.observers() {
                self.send(peer, Message::ClaudeSession(rustam_proto::ClaudeSession { id: id.clone() }));
            }
        }
    }
    fn focus_changed(&mut self, focused: bool) {
        if self.core.focus_reporting() {
            let _ = self.pty.queue(if focused { b"\x1b[I" } else { b"\x1b[O" }.to_vec());
        }
    }
    fn core_actions(&mut self, actions: Vec<CoreAction>) -> io::Result<()> {
        for action in actions {
            match action {
                CoreAction::Pty(bytes) => self.pty.queue(bytes)?,
                CoreAction::Status { status, previous } => {
                    if previous == Some(rustam_proto::osc7501::StreamState::Working)
                        && matches!(status.state, rustam_proto::osc7501::StreamState::Idle | rustam_proto::osc7501::StreamState::Done) {
                        let update = self.session.on_turn_ended(false);
                        self.publish(update);
                    }
                    if core::state_changed(previous.as_ref(), &status) {
                        self.journal.record("stream", "Stream status changed", &[("RUSTAM_STREAM", format!("{:?}", status.state))]);
                    }
                    for id in self.observers() { self.send(id, Message::StreamStatus(status.clone())); }
                }
                CoreAction::Title(title) => {
                    for id in self.observers() { self.send(id, Message::Title(rustam_proto::Title { title: title.clone() })); }
                }
                CoreAction::Bell => for id in self.observers() { self.send(id, Message::Bell); },
                CoreAction::ClipboardStore { target, data } => {
                    if let Some(id) = self.session.view { self.send(id, Message::ClipboardStore(rustam_proto::ClipboardStore { target, data })); }
                }
                CoreAction::ClipboardLoad { target, formatter } => {
                    if let Some(id) = self.session.view {
                        self.clipboard_loads.push_back(formatter);
                        self.send(id, Message::ClipboardRequest(rustam_proto::ClipboardRequest { target }));
                    } else { self.pty.queue(formatter("").into_bytes())?; }
                }
                CoreAction::Reset => {
                    self.journal.record("core-reset", "Terminal core reset after panic", &[]);
                    if let Err(e) = self.program.winch() && e.raw_os_error() != Some(libc::ESRCH) { return Err(e); }
                    for id in self.audience() { self.send(id, Message::CoreReset); }
                }
            }
        }
        Ok(())
    }
    fn sync_timer(&mut self, handle: &calloop::LoopHandle<'_, App>) -> io::Result<()> {
        let deadline = self.core.sync_deadline();
        if deadline == self.sync_deadline { return Ok(()); }
        if let Some(token) = self.sync_token.take() { handle.remove(token); }
        self.sync_deadline = deadline;
        if let Some(deadline) = deadline {
            self.sync_token = Some(handle.insert_source(Timer::from_deadline(deadline), |_, _, app| {
                app.pending.push(Event::Sync);
                TimeoutAction::Drop
            }).map_err(|e| io::Error::other(format!("calloop: {}", e.error)))?);
        }
        Ok(())
    }
    /// The timer follows the activity's deadline; run after every round of events. Output only moves the deadline
    /// later, so a timer armed for an earlier time stays (no new timer per chunk of a stream): its event looks, and
    /// this arms the next one.
    fn activity_timer(&mut self, handle: &calloop::LoopHandle<'_, App>) -> io::Result<()> {
        let deadline = self.session.activity.deadline();
        match (self.activity_deadline, deadline) {
            (Some(armed), Some(next)) if armed <= next => return Ok(()),
            (None, None) => return Ok(()),
            _ => (),
        }
        if let Some(token) = self.activity_token.take() { handle.remove(token); }
        self.activity_deadline = deadline;
        if let Some(deadline) = deadline {
            self.activity_token = Some(handle.insert_source(Timer::from_deadline(deadline), |_, _, app| {
                app.pending.push(Event::Activity);
                TimeoutAction::Drop
            }).map_err(|e| io::Error::other(format!("calloop: {}", e.error)))?);
        }
        Ok(())
    }
    /// What the output, input or deadline just taken changed of the program's activity goes to every observer. A shell's
    /// terminal that went back to the shell from a command ends what that command told of itself (hour-crit-05 B3: a
    /// `claude` run by hand in the shell and left): the core's stream status is cleared, and the observers hear it.
    fn activity_news(&mut self) -> io::Result<()> {
        let held = self.session.activity.holds();
        let (master, shell) = (&self.pty.master, self.program.child.id());
        let job = &self.job;
        // The processes a command of the shell may be: the job's, or the machine's when the session follows no job.
        let procs = || if job.path.is_some() { job.procs().unwrap_or_default() } else { activity::all_pids() };
        let change = self.session.activity.news(std::time::Instant::now(), || activity::holder(master, shell, procs));
        if held && !self.session.activity.holds() && let Some(action) = self.core.clear_status() { self.core_actions(vec![action])?; }
        self.tell_activity(change);
        Ok(())
    }
    /// The owner's input (or a paste asked of the session) goes to the program now: the activity hears it, with who reads
    /// the terminal as it goes (a command read key by key answers it).
    fn activity_input(&mut self, bytes: &[u8]) {
        let reader = self.session.activity.reader(&self.pty.master, self.program.child.id());
        self.session.activity.input(bytes, std::time::Instant::now(), reader);
    }
    /// A change of the program's activity goes to every observer.
    fn tell_activity(&mut self, change: Option<rustam_proto::Activity>) {
        let Some(activity) = change else { return };
        for id in self.observers() { self.send(id, Message::Activity(activity.clone())); }
    }
    /// The timer follows the nearest settle time of the waiting texts; run after every round of events.
    fn paste_timer(&mut self, handle: &calloop::LoopHandle<'_, App>) -> io::Result<()> {
        let deadline = self.pastes.deadline();
        if deadline == self.paste_deadline { return Ok(()); }
        if let Some(token) = self.paste_token.take() { handle.remove(token); }
        self.paste_deadline = deadline;
        if let Some(deadline) = deadline {
            self.paste_token = Some(handle.insert_source(Timer::from_deadline(deadline), |_, _, app| {
                app.pending.push(Event::Paste);
                TimeoutAction::Drop
            }).map_err(|e| io::Error::other(format!("calloop: {}", e.error)))?);
        }
        Ok(())
    }
    /// Arms the one-shot grace timer asked for by `TermAll`; run after every round of events.
    fn grace_timer(&mut self, handle: &calloop::LoopHandle<'_, App>) -> io::Result<()> {
        if let Some(deadline) = self.grace_due.take() {
            handle.insert_source(Timer::from_deadline(deadline), |_, _, app| {
                app.pending.push(Event::Grace);
                TimeoutAction::Drop
            }).map_err(|e| io::Error::other(format!("calloop: {}", e.error)))?;
        }
        Ok(())
    }
    /// The timer follows the nearest term among the closing connections that have bytes queued; run after every round
    /// of events. A term only moves later (progress), so a timer that is armed for an earlier time stays: its event
    /// runs the rule and this arms the next one.
    fn drain_timer(&mut self, handle: &calloop::LoopHandle<'_, App>) -> io::Result<()> {
        let nearest = conn::nearest_term(conn::DRAIN, &self.conns.waiting());
        match (self.drain_deadline, nearest) {
            (Some(armed), Some(near)) if armed <= near => return Ok(()),
            (None, None) => return Ok(()),
            _ => (),
        }
        if let Some(token) = self.drain_token.take() { handle.remove(token); }
        self.drain_deadline = nearest;
        if let Some(deadline) = nearest {
            self.drain_token = Some(handle.insert_source(Timer::from_deadline(deadline), |_, _, app| {
                app.pending.push(Event::Drain);
                TimeoutAction::Drop
            }).map_err(|e| io::Error::other(format!("calloop: {}", e.error)))?);
        }
        Ok(())
    }
    /// What the owner of the texts asked for: the bytes to the program, each answer to its asker while connected.
    fn paste_step(&mut self, step: paste::Step) -> io::Result<()> {
        let tell_view = step.tells_view(self.session.view);
        // A paste asked of the session (`rustam-ctl paste`) is input as the owner's typing is: its echo is not work.
        self.activity_input(&step.bytes);
        self.pty.queue(step.bytes)?;
        if let Some(view) = self.session.view.filter(|_| tell_view) { self.send(view, Message::TextPasted); }
        for (id, answer) in step.answers {
            if self.conns.peers.contains_key(&id) { self.send(id, Message::Pasted(answer)); }
        }
        Ok(())
    }
    fn execute(&mut self, actions: Vec<rules::Action>, requester: Option<u64>) -> io::Result<()> {
        for action in actions {
            if self.ended {
                break;
            }
            match action {
                rules::Action::Hangup => {
                    if let Err(e) = self.program.hangup()
                        && e.raw_os_error() != Some(libc::ESRCH)
                    {
                        return Err(e);
                    }
                }
                rules::Action::TermAll => {
                    if self.job.path.is_some() {
                        self.job.term_all()?;
                    } else if let Err(e) = self.program.terminate()
                        && e.raw_os_error() != Some(libc::ESRCH)
                    {
                        return Err(e);
                    }
                    // The grace period is one event, armed by `grace_timer` after this round.
                    self.grace_due = Some(std::time::Instant::now() + GRACE);
                }
                rules::Action::KillAll => {
                    self.job.kill_all()?;
                    // Without a cgroup the program is the whole job.
                    if self.job.path.is_none()
                        && let Err(e) = self.program.kill()
                        && e.raw_os_error() != Some(libc::ESRCH)
                    {
                        return Err(e);
                    }
                }
                rules::Action::StateChanged(state) => {
                    self.journal.record(
                        "state",
                        "Program state changed",
                        // JSON, the same form the socket carries: the window reads this record for the card of a dead session.
                        &[("RUSTAM_STATE", serde_json::to_string(&state).unwrap_or_default())],
                    );
                    let audience = self.audience();
                    for id in &audience {
                        self.send(*id, Message::ProgramState(state.clone()));
                    }
                    if let Some(id) = requester
                        && !audience.contains(&id)
                    {
                        self.send(id, Message::ProgramState(state));
                    }
                }
                rules::Action::Reply => {
                    if let Some(id) = requester {
                        self.send(id, Message::ProgramState(self.session.state.clone()));
                    }
                }
                rules::Action::SnapshotAndClose(reason) => {
                    // Welcome and SnapshotEnd have already been queued by Session::hello.
                    self.finish(reason);
                }
                rules::Action::Close(reason) => self.finish(reason),
            }
        }
        Ok(())
    }
    /// The end is decided: its record, `Closing` to every view and observer, and every connection is closing — it
    /// goes once its queue has been written (`Event::Peer`), or at once when the queue is empty or the peer is gone.
    /// The process exits when no connection is left (`exits`); SIGTERM does not wait for the queues.
    fn finish(&mut self, reason: rules::EndReason) {
        let mut fields = vec![("RUSTAM_REASON", reason.as_str().to_owned())];
        // The last screen belongs to the record of the end: the card of an ended session is built from it. The
        // core is the owner of the screen; a panic of the term gives no screen (the actions of its recovery are
        // moot, the session is ending).
        let mut moot = self.core.end_sync();
        let screen = self.core.screen(&mut moot);
        if !screen.is_empty()
            && screen.len() <= rustam_proto::MAX_SCREEN_FIELD
            && let Ok(text) = String::from_utf8(screen)
        {
            let size = self.core.size();
            fields.push(("RUSTAM_SCREEN", text));
            fields.push(("RUSTAM_SCREEN_SIZE", format!("{}x{}", size.cols, size.rows)));
        }
        self.journal.record("end", "Session ended", &fields);
        self.broadcast_closing();
        self.ended = true;
        // Each queue is written out while its client takes bytes: one that takes none for `DRAIN` is left, and only it
        // (`Event::Drain`); the process exits when no connection is left.
        let ids: Vec<u64> = self.conns.peers.keys().copied().collect();
        for id in ids {
            if let Some(conn) = self.conns.peers.get_mut(&id) {
                conn.begin_closing();
                if conn.flush().is_err() || conn.queued_empty() {
                    self.disconnect(id);
                }
            }
        }
        if reason == rules::EndReason::Sigterm {
            self.done = true;
        }
    }
    /// Whether the loop in `run` ends: at once on SIGTERM, otherwise after the end once every queue is written.
    fn exits(&self) -> bool {
        self.done || (self.ended && self.conns.peers.is_empty())
    }
    fn handle_message(&mut self, id: u64, message: Message) -> io::Result<()> {
        let role = self.conns.peers.get(&id).and_then(|conn| conn.role);
        if role.is_none() {
            let Message::Hello(hello) = message else {
                self.disconnect(id);
                return Ok(());
            };
            if Message::Hello(hello.clone()).first_role().is_none() {
                self.disconnect(id);
                return Ok(());
            }
            let refusal = if hello.role == Role::View {
                let peer = self.conns.peers.get(&id).and_then(|conn| conn.peer_pid());
                session::refusal(peer, &self.job.procs().unwrap_or_default())
            } else {
                None
            };
            let result = match self.session.hello(id, &hello, &mut self.pty, &mut self.core, refusal) {
                Ok(v) => v,
                Err(_) => {
                    self.disconnect(id);
                    return Ok(());
                }
            };
            if let Some(conn) = self.conns.peers.get_mut(&id) {
                conn.role = Some(result.role);
            }
            // The pty and the core followed the view's size inside Session::hello (a refused view never does).
            self.core_actions(result.core_actions)?;
            for (target, msg) in result.outgoing {
                self.send(target, msg);
            }
            if let Some(old) = result.evict
                && let Some(conn) = self.conns.peers.get_mut(&old)
            {
                conn.begin_closing();
                if conn.flush().is_err() || conn.queued_empty() {
                    self.disconnect(old);
                }
            }
            if result.role == Role::View {
                self.core.set_colors(hello.colors);
                self.focus_changed(hello.focused);
                let actions = self.session.apply(rules::Event::ViewConnected);
                self.execute(actions, None)?;
            }
            return Ok(());
        }
        let role = role.unwrap();
        if matches!(message, Message::Hello(_)) || !message.allowed_from(role) {
            self.disconnect(id);
            return Ok(());
        }
        match message {
            Message::Input(bytes) if self.session.view == Some(id) => {
                self.activity_input(&bytes);
                self.pty.queue(bytes)?;
            }
            Message::Resize(size) if self.session.view == Some(id) => {
                // The pty refuses a zero size or a pixel size past u16, as at Hello: that is this view's error, and
                // the core never sees such a size.
                if self.pty.resize(size.clone()).is_err() {
                    self.disconnect(id);
                    return Ok(());
                }
                let actions = self.core.resize(size);
                self.core_actions(actions)?;
            }
            Message::Focus(focus) if self.session.view == Some(id) => {
                self.session.on_focus(focus.clone());
                self.focus_changed(focus.focused);
            }
            Message::Colors(colors) if self.session.view == Some(id) => {
                self.core.set_colors(colors.colors.clone());
                self.session.on_colors(colors.colors);
            }
            Message::Bye => self.disconnect(id),
            Message::WhoIsAlive => self.send_alive()?,
            Message::StopProcess(stop) => self.stop_process(stop.pid)?,
            Message::End(end) => {
                let all = end.mode == rustam_proto::EndMode::All;
                let actions = self.session.on_end(end);
                self.execute(actions, Some(id))?;
                if all && !self.ended {
                    let actions = self
                        .session
                        .apply(rules::Event::JobPopulation(self.job.populated()?));
                    self.execute(actions, None)?;
                }
            }
            Message::Remove => {
                let actions = self.session.on_remove();
                self.execute(actions, Some(id))?;
            }
            Message::HookEvent(event) => {
                // The sender waits for the answer, so its pid is alive and its parent can be read now.
                let sender = self.conns.peers.get(&id).and_then(|conn| conn.peer_pid());
                let outcome = self.session.on_hook_event(sender, event, session::parent_of_pid);
                self.publish(outcome.update);
                self.send(id, outcome.reply);
            }
            // From the view or any observer: the view keeps its screen, the session decides from its own.
            Message::Paste(paste) => {
                let exited = self.session.rules.exit.is_some();
                let mut actions = Vec::new();
                let step = self.pastes.ask(id, paste, &mut self.core, &mut actions, exited, std::time::Instant::now());
                self.core_actions(actions)?;
                self.paste_step(step)?;
            }
            Message::ClipboardData(data) if self.session.view == Some(id) => {
                if let Some(formatter) = self.clipboard_loads.pop_front() {
                    let bytes = formatter(&String::from_utf8_lossy(&data)).into_bytes();
                    self.activity_input(&bytes);
                    self.pty.queue(bytes)?;
                }
            }
            _ => (),
        }
        Ok(())
    }
    /// The list of the job's processes to every observer (the answer to `WhoIsAlive`, and the news after a stop).
    fn send_alive(&mut self) -> io::Result<()> {
        let alive = self.session.on_who_is_alive(&self.job)?;
        if let Ok(json) = serde_json::to_string(&alive) {
            self.journal
                .record("alive", "Session process list", &[("RUSTAM_ALIVE", json)]);
        }
        for peer in self.observers() {
            self.send(peer, Message::Alive(alive.clone()));
        }
        Ok(())
    }
    /// SIGTERM to one process of the job, through a pidfd opened now (a number reused by another process is never
    /// signalled). Its pidfd is watched (`watch_stops`), and the observers get a fresh list when it is gone; a pid that is
    /// not in the job, or already gone, gets the fresh list at once.
    fn stop_process(&mut self, pid: u32) -> io::Result<()> {
        let fd = self.job.procs()?.contains(&pid)
            .then(|| rustix::process::Pid::from_raw(pid as i32)).flatten()
            .and_then(|p| rustix::process::pidfd_open(p, rustix::process::PidfdFlags::empty()).ok());
        let Some(fd) = fd else { return self.send_alive() };
        match rustix::process::pidfd_send_signal(&fd, rustix::process::Signal::TERM) {
            Ok(()) if !self.stop_tokens.contains_key(&pid) => self.stops.push((pid, fd)),
            Ok(()) => (),
            Err(rustix::io::Errno::SRCH) => return self.send_alive(),
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }
    /// The pidfds of the processes asked to stop, watched from now on.
    fn watch_stops(&mut self, handle: &calloop::LoopHandle<'_, App>) -> io::Result<()> {
        for (pid, fd) in std::mem::take(&mut self.stops) {
            let token = register(handle, fd, Interest::READ, Event::Stopped(pid))?;
            self.stop_tokens.insert(pid, token);
        }
        Ok(())
    }
    fn observers(&self) -> Vec<u64> {
        self.conns
            .peers
            .iter()
            .filter_map(|(&id, conn)| (conn.role == Some(Role::Observer)).then_some(id))
            .collect()
    }
    fn process(&mut self, event: Event, handle: &calloop::LoopHandle<'_, App>) -> io::Result<()> {
        match event {
            Event::Listener => {
                let ids = self.conns.accept();
                for id in ids {
                    if self.ended {
                        // An ended session serves no one new: the client sees the socket close.
                        self.conns.peers.remove(&id);
                        continue;
                    }
                    // A client whose connection cannot be watched is dropped; the session and the others go on.
                    let token = match self.conns.peers.get(&id).map(|conn| conn.stream.try_clone()) {
                        Some(Ok(stream)) => register(handle, stream, Interest::BOTH, Event::Peer(id)),
                        Some(Err(e)) => Err(e),
                        None => continue,
                    };
                    match (token, self.conns.peers.get_mut(&id)) {
                        (Ok(token), Some(conn)) => conn.token = Some(token),
                        (Ok(token), None) => handle.remove(token),
                        (Err(e), _) => {
                            eprintln!("rustam-session: a connection was dropped: {e}");
                            self.conns.peers.remove(&id);
                        }
                    }
                }
            }
            Event::Pty => {
                let mut chunks = Vec::new();
                let open = self
                    .pty
                    .read_available(|bytes| chunks.push(bytes.to_vec()))?;
                let wrote = !chunks.is_empty();
                // Who reads the terminal, once per read: a shell's own output in its line editor (its prompt, line
                // editing) is not work, a command's is (`activity::Reader`).
                let reader = if wrote { self.session.activity.reader(&self.pty.master, self.program.child.id()) } else { activity::Reader::Lines };
                for chunk in chunks {
                    self.session.activity.output(&chunk, std::time::Instant::now(), reader);
                    let (actions, output) = self.session.on_pty_bytes(&mut self.core, &chunk);
                    self.core_actions(actions)?;
                    if let Some((id, msg)) = output {
                        self.send(id, msg);
                    }
                }
                if wrote { self.activity_news()?; }
                let mut actions = Vec::new();
                self.pastes.screen_changed(&mut self.core, &mut actions, std::time::Instant::now());
                self.core_actions(actions)?;
                self.sync_timer(handle)?;
                self.pty.flush()?;
                if !open && let Some(token) = self.pty_token.take() {
                    handle.remove(token);
                }
            }
            Event::Pidfd => {
                if let Some(status) = self.program.reap()? {
                    // The end of the program is kept in the journal: its exit code, or the signal that ended it. A kill from
                    // outside leaves no other trace (no output, no record of the kernel), and the state the window gets
                    // ("processes left") does not carry it.
                    let (message, fields) = exit_record(self.program.child.id(), status.code(), status.signal(), status.core_dumped());
                    self.journal.record("exit", &message, &fields);
                    self.process(Event::Pty, handle)?;
                    if let Some(token) = self.pid_token.take() {
                        handle.remove(token);
                    }
                    let actions = self.session.apply(rules::Event::ProgramExit {
                        code: status.code(),
                        signal: status.signal(),
                        job_empty: !self.job.populated()?,
                    });
                    self.execute(actions, None)?;
                    let update = self.session.on_program_exit();
                    self.publish(update);
                    let change = self.session.activity.ended();
                    self.tell_activity(change);
                    let step = self.pastes.program_exited();
                    self.paste_step(step)?;
                }
            }
            Event::Activity => {
                self.activity_token = None;
                self.activity_deadline = None;
                self.session.activity.due(std::time::Instant::now());
                self.activity_news()?;
            }
            Event::Stopped(pid) => {
                if let Some(token) = self.stop_tokens.remove(&pid) { self.to_remove.push(token); }
                self.send_alive()?;
            }
            Event::Job => {
                self.job.drain_events()?;
                let actions = self
                    .session
                    .apply(rules::Event::JobPopulation(self.job.populated()?));
                self.execute(actions, None)?;
            }
            Event::Term => {
                if self.ended {
                    // Stopped while writing out the queues after the end: the end is recorded, exit now.
                    self.done = true;
                } else {
                    let actions = self.session.apply(rules::Event::Sigterm);
                    self.execute(actions, None)?;
                }
            }
            Event::Sync => {
                self.sync_token = None;
                self.sync_deadline = None;
                let mut actions = self.core.expire_sync();
                // The end of a synchronized block shows what the block held back.
                self.pastes.screen_changed(&mut self.core, &mut actions, std::time::Instant::now());
                self.core_actions(actions)?;
                self.sync_timer(handle)?;
            }
            Event::Grace => {
                let actions = self.session.apply(rules::Event::GraceExpired);
                self.execute(actions, None)?;
            }
            Event::Drain => {
                // The end is recorded in `finish`. A closing client that took no byte for `DRAIN` is left; the others
                // go on, and `drain_timer` arms the next term after this round.
                self.drain_token = None;
                self.drain_deadline = None;
                let round = conn::drain_round(std::time::Instant::now(), conn::DRAIN, &self.conns.waiting());
                for id in round.dropped {
                    self.disconnect(id);
                }
            }
            Event::Paste => {
                self.paste_token = None;
                self.paste_deadline = None;
                let mut actions = Vec::new();
                let step = self.pastes.serve(&mut self.core, &mut actions, std::time::Instant::now());
                self.core_actions(actions)?;
                self.paste_step(step)?;
            }
            Event::Peer(id) => {
                let (messages, open) = match self.conns.peers.get_mut(&id) {
                    Some(conn) => {
                        if conn.flush().is_err() {
                            self.disconnect(id);
                            return Ok(());
                        }
                        if conn.closing {
                            if conn.queued_empty() {
                                self.disconnect(id);
                            }
                            return Ok(());
                        }
                        match conn.read_messages() {
                            Ok(read) => read,
                            Err(_) => {
                                self.disconnect(id);
                                return Ok(());
                            }
                        }
                    }
                    None => return Ok(()),
                };
                for message in messages {
                    if self.conns.peers.contains_key(&id) {
                        self.handle_message(id, message)?;
                    }
                }
                // The peer closed its end: what it asked before that has been done above.
                if !open && self.conns.peers.contains_key(&id) {
                    self.disconnect(id);
                }
            }
        }
        Ok(())
    }
}

fn term_fd() -> io::Result<File> {
    // SAFETY: sigset_t is zero-initialized and passed only to signal mask and signalfd syscalls.
    let mut set = unsafe { std::mem::zeroed::<libc::sigset_t>() };
    // SAFETY: set is valid; SIGTERM is blocked before the child is spawned.
    let rc = unsafe {
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut())
    };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc));
    }
    // SAFETY: signalfd reads the initialized signal set and returns a new descriptor.
    let fd = unsafe { libc::signalfd(-1, &set, libc::SFD_NONBLOCK | libc::SFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: signalfd returned a uniquely owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}
fn notify_ready() -> io::Result<()> {
    let Some(address) = std::env::var_os("NOTIFY_SOCKET") else {
        return Ok(());
    };
    let socket = UnixDatagram::unbound()?;
    let raw = address.to_string_lossy();
    if let Some(name) = raw.strip_prefix('@') {
        let addr = SocketAddr::from_abstract_name(name.as_bytes())?;
        socket.connect_addr(&addr)?;
        socket.send(b"READY=1")?;
    } else {
        socket.send_to(b"READY=1", Path::new(&address))?;
    }
    Ok(())
}
fn run(mut args: Args) -> io::Result<()> {
    let runtime = std::env::var_os("RUNTIME_DIRECTORY")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "RUNTIME_DIRECTORY missing"))?;
    if args.env_file {
        let taken = take_env_file(Path::new(&runtime))?;
        args.env.extend(taken);
    }
    if args.env_credential {
        let read = read_env_credential(std::env::var_os("CREDENTIALS_DIRECTORY").as_deref())?;
        args.env.extend(read);
    }
    let term = term_fd()?;
    let job = cgroup::Job::create(args.no_cgroup, &args.id)?;
    let pty = pty::Pty::open(args.size.clone())?;
    let program =
        program::Program::start(&args.command, &args.env, &pty.slave, &pty.master, job.path.as_deref())?;
    let runtime = if args.no_cgroup {
        rundir::RuntimeDir::make(Path::new(&runtime))?
    } else {
        rundir::RuntimeDir::given(Path::new(&runtime))
    };
    let conns = Connections::bind(runtime, args.view_limit)?;
    let cwd = std::env::current_dir()?.to_string_lossy().into_owned();
    let program_name = Path::new(&args.command[0])
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let to = args.journal.unwrap_or_else(|| journal::SYSTEM.into());
    let journal = journal::Journal::new(args.id.clone(), journal::To::Socket(to));
    journal.record(
        "start",
        "Session started",
        &[
            ("RUSTAM_PROGRAM", program_name.clone()),
            ("RUSTAM_PID", program.child.id().to_string()),
            ("RUSTAM_CWD", cwd.clone()),
            ("RUSTAM_LAUNCH_NAME", args.name.clone()),
        ],
    );
    // The conversation it continues is journaled as Claude Code's own word of it is (`Session::on_hook_event`): the
    // record of the session holds it whether or not the program lives to say it.
    if let Some(conversation) = &args.claude_session {
        journal.record("claude-session", "Claude Code session id", &[("RUSTAM_CLAUDE_SESSION", conversation.clone())]);
    }
    let core = Core::new(args.size, args.scrollback, args.fg, args.bg);
    let session = session::Session::new(args.id, program_name, cwd, program.child.id(), args.claude, args.claude_session);
    let mut app = App {
        job,
        pty,
        program,
        conns,
        session,
        core,
        journal,
        pending: Vec::new(),
        pid_token: None,
        stops: Vec::new(),
        stop_tokens: std::collections::HashMap::new(),
        pty_token: None,
        sync_token: None,
        sync_deadline: None,
        pastes: paste::Pastes::default(),
        paste_token: None,
        paste_deadline: None,
        grace_due: None,
        drain_token: None,
        drain_deadline: None,
        activity_token: None,
        activity_deadline: None,
        clipboard_loads: std::collections::VecDeque::new(),
        term,
        ended: false,
        done: false,
        to_remove: Vec::new(),
    };
    let mut event_loop = EventLoop::<App>::try_new().map_err(io::Error::other)?;
    let handle = event_loop.handle();
    register(
        &handle,
        app.conns.listener.try_clone()?,
        Interest::READ,
        Event::Listener,
    )?;
    app.pty_token = Some(register(
        &handle,
        app.pty.master.try_clone()?,
        Interest::BOTH,
        Event::Pty,
    )?);
    let pid_file = File::from(app.program.pidfd.try_clone()?);
    app.pid_token = Some(register(&handle, pid_file, Interest::READ, Event::Pidfd)?);
    if let Some(watch) = app.job.watch() {
        register(&handle, watch.try_clone()?, Interest::READ, Event::Job)?;
    }
    register(&handle, app.term.try_clone()?, Interest::READ, Event::Term)?;
    notify_ready()?;
    while !app.exits() {
        event_loop
            .dispatch(None, &mut app)
            .map_err(io::Error::other)?;
        for event in std::mem::take(&mut app.pending) {
            app.process(event, &handle)?;
        }
        app.paste_timer(&handle)?;
        app.watch_stops(&handle)?;
        app.grace_timer(&handle)?;
        app.drain_timer(&handle)?;
        app.activity_timer(&handle)?;
        for token in std::mem::take(&mut app.to_remove) {
            handle.remove(token);
        }
    }
    Ok(())
}
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(args.as_slice(), [only] if only == "--version" || only == "-V") {
        println!("{}", rustam_proto::build::Build::own().line("rustam-session"));
        return;
    }
    match parse_args(&args).map_err(io::Error::other).and_then(run) {
        Ok(()) => (),
        Err(e) => {
            eprintln!("rustam-session: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The live tests of the session process are integration tests (`tests/`): cargo builds this binary before them.

    /// A session the window starts has the 4 MiB slow-view limit; `--view-limit` gives another, never zero.
    #[test]
    fn the_view_limit_is_the_default_unless_given() {
        let with = |extra: &[&str]| -> Vec<String> {
            ["--id", "aaaaaaaaaaaa", "--name", "t", "--cols", "80", "--rows", "24", "--cell-w", "10", "--cell-h", "20"].iter()
                .chain(extra).chain(&["--", "sh"]).map(|s| s.to_string()).collect()
        };
        assert_eq!(parse_args(&with(&[])).unwrap().view_limit, conn::MAX_PENDING);
        assert_eq!(parse_args(&with(&["--view-limit", "524288"])).unwrap().view_limit, 524288);
        for bad in ["0", "x", "-1"] { assert!(parse_args(&with(&["--view-limit", bad])).is_err(), "{bad}"); }
    }

    #[test]
    fn env_file_key_and_lines() {
        use std::os::unix::ffi::OsStrExt;
        let base = ["--id", "aaaaaaaaaaaa", "--name", "t", "--cols", "80", "--rows", "24", "--cell-w", "10", "--cell-h", "20"];
        let with = |extra: &[&str]| -> Vec<String> {
            base.iter().chain(extra).chain(&["--", "sh"]).map(|s| s.to_string()).collect()
        };
        assert!(!parse_args(&with(&[])).unwrap().env_file);
        // The key takes no value: the next key still counts.
        let parsed = parse_args(&with(&["--env-file", "--claude"])).unwrap();
        assert!(parsed.env_file && parsed.claude && parsed.env.is_empty());
        assert!(!parse_args(&with(&[])).unwrap().env_credential);
        let parsed = parse_args(&with(&["--env-credential", "--claude"])).unwrap();
        assert!(parsed.env_credential && !parsed.env_file && parsed.claude && parsed.env.is_empty());
        // The conversation a Claude Code session continues; no other program has one.
        assert_eq!(parsed.claude_session, None);
        assert_eq!(parse_args(&with(&["--claude", "--claude-session", "c-1"])).unwrap().claude_session.as_deref(), Some("c-1"));
        assert!(parse_args(&with(&["--claude-session", "c-1"])).is_err(), "not without --claude");
        assert!(parse_args(&with(&["--claude", "--claude-session", ""])).is_err());
        let lines = parse_env_file("41ff=80\n42=\n").unwrap();
        assert_eq!((lines[0].0.as_bytes(), lines[0].1.as_bytes()), (&b"A\xff"[..], &b"\x80"[..]));
        assert_eq!(lines.len(), 2);
        assert!(parse_env_file("").unwrap().is_empty());
        let error = parse_env_file("41=01\n41=zz7788\n").unwrap_err();
        assert!(error.contains("line 2") && !error.contains("7788"), "{error}");
    }

    #[test]
    fn env_hex_arguments() {
        use std::os::unix::ffi::OsStrExt;
        let base = ["--id", "aaaaaaaaaaaa", "--name", "t", "--cols", "80", "--rows", "24", "--cell-w", "10", "--cell-h", "20"];
        let with = |extra: &[&str]| -> Vec<String> {
            base.iter().chain(extra).chain(&["--", "sh"]).map(|s| s.to_string()).collect()
        };
        assert!(parse_args(&with(&[])).unwrap().env.is_empty());
        let parsed = parse_args(&with(&["--env-hex", "41ff=80", "--env-hex", "42=", "--claude"])).unwrap();
        assert_eq!(parsed.env.len(), 2);
        assert_eq!(parsed.env[0].0.as_bytes(), b"A\xff");
        assert_eq!(parsed.env[0].1.as_bytes(), b"\x80");
        assert_eq!((parsed.env[1].0.as_bytes(), parsed.env[1].1.as_bytes()), (&b"B"[..], &b""[..]));
        for bad in ["zz=41", "41=4", "=41", "41", "3d=41"] {
            let error = parse_args(&with(&["--env-hex", bad])).unwrap_err();
            assert!(error.contains("--env-hex"), "{bad:?}: {error}");
        }
    }

    #[test]
    fn arguments() {
        let args = [
            "--id",
            "aaaaaaaaaaaa",
            "--name",
            "t",
            "--cols",
            "80",
            "--rows",
            "24",
            "--cell-w",
            "10",
            "--cell-h",
            "20",
            "--",
            "sh",
        ];
        assert_eq!(
            parse_args(&args.map(str::to_owned)).unwrap().command,
            ["sh"]
        );
        assert_eq!(parse_args(&args.map(str::to_owned)).unwrap().journal, None, "the user's journal unless named");
        let named: Vec<String> = ["--journal", "/tmp/j"].into_iter().chain(args).map(str::to_owned).collect();
        assert_eq!(parse_args(&named).unwrap().journal, Some("/tmp/j".into()));
        assert!(!parse_args(&named).unwrap().claude, "not Claude Code unless the launcher says so");
        let claude: Vec<String> = ["--claude"].into_iter().chain(args).map(str::to_owned).collect();
        assert!(parse_args(&claude).unwrap().claude);
        assert!(
            parse_args(
                &args[..args.len() - 2]
                    .iter()
                    .map(|s| s.to_string())
                    .collect::<Vec<_>>()
            )
            .is_err()
        );
    }
}

/// The journal record of the program's end: the message and the fields (`RUSTAM_PID`, `RUSTAM_EXIT_CODE` or
/// `RUSTAM_EXIT_SIGNAL` with `RUSTAM_CORE`).
fn exit_record(pid: u32, code: Option<i32>, signal: Option<i32>, core: bool) -> (String, Vec<(&'static str, String)>) {
    let mut fields = vec![("RUSTAM_PID", pid.to_string())];
    let message = match (code, signal) {
        (Some(code), _) => { fields.push(("RUSTAM_EXIT_CODE", code.to_string())); format!("Program {pid} exited with code {code}") }
        (None, Some(signal)) => {
            fields.push(("RUSTAM_EXIT_SIGNAL", signal.to_string()));
            fields.push(("RUSTAM_CORE", core.to_string()));
            let name = match signal { 1 => " (SIGHUP)", 2 => " (SIGINT)", 3 => " (SIGQUIT)", 6 => " (SIGABRT)", 9 => " (SIGKILL)", 11 => " (SIGSEGV)", 15 => " (SIGTERM)", _ => "" };
            format!("Program {pid} killed by signal {signal}{name}{}", if core { ", core dumped" } else { "" })
        }
        (None, None) => "Program {pid} ended, its status not known".replace("{pid}", &pid.to_string()),
    };
    (message, fields)
}

#[cfg(test)]
mod exit_record_tests {
    use super::exit_record;
    #[test]
    fn the_end_of_the_program_names_its_code_or_its_signal() {
        let (message, fields) = exit_record(42, None, Some(9), false);
        assert_eq!(message, "Program 42 killed by signal 9 (SIGKILL)");
        assert_eq!(fields, [("RUSTAM_PID", "42".to_string()), ("RUSTAM_EXIT_SIGNAL", "9".to_string()), ("RUSTAM_CORE", "false".to_string())]);
        let (message, fields) = exit_record(7, Some(1), None, false);
        assert_eq!(message, "Program 7 exited with code 1");
        assert_eq!(fields[1], ("RUSTAM_EXIT_CODE", "1".to_string()));
        assert_eq!(exit_record(7, None, Some(11), true).0, "Program 7 killed by signal 11 (SIGSEGV), core dumped");
    }
}
