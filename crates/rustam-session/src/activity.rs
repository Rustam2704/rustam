//! Whether the program is at work now, for a program that does not tell its own status (owner 26.11, TASK.md 39:
//! the blue of work only while work is known to go on; at rest a session reads as waiting for the owner), and, for a
//! shell, which command holds its terminal.
//!
//! The work (the dot, lead's decision w10-dot2) is the same for every program but Claude Code:
//! - output is work, and a quiet spell of `QUIET` is rest: one deadline, moved by later output when it comes due. So a
//!   loop of short commands that write stays at work, and a program that waits for input (`cat`, `less`, `ssh`, a REPL)
//!   rests once it has drawn itself. A command that writes nothing (`sleep 60`) reads as at rest: the accepted cost.
//! - the echo of the owner's own typing is not work: output that comes within `ECHO` of the owner's input and is no
//!   longer than the input can echo (`echo_room`).
//! - a shell's OSC 133 marks are taken at their word: `C` (the command starts) is work; `D` (it ended), `A` and `B` (the
//!   prompt) are rest at once, and what the shell writes until the next `C` is its prompt and line editing, not work.
//! - Claude Code tells its own status (its hooks and OSC 7501): nothing is said for it. Codex's OSC 7501 is read first
//!   by the window.
//!
//! The command a shell runs (its second line, w9-fix) is the terminal's foreground process group, named by its leader:
//! looked at `LINE_SETTLE` after a line the owner sent (a command that writes nothing takes the terminal after its line
//! was echoed) and whenever the work starts or ends, so the name changes with the work, not with every chunk of output.
//! The name and the dot may differ on purpose: "running cat" beside a dot at rest is `cat` waiting for input.
use std::time::{Duration, Instant};

/// How long a program must be quiet to read as at rest.
pub const QUIET: Duration = Duration::from_secs(2);
/// How long after the owner's input its echo is expected.
pub const ECHO: Duration = Duration::from_millis(500);
/// How long after a line sent to a shell its command has had to take the terminal: the one look that names a command
/// which writes nothing.
pub const LINE_SETTLE: Duration = Duration::from_millis(150);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The foreground process group names its command.
    Shell,
    /// The program tells its own status: the session says nothing.
    Claude,
    /// Any other program.
    Output,
}
impl Kind {
    /// The kind of the program by its name (the file name of the command) and the launch's `--claude`: only to leave
    /// Claude Code to its own status and to name a shell's command; the work is the same for the rest.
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

/// A shell's OSC 133 mark: where its command starts, or where its prompt is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark { Command, Prompt }
/// The marks in the output, also one cut between two reads.
#[derive(Debug, Default)]
struct Marks { carry: Vec<u8> }
impl Marks {
    const LEAD: &[u8] = b"\x1b]133;";
    /// The last mark in `bytes` (with what was left of the read before).
    fn last(&mut self, bytes: &[u8]) -> Option<Mark> {
        let mut seen = std::mem::take(&mut self.carry);
        seen.extend_from_slice(bytes);
        let mark = seen.windows(Self::LEAD.len() + 1).rev().find(|w| w.starts_with(Self::LEAD)).and_then(|w| match w[Self::LEAD.len()] {
            b'C' => Some(Mark::Command),
            b'A' | b'B' | b'D' => Some(Mark::Prompt),
            _ => None,
        });
        // Shorter than a whole mark: no mark is read twice.
        self.carry = seen[seen.len().saturating_sub(Self::LEAD.len())..].to_vec();
        mark
    }
}

#[derive(Debug)]
pub struct Activity {
    kind: Kind,
    working: bool,
    /// The last output that was work, while the work goes on.
    last_output: Option<Instant>,
    /// How many more bytes of output can be the echo of the owner's input, and until when.
    echo: usize,
    echo_until: Option<Instant>,
    marks: Marks,
    /// The shell said its prompt is up (OSC 133) and no command started since.
    at_prompt: bool,
    /// The command that holds a shell's terminal, by name when known (`None` inside: no name).
    held: Option<Option<String>>,
    /// The one look at a shell's terminal asked for after a line, or after a fork of the shell was found.
    look_at: Option<Instant>,
    /// The look is due.
    look_due: bool,
    /// A fork of the shell has had its one more look since the last line: the name it still has is its own.
    fork_looked: bool,
    /// What the observers were last told.
    told: rustam_proto::Activity,
}
impl Activity {
    pub fn new(kind: Kind) -> Self {
        Self { kind, working: false, last_output: None, echo: 0, echo_until: None, marks: Marks::default(), at_prompt: false,
            held: None, look_at: None, look_due: false, fork_looked: false, told: rustam_proto::Activity { working: false, command: None } }
    }
    /// What the window is told in `Welcome`: `None` for a program that tells its own status.
    pub fn now(&self) -> Option<rustam_proto::Activity> { (self.kind != Kind::Claude).then(|| self.told.clone()) }
    /// Whether a command holds a shell's terminal (as last looked at).
    pub fn holds(&self) -> bool { self.held.is_some() }
    /// The program wrote `bytes` at `now`. What changed is told by `news`.
    pub fn output(&mut self, bytes: &[u8], now: Instant) {
        if self.kind == Kind::Claude || bytes.is_empty() { return; }
        match self.marks.last(bytes) {
            Some(Mark::Command) => { self.at_prompt = false; self.work(now); }
            Some(Mark::Prompt) => { self.at_prompt = true; self.rest(); }
            None if self.at_prompt => (),
            None if self.echo_until.is_some_and(|t| now <= t) && bytes.len() <= self.echo => self.echo -= bytes.len(),
            None => { self.echo = 0; self.work(now); }
        }
    }
    /// The owner (or a paste asked of the session) sent `bytes` to the program at `now`: room for its echo, and for a
    /// line to a shell one look `LINE_SETTLE` later.
    pub fn input(&mut self, bytes: &[u8], now: Instant) {
        if self.kind == Kind::Claude { return; }
        self.echo = if self.echo_until.is_some_and(|t| now <= t) { self.echo } else { 0 } + echo_room(bytes);
        self.echo_until = Some(now + ECHO);
        if self.kind == Kind::Shell && bytes.iter().any(|b| matches!(b, b'\r' | b'\n')) {
            self.look_at = Some(now + LINE_SETTLE);
            self.fork_looked = false;
        }
    }
    /// The time the session must look again, if any.
    pub fn deadline(&self) -> Option<Instant> {
        let quiet = self.last_output.filter(|_| self.working).map(|t| t + QUIET);
        match (quiet, self.look_at) { (Some(a), Some(b)) => Some(a.min(b)), (a, b) => a.or(b) }
    }
    /// The deadline came at `now`. What changed is told by `news`.
    pub fn due(&mut self, now: Instant) {
        if self.look_at.is_some_and(|t| t <= now) { self.look_at = None; self.look_due = true; }
        if self.last_output.is_some_and(|t| t + QUIET <= now) { self.rest(); }
    }
    /// What the observers have to hear after the output, input or deadline just taken: the new state when it changed.
    /// A shell's terminal is looked at (`holder`) when a look is due or the work started or ended.
    pub fn news(&mut self, now: Instant, holder: impl FnOnce() -> Holder) -> Option<rustam_proto::Activity> {
        if self.kind == Kind::Claude { return None; }
        if self.kind == Kind::Shell && (std::mem::take(&mut self.look_due) || self.working != self.told.working) {
            self.look(holder(), now);
        }
        let now_told = rustam_proto::Activity { working: self.working, command: self.held.clone().flatten() };
        (now_told != self.told).then(|| { self.told = now_told.clone(); now_told })
    }
    /// The program ended: nothing works any more.
    pub fn ended(&mut self) -> Option<rustam_proto::Activity> {
        self.look_at = None;
        self.look_due = false;
        self.held = None;
        self.rest();
        self.news(Instant::now(), || Holder::Shell)
    }
    fn work(&mut self, now: Instant) { self.working = true; self.last_output = Some(now); }
    fn rest(&mut self) { self.working = false; self.last_output = None; }
    /// A look at `now` found `holder`. A fork of the shell has not started its program yet: it holds the terminal
    /// without a name, and one more look `LINE_SETTLE` later reads the name of the program it started — or the shell's
    /// own once more, for a shell run inside the shell.
    fn look(&mut self, holder: Holder, now: Instant) {
        self.held = match holder {
            Holder::Shell => None,
            Holder::Command(name) => Some(name),
            Holder::Forked(name) if self.fork_looked => Some(Some(name)),
            Holder::Forked(_) => {
                self.fork_looked = true;
                self.look_at = Some(self.look_at.map_or(now + LINE_SETTLE, |t| t.min(now + LINE_SETTLE)));
                Some(None)
            }
        };
    }
}

/// How many bytes of output the echo of `input` can take: a character echoes as itself; a control byte as `^X`, an
/// erase as `\b \b` (canonical mode), or the line editor's redraw of as much; the end of a line as CR LF, or as the line
/// editor's end of it (bash: bracketed paste off, `ESC [?2004l CR CR LF`).
fn echo_room(input: &[u8]) -> usize {
    input.iter().map(|b| match b { b'\r' | b'\n' => 16, 0..0x20 | 0x7f => 3, _ => 1 }).sum()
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

    fn told(working: bool, command: Option<&str>) -> Option<rustam_proto::Activity> {
        Some(rustam_proto::Activity { working, command: command.map(String::from) })
    }
    fn command(name: &str) -> Holder { Holder::Command(Some(name.into())) }
    const MS: Duration = Duration::from_millis(1);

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

    /// hour-crit-05 A1: a command that waits for input (`cat`) is named but rests; the echo of the owner's typing is not
    /// work; its output is, until a quiet spell.
    #[test]
    fn a_shell_names_its_command_and_works_only_while_output_comes() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Shell);
        assert_eq!(a.now(), told(false, None), "a fresh shell is at rest");
        // The prompt: output, work for a moment; the shell holds its terminal.
        a.output(b"$ ", t);
        assert_eq!(a.news(t, || Holder::Shell), told(true, None));
        a.due(t + QUIET);
        assert_eq!(a.news(t + QUIET, || Holder::Shell), told(false, None), "the quiet spell is rest");
        let t = t + QUIET;
        // `cat` + Enter, typed: the echo is not work.
        for (i, key) in b"cat\r".iter().enumerate() {
            let at = t + MS * (i as u32 * 50);
            a.input(&[*key], at);
            a.output(if *key == b'\r' { b"\r\n" } else { std::slice::from_ref(key) }, at + MS);
            assert_eq!(a.news(at + MS, || unreachable!("no look before the line")), None, "the echo of {:?}", *key as char);
        }
        let line = t + MS * 150;
        assert_eq!(a.deadline(), Some(line + LINE_SETTLE), "one look after the line");
        a.due(line + LINE_SETTLE);
        assert_eq!(a.news(line + LINE_SETTLE, || command("cat")), told(false, Some("cat")), "named, at rest: it waits for input");
        assert_eq!(a.deadline(), None, "nothing to wait for while cat waits");
        // A line typed into cat: its echo is not work, output past the echo's room is.
        let t = line + Duration::from_secs(10);
        a.input(b"hi\r", t);
        a.output(b"hi\r\n", t + MS);
        assert_eq!(a.news(t + MS, || unreachable!()), None, "the echo");
        a.output(b"a reply longer than what the line can echo\r\n", t + MS * 2);
        assert_eq!(a.news(t + MS * 2, || command("cat")), told(true, Some("cat")), "its output is work");
        a.due(t + MS * 2 + QUIET);
        assert_eq!(a.news(t + MS * 2 + QUIET, || command("cat")), told(false, Some("cat")));
        // Late output, past the echo's time, is work even when short.
        a.input(b"x", t + Duration::from_secs(5));
        a.output(b"x", t + Duration::from_secs(5) + ECHO + MS);
        assert_eq!(a.news(t + Duration::from_secs(5), || command("cat")), told(true, Some("cat")));
    }

    /// hour-crit-05 A2: output that keeps coming keeps the work on: one change in, one change out.
    #[test]
    fn a_loop_of_short_commands_is_one_spell_of_work() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Shell);
        a.input(b"for i in 1 2 3; do echo x; sleep 0.01; done\r", t);
        a.output(b"for i in 1 2 3; do echo x; sleep 0.01; done\r\n", t);
        let mut changes: Vec<_> = a.news(t, || unreachable!("the echo of the line")).into_iter().collect();
        for i in 0..300u32 {
            let at = t + MS * (20 * i);
            if a.deadline().is_some_and(|d| d <= at) { a.due(at); }
            a.output(b"x\r\n", at);
            // The holder flips between the shell and each command of the loop: only a start or an end looks at it.
            changes.extend(a.news(at, || if i % 2 == 0 { command("echo") } else { Holder::Shell }));
        }
        let end = t + MS * (20 * 300) + QUIET;
        a.due(end);
        changes.extend(a.news(end, || Holder::Shell));
        assert_eq!(changes, [told(true, Some("echo")).unwrap(), told(false, None).unwrap()], "6 s of a loop: two changes");
    }

    #[test]
    fn the_shells_marks_start_and_end_the_work_at_once() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Shell);
        a.output(b"\x1b]133;A\x07$ \x1b]133;B\x07", t);
        assert_eq!(a.news(t, || Holder::Shell), None, "the prompt is rest");
        // Line editing at the marked prompt (a completion list, a redraw) is not work.
        a.output(b"\x1b[2K\rlong redraw of the line with completions", t + Duration::from_secs(3));
        assert_eq!(a.news(t, || Holder::Shell), None);
        // The command starts (the mark cut between two reads) and writes; it ends: rest at once, not after a quiet spell.
        a.output(b"\r\n\x1b]1", t + Duration::from_secs(4));
        a.output(b"33;C\x07", t + Duration::from_secs(4));
        assert_eq!(a.news(t, || command("make")), told(true, Some("make")));
        a.output(b"cc -o x x.c\r\n", t + Duration::from_secs(5));
        a.output(b"\x1b]133;D;0\x07\x1b]133;A\x07$ ", t + Duration::from_secs(5));
        assert_eq!(a.news(t, || Holder::Shell), told(false, None), "its end is rest at once");
        assert_eq!(a.deadline(), None);
    }

    #[test]
    fn a_fork_of_the_shell_that_has_not_started_its_program_is_looked_at_once_more() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Shell);
        a.input(b"sleep 5\r", t);
        a.due(t + LINE_SETTLE);
        // The look finds the fork before its `exec`: held, no name yet, and one more look.
        assert_eq!(a.news(t + LINE_SETTLE, || Holder::Forked("sh".into())), None, "no name yet, the dot is at rest");
        assert!(a.holds());
        assert_eq!(a.deadline(), Some(t + LINE_SETTLE * 2));
        a.due(t + LINE_SETTLE * 2);
        assert_eq!(a.news(t + LINE_SETTLE * 2, || command("sleep")), told(false, Some("sleep")), "the program it started; silent, at rest");
        assert_eq!(a.deadline(), None, "and nothing more is looked at");
        // A shell run inside the shell keeps the shell's name after its one more look.
        let t = t + Duration::from_secs(10);
        a.input(b"sh\r", t);
        a.due(t + LINE_SETTLE);
        assert_eq!(a.news(t + LINE_SETTLE, || Holder::Forked("sh".into())), told(false, None));
        a.due(t + LINE_SETTLE * 2);
        assert_eq!(a.news(t + LINE_SETTLE * 2, || Holder::Forked("sh".into())), told(false, Some("sh")));
        assert_eq!(a.deadline(), None);
        // Back at the outer prompt: the next look says the shell holds its terminal.
        a.output(b"$ ", t + Duration::from_secs(1));
        assert_eq!(a.news(t, || Holder::Shell), told(true, None));
        assert!(!a.holds());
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
        a.output(b"drawing", t);
        assert_eq!(a.news(t, || unreachable!()), told(true, None));
        assert_eq!(a.deadline(), Some(t + QUIET));
        a.output(b"more", t + Duration::from_secs(1));
        assert_eq!(a.news(t, || unreachable!()), None);
        // The deadline armed for the first output comes: the later output keeps the work on and moves the deadline.
        a.due(t + QUIET);
        assert_eq!(a.news(t + QUIET, || unreachable!()), None);
        assert_eq!(a.deadline(), Some(t + Duration::from_secs(1) + QUIET));
        a.due(t + Duration::from_secs(1) + QUIET);
        assert_eq!(a.news(t, || unreachable!()), told(false, None));
        assert_eq!(a.deadline(), None, "at rest nothing more is looked at");
        a.input(b"q\r", t);
        assert_eq!(a.deadline(), None, "input alone is not work");
        a.output(b"q\r\n", t + MS);
        assert_eq!(a.news(t, || unreachable!()), None, "nor its echo");
        assert_eq!(a.ended(), None, "at rest already");
    }

    #[test]
    fn claude_code_is_left_to_tell_its_own_status() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Claude);
        assert_eq!(a.now(), None);
        a.output(b"x", t);
        a.input(b"\r", t);
        assert_eq!((a.deadline(), a.news(t, || command("x")), a.ended()), (None, None, None));
    }

    #[test]
    fn the_foreground_group_of_a_fresh_terminal_is_its_leader() {
        let pty = crate::pty::Pty::open(rustam_proto::Resize { cols: 20, rows: 5, cell_w: 8, cell_h: 16 }).unwrap();
        // No process has the terminal as its controlling one: no foreground group, no command.
        assert_eq!(holder(&pty.master, std::process::id()), Holder::Shell);
    }
}
