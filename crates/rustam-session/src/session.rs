use crate::{agents, cgroup::Job, core::{Action, Core}, pty::Pty, rules};
use crate::activity::{Activity, Kind};
use rustam_proto::{
    Agents, Alive, End, Focus, Hello, HookEvent, NegotiatedVersion, Process, ProgramState, Rejected,
    Refused, Resize, Role, Welcome, frame::Message, negotiate_version,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewParams {
    pub focused: bool,
    pub colors: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewChoice {
    Free,
    Busy,
    Take(u64),
}
pub fn choose_view(current: Option<u64>, incoming: u64, take: bool) -> ViewChoice {
    match current {
        None => ViewChoice::Free,
        Some(old) if old == incoming => ViewChoice::Free,
        Some(old) if take => ViewChoice::Take(old),
        Some(_) => ViewChoice::Busy,
    }
}

/// A view whose process sits in this session's own job would print the session's output into the session's
/// own terminal: the output grows without end. `peer` is the pid the kernel recorded at connect, `job_procs`
/// the pids of `job/cgroup.procs`. A peer that cannot be identified is not refused.
pub fn refusal(peer: Option<u32>, job_procs: &[u32]) -> Option<String> {
    peer.filter(|pid| job_procs.contains(pid))
        .map(|_| "a connection from inside the session itself: its output would go round in a loop".to_owned())
}

pub struct Session {
    id: String,
    name: String,
    cwd: String,
    pid: u32,
    /// The program is Claude Code (`--claude` of the command line): only then are the plugin's events taken.
    claude: bool,
    pub state: ProgramState,
    pub view: Option<u64>,
    pub view_params: Option<ViewParams>,
    pub rules: rules::State,
    agents: Agents,
    claude_session: Option<String>,
    rejected: HashSet<u32>,
    /// Whether the program is at work, for one that does not tell its own status (`activity`).
    pub activity: Activity,
}

pub struct HelloResult {
    pub role: Role,
    pub outgoing: Vec<(u64, Message)>,
    pub evict: Option<u64>,
    /// What the core produced while following the new view's size; handled before `outgoing` is sent.
    pub core_actions: Vec<Action>,
}
impl Session {
    /// `claude_session`: the Claude Code conversation the program was started to continue (`--claude-session` of the
    /// command line): the session says it from its first welcome, before the program's own first event.
    pub fn new(id: String, name: String, cwd: String, pid: u32, claude: bool, claude_session: Option<String>) -> Self {
        let activity = Activity::new(Kind::of(&name, claude));
        Self {
            id,
            name,
            cwd,
            pid,
            activity,
            claude,
            state: ProgramState::Running,
            view: None,
            view_params: None,
            rules: rules::State::default(),
            agents: Agents::default(),
            claude_session,
            rejected: HashSet::new(),
        }
    }
    /// Title and stream status are read from the core, their only owner, at the moment of sending.
    fn welcome(&self, proto: u32, core: &Core) -> Message {
        Message::Welcome(Welcome {
            proto,
            id: Some(self.id.clone()),
            program_pid: Some(self.pid),
            program_name: Some(self.name.clone()),
            cwd: Some(self.cwd.clone()),
            title: core.title().filter(|t| !t.is_empty()).map(str::to_owned),
            state: Some(self.state.clone()),
            claude_session_id: self.claude_session.clone(),
            agents: self.agents.clone(),
            stream_status: core.status().cloned(),
            activity: self.activity.now(),
            cols: Some(core.size().cols),
            rows: Some(core.size().rows),
            build: Some(rustam_proto::build::Build::own()),
            claude: Some(self.claude),
        })
    }
    /// A view gets `Welcome`, the snapshot pieces and `SnapshotEnd`, in this order. The core follows the
    /// view's size first, and the view is subscribed to output in the same step as the snapshot is taken:
    /// everything the program prints later is sent as `Output` after `SnapshotEnd`.
    pub fn hello(&mut self, id: u64, hello: &Hello, pty: &mut Pty, core: &mut Core, refusal: Option<String>) -> io::Result<HelloResult> {
        let version = match negotiate_version(hello.proto) {
            NegotiatedVersion::Compatible(v) | NegotiatedVersion::PeerNewer { common: v, .. } => v,
        };
        if version == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unsupported protocol version",
            ));
        }
        let mut result = HelloResult {
            role: hello.role,
            outgoing: Vec::new(),
            evict: None,
            core_actions: Vec::new(),
        };
        if hello.role == Role::View {
            if let Some(reason) = refusal {
                // Refused like a busy view: it stays a bare connection and the session's view is untouched.
                result.role = Role::Observer;
                result.outgoing.push((id, Message::Refused(Refused { reason })));
                return Ok(result);
            }
            match choose_view(self.view, id, hello.take) {
                ViewChoice::Busy => {
                    result.role = Role::Observer;
                    result.outgoing.push((id, Message::Busy));
                    return Ok(result);
                }
                ViewChoice::Take(old) => {
                    result.outgoing.push((old, Message::Evicted));
                    result.evict = Some(old);
                }
                ViewChoice::Free => (),
            }
            let size = Resize {
                cols: hello
                    .cols
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing columns"))?,
                rows: hello
                    .rows
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing rows"))?,
                cell_w: hello.cell_w.ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "missing cell width")
                })?,
                cell_h: hello.cell_h.ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "missing cell height")
                })?,
            };
            pty.resize(size.clone())?;
            self.view = Some(id);
            self.view_params = Some(ViewParams {
                focused: hello.focused,
                colors: hello.colors.clone(),
            });
            // The held bytes of an open synchronized block belong to the screen before the snapshot is taken.
            result.core_actions = core.end_sync();
            result.core_actions.extend(core.resize(size));
            result.outgoing.push((id, self.welcome(version, core)));
            for piece in core.snapshot(&mut result.core_actions) {
                result.outgoing.push((id, Message::Snapshot(piece)));
            }
            let lines = core.snapshot_wraps(&mut result.core_actions);
            if !lines.is_empty() {
                result.outgoing.push((id, Message::SnapshotWraps(rustam_proto::SnapshotWraps { lines })));
            }
            result.outgoing.push((id, Message::SnapshotEnd));
        } else if hello.role == Role::Observer {
            result.outgoing.push((id, self.welcome(version, core)));
        }
        Ok(result)
    }
    pub fn disconnected(&mut self, id: u64) {
        if self.view == Some(id) {
            self.view = None;
            if let Some(params) = &mut self.view_params {
                params.focused = false;
            }
        }
    }
    pub fn on_pty_bytes(&mut self, core: &mut Core, bytes: &[u8]) -> (Vec<Action>, Option<(u64, Message)>) {
        let actions = core.feed(bytes);
        (actions, self.view.map(|id| (id, Message::Output(bytes.to_vec()))))
    }
    pub fn on_focus(&mut self, focus: Focus) {
        if let Some(params) = &mut self.view_params {
            params.focused = focus.focused;
        }
    }
    pub fn on_colors(&mut self, colors: BTreeMap<String, String>) {
        if let Some(params) = &mut self.view_params {
            params.colors = colors;
        }
    }
    /// The core saw the stream status go from working to idle or done. A finished and an interrupted turn
    /// alike leave no foreground agent alive, so the flag does not change what happens.
    pub fn on_turn_ended(&mut self, _interrupted: bool) -> Update {
        let before = self.counts();
        let changed = agents::turn_ended(&mut self.agents);
        self.update(changed, before)
    }
    /// The program is gone, and so is everything it started.
    pub fn on_program_exit(&mut self) -> Update {
        let before = self.counts();
        let changed = agents::program_ended(&mut self.agents);
        self.update(changed, before)
    }
    fn counts(&self) -> (usize, usize) {
        (self.agents.by_id.len(), self.agents.tasks.len())
    }
    /// A changed set is sent to the observers; only a change in the numbers goes to the journal.
    fn update(&self, changed: bool, before: (usize, usize)) -> Update {
        let mut update = Update::default();
        if changed {
            update.agents = Some(self.agents.clone());
        }
        if self.counts() != before {
            update.notes.push(Note {
                event: "agents",
                message: "Agents or tasks changed",
                fields: vec![
                    ("RUSTAM_AGENTS", self.agents.by_id.len().to_string()),
                    ("RUSTAM_TASKS", self.agents.tasks.len().to_string()),
                ],
            });
        }
        update
    }
    pub fn apply(&mut self, event: rules::Event) -> Vec<rules::Action> {
        let (next, actions) = rules::step(&self.rules, event);
        self.state = next.program.clone();
        self.rules = next;
        actions
    }
    pub fn on_who_is_alive(&self, job: &Job) -> io::Result<Alive> {
        let mut found = Vec::new();
        let mut parents = HashMap::new();
        for pid in job.procs()? {
            match read_stat(pid) {
                Ok((comm, ppid)) => {
                    parents.insert(pid, ppid);
                    found.push((pid, comm));
                }
                Err(e)
                    if e.kind() == io::ErrorKind::NotFound
                        || e.raw_os_error() == Some(libc::ESRCH) => {}
                Err(e) => return Err(e),
            }
        }
        let root_live = self.rules.exit.is_none();
        let processes = found
            .into_iter()
            .map(|(pid, comm)| Process {
                pid,
                comm,
                detached: !root_live
                    || detached(pid, self.pid, |parent| {
                        if let Some(ppid) = parents.get(&parent) {
                            Some(*ppid)
                        } else {
                            read_stat(parent).ok().map(|(_, ppid)| ppid)
                        }
                    }),
                command: read_cmdline(pid),
                age: read_age(pid),
            })
            .collect();
        Ok(Alive {
            time: utc_now(),
            processes,
            agents: self.agents.clone(),
        })
    }
    pub fn on_end(&mut self, end: End) -> Vec<rules::Action> {
        self.apply(rules::Event::End(end.mode))
    }
    pub fn on_remove(&mut self) -> Vec<rules::Action> {
        self.apply(rules::Event::Remove)
    }
    /// A plugin hook event. It counts only when the sender is a direct child of the program: Claude Code
    /// starts its hook handlers itself, while every other `claude` below the session (delegates, background
    /// sessions) inherits `RUSTAM_SESSION` and sends through handlers whose parent is some other process.
    /// `sender` is the pid of the connection's peer, `parent_of` reads a process's parent.
    pub fn on_hook_event(
        &mut self,
        sender: Option<u32>,
        event: HookEvent,
        parent_of: impl Fn(u32) -> Option<u32>,
    ) -> HookOutcome {
        if let Err(reason) = self.check_sender(sender, parent_of) {
            let mut update = Update::default();
            // One journal line per sender pid, however many events it sends.
            if let Some(pid) = sender.filter(|pid| self.rejected.insert(*pid)) {
                update.notes.push(Note {
                    event: "hook-rejected",
                    message: "Hook event rejected",
                    fields: vec![
                        ("RUSTAM_SENDER", pid.to_string()),
                        ("RUSTAM_REASON", reason.clone()),
                        ("RUSTAM_HOOK", event.name.clone()),
                    ],
                });
            }
            return HookOutcome { reply: Message::Rejected(Rejected { reason }), update };
        }
        let mut update = Update::default();
        if let Some(id) = agents::session_id(&event)
            && self.claude_session.as_deref() != Some(id)
        {
            self.claude_session = Some(id.to_owned());
            update.claude_session = Some(id.to_owned());
            update.notes.push(Note {
                event: "claude-session",
                message: "Claude Code session id",
                fields: vec![("RUSTAM_CLAUDE_SESSION", id.to_owned())],
            });
        }
        let before = self.counts();
        let changed = agents::apply(&mut self.agents, &event);
        let tracked = self.update(changed, before);
        update.agents = tracked.agents;
        update.notes.extend(tracked.notes);
        HookOutcome { reply: Message::Accepted, update }
    }
    fn check_sender(&self, sender: Option<u32>, parent_of: impl Fn(u32) -> Option<u32>) -> Result<(), String> {
        if !self.claude {
            return Err(format!("the program is {}, not Claude Code", self.name));
        }
        if self.rules.exit.is_some() {
            return Err("the program has exited".into());
        }
        let pid = sender.ok_or("the sender process is unknown")?;
        match parent_of(pid) {
            Some(parent) if parent == self.pid => Ok(()),
            Some(parent) => Err(format!("the sender's parent is {parent}, not the program {}", self.pid)),
            None => Err("the sender's parent is unreadable".into()),
        }
    }
}

/// A line for the journal, written by the owner of the journal.
#[derive(Debug, PartialEq, Eq)]
pub struct Note {
    pub event: &'static str,
    pub message: &'static str,
    pub fields: Vec<(&'static str, String)>,
}

/// What a change of the agent set asks of the caller: the new set for the observers (when it changed)
/// and the journal lines.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Update {
    pub agents: Option<Agents>,
    /// The Claude Code session id changed: observers are told.
    pub claude_session: Option<String>,
    pub notes: Vec<Note>,
}

pub struct HookOutcome {
    pub reply: Message,
    pub update: Update,
}

fn utc_now() -> String {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let seconds = duration.as_secs() as libc::time_t;
    // SAFETY: gmtime_r writes only to the supplied tm, using a valid time_t pointer.
    let mut utc = unsafe { std::mem::zeroed::<libc::tm>() };
    // SAFETY: both pointers refer to initialized, live stack values.
    unsafe { libc::gmtime_r(&seconds, &mut utc) };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        utc.tm_year + 1900,
        utc.tm_mon + 1,
        utc.tm_mday,
        utc.tm_hour,
        utc.tm_min,
        utc.tm_sec,
        duration.subsec_millis()
    )
}

fn read_stat(pid: u32) -> io::Result<(String, u32)> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let start = text
        .find('(')
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "stat comm"))?;
    let end = text
        .rfind(')')
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "stat comm"))?;
    let tail = text
        .get(end + 1..)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "stat tail"))?;
    let ppid = tail
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "stat ppid"))?
        .parse()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "stat ppid"))?;
    Ok((text[start + 1..end].to_owned(), ppid))
}

/// The command line of a live process, its arguments joined by spaces (empty when it has none or is gone).
fn read_cmdline(pid: u32) -> String {
    let Ok(raw) = std::fs::read(format!("/proc/{pid}/cmdline")) else { return String::new() };
    raw.split(|b| *b == 0).filter(|a| !a.is_empty()).map(String::from_utf8_lossy).collect::<Vec<_>>().join(" ")
}

/// How many seconds a live process has lived: the machine's uptime less its start (`/proc/<pid>/stat` field 22, in clock
/// ticks since boot).
fn read_age(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let start: u64 = stat.get(stat.rfind(')')? + 1..)?.split_whitespace().nth(19)?.parse().ok()?;
    let uptime: f64 = std::fs::read_to_string("/proc/uptime").ok()?.split_whitespace().next()?.parse().ok()?;
    // SAFETY: sysconf reads a constant of the system and has no preconditions.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if ticks <= 0 { return None; }
    Some((uptime - start as f64 / ticks as f64).max(0.0) as u64)
}

/// The parent of a live process, from `/proc`.
pub fn parent_of_pid(pid: u32) -> Option<u32> {
    read_stat(pid).ok().map(|(_, ppid)| ppid)
}

fn detached(mut pid: u32, root: u32, mut parent: impl FnMut(u32) -> Option<u32>) -> bool {
    let mut seen = HashSet::new();
    loop {
        if pid == root {
            return false;
        }
        if pid == 0 || !seen.insert(pid) {
            return true;
        }
        pid = match parent(pid) {
            Some(ppid) => ppid,
            None => return true,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// The list says what a process is (its command line) and how long it has lived.
    #[test]
    fn a_process_of_the_list_has_its_command_line_and_its_age() {
        use std::io::BufRead;
        use std::process::Stdio;
        // The child says "ready" once it runs its own program (before that, /proc shows the forked test's command line).
        let child = std::process::Command::new("sh").args(["-c", "echo ready; read x"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut child = Reaped(child);
        let mut line = String::new();
        std::io::BufReader::new(child.0.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
        assert_eq!(line, "ready\n");
        assert_eq!(read_cmdline(child.0.id()), "sh -c echo ready; read x");
        assert!(read_age(child.0.id()).is_some_and(|age| age < 30), "{:?}", read_age(child.0.id()));
        assert!(read_age(std::process::id()).is_some());
        assert!(read_cmdline(u32::MAX).is_empty() && read_age(u32::MAX).is_none(), "a process that is gone");
        child.0.kill().unwrap();
    }
    /// A child killed and reaped when the test lets it go, also when an assertion fails.
    struct Reaped(std::process::Child);
    impl Drop for Reaped { fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); } }
    #[test]
    fn a_view_from_the_sessions_own_job_is_refused() {
        let procs = [4100, 4101, 4150];
        assert!(refusal(Some(4101), &procs).is_some());
        assert_eq!(refusal(Some(999), &procs), None);
        assert_eq!(refusal(None, &procs), None);
        assert_eq!(refusal(Some(4101), &[]), None);
    }
    /// A view that connects inside an open synchronized block gets the held bytes in its snapshot: it receives only
    /// what is printed after it, so without them its screen would differ from the session's.
    #[test]
    fn the_snapshot_has_the_bytes_of_an_open_synchronized_block() {
        let size = Resize { cols: 40, rows: 5, cell_w: 10, cell_h: 20 };
        let mut pty = Pty::open(size.clone()).unwrap();
        let mut core = Core::new(size.clone(), 100, "cdd6f4".into(), "1e1e2e".into());
        core.feed(b"\x1b[?2026hheld back");
        assert!(core.sync_deadline().is_some(), "the block is open");
        let hello = Hello { proto: rustam_proto::PROTO, role: Role::View, cols: Some(40), rows: Some(5),
            cell_w: Some(10), cell_h: Some(20), colors: Default::default(), focused: true, take: false, build: None };
        let mut s = Session::new("id".into(), "sh".into(), "/".into(), 100, false, None);
        let result = s.hello(1, &hello, &mut pty, &mut core, None).unwrap();
        let mut view = Core::new(size, 100, "cdd6f4".into(), "1e1e2e".into());
        for (_, message) in &result.outgoing {
            if let Message::Snapshot(piece) = message {
                view.feed(piece);
            }
        }
        let mut actions = Vec::new();
        assert_eq!(rustam_inputbox::ScreenRow::text(&view.screen_rows(&mut actions)[0]), "held back");
        assert_eq!(view.screen_rows(&mut actions), core.screen_rows(&mut actions));
        assert!(core.sync_deadline().is_none(), "the block stays open in the session");
        // The rest of the block reaches both screens alike.
        core.feed(b" and more\x1b[?2026l");
        view.feed(b" and more\x1b[?2026l");
        assert_eq!(view.screen_rows(&mut actions), core.screen_rows(&mut actions));
        assert!(actions.is_empty());
    }
    #[test]
    fn view_choices() {
        assert_eq!(choose_view(None, 2, false), ViewChoice::Free);
        assert_eq!(choose_view(Some(1), 2, false), ViewChoice::Busy);
        assert_eq!(choose_view(Some(1), 2, true), ViewChoice::Take(1));
    }
    fn hook(name: &str, payload: serde_json::Value) -> HookEvent {
        HookEvent { name: name.into(), payload }
    }

    #[test]
    fn only_the_programs_direct_children_are_accepted() {
        // pid 100 is the program; 200 its hook handler; 300 the handler of a nested claude started by
        // the program's shell tool (200's child); 400 a stranger from another tree.
        let tree = HashMap::from([(200, 100), (300, 250), (250, 100), (400, 1)]);
        let parent_of = |pid| tree.get(&pid).copied();
        // Claude Code under another file name: the launcher's word decides, not the name.
        let mut s = Session::new("id".into(), "cc-wrapper".into(), "/".into(), 100, true, None);
        let start = hook("SubagentStart", serde_json::json!({"session_id": "s", "agent_id": "a1"}));
        let ok = s.on_hook_event(Some(200), start.clone(), parent_of);
        assert_eq!(ok.reply, Message::Accepted);
        assert_eq!(ok.update.agents.as_ref().map(|a| a.by_id.len()), Some(1));
        assert_eq!(ok.update.notes[0].event, "agents");

        let grandchild = s.on_hook_event(Some(300), start.clone(), parent_of);
        assert!(matches!(grandchild.reply, Message::Rejected(_)));
        assert!(grandchild.update.agents.is_none());
        assert_eq!(grandchild.update.notes[0].event, "hook-rejected");
        // The same pid is journaled once.
        let again = s.on_hook_event(Some(300), start.clone(), parent_of);
        assert!(matches!(again.reply, Message::Rejected(_)));
        assert!(again.update.notes.is_empty());
        let stranger = s.on_hook_event(Some(400), start.clone(), parent_of);
        assert!(matches!(stranger.reply, Message::Rejected(_)));
        let unknown_pid = s.on_hook_event(Some(999), start.clone(), parent_of);
        assert!(matches!(unknown_pid.reply, Message::Rejected(_)));
        let no_pid = s.on_hook_event(None, start.clone(), parent_of);
        assert!(matches!(no_pid.reply, Message::Rejected(_)));
        assert_eq!(s.agents.by_id.len(), 1);

        // A program that is not Claude Code accepts nothing, even from its own child.
        let mut sh = Session::new("id".into(), "bash".into(), "/".into(), 100, false, None);
        assert!(matches!(sh.on_hook_event(Some(200), start.clone(), parent_of).reply, Message::Rejected(_)));
        // Nor one called `claude` that its launcher did not say is Claude Code.
        let mut named = Session::new("id".into(), "claude".into(), "/".into(), 100, false, None);
        assert!(matches!(named.on_hook_event(Some(200), start.clone(), parent_of).reply, Message::Rejected(_)));
        // Nor does a program that has already exited.
        s.apply(rules::Event::ProgramExit { code: Some(0), signal: None, job_empty: true });
        assert!(matches!(s.on_hook_event(Some(200), start, parent_of).reply, Message::Rejected(_)));
    }

    /// A session started to continue a conversation knows it before Claude Code says anything (the owner 6.12: for the
    /// second and a half until the plugin's first event the window showed the resumed tab and its conversation as two rows).
    #[test]
    fn a_resumed_conversation_is_in_the_first_welcome_and_its_own_event_is_no_news() {
        let tree = HashMap::from([(200, 100)]);
        let parent_of = |pid| tree.get(&pid).copied();
        let mut s = Session::new("id".into(), "claude".into(), "/".into(), 100, true, Some("c1".into()));
        let core = Core::new(Resize { cols: 80, rows: 24, cell_w: 10, cell_h: 20 }, 100, "ffffff".into(), "000000".into());
        let Message::Welcome(welcome) = s.welcome(1, &core) else { panic!("a welcome") };
        assert_eq!(welcome.claude_session_id.as_deref(), Some("c1"));
        let resumed = hook("SessionStart", serde_json::json!({"session_id": "c1", "source": "resume"}));
        let out = s.on_hook_event(Some(200), resumed, parent_of);
        assert!(out.update.claude_session.is_none() && out.update.notes.is_empty(), "the same conversation: nothing to tell");
        // The program went on to another conversation (`/clear`, `/resume`): told as before.
        let clear = hook("SessionStart", serde_json::json!({"session_id": "c2", "source": "clear"}));
        assert_eq!(s.on_hook_event(Some(200), clear, parent_of).update.claude_session.as_deref(), Some("c2"));
    }
    #[test]
    fn session_id_and_counts_are_journaled_once() {
        let tree = HashMap::from([(200, 100)]);
        let parent_of = |pid| tree.get(&pid).copied();
        let mut s = Session::new("id".into(), "claude".into(), "/".into(), 100, true, None);
        let start = hook("SessionStart", serde_json::json!({"session_id": "c1", "source": "startup"}));
        let out = s.on_hook_event(Some(200), start.clone(), parent_of);
        assert_eq!(out.update.notes.len(), 1);
        assert_eq!(out.update.notes[0].fields, vec![("RUSTAM_CLAUDE_SESSION", "c1".to_owned())]);
        assert!(out.update.agents.is_none());
        assert!(s.on_hook_event(Some(200), start, parent_of).update.notes.is_empty());
        // After /clear the agents stay, the id is replaced.
        let launched = hook("PostToolUse", serde_json::json!({"tool_name": "Agent",
            "tool_response": {"status": "async_launched", "agentId": "a1", "isAsync": true}}));
        s.on_hook_event(Some(200), launched, parent_of);
        let clear = hook("SessionStart", serde_json::json!({"session_id": "c2", "source": "clear"}));
        s.on_hook_event(Some(200), clear, parent_of);
        assert_eq!(s.claude_session.as_deref(), Some("c2"));
        assert_eq!(s.agents.by_id.len(), 1);
        // Turn end drops no background agent; program exit drops everything.
        assert!(s.on_turn_ended(true).agents.is_none());
        let end = s.on_program_exit();
        assert_eq!(end.agents, Some(Agents::default()));
        assert_eq!(end.notes[0].fields[0], ("RUSTAM_AGENTS", "0".to_owned()));
    }

    #[test]
    fn parent_chain_marks_detachment() {
        let parents = HashMap::from([(11, 10), (12, 11), (20, 1)]);
        assert!(!detached(10, 10, |pid| parents.get(&pid).copied()));
        assert!(!detached(12, 10, |pid| parents.get(&pid).copied()));
        assert!(detached(20, 10, |pid| parents.get(&pid).copied()));
    }
}
