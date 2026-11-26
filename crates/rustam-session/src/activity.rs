//! Whether the program is at work now, for a program that does not tell its own status (owner 26.11, TASK.md 39:
//! the blue of work only while work is known to go on; at rest a session reads as waiting for the owner).
//!
//! - A shell works while the terminal runs a command: the terminal's foreground process group is not the shell's own.
//!   The session looks at it when something happens on the terminal — output, and once `LINE_SETTLE` after a line the
//!   owner sent (a command that writes nothing starts after its line was echoed). A shell takes the terminal back
//!   before it writes its prompt, so the prompt's output finds it at rest. The name of the command that holds the
//!   terminal (its group leader's `comm`) goes with the work, so the window can say what runs.
//! - Claude Code tells its own status (its hooks and OSC 7501): nothing is said for it.
//! - Any other program works while it writes output, and rests once it has been quiet for `QUIET`: one deadline, moved
//!   by later output when it comes due.
//!
//! A program that tells its status itself (OSC 7501, Codex) is taken at its word by the window, which reads that first.
use std::time::{Duration, Instant};

/// How long a program that tells nothing must be quiet to read as at rest.
pub const QUIET: Duration = Duration::from_secs(2);
/// How long after a line sent to a shell its command has had to take the terminal: the one look that finds a
/// command which writes nothing.
pub const LINE_SETTLE: Duration = Duration::from_millis(150);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The foreground process group tells.
    Shell,
    /// The program tells its own status: the session says nothing.
    Claude,
    /// The output tells.
    Output,
}
impl Kind {
    /// The kind of the program by its name (the file name of the command) and the launch's `--claude`.
    pub fn of(program_name: &str, claude: bool) -> Self {
        let name = program_name.strip_prefix('-').unwrap_or(program_name);
        if claude || name == "claude" { Self::Claude } else if rustam_proto::is_shell(name) { Self::Shell } else { Self::Output }
    }
}

/// Who holds a shell's terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Holder {
    /// The shell itself: it is at its prompt.
    Shell,
    /// A command, by its name when it is known.
    Command(Option<String>),
    /// A command whose name is the shell's own: the shell's fork that has taken the terminal and not yet started its
    /// program (job control gives the group the terminal before `exec`), or a shell run inside the shell.
    Forked(String),
}

#[derive(Debug)]
pub struct Activity {
    kind: Kind,
    working: bool,
    /// The command that holds a shell's terminal while it works.
    command: Option<String>,
    /// The last output of an `Output` program.
    last_output: Option<Instant>,
    /// The one look at a shell's terminal asked for after a line, or after a fork of the shell was found.
    look_at: Option<Instant>,
    /// A fork of the shell has had its one more look since the last line: the name it still has is its own.
    fork_looked: bool,
}
impl Activity {
    pub fn new(kind: Kind) -> Self { Self { kind, working: false, command: None, last_output: None, look_at: None, fork_looked: false } }
    /// What the window is told in `Welcome`: `None` for a program that tells its own status.
    pub fn now(&self) -> Option<rustam_proto::Activity> { (self.kind != Kind::Claude).then(|| self.told()) }
    /// Output came at `now`; `holder` tells who holds the terminal (asked only for a shell). The new state when it
    /// changed.
    pub fn output(&mut self, now: Instant, holder: impl FnOnce() -> Holder) -> Option<rustam_proto::Activity> {
        match self.kind {
            Kind::Claude => None,
            Kind::Shell => self.held(holder(), now),
            Kind::Output => { self.last_output = Some(now); self.set(true, None) }
        }
    }
    /// The owner sent `bytes` to the program at `now`: a line to a shell asks for one look `LINE_SETTLE` later.
    pub fn input(&mut self, bytes: &[u8], now: Instant) {
        if self.kind == Kind::Shell && bytes.iter().any(|b| matches!(b, b'\r' | b'\n')) {
            self.look_at = Some(now + LINE_SETTLE);
            self.fork_looked = false;
        }
    }
    /// The time the session must look again, if any.
    pub fn deadline(&self) -> Option<Instant> {
        match self.kind {
            Kind::Claude => None,
            Kind::Shell => self.look_at,
            Kind::Output => self.last_output.filter(|_| self.working).map(|t| t + QUIET),
        }
    }
    /// The deadline came at `now`. The new state when it changed.
    pub fn due(&mut self, now: Instant, holder: impl FnOnce() -> Holder) -> Option<rustam_proto::Activity> {
        match self.kind {
            Kind::Claude => None,
            Kind::Shell => {
                if self.look_at.is_some_and(|t| t <= now) { self.look_at = None; self.held(holder(), now) } else { None }
            }
            Kind::Output => {
                if self.last_output.is_some_and(|t| t + QUIET <= now) { self.set(false, None) } else { None }
            }
        }
    }
    /// The program ended: nothing works any more.
    pub fn ended(&mut self) -> Option<rustam_proto::Activity> {
        self.look_at = None;
        if self.kind == Kind::Claude { None } else { self.set(false, None) }
    }
    /// A look at `now` found `holder`. A fork of the shell has not started its program yet, and a command that writes
    /// nothing brings no later look: it is work without a name, and one more look `LINE_SETTLE` later reads the name of
    /// the program it started — or the shell's own once more, for a shell run inside the shell.
    fn held(&mut self, holder: Holder, now: Instant) -> Option<rustam_proto::Activity> {
        match holder {
            Holder::Shell => self.set(false, None),
            Holder::Command(name) => self.set(true, name),
            Holder::Forked(name) if self.fork_looked => self.set(true, Some(name)),
            Holder::Forked(_) => {
                self.fork_looked = true;
                self.look_at = Some(self.look_at.map_or(now + LINE_SETTLE, |t| t.min(now + LINE_SETTLE)));
                self.set(true, None)
            }
        }
    }
    /// A change of the work or of the command that does it is news; the same state again is not.
    fn set(&mut self, working: bool, command: Option<String>) -> Option<rustam_proto::Activity> {
        if (self.working, &self.command) == (working, &command) { return None; }
        self.working = working;
        self.command = command;
        Some(self.told())
    }
    fn told(&self) -> rustam_proto::Activity { rustam_proto::Activity { working: self.working, command: self.command.clone() } }
}

/// Who holds the terminal of `master`: a command when its foreground process group is not the one of `shell`, which
/// leads its own (the session starts it with `setsid`, and a shell with job control gives each command its own group);
/// the command's name is the one of its group's leader.
pub fn holder(master: &impl std::os::fd::AsRawFd, shell: u32) -> Holder {
    // SAFETY: tcgetpgrp only reads the terminal's foreground process group of a descriptor the session owns.
    let group = unsafe { libc::tcgetpgrp(master.as_raw_fd()) };
    holder_of(u32::try_from(group).ok().filter(|g| *g > 0), shell, comm)
}
/// `holder` over the terminal's foreground group (`None`: there is none) and a lookup of a process's name.
fn holder_of(group: Option<u32>, shell: u32, name: impl Fn(u32) -> Option<String>) -> Holder {
    match group {
        Some(group) if group != shell => match name(group) {
            Some(command) if name(shell).as_deref() == Some(command.as_str()) => Holder::Forked(command),
            command => Holder::Command(command),
        },
        _ => Holder::Shell,
    }
}
/// The name of process `pid` (`/proc/<pid>/comm`); `None` once it is gone.
fn comm(pid: u32) -> Option<String> {
    std::fs::read_to_string(format!("/proc/{pid}/comm")).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn working(command: Option<&str>) -> Option<rustam_proto::Activity> {
        Some(rustam_proto::Activity { working: true, command: command.map(String::from) })
    }
    const AT_REST: Option<rustam_proto::Activity> = Some(rustam_proto::Activity { working: false, command: None });
    fn command(name: &str) -> Holder { Holder::Command(Some(name.into())) }

    #[test]
    fn the_kind_comes_from_the_programs_name() {
        assert_eq!(Kind::of("sh", false), Kind::Shell);
        assert_eq!(Kind::of("-bash", false), Kind::Shell);
        assert_eq!(Kind::of("fish", false), Kind::Shell);
        assert_eq!(Kind::of("claude", false), Kind::Claude);
        assert_eq!(Kind::of("node", true), Kind::Claude);
        assert_eq!(Kind::of("codex", false), Kind::Output);
        assert_eq!(Kind::of("htop", false), Kind::Output);
    }

    #[test]
    fn a_shell_works_while_a_command_holds_the_terminal_and_rests_at_its_prompt() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Shell);
        assert_eq!(a.now(), AT_REST, "a fresh shell is at rest");
        // The prompt and the owner's typing at it: the shell holds the terminal.
        assert_eq!(a.output(t, || Holder::Shell), None);
        // `sleep 5` + Enter: its echo comes before the command takes the terminal, and the command writes nothing.
        a.input(b"sleep 5\r", t);
        assert_eq!(a.output(t, || Holder::Shell), None, "the echo of the line");
        assert_eq!(a.deadline(), Some(t + LINE_SETTLE), "one look after the line");
        assert_eq!(a.due(t + LINE_SETTLE / 2, || command("sleep")), None, "not before its time");
        assert_eq!(a.due(t + LINE_SETTLE, || command("sleep")), working(Some("sleep")), "the silent command is found");
        assert_eq!(a.deadline(), None, "and nothing more is looked at");
        assert_eq!(a.now(), working(Some("sleep")));
        // The command ends: the shell takes the terminal back and writes its prompt.
        assert_eq!(a.output(t + Duration::from_secs(5), || Holder::Shell), AT_REST);
        assert_eq!(a.now(), AT_REST);
        // A command that writes is found by its output.
        assert_eq!(a.output(t + Duration::from_secs(6), || command("make")), working(Some("make")));
        assert_eq!(a.ended(), AT_REST, "the end of the program ends the work");
    }

    #[test]
    fn the_command_named_follows_the_one_that_holds_the_terminal() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Shell);
        assert_eq!(a.output(t, || command("make")), working(Some("make")));
        assert_eq!(a.output(t, || command("make")), None, "the same command again is no news");
        // `make` hands the terminal to another group (a job of its own): the work goes on, its name changes.
        assert_eq!(a.output(t, || command("cc")), working(Some("cc")));
        assert_eq!(a.output(t, || Holder::Command(None)), working(None), "a command whose leader is gone");
        assert_eq!(a.output(t, || Holder::Shell), AT_REST);
    }

    #[test]
    fn a_fork_of_the_shell_that_has_not_started_its_program_is_looked_at_once_more() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Shell);
        a.input(b"sleep 5\r", t);
        // The echo of the line finds the fork before its `exec`: work, no name yet, and one more look.
        assert_eq!(a.output(t, || Holder::Forked("sh".into())), working(None));
        assert_eq!(a.deadline(), Some(t + LINE_SETTLE));
        assert_eq!(a.due(t + LINE_SETTLE, || command("sleep")), working(Some("sleep")), "the program it started");
        assert_eq!(a.deadline(), None, "and nothing more is looked at");
        // A shell run inside the shell keeps the shell's name after its one more look.
        a.input(b"sh\r", t);
        assert_eq!(a.output(t, || Holder::Forked("sh".into())), working(None));
        assert_eq!(a.due(t + LINE_SETTLE, || Holder::Forked("sh".into())), working(Some("sh")));
        assert_eq!(a.deadline(), None);
        assert_eq!(a.output(t, || Holder::Forked("sh".into())), None, "no news, no more looks");
        assert_eq!(a.deadline(), None);
    }

    #[test]
    fn the_holder_is_the_foreground_group_named_by_its_leader() {
        let names = |pid: u32| match pid { 7 => Some("bash".to_string()), 40 => Some("sleep".to_string()), 42 => Some("bash".to_string()), _ => None };
        assert_eq!(holder_of(Some(42), 7, names), Holder::Forked("bash".into()), "named like the shell: a fork or a shell inside");
        assert_eq!(holder_of(Some(7), 7, |_| unreachable!()), Holder::Shell, "the shell's own group");
        assert_eq!(holder_of(None, 7, |_| unreachable!()), Holder::Shell, "no foreground group");
        assert_eq!(holder_of(Some(40), 7, names), command("sleep"));
        assert_eq!(holder_of(Some(41), 7, names), Holder::Command(None), "a leader that is gone");
        assert_eq!(comm(std::process::id()).as_deref().map(|n| !n.is_empty()), Some(true), "a live process has a name");
    }

    #[test]
    fn a_program_that_tells_nothing_works_while_it_writes_and_rests_after_a_quiet_spell() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Output);
        assert_eq!(a.deadline(), None, "nothing to wait for at rest");
        assert_eq!(a.output(t, || unreachable!()), working(None));
        assert_eq!(a.deadline(), Some(t + QUIET));
        assert_eq!(a.output(t + Duration::from_secs(1), || unreachable!()), None);
        // The deadline armed for the first output comes: the later output keeps the work on and moves the deadline.
        assert_eq!(a.due(t + QUIET, || unreachable!()), None);
        assert_eq!(a.deadline(), Some(t + Duration::from_secs(1) + QUIET));
        assert_eq!(a.due(t + Duration::from_secs(1) + QUIET, || unreachable!()), AT_REST);
        assert_eq!(a.deadline(), None, "at rest nothing more is looked at");
        a.input(b"q\r", t);
        assert_eq!(a.deadline(), None, "input alone is not work");
    }

    #[test]
    fn claude_code_is_left_to_tell_its_own_status() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Claude);
        assert_eq!(a.now(), None);
        assert_eq!(a.output(t, || command("x")), None);
        a.input(b"\r", t);
        assert_eq!((a.deadline(), a.due(t + QUIET, || command("x")), a.ended()), (None, None, None));
    }

    #[test]
    fn the_foreground_group_of_a_fresh_terminal_is_its_leader() {
        let pty = crate::pty::Pty::open(rustam_proto::Resize { cols: 20, rows: 5, cell_w: 8, cell_h: 16 }).unwrap();
        // No process has the terminal as its controlling one: no foreground group, no command.
        assert_eq!(holder(&pty.master, std::process::id()), Holder::Shell);
    }
}
