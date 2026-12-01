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
//! - a shell's own output while it holds its terminal in its line editor (its foreground process group is the shell's
//!   and the terminal is out of canonical mode, as readline, zle and fish's reader set it; looked at once per read) is
//!   its prompt, line editing and completion lists: not work. Work is the output of a command that holds the terminal,
//!   or of the shell running a command line (a loop, a builtin: the terminal is back in canonical mode). Lead's decision
//!   w12-dot3: bash's prompt with its bracketed-paste codes is longer than any echo room.
//! - a shell's OSC 133 marks are taken at their word: `C` (the command starts) is work; `D` (it ended), `A` and `B` (the
//!   prompt) are rest at once and a look at who holds the terminal. The output after a mark is read as any other.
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
    /// program (job control gives the group the terminal before `exec`), or a shell run inside the shell. `group` is its
    /// process group: what tells one fork from the next one of the same command line.
    Forked { name: String, group: u32 },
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
    /// The command that holds a shell's terminal, by name when known (`None` inside: no name).
    held: Option<Option<String>>,
    /// The one look at a shell's terminal asked for after a line, or after a fork of the shell was found.
    look_at: Option<Instant>,
    /// The look is due.
    look_due: bool,
    /// The process group of the shell's fork that has had its one more look: found again, the name it still has is its
    /// own (a shell run inside the shell). Another fork of the same command line (the next command of `a; b`, a loop,
    /// a pipeline) is another group and has its own one more look. Cleared when the shell holds its terminal again.
    looked_fork: Option<u32>,
    /// What the observers were last told.
    told: rustam_proto::Activity,
}
impl Activity {
    pub fn new(kind: Kind) -> Self {
        Self { kind, working: false, last_output: None, echo: 0, echo_until: None, marks: Marks::default(),
            held: None, look_at: None, look_due: false, looked_fork: None, told: rustam_proto::Activity { working: false, command: None } }
    }
    /// What the window is told in `Welcome`: `None` for a program that tells its own status.
    pub fn now(&self) -> Option<rustam_proto::Activity> { (self.kind != Kind::Claude).then(|| self.told.clone()) }
    /// Whether a command holds a shell's terminal (as last looked at).
    pub fn holds(&self) -> bool { self.held.is_some() }
    /// Whether the session has to tell `output` who holds the terminal: only for a shell.
    pub fn is_shell(&self) -> bool { self.kind == Kind::Shell }
    /// The program wrote `bytes` at `now`; `shell_edits`: a shell held its own terminal in its line editor when the
    /// output was read (`line_editor`, looked at once per read; always `false` for a program that is not a shell). What
    /// changed is told by `news`.
    pub fn output(&mut self, bytes: &[u8], now: Instant, shell_edits: bool) {
        if self.kind == Kind::Claude || bytes.is_empty() { return; }
        match self.marks.last(bytes) {
            Some(Mark::Command) => self.work(now),
            // The prompt: rest at once, and the command that held the terminal has given it back, so one look names no
            // command (hour-crit-06 B2: the name stuck after 133;D, as `rest` alone does not look). The marks do not stop
            // the reading of the output after them (hour-crit-06 B1: a lone 133;A left the dot dead until a 133;C).
            Some(Mark::Prompt) => {
                self.rest();
                if self.held.is_some() { self.look_due = true; }
            }
            // The shell's own output in its line editor is its prompt, its line editing and its completion lists: not
            // work (p-crit4 B3). A quiet spell still ends a command's work, so a loop does not blink.
            // A command that held the terminal at rest (`cat` waiting, then Ctrl+D) has given it back: one look names
            // no command at once (a command at work is looked at when its work ends).
            // The echo of the owner's typing at the prompt uses its room as well, so the room does not cover a command's
            // first output.
            // The line editor back after a command's work is the end of the command line, as a 133;D: rest at once (the
            // live `ls` read 2 s of work for its listing). A loop does not reach the line editor between its commands.
            None if shell_edits => {
                self.echo = self.echo.saturating_sub(bytes.len());
                if self.working { self.rest(); } else if self.held.is_some() { self.look_due = true; }
            }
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
        self.looked_fork = None;
        self.rest();
        self.news(Instant::now(), || Holder::Shell)
    }
    fn work(&mut self, now: Instant) { self.working = true; self.last_output = Some(now); }
    fn rest(&mut self) { self.working = false; self.last_output = None; }
    /// A look at `now` found `holder`. A fork of the shell has not started its program yet: it holds the terminal
    /// without a name, and one more look `LINE_SETTLE` later reads the name of the program it started — or the shell's
    /// own once more, for a shell run inside the shell. Each fork has its one more look: they are told apart by their
    /// process group (a second fork of `a; b` found while its program has not started is not named after the shell).
    fn look(&mut self, holder: Holder, now: Instant) {
        self.held = match holder {
            Holder::Shell => {
                self.looked_fork = None;
                None
            }
            Holder::Command(name) => Some(name),
            Holder::Forked { name, group } if self.looked_fork == Some(group) => Some(Some(name)),
            Holder::Forked { group, .. } => {
                self.looked_fork = Some(group);
                self.look_at = Some(self.look_at.map_or(now + LINE_SETTLE, |t| t.min(now + LINE_SETTLE)));
                // While the work goes on, the fork is the next command of the same command line (a loop): the name held
                // stays until the one more look names its program, so the name does not blink to none and back.
                Some(if self.working { self.held.clone().flatten() } else { None })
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
/// Whether the shell holds the terminal of `master` in its line editor: the shell's own group is in the foreground and
/// the terminal is out of canonical mode (readline, zle and fish's reader read key by key; the shell running a command
/// line, a builtin or a loop, has it back in canonical mode). The terminal's mode of a pseudo-terminal's master is its
/// slave's (the kernel's `tty_mode_ioctl`).
pub fn line_editor(master: &impl std::os::fd::AsRawFd, shell: u32) -> bool {
    holder(master, shell) == Holder::Shell && !canonical(master)
}
/// Whether the terminal of `master` is in canonical mode (a terminal that cannot be read counts as canonical).
fn canonical(master: &impl std::os::fd::AsRawFd) -> bool {
    // SAFETY: tcgetattr only fills the termios given, of a descriptor the session owns.
    let mut termios = unsafe { std::mem::zeroed::<libc::termios>() };
    let read = unsafe { libc::tcgetattr(master.as_raw_fd(), &raw mut termios) };
    read != 0 || termios.c_lflag & libc::ICANON != 0
}
/// `holder` over the terminal's foreground group (`None`: there is none) and a lookup of a process's name.
fn holder_of(group: Option<u32>, shell: u32, name: impl Fn(u32) -> Option<String>) -> Holder {
    match group {
        Some(group) if group != shell => match name(group) {
            Some(command) if name(shell).as_deref() == Some(command.as_str()) => Holder::Forked { name: command, group },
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
    use std::os::fd::AsRawFd;

    fn told(working: bool, command: Option<&str>) -> Option<rustam_proto::Activity> {
        Some(rustam_proto::Activity { working, command: command.map(String::from) })
    }
    fn command(name: &str) -> Holder { Holder::Command(Some(name.into())) }
    fn fork(name: &str, group: u32) -> Holder { Holder::Forked { name: name.into(), group } }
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
        // The prompt, written while the shell holds its terminal: not work.
        a.output(b"$ ", t, true);
        assert_eq!(a.news(t, || unreachable!("nothing to look at")), None, "the prompt is rest");
        assert_eq!(a.deadline(), None);
        // `cat` + Enter, typed: the echo is not work.
        for (i, key) in b"cat\r".iter().enumerate() {
            let at = t + MS * (i as u32 * 50);
            a.input(&[*key], at);
            a.output(if *key == b'\r' { b"\r\n" } else { std::slice::from_ref(key) }, at + MS, true);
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
        a.output(b"hi\r\n", t + MS, false);
        assert_eq!(a.news(t + MS, || unreachable!()), None, "the echo");
        a.output(b"a reply longer than what the line can echo\r\n", t + MS * 2, false);
        assert_eq!(a.news(t + MS * 2, || command("cat")), told(true, Some("cat")), "its output is work");
        a.due(t + MS * 2 + QUIET);
        assert_eq!(a.news(t + MS * 2 + QUIET, || command("cat")), told(false, Some("cat")));
        // Late output, past the echo's time, is work even when short.
        a.input(b"x", t + Duration::from_secs(5));
        a.output(b"x", t + Duration::from_secs(5) + ECHO + MS, false);
        assert_eq!(a.news(t + Duration::from_secs(5), || command("cat")), told(true, Some("cat")));
    }

    /// hour-crit-05 A2: output that keeps coming keeps the work on: one change in, one change out.
    #[test]
    fn a_loop_of_short_commands_is_one_spell_of_work() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Shell);
        a.input(b"for i in 1 2 3; do echo x; sleep 0.01; done\r", t);
        a.output(b"for i in 1 2 3; do echo x; sleep 0.01; done\r\n", t, true);
        let mut changes: Vec<_> = a.news(t, || unreachable!("the echo of the line")).into_iter().collect();
        for i in 0..300u32 {
            let at = t + MS * (20 * i);
            if a.deadline().is_some_and(|d| d <= at) { a.due(at); }
            a.output(b"x\r\n", at, false);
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
        a.output(b"\x1b]133;A\x07$ \x1b]133;B\x07", t, true);
        assert_eq!(a.news(t, || Holder::Shell), None, "the prompt is rest");
        // Line editing at the marked prompt (a completion list, a redraw) is not work.
        a.output(b"\x1b[2K\rlong redraw of the line with completions", t + Duration::from_secs(3), true);
        assert_eq!(a.news(t, || Holder::Shell), None);
        // The command starts (the mark cut between two reads) and writes; it ends: rest at once, not after a quiet spell.
        a.output(b"\r\n\x1b]1", t + Duration::from_secs(4), false);
        a.output(b"33;C\x07", t + Duration::from_secs(4), false);
        assert_eq!(a.news(t, || command("make")), told(true, Some("make")));
        a.output(b"cc -o x x.c\r\n", t + Duration::from_secs(5), false);
        a.output(b"\x1b]133;D;0\x07\x1b]133;A\x07$ ", t + Duration::from_secs(5), true);
        assert_eq!(a.news(t, || Holder::Shell), told(false, None), "its end is rest at once");
        assert_eq!(a.deadline(), None);
    }

    /// hour-crit-06 B1, B2: a lone prompt mark does not leave the dot dead (a command's output after it is work), and the
    /// end mark of a quiet command takes its name at once.
    #[test]
    fn the_marks_neither_stop_the_reading_nor_keep_a_name() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Shell);
        a.output(b"\x1b]133;A\x07$ ", t, true);
        assert_eq!(a.news(t, || unreachable!()), None);
        // No 133;C comes (a shell that marks only its prompt): a command's output is still work.
        a.output(b"output of make\r\n", t + MS, false);
        assert_eq!(a.news(t + MS, || command("make")), told(true, Some("make")), "not dead after a lone 133;A");
        // `sleep 4`, quiet, marked: its end mark looks at the terminal at once.
        let t = t + Duration::from_secs(10);
        a.output(b"\x1b]133;D;0\x07\x1b]133;A\x07$ ", t, true);
        assert_eq!(a.news(t, || Holder::Shell), told(false, None));
        a.input(b"sleep 4\r", t);
        a.output(b"sleep 4\r\n\x1b]133;C\x07", t + MS, false);
        assert_eq!(a.news(t + MS, || command("sleep")), told(true, Some("sleep")));
        a.due(t + MS + QUIET);
        assert_eq!(a.news(t + MS + QUIET, || command("sleep")), told(false, Some("sleep")), "quiet: at rest, still named");
        a.output(b"\x1b]133;D;0\x07\x1b]133;A\x07$ ", t + Duration::from_secs(4), true);
        assert_eq!(a.news(t + Duration::from_secs(4), || Holder::Shell), told(false, None), "its end takes the name at once");
    }

    #[test]
    fn a_fork_of_the_shell_that_has_not_started_its_program_is_looked_at_once_more() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Shell);
        a.input(b"sleep 5\r", t);
        a.due(t + LINE_SETTLE);
        // The look finds the fork before its `exec`: held, no name yet, and one more look.
        assert_eq!(a.news(t + LINE_SETTLE, || fork("sh", 40)), None, "no name yet, the dot is at rest");
        assert!(a.holds());
        assert_eq!(a.deadline(), Some(t + LINE_SETTLE * 2));
        a.due(t + LINE_SETTLE * 2);
        assert_eq!(a.news(t + LINE_SETTLE * 2, || command("sleep")), told(false, Some("sleep")), "the program it started; silent, at rest");
        assert_eq!(a.deadline(), None, "and nothing more is looked at");
        // A shell run inside the shell keeps the shell's name after its one more look.
        let t = t + Duration::from_secs(10);
        a.input(b"sh\r", t);
        a.due(t + LINE_SETTLE);
        assert_eq!(a.news(t + LINE_SETTLE, || fork("sh", 41)), told(false, None));
        a.due(t + LINE_SETTLE * 2);
        assert_eq!(a.news(t + LINE_SETTLE * 2, || fork("sh", 41)), told(false, Some("sh")));
        assert_eq!(a.deadline(), None);
        // A line typed into the inner shell, which is at its prompt again by the line's look: the same fork, named at
        // once, not dropped to no name for one more look.
        a.input(b"cd /\r", t + Duration::from_millis(500));
        a.due(t + Duration::from_millis(500) + LINE_SETTLE);
        assert_eq!(a.news(t + Duration::from_millis(500) + LINE_SETTLE, || fork("sh", 41)), None, "still sh");
        assert_eq!(a.deadline(), None);
        // Back at the outer prompt: the shell holds its terminal again, one look says so at once; the prompt is not work.
        a.output(b"$ ", t + Duration::from_secs(1), true);
        assert_eq!(a.news(t, || Holder::Shell), told(false, None));
        assert!(!a.holds());
    }

    /// A loop at work: the line's look lands on the shell's fork of the next command, before its `exec`. The name of the
    /// command before stays until the one more look names the new one: no frame without a name in the spell.
    #[test]
    fn a_fork_inside_a_loop_at_work_keeps_the_name_until_its_program_is_named() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Shell);
        a.input(b"for i in 1 2 3; do echo x; sleep 1; done\r", t);
        // More than the echo of the line can be.
        a.output(&b"x\r\n".repeat(40), t + MS * 2, false);
        assert_eq!(a.news(t + MS * 2, || command("echo")), told(true, Some("echo")));
        a.due(t + LINE_SETTLE);
        assert_eq!(a.news(t + LINE_SETTLE, || fork("bash", 40)), None, "the fork keeps the name");
        assert_eq!(a.deadline(), Some(t + LINE_SETTLE * 2));
        a.due(t + LINE_SETTLE * 2);
        assert_eq!(a.news(t + LINE_SETTLE * 2, || command("sleep")), told(true, Some("sleep")), "its program, named");
    }

    /// The previous executor's find (restsess-flaky, item 5): a second, different fork of the same command line, found
    /// before its `exec` by a look the work's start asks for, was named after the shell at once, as the first fork had
    /// had its one more look; the name stayed until the next look (the end of the work: a quiet spell or the prompt).
    /// Each fork is its own process group: the second one keeps the name held and has its own one more look.
    #[test]
    fn a_second_fork_of_one_command_line_is_not_named_after_the_shell() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Shell);
        // `sleep 1; ls -l; sleep 5`: the line's look finds the first fork before its `exec`.
        a.input(b"sleep 1; ls -l; sleep 5\r", t);
        a.due(t + LINE_SETTLE);
        assert_eq!(a.news(t + LINE_SETTLE, || fork("bash", 40)), None);
        a.due(t + LINE_SETTLE * 2);
        assert_eq!(a.news(t + LINE_SETTLE * 2, || command("sleep")), told(false, Some("sleep")));
        // `ls -l` writes and is gone; the work's start looks at the terminal while the shell's fork of `sleep 5` has it
        // and has not started its program yet.
        let w = t + Duration::from_secs(1);
        a.output(&b"total 0\r\n".repeat(40), w, false);
        assert_eq!(a.news(w, || fork("bash", 42)), told(true, Some("sleep")), "not bash: the name held stays");
        assert_eq!(a.deadline(), Some(w + LINE_SETTLE), "its own one more look");
        a.due(w + LINE_SETTLE);
        assert_eq!(a.news(w + LINE_SETTLE, || command("sleep")), None, "the program it started: sleep");
        // The outer prompt: the shell holds the terminal, the next line's fork is looked at once more again.
        a.output(b"$ ", t + Duration::from_secs(7), true);
        assert_eq!(a.news(t + Duration::from_secs(7), || Holder::Shell), told(false, None));
        let t = t + Duration::from_secs(10);
        a.input(b"sleep 9\r", t);
        a.due(t + LINE_SETTLE);
        assert_eq!(a.news(t + LINE_SETTLE, || fork("bash", 40)), None, "a group seen in an earlier line is new again");
    }

    /// p-crit4 B3: bash's prompt after a command (with its bracketed-paste codes, longer than any echo room) is written
    /// while the shell holds its terminal: not one frame of work, after a command that wrote or one that waited (`cat` +
    /// Ctrl+D), and the command's name goes at once.
    #[test]
    fn the_prompt_after_a_command_is_not_work() {
        const PROMPT: &[u8] = b"\x1b[?2004h\x1b]0;user@host:~\x07[user@host ~]$ ";
        let t = Instant::now();
        let mut a = Activity::new(Kind::Shell);
        let mut frames = Vec::new();
        // `ls` + Enter: the echo, then its listing and the prompt read in one pass once the shell has the terminal back.
        a.input(b"ls\r", t);
        a.output(b"ls\r\n\x1b[?2004l\r", t + MS, true);
        frames.extend(a.news(t + MS, || unreachable!()));
        a.due(t + LINE_SETTLE);
        frames.extend(a.news(t + LINE_SETTLE, || Holder::Shell));
        a.output(&[b"Cargo.toml  crates  target\r\n".as_slice(), PROMPT].concat(), t + LINE_SETTLE + MS, true);
        frames.extend(a.news(t + LINE_SETTLE + MS, || unreachable!("the shell holds: no look")));
        assert_eq!(frames, [], "no frame at all");
        assert_eq!(a.deadline(), None);
        // `cat` waits (at rest), Ctrl+D: the prompt is no work, and "running cat" goes at once.
        let t = t + Duration::from_secs(5);
        a.input(b"cat\r", t);
        a.output(b"cat\r\n\x1b[?2004l\r", t + MS, true);
        a.due(t + LINE_SETTLE);
        assert_eq!(a.news(t + LINE_SETTLE, || command("cat")), told(false, Some("cat")), "cat waits: at rest");
        a.input(b"\x04", t + Duration::from_secs(1));
        a.output(PROMPT, t + Duration::from_secs(1) + MS, true);
        assert_eq!(a.news(t + Duration::from_secs(1) + MS, || Holder::Shell), told(false, None), "at the prompt, no work frame");
        // Typing and Tab completion at the prompt: the shell's redraws are not work.
        a.input(b"\t", t + Duration::from_secs(9));
        a.output(b"\x07\r\nCargo.toml  crates/  target/\r\n[user@host ~]$ ca", t + Duration::from_secs(9) + ECHO * 2, true);
        assert_eq!(a.news(t + Duration::from_secs(10), || unreachable!()), None);
        // A command's output read while it holds the terminal is work.
        a.output(b"x\r\n", t + Duration::from_secs(11), false);
        assert_eq!(a.news(t + Duration::from_secs(11), || command("yes")), told(true, Some("yes")));
        // Its end: the prompt in the line editor is rest at once, not after a quiet spell.
        a.output(PROMPT, t + Duration::from_secs(11) + MS, true);
        assert_eq!(a.news(t + Duration::from_secs(11) + MS, || Holder::Shell), told(false, None));
        assert_eq!(a.deadline(), None);
    }

    #[test]
    fn the_holder_is_the_foreground_group_named_by_its_leader() {
        let names = |pid: u32| match pid { 7 => Some("bash".to_string()), 40 => Some("sleep".to_string()), 42 => Some("bash".to_string()), _ => None };
        assert_eq!(holder_of(Some(42), 7, names), fork("bash", 42), "named like the shell: a fork or a shell inside, by its group");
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
        a.output(b"drawing", t, false);
        assert_eq!(a.news(t, || unreachable!()), told(true, None));
        assert_eq!(a.deadline(), Some(t + QUIET));
        a.output(b"more", t + Duration::from_secs(1), false);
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
        a.output(b"q\r\n", t + MS, false);
        assert_eq!(a.news(t, || unreachable!()), None, "nor its echo");
        assert_eq!(a.ended(), None, "at rest already");
    }

    #[test]
    fn claude_code_is_left_to_tell_its_own_status() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Claude);
        assert_eq!(a.now(), None);
        a.output(b"x", t, false);
        a.input(b"\r", t);
        assert_eq!((a.deadline(), a.news(t, || command("x")), a.ended()), (None, None, None));
    }

    #[test]
    fn the_foreground_group_of_a_fresh_terminal_is_its_leader() {
        let pty = crate::pty::Pty::open(rustam_proto::Resize { cols: 20, rows: 5, cell_w: 8, cell_h: 16 }).unwrap();
        // No process has the terminal as its controlling one: no foreground group, no command.
        assert_eq!(holder(&pty.master, std::process::id()), Holder::Shell);
    }

    /// A line editor takes the terminal out of canonical mode: then, and only then, the shell's own output is not work.
    #[test]
    fn the_line_editor_is_the_shell_holding_a_terminal_out_of_canonical_mode() {
        let pty = crate::pty::Pty::open(rustam_proto::Resize { cols: 20, rows: 5, cell_w: 8, cell_h: 16 }).unwrap();
        assert!(!line_editor(&pty.master, std::process::id()), "a fresh terminal is canonical: a shell running a command line");
        // SAFETY: tcgetattr and tcsetattr on the test's own terminal.
        unsafe {
            let mut termios = std::mem::zeroed::<libc::termios>();
            assert_eq!(libc::tcgetattr(pty.master.as_raw_fd(), &raw mut termios), 0);
            termios.c_lflag &= !libc::ICANON;
            assert_eq!(libc::tcsetattr(pty.master.as_raw_fd(), libc::TCSANOW, &raw const termios), 0);
        }
        assert!(line_editor(&pty.master, std::process::id()), "key by key, the shell's own group: its line editor");
    }
}
