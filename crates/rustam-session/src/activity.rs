//! Whether the program is at work now, for a program that does not tell its own status (owner 26.11, TASK.md 39:
//! the blue of work only while work is known to go on; at rest a session reads as waiting for the owner).
//!
//! - A shell works while the terminal runs a command: the terminal's foreground process group is not the shell's own.
//!   The session looks at it when something happens on the terminal — output, and once `LINE_SETTLE` after a line the
//!   owner sent (a command that writes nothing starts after its line was echoed). A shell takes the terminal back
//!   before it writes its prompt, so the prompt's output finds it at rest.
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

/// The shells whose prompt is the rest of the session.
const SHELLS: &[&str] = &["sh", "bash", "zsh", "fish", "dash", "ksh", "mksh", "oksh", "yash", "tcsh", "csh", "nu", "elvish", "xonsh"];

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
        if claude || name == "claude" { Self::Claude } else if SHELLS.contains(&name) { Self::Shell } else { Self::Output }
    }
}

#[derive(Debug)]
pub struct Activity {
    kind: Kind,
    working: bool,
    /// The last output of an `Output` program.
    last_output: Option<Instant>,
    /// The one look at a shell's terminal asked for after a line.
    look_at: Option<Instant>,
}
impl Activity {
    pub fn new(kind: Kind) -> Self { Self { kind, working: false, last_output: None, look_at: None } }
    /// What the window is told in `Welcome`: `None` for a program that tells its own status.
    pub fn now(&self) -> Option<bool> { (self.kind != Kind::Claude).then_some(self.working) }
    /// Output came at `now`; `command_runs` tells whether a command holds the terminal (asked only for a shell). The
    /// new state when it changed.
    pub fn output(&mut self, now: Instant, command_runs: impl FnOnce() -> bool) -> Option<bool> {
        match self.kind {
            Kind::Claude => None,
            Kind::Shell => self.set(command_runs()),
            Kind::Output => { self.last_output = Some(now); self.set(true) }
        }
    }
    /// The owner sent `bytes` to the program at `now`: a line to a shell asks for one look `LINE_SETTLE` later.
    pub fn input(&mut self, bytes: &[u8], now: Instant) {
        if self.kind == Kind::Shell && bytes.iter().any(|b| matches!(b, b'\r' | b'\n')) { self.look_at = Some(now + LINE_SETTLE); }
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
    pub fn due(&mut self, now: Instant, command_runs: impl FnOnce() -> bool) -> Option<bool> {
        match self.kind {
            Kind::Claude => None,
            Kind::Shell => {
                if self.look_at.is_some_and(|t| t <= now) { self.look_at = None; self.set(command_runs()) } else { None }
            }
            Kind::Output => {
                if self.last_output.is_some_and(|t| t + QUIET <= now) { self.set(false) } else { None }
            }
        }
    }
    /// The program ended: nothing works any more.
    pub fn ended(&mut self) -> Option<bool> {
        self.look_at = None;
        if self.kind == Kind::Claude { None } else { self.set(false) }
    }
    fn set(&mut self, working: bool) -> Option<bool> {
        (self.working != working).then(|| { self.working = working; working })
    }
}

/// Whether a command holds the terminal of `master`: its foreground process group is not the one of `shell`, which
/// leads its own (the session starts it with `setsid`, and a shell with job control gives each command its own group).
pub fn command_runs(master: &impl std::os::fd::AsRawFd, shell: u32) -> bool {
    // SAFETY: tcgetpgrp only reads the terminal's foreground process group of a descriptor the session owns.
    let group = unsafe { libc::tcgetpgrp(master.as_raw_fd()) };
    group > 0 && u32::try_from(group).is_ok_and(|g| g != shell)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(a.now(), Some(false), "a fresh shell is at rest");
        // The prompt and the owner's typing at it: the shell holds the terminal.
        assert_eq!(a.output(t, || false), None);
        // `sleep 5` + Enter: its echo comes before the command takes the terminal, and the command writes nothing.
        a.input(b"sleep 5\r", t);
        assert_eq!(a.output(t, || false), None, "the echo of the line");
        assert_eq!(a.deadline(), Some(t + LINE_SETTLE), "one look after the line");
        assert_eq!(a.due(t + LINE_SETTLE / 2, || true), None, "not before its time");
        assert_eq!(a.due(t + LINE_SETTLE, || true), Some(true), "the silent command is found");
        assert_eq!(a.deadline(), None, "and nothing more is looked at");
        assert_eq!(a.now(), Some(true));
        // The command ends: the shell takes the terminal back and writes its prompt.
        assert_eq!(a.output(t + Duration::from_secs(5), || false), Some(false));
        assert_eq!(a.now(), Some(false));
        // A command that writes is found by its output.
        assert_eq!(a.output(t + Duration::from_secs(6), || true), Some(true));
        assert_eq!(a.ended(), Some(false), "the end of the program ends the work");
    }

    #[test]
    fn a_program_that_tells_nothing_works_while_it_writes_and_rests_after_a_quiet_spell() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Output);
        assert_eq!(a.deadline(), None, "nothing to wait for at rest");
        assert_eq!(a.output(t, || unreachable!()), Some(true));
        assert_eq!(a.deadline(), Some(t + QUIET));
        assert_eq!(a.output(t + Duration::from_secs(1), || unreachable!()), None);
        // The deadline armed for the first output comes: the later output keeps the work on and moves the deadline.
        assert_eq!(a.due(t + QUIET, || unreachable!()), None);
        assert_eq!(a.deadline(), Some(t + Duration::from_secs(1) + QUIET));
        assert_eq!(a.due(t + Duration::from_secs(1) + QUIET, || unreachable!()), Some(false));
        assert_eq!(a.deadline(), None, "at rest nothing more is looked at");
        a.input(b"q\r", t);
        assert_eq!(a.deadline(), None, "input alone is not work");
    }

    #[test]
    fn claude_code_is_left_to_tell_its_own_status() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Claude);
        assert_eq!(a.now(), None);
        assert_eq!(a.output(t, || true), None);
        a.input(b"\r", t);
        assert_eq!((a.deadline(), a.due(t + QUIET, || true), a.ended()), (None, None, None));
    }

    #[test]
    fn the_foreground_group_of_a_fresh_terminal_is_its_leader() {
        let pty = crate::pty::Pty::open(rustam_proto::Resize { cols: 20, rows: 5, cell_w: 8, cell_h: 16 }).unwrap();
        // No process has the terminal as its controlling one: no foreground group, no command.
        assert!(!command_runs(&pty.master, std::process::id()));
    }
}
