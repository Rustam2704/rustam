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
//! - who reads the terminal is looked at once per read (`Reader`): the terminal's foreground process group, whether its
//!   leader is a shell that reads the terminal itself (not waiting for a command it runs in its own group, as a shell
//!   without job control does: `sh -c …`, `bash script.sh`), and whether the terminal is read key by key (out of
//!   canonical mode, as readline, zle, fish's reader, less, a REPL or a full-screen program set it).
//! - a shell's own output in its line editor is its prompt, line editing and completion lists: not work. Lead's decision
//!   w12-dot3: bash's prompt with its bracketed-paste codes is longer than any echo room. This holds for a shell run
//!   inside the shell as well (hc-07 B3).
//! - a shell's own output by lines is either a command line it runs itself (a loop of builtins) or what it writes
//!   between two command lines (`PROMPT_COMMAND`'s title, the end of bracketed paste): one such write is not work yet;
//!   more of it before the line editor is back is (hc-07 B4: the dot blinked for a frame after every command).
//! - a command that reads key by key answers the owner's key with a redraw of any length (less's page, a REPL's line, a
//!   full-screen program): its output within `ECHO` of the owner's input is that answer, not work (hc-07 B3).
//! - a shell's OSC 133 marks are taken at their word: `C` (the command starts) is work; `D` (it ended), `A` and `B` (the
//!   prompt) are rest at once and a look at who holds the terminal. The output after a mark is read as any other.
//! - Claude Code tells its own status (its hooks and OSC 7501): nothing is said for it. Codex's OSC 7501 is read first
//!   by the window.
//!
//! The command a shell runs (its second line, w9-fix) is the terminal's foreground process group, named by its leader,
//! or by its oldest live member once the leader is gone (`seq … | less` after `seq` ended, hc-07 B2); for a shell that
//! runs its commands in its own group, by the oldest other member of that group. It is looked at `LINE_SETTLE` after a
//! line the owner sent (a command that writes nothing takes the terminal after its line was echoed) and whenever the
//! work starts or ends, so the name changes with the work, not with every chunk of output. The one look after a line
//! stays a look at a time: Linux tells nobody when a terminal's foreground group changes (no packet-mode flag, no
//! signal to the master's side), and the exec events of the process connector come for every process of the machine,
//! not for one session, and a line of builtins that waits (`read`) would hear them with no end.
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

/// Who reads the terminal when output is read, and how (`reader`, looked at once per read).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reader {
    /// A shell reads it itself, key by key: its line editor (the session's shell, or a shell run inside it).
    LineEditor,
    /// A shell reads it itself, by lines: it runs a command line itself (builtins, a loop) or is between two. The shell
    /// by its pid (a shell run inside the shell writes its last line as it leaves, before the outer one's next prompt).
    Shell(u32),
    /// A command reads it key by key (less, a REPL, a full-screen program).
    Keys,
    /// A command reads it by lines, or nothing is known of the reader.
    Lines,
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
    /// A shell's own output by lines, read at rest: not work yet. More of it within `QUIET`, before the line editor is
    /// back, is a command line the shell runs itself (work); the line editor back drops it (it was written between two
    /// command lines).
    pending: Option<(Instant, u32)>,
    /// The terminal's foreground group at the last read (`None` before the first).
    seen_group: Option<Option<u32>>,
    /// Until when output answers the owner's input to a command read key by key (`ECHO` after it).
    answer_until: Option<Instant>,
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
        Self { kind, working: false, last_output: None, echo: 0, echo_until: None, pending: None, seen_group: None, answer_until: None, marks: Marks::default(),
            held: None, look_at: None, look_due: false, looked_fork: None, told: rustam_proto::Activity { working: false, command: None } }
    }
    /// What the window is told in `Welcome`: `None` for a program that tells its own status.
    pub fn now(&self) -> Option<rustam_proto::Activity> { (self.kind != Kind::Claude).then(|| self.told.clone()) }
    /// Whether a command holds a shell's terminal (as last looked at).
    pub fn holds(&self) -> bool { self.held.is_some() }
    /// Who reads the terminal of `master` now (`Reader`), for output read now; `shell` is the session's shell (the leader
    /// of its own group), `procs` the processes the session may hold (the job, or the whole machine). Looked at once
    /// per read; what does not change the reading is not looked at (a shell's group at work by lines).
    /// At rest, a group read key by key that has taken a shell's terminal since the last read has who holds it looked at
    /// (`news`): a shell run inside the shell at its prompt, a command answering a key, also when the look after the line
    /// came before the command had the terminal. At work only its start and end look, so a loop's name does not blink.
    pub fn reader(&mut self, master: &impl std::os::fd::AsRawFd, shell: u32) -> Reader {
        let keys = !canonical(master);
        match self.kind {
            Kind::Claude => Reader::Lines,
            Kind::Output => if keys { Reader::Keys } else { Reader::Lines },
            Kind::Shell => {
                let group = foreground(master);
                let reader = reader_of(group, keys, shell, self.working, comm, |pid| !job_control(pid) || waits_for_a_command(pid));
                // Only a group read key by key: a command by lines that just took the terminal writes its first output
                // as work, and the work's start looks (a frame at rest before it would split the spell).
                if self.seen_group.replace(group) != Some(group) && !self.working && keys { self.look_due = true; }
                reader
            }
        }
    }
    /// The program wrote `bytes` at `now`, read while `reader` read the terminal (`reader`). What changed is told by
    /// `news`.
    pub fn output(&mut self, bytes: &[u8], now: Instant, reader: Reader) {
        if self.kind == Kind::Claude || bytes.is_empty() { return; }
        let in_echo_time = self.echo_until.is_some_and(|t| now <= t);
        match self.marks.last(bytes) {
            Some(Mark::Command) => { self.pending = None; self.work(now); }
            // The prompt: rest at once, and the command that held the terminal has given it back, so one look names no
            // command (hour-crit-06 B2: the name stuck after 133;D, as `rest` alone does not look). The marks do not stop
            // the reading of the output after them (hour-crit-06 B1: a lone 133;A left the dot dead until a 133;C).
            Some(Mark::Prompt) => {
                self.pending = None;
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
            // What the shell wrote by lines before it (`pending`) was written between two command lines.
            None if reader == Reader::LineEditor => {
                self.echo = self.echo.saturating_sub(bytes.len());
                self.pending = None;
                if self.working { self.rest(); } else if self.held.is_some() { self.look_due = true; }
            }
            // A command read key by key answers the owner's key: a redraw of any length (hc-07 B3: a space in less, an
            // Enter in python read 2 s of work each), also once it has put the terminal back to lines for it (less
            // leaving on `q`, a REPL running the line).
            None if (reader == Reader::Keys && in_echo_time) || self.answer_until.is_some_and(|t| now <= t) => self.pending = None,
            None if in_echo_time && bytes.len() <= self.echo => self.echo -= bytes.len(),
            // The shell's own output by lines at rest: one write is not work yet (hc-07 B4: `PROMPT_COMMAND`'s title,
            // written by lines before the line editor takes the terminal, read a frame of work after every command).
            // More of it, from the same shell within a quiet spell, is work (below).
            None if let Reader::Shell(shell) = reader && !self.working && self.pending.is_none_or(|(p, s)| s != shell || now >= p + QUIET) => {
                self.echo = 0;
                self.pending = Some((now, shell));
            }
            None => { self.echo = 0; self.pending = None; self.work(now); }
        }
    }
    /// The owner (or a paste asked of the session) sent `bytes` to the program at `now`, while `reader` read the terminal:
    /// room for its echo, time for the answer of a command read key by key, and for a line to a shell one look
    /// `LINE_SETTLE` later.
    pub fn input(&mut self, bytes: &[u8], now: Instant, reader: Reader) {
        if self.kind == Kind::Claude { return; }
        self.echo = if self.echo_until.is_some_and(|t| now <= t) { self.echo } else { 0 } + echo_room(bytes);
        self.echo_until = Some(now + ECHO);
        if reader == Reader::Keys { self.answer_until = Some(now + ECHO); }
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
        self.pending = None;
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
/// leads its own (the session starts it with `setsid`, and a shell with job control gives each command its own group),
/// or when `shell` waits for a command it runs in its own group (a shell without job control). The command's name is
/// the one of its group's leader, or of the oldest live process of the group (`procs`: the processes to look among)
/// once the leader is gone or the group is the shell's own.
pub fn holder(master: &impl std::os::fd::AsRawFd, shell: u32, procs: impl FnOnce() -> Vec<u32>) -> Holder {
    holder_of(foreground(master), shell, comm, waits_for_a_command, || procs().into_iter().filter_map(member).collect())
}
/// The terminal's foreground process group of `master` (`None`: there is none).
fn foreground(master: &impl std::os::fd::AsRawFd) -> Option<u32> {
    // SAFETY: tcgetpgrp only reads the terminal's foreground process group of a descriptor the session owns.
    let group = unsafe { libc::tcgetpgrp(master.as_raw_fd()) };
    u32::try_from(group).ok().filter(|g| *g > 0)
}
/// Whether the terminal of `master` is in canonical mode (a terminal that cannot be read counts as canonical). The
/// terminal's mode of a pseudo-terminal's master is its slave's (the kernel's `tty_mode_ioctl`).
fn canonical(master: &impl std::os::fd::AsRawFd) -> bool {
    // SAFETY: tcgetattr only fills the termios given, of a descriptor the session owns.
    let mut termios = unsafe { std::mem::zeroed::<libc::termios>() };
    let read = unsafe { libc::tcgetattr(master.as_raw_fd(), &raw mut termios) };
    read != 0 || termios.c_lflag & libc::ICANON != 0
}
/// `Reader` over the terminal's foreground group (`None`: there is none, read as the shell's), whether it is read key by
/// key, the session's `shell`, whether the work goes on, a lookup of a process's name and whether a shell is away from
/// its terminal (`away`: it has no job control, or it waits for a child). A shell reads its terminal itself, in a line
/// editor or between its command lines, when it leads the foreground group (the session's shell, or a group led by a
/// process named as a shell: a shell run inside the shell), has job control (it ignores SIGTTOU, as every shell that
/// hands its terminal to its jobs must: an interactive one) and does not wait for a command. A shell without job control
/// (`sh -c …`, `bash script.sh`) has no line editor: its commands run in its own group, and what it writes itself, even
/// out of canonical mode (`stty -icanon` in a script), is a command's output (hc-07 B1, as in 0e5eae4).
/// At work by lines a shell and a command read the same (more output is more work): nothing more is looked at.
fn reader_of(group: Option<u32>, keys: bool, shell: u32, working: bool, name: impl Fn(u32) -> Option<String>, away: impl Fn(u32) -> bool) -> Reader {
    let leader = group.unwrap_or(shell);
    let shell_reads = (keys || !working)
        && (leader == shell || name(leader).is_some_and(|n| rustam_proto::is_shell(n.strip_prefix('-').unwrap_or(&n))))
        && !away(leader);
    match (shell_reads, keys) {
        (true, true) => Reader::LineEditor,
        (true, false) => Reader::Shell(leader),
        (false, true) => Reader::Keys,
        (false, false) => Reader::Lines,
    }
}
/// A process of the session: its pid, its process group and its start time (in clock ticks since boot).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Member { pid: u32, group: u32, start: u64 }
/// `holder` over the terminal's foreground group, a lookup of a process's name, whether a process waits for a child, and
/// the processes to look among (asked for only when the name of a group's leader is not the command's).
fn holder_of(group: Option<u32>, shell: u32, name: impl Fn(u32) -> Option<String>, waits: impl Fn(u32) -> bool,
    members: impl FnOnce() -> Vec<Member>) -> Holder {
    let oldest_of = |group: u32, members: Vec<Member>| members.into_iter().filter(|m| m.group == group && m.pid != group)
        .min_by_key(|m| (m.start, m.pid)).map(|m| m.pid);
    match group {
        Some(group) if group != shell => match name(group) {
            Some(command) if name(shell).as_deref() == Some(command.as_str()) => Holder::Forked { name: command, group },
            Some(command) => Holder::Command(Some(command)),
            // The leader is gone (the first process of a pipeline ended): the group is named by a process left in it.
            None => Holder::Command(oldest_of(group, members()).and_then(name)),
        },
        // A shell without job control waits for the command it runs in its own group (a shell that waits for none there,
        // as bash's `wait` for a job of its own group, holds its terminal itself).
        _ if waits(shell) => oldest_of(shell, members()).map_or(Holder::Shell, |pid| Holder::Command(name(pid))),
        _ => Holder::Shell,
    }
}
/// The name of process `pid` (`/proc/<pid>/comm`); `None` once it is gone.
fn comm(pid: u32) -> Option<String> {
    std::fs::read_to_string(format!("/proc/{pid}/comm")).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}
/// Whether process `pid` waits for a child (`/proc/<pid>/wchan` is the kernel's `do_wait`: `wait4`, `waitid`): a shell
/// that runs a command and waits for it does not read its terminal.
fn waits_for_a_command(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/wchan")).is_ok_and(|w| w.trim() == "do_wait")
}
/// Whether process `pid` has job control: it ignores SIGTTOU (`/proc/<pid>/status`, `SigIgn`), as a shell that gives its
/// terminal to its jobs must (bash, zsh and fish do when interactive; `sh -c` and a script do not).
fn job_control(pid: u32) -> bool {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    let ignored = status.lines().find_map(|l| l.strip_prefix("SigIgn:")).and_then(|m| u64::from_str_radix(m.trim(), 16).ok());
    ignored.is_some_and(|mask| mask & (1 << (libc::SIGTTOU - 1)) != 0)
}
/// Process `pid` with its group and start time (`/proc/<pid>/stat`); `None` once it is gone.
fn member(pid: u32) -> Option<Member> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name in parentheses may hold spaces and parentheses: the fields after it count from the last ')'.
    let fields: Vec<&str> = stat.get(stat.rfind(')')? + 1..)?.split_whitespace().collect();
    Some(Member { pid, group: fields.get(2)?.parse().ok()?, start: fields.get(19)?.parse().ok()? })
}
/// Every process of the machine: what a session without its job's cgroup (`--no-cgroup`) looks among.
pub fn all_pids() -> Vec<u32> {
    std::fs::read_dir("/proc").map(|dir| dir.filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok()).collect()).unwrap_or_default()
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
    const EDITOR: Reader = Reader::LineEditor;
    const LINES: Reader = Reader::Lines;
    /// Input while no command reads key by key.
    fn input(a: &mut Activity, bytes: &[u8], now: Instant) { a.input(bytes, now, LINES) }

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
        a.output(b"$ ", t, EDITOR);
        assert_eq!(a.news(t, || unreachable!("nothing to look at")), None, "the prompt is rest");
        assert_eq!(a.deadline(), None);
        // `cat` + Enter, typed: the echo is not work.
        for (i, key) in b"cat\r".iter().enumerate() {
            let at = t + MS * (i as u32 * 50);
            input(&mut a,&[*key], at);
            a.output(if *key == b'\r' { b"\r\n" } else { std::slice::from_ref(key) }, at + MS, EDITOR);
            assert_eq!(a.news(at + MS, || unreachable!("no look before the line")), None, "the echo of {:?}", *key as char);
        }
        let line = t + MS * 150;
        assert_eq!(a.deadline(), Some(line + LINE_SETTLE), "one look after the line");
        a.due(line + LINE_SETTLE);
        assert_eq!(a.news(line + LINE_SETTLE, || command("cat")), told(false, Some("cat")), "named, at rest: it waits for input");
        assert_eq!(a.deadline(), None, "nothing to wait for while cat waits");
        // A line typed into cat: its echo is not work, output past the echo's room is.
        let t = line + Duration::from_secs(10);
        input(&mut a,b"hi\r", t);
        a.output(b"hi\r\n", t + MS, LINES);
        assert_eq!(a.news(t + MS, || unreachable!()), None, "the echo");
        a.output(b"a reply longer than what the line can echo\r\n", t + MS * 2, LINES);
        assert_eq!(a.news(t + MS * 2, || command("cat")), told(true, Some("cat")), "its output is work");
        a.due(t + MS * 2 + QUIET);
        assert_eq!(a.news(t + MS * 2 + QUIET, || command("cat")), told(false, Some("cat")));
        // Late output, past the echo's time, is work even when short.
        input(&mut a,b"x", t + Duration::from_secs(5));
        a.output(b"x", t + Duration::from_secs(5) + ECHO + MS, LINES);
        assert_eq!(a.news(t + Duration::from_secs(5), || command("cat")), told(true, Some("cat")));
    }

    /// hour-crit-05 A2: output that keeps coming keeps the work on: one change in, one change out.
    #[test]
    fn a_loop_of_short_commands_is_one_spell_of_work() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Shell);
        input(&mut a,b"for i in 1 2 3; do echo x; sleep 0.01; done\r", t);
        a.output(b"for i in 1 2 3; do echo x; sleep 0.01; done\r\n", t, EDITOR);
        let mut changes: Vec<_> = a.news(t, || unreachable!("the echo of the line")).into_iter().collect();
        for i in 0..300u32 {
            let at = t + MS * (20 * i);
            if a.deadline().is_some_and(|d| d <= at) { a.due(at); }
            a.output(b"x\r\n", at, LINES);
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
        a.output(b"\x1b]133;A\x07$ \x1b]133;B\x07", t, EDITOR);
        assert_eq!(a.news(t, || Holder::Shell), None, "the prompt is rest");
        // Line editing at the marked prompt (a completion list, a redraw) is not work.
        a.output(b"\x1b[2K\rlong redraw of the line with completions", t + Duration::from_secs(3), EDITOR);
        assert_eq!(a.news(t, || Holder::Shell), None);
        // The command starts (the mark cut between two reads) and writes; it ends: rest at once, not after a quiet spell.
        a.output(b"\r\n\x1b]1", t + Duration::from_secs(4), LINES);
        a.output(b"33;C\x07", t + Duration::from_secs(4), LINES);
        assert_eq!(a.news(t, || command("make")), told(true, Some("make")));
        a.output(b"cc -o x x.c\r\n", t + Duration::from_secs(5), LINES);
        a.output(b"\x1b]133;D;0\x07\x1b]133;A\x07$ ", t + Duration::from_secs(5), EDITOR);
        assert_eq!(a.news(t, || Holder::Shell), told(false, None), "its end is rest at once");
        assert_eq!(a.deadline(), None);
    }

    /// hour-crit-06 B1, B2: a lone prompt mark does not leave the dot dead (a command's output after it is work), and the
    /// end mark of a quiet command takes its name at once.
    #[test]
    fn the_marks_neither_stop_the_reading_nor_keep_a_name() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Shell);
        a.output(b"\x1b]133;A\x07$ ", t, EDITOR);
        assert_eq!(a.news(t, || unreachable!()), None);
        // No 133;C comes (a shell that marks only its prompt): a command's output is still work.
        a.output(b"output of make\r\n", t + MS, LINES);
        assert_eq!(a.news(t + MS, || command("make")), told(true, Some("make")), "not dead after a lone 133;A");
        // `sleep 4`, quiet, marked: its end mark looks at the terminal at once.
        let t = t + Duration::from_secs(10);
        a.output(b"\x1b]133;D;0\x07\x1b]133;A\x07$ ", t, EDITOR);
        assert_eq!(a.news(t, || Holder::Shell), told(false, None));
        input(&mut a,b"sleep 4\r", t);
        a.output(b"sleep 4\r\n\x1b]133;C\x07", t + MS, LINES);
        assert_eq!(a.news(t + MS, || command("sleep")), told(true, Some("sleep")));
        a.due(t + MS + QUIET);
        assert_eq!(a.news(t + MS + QUIET, || command("sleep")), told(false, Some("sleep")), "quiet: at rest, still named");
        a.output(b"\x1b]133;D;0\x07\x1b]133;A\x07$ ", t + Duration::from_secs(4), EDITOR);
        assert_eq!(a.news(t + Duration::from_secs(4), || Holder::Shell), told(false, None), "its end takes the name at once");
    }

    #[test]
    fn a_fork_of_the_shell_that_has_not_started_its_program_is_looked_at_once_more() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Shell);
        input(&mut a,b"sleep 5\r", t);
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
        input(&mut a,b"sh\r", t);
        a.due(t + LINE_SETTLE);
        assert_eq!(a.news(t + LINE_SETTLE, || fork("sh", 41)), told(false, None));
        a.due(t + LINE_SETTLE * 2);
        assert_eq!(a.news(t + LINE_SETTLE * 2, || fork("sh", 41)), told(false, Some("sh")));
        assert_eq!(a.deadline(), None);
        // A line typed into the inner shell, which is at its prompt again by the line's look: the same fork, named at
        // once, not dropped to no name for one more look.
        input(&mut a,b"cd /\r", t + Duration::from_millis(500));
        a.due(t + Duration::from_millis(500) + LINE_SETTLE);
        assert_eq!(a.news(t + Duration::from_millis(500) + LINE_SETTLE, || fork("sh", 41)), None, "still sh");
        assert_eq!(a.deadline(), None);
        // Back at the outer prompt: the shell holds its terminal again, one look says so at once; the prompt is not work.
        a.output(b"$ ", t + Duration::from_secs(1), EDITOR);
        assert_eq!(a.news(t, || Holder::Shell), told(false, None));
        assert!(!a.holds());
    }

    /// A loop at work: the line's look lands on the shell's fork of the next command, before its `exec`. The name of the
    /// command before stays until the one more look names the new one: no frame without a name in the spell.
    #[test]
    fn a_fork_inside_a_loop_at_work_keeps_the_name_until_its_program_is_named() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Shell);
        input(&mut a,b"for i in 1 2 3; do echo x; sleep 1; done\r", t);
        // More than the echo of the line can be.
        a.output(&b"x\r\n".repeat(40), t + MS * 2, LINES);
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
        input(&mut a,b"sleep 1; ls -l; sleep 5\r", t);
        a.due(t + LINE_SETTLE);
        assert_eq!(a.news(t + LINE_SETTLE, || fork("bash", 40)), None);
        a.due(t + LINE_SETTLE * 2);
        assert_eq!(a.news(t + LINE_SETTLE * 2, || command("sleep")), told(false, Some("sleep")));
        // `ls -l` writes and is gone; the work's start looks at the terminal while the shell's fork of `sleep 5` has it
        // and has not started its program yet.
        let w = t + Duration::from_secs(1);
        a.output(&b"total 0\r\n".repeat(40), w, LINES);
        assert_eq!(a.news(w, || fork("bash", 42)), told(true, Some("sleep")), "not bash: the name held stays");
        assert_eq!(a.deadline(), Some(w + LINE_SETTLE), "its own one more look");
        a.due(w + LINE_SETTLE);
        assert_eq!(a.news(w + LINE_SETTLE, || command("sleep")), None, "the program it started: sleep");
        // The outer prompt: the shell holds the terminal, the next line's fork is looked at once more again.
        a.output(b"$ ", t + Duration::from_secs(7), EDITOR);
        assert_eq!(a.news(t + Duration::from_secs(7), || Holder::Shell), told(false, None));
        let t = t + Duration::from_secs(10);
        input(&mut a,b"sleep 9\r", t);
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
        input(&mut a,b"ls\r", t);
        a.output(b"ls\r\n\x1b[?2004l\r", t + MS, EDITOR);
        frames.extend(a.news(t + MS, || unreachable!()));
        a.due(t + LINE_SETTLE);
        frames.extend(a.news(t + LINE_SETTLE, || Holder::Shell));
        a.output(&[b"Cargo.toml  crates  target\r\n".as_slice(), PROMPT].concat(), t + LINE_SETTLE + MS, EDITOR);
        frames.extend(a.news(t + LINE_SETTLE + MS, || unreachable!("the shell holds: no look")));
        assert_eq!(frames, [], "no frame at all");
        assert_eq!(a.deadline(), None);
        // `cat` waits (at rest), Ctrl+D: the prompt is no work, and "running cat" goes at once.
        let t = t + Duration::from_secs(5);
        input(&mut a,b"cat\r", t);
        a.output(b"cat\r\n\x1b[?2004l\r", t + MS, EDITOR);
        a.due(t + LINE_SETTLE);
        assert_eq!(a.news(t + LINE_SETTLE, || command("cat")), told(false, Some("cat")), "cat waits: at rest");
        input(&mut a,b"\x04", t + Duration::from_secs(1));
        a.output(PROMPT, t + Duration::from_secs(1) + MS, EDITOR);
        assert_eq!(a.news(t + Duration::from_secs(1) + MS, || Holder::Shell), told(false, None), "at the prompt, no work frame");
        // Typing and Tab completion at the prompt: the shell's redraws are not work.
        input(&mut a,b"\t", t + Duration::from_secs(9));
        a.output(b"\x07\r\nCargo.toml  crates/  target/\r\n[user@host ~]$ ca", t + Duration::from_secs(9) + ECHO * 2, EDITOR);
        assert_eq!(a.news(t + Duration::from_secs(10), || unreachable!()), None);
        // A command's output read while it holds the terminal is work.
        a.output(b"x\r\n", t + Duration::from_secs(11), LINES);
        assert_eq!(a.news(t + Duration::from_secs(11), || command("yes")), told(true, Some("yes")));
        // Its end: the prompt in the line editor is rest at once, not after a quiet spell.
        a.output(PROMPT, t + Duration::from_secs(11) + MS, EDITOR);
        assert_eq!(a.news(t + Duration::from_secs(11) + MS, || Holder::Shell), told(false, None));
        assert_eq!(a.deadline(), None);
    }

    #[test]
    fn the_holder_is_the_foreground_group_named_by_its_leader() {
        let names = |pid: u32| match pid {
            7 => Some("bash".to_string()), 40 => Some("sleep".to_string()), 42 => Some("bash".to_string()), 44 => Some("less".to_string()),
            45 => Some("yes".to_string()), 46 => Some("head".to_string()), _ => None,
        };
        let idle = |_| false;
        let none = || unreachable!("the leader names the group");
        assert_eq!(holder_of(Some(42), 7, names, idle, none), fork("bash", 42), "named like the shell: a fork or a shell inside, by its group");
        assert_eq!(holder_of(Some(7), 7, |_| unreachable!(), idle, none), Holder::Shell, "the shell's own group");
        assert_eq!(holder_of(None, 7, |_| unreachable!(), idle, none), Holder::Shell, "no foreground group");
        assert_eq!(holder_of(Some(40), 7, names, idle, none), command("sleep"));
        // hc-07 B2: `seq … | less` after `seq` ended: the group is named by the process left in it, not "at the prompt".
        let pipeline = || vec![Member { pid: 7, group: 7, start: 1 }, Member { pid: 44, group: 41, start: 5 }, Member { pid: 99, group: 98, start: 2 }];
        assert_eq!(holder_of(Some(41), 7, names, idle, pipeline), command("less"), "a leader that is gone: a member left");
        assert_eq!(holder_of(Some(41), 7, names, idle, Vec::new), Holder::Command(None), "a group with no one left");
        // hc-07 B1: a shell without job control runs `yes | head` in its own group and waits: the oldest of them holds.
        let own = || vec![Member { pid: 7, group: 7, start: 1 }, Member { pid: 46, group: 7, start: 9 }, Member { pid: 45, group: 7, start: 8 }];
        assert_eq!(holder_of(Some(7), 7, names, |pid| pid == 7, own), command("yes"), "the shell waits for its command");
        assert_eq!(holder_of(Some(7), 7, names, |pid| pid == 7, || vec![Member { pid: 7, group: 7, start: 1 }]), Holder::Shell,
            "a shell that waits for no process of its group (`wait` for a job) holds its terminal");
        assert_eq!(comm(std::process::id()).as_deref().map(|n| !n.is_empty()), Some(true), "a live process has a name");
        let me = member(std::process::id()).unwrap();
        // SAFETY: getpgrp only reads the calling process's group.
        assert_eq!((me.pid, me.group), (std::process::id(), unsafe { libc::getpgrp() } as u32));
        assert!(all_pids().contains(&std::process::id()));
    }

    /// hc-07 B1, B3: who reads the terminal. The session's shell or a shell run inside it reads it itself unless it waits
    /// for a command it runs in its own group; key by key it is its line editor.
    #[test]
    fn the_reader_is_a_shell_only_while_the_shell_itself_reads() {
        let names = |pid: u32| match pid { 7 => Some("bash".to_string()), 42 => Some("-zsh".to_string()), 44 => Some("less".to_string()), _ => None };
        let idle = |_| false;
        assert_eq!(reader_of(Some(7), true, 7, false, names, idle), Reader::LineEditor, "the shell at its prompt");
        assert_eq!(reader_of(None, true, 7, false, names, idle), Reader::LineEditor, "no foreground group: the shell's");
        assert_eq!(reader_of(Some(7), false, 7, false, names, idle), Reader::Shell(7), "the shell runs a line itself");
        assert_eq!(reader_of(Some(42), true, 7, false, names, idle), Reader::LineEditor, "a shell run inside the shell");
        assert_eq!(reader_of(Some(44), true, 7, false, names, idle), Reader::Keys, "less");
        assert_eq!(reader_of(Some(44), false, 7, false, names, idle), Reader::Lines);
        assert_eq!(reader_of(Some(41), true, 7, false, names, idle), Reader::Keys, "a group whose leader is gone");
        // `sh -c 'stty -icanon; codex'`: the shell waits for the command in its own group, which reads key by key.
        assert_eq!(reader_of(Some(7), true, 7, false, names, |pid| pid == 7), Reader::Keys, "a shell without job control waits");
        assert_eq!(reader_of(Some(7), false, 7, false, names, |pid| pid == 7), Reader::Lines);
        assert_eq!(reader_of(Some(42), false, 7, false, names, |pid| pid == 42), Reader::Lines, "a script run by hand waits for its command");
        // At work by lines nothing more is looked at: a shell and a command read the same.
        assert_eq!(reader_of(Some(7), false, 7, true, |_| unreachable!(), |_| unreachable!()), Reader::Lines);
    }

    /// hc-07 B1: a raw-mode command of a shell without job control writes on its own: work, as in 0e5eae4.
    #[test]
    fn a_key_by_key_command_writing_on_its_own_is_work() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Shell);
        a.output(b"drawn by codex", t, Reader::Keys);
        assert_eq!(a.news(t, || command("codex")), told(true, Some("codex")));
    }

    /// hc-07 B3: a command read key by key (less, python, a shell inside the shell) answers each key of the owner's with a
    /// redraw of any length: not work; its output with no key before it is.
    #[test]
    fn the_answer_to_a_key_is_not_work() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Shell);
        // less: a space, a whole page redrawn.
        a.input(b" ", t, Reader::Keys);
        a.output(&b"line of the page\r\n".repeat(60), t + MS * 5, Reader::Keys);
        assert_eq!(a.news(t + MS * 5, || unreachable!("no change, no look")), None, "a page of less on a space");
        // python: Enter, the result by lines (the REPL has put the terminal back to lines to run it), the next prompt key
        // by key.
        a.input(b"\r", t + Duration::from_secs(3), Reader::Keys);
        a.output(b"\r\n", t + Duration::from_secs(3) + MS, Reader::Keys);
        a.output(b"[0, 1, 4, 9, 16, 25, 36, 49, 64, 81, 100]\r\n", t + Duration::from_secs(3) + MS * 2, LINES);
        a.output(b"\x1b[?2004h>>> \x1b[K", t + Duration::from_secs(3) + MS * 3, Reader::Keys);
        assert_eq!(a.news(t + Duration::from_secs(3) + MS * 3, || unreachable!()), None, "a list comprehension in python");
        // less leaves on `q`: it put the terminal back to lines before it wrote its last screen.
        a.input(b"q", t + Duration::from_secs(5), Reader::Keys);
        a.output(b"\r\x1b[K\x1b[?1049l\x1b[23;0;0t\r\x1b[?1l\x1b>", t + Duration::from_secs(5) + MS, LINES);
        assert_eq!(a.news(t + Duration::from_secs(5) + MS, || unreachable!()), None, "less leaving");
        // The same bytes from a command read by lines (`cat` waiting) are work: their room is the echo's.
        input(&mut a, b"q", t + Duration::from_secs(7));
        a.output(b"\r\x1b[K\x1b[?1049l\x1b[23;0;0t\r\x1b[?1l\x1b>", t + Duration::from_secs(7) + MS, LINES);
        assert_eq!(a.news(t + Duration::from_secs(7) + MS, || command("cat")), told(true, Some("cat")));
        a.due(t + Duration::from_secs(7) + MS + QUIET);
        assert_eq!(a.news(t + Duration::from_secs(7) + MS + QUIET, || command("cat")), told(false, Some("cat")));
        a.output(b"$ ", t + Duration::from_secs(9), EDITOR);
        assert_eq!(a.news(t + Duration::from_secs(9), || Holder::Shell), told(false, None), "cat ends");
        // A shell run inside the shell: Backspace and Enter are its line editor; `true` with its `PROMPT_COMMAND`.
        let t = t + Duration::from_secs(10);
        input(&mut a,b"\x7f", t);
        a.output(b"\x08\x1b[K", t + MS, EDITOR);
        input(&mut a,b"\r", t + Duration::from_secs(1));
        a.output(b"\r\n\x1b[?2004l\r", t + Duration::from_secs(1) + MS, EDITOR);
        a.output(b"\x1b]0;user@host:~\x07", t + Duration::from_secs(1) + MS * 2, Reader::Shell(7));
        a.output(b"\x1b[?2004h[user@host ~]$ ", t + Duration::from_secs(1) + MS * 3, EDITOR);
        assert_eq!(a.news(t + Duration::from_secs(1) + MS * 3, || unreachable!()), None, "keys of a shell inside the shell");
        // Output of a command read key by key with no key before it is work (less fed by a pipe, a full-screen program).
        a.output(b"more lines came in", t + Duration::from_secs(5), Reader::Keys);
        assert_eq!(a.news(t + Duration::from_secs(5), || command("less")), told(true, Some("less")));
    }

    /// hc-07 B4: the owner's bash with `PROMPT_COMMAND` (its title is written by lines, before readline takes the terminal):
    /// after a command that writes nothing, no frame of work; a loop of builtins that writes is work.
    #[test]
    fn what_a_shell_writes_between_two_command_lines_is_not_work() {
        const TITLE: &[u8] = b"\x1b]0;user@host:~/a/longer/folder\x07";
        const PROMPT: &[u8] = b"\x1b[?2004h[user@host folder]$ ";
        let t = Instant::now();
        let mut a = Activity::new(Kind::Shell);
        let mut frames = Vec::new();
        // `sleep 1; true`: the title comes past the echo's time.
        input(&mut a,b"sleep 1; true\r", t);
        a.output(b"sleep 1; true\r\n\x1b[?2004l\r", t + MS, EDITOR);
        a.due(t + LINE_SETTLE);
        frames.extend(a.news(t + LINE_SETTLE, || command("sleep")));
        a.output(TITLE, t + Duration::from_secs(1), Reader::Shell(7));
        frames.extend(a.news(t + Duration::from_secs(1), || unreachable!("no change, no look")));
        a.output(PROMPT, t + Duration::from_secs(1) + MS, EDITOR);
        frames.extend(a.news(t + Duration::from_secs(1) + MS, || Holder::Shell));
        assert_eq!(frames, [told(false, Some("sleep")).unwrap(), told(false, None).unwrap()], "named, then at the prompt: no work");
        // `while :; do echo x; done`: more of the shell's own output follows: work from the second write on.
        let t = t + Duration::from_secs(10);
        a.output(b"x\r\nx\r\nx\r\nx\r\nx\r\nx\r\nx\r\nx\r\nx\r\n", t, Reader::Shell(7));
        assert_eq!(a.news(t, || unreachable!()), None, "one write: not yet");
        a.output(b"x\r\nx\r\nx\r\n", t + MS, Reader::Shell(7));
        assert_eq!(a.news(t + MS, || Holder::Shell), told(true, None), "a builtin loop is work");
        a.output(b"x\r\n", t + MS * 2, LINES);
        a.output(PROMPT, t + Duration::from_secs(1), EDITOR);
        assert_eq!(a.news(t + Duration::from_secs(1), || Holder::Shell), told(false, None), "the prompt ends it at once");
        // A write long before another is not its spell: the second starts its own wait.
        let t = t + Duration::from_secs(10);
        a.output(TITLE, t, Reader::Shell(7));
        a.output(TITLE, t + QUIET, Reader::Shell(7));
        assert_eq!(a.news(t + QUIET, || unreachable!()), None, "two lone writes a quiet spell apart");
        // `exit` in a shell run inside the shell: its last line, then the outer shell's title, then its prompt.
        let t = t + Duration::from_secs(10);
        a.output(b"exit\r\n", t, Reader::Shell(42));
        a.output(TITLE, t + MS, Reader::Shell(7));
        a.output(PROMPT, t + MS * 2, EDITOR);
        assert_eq!(a.news(t + MS * 2, || unreachable!()), None, "one write of each shell is no loop");
    }

    /// At rest, a group that took the terminal since the last read is looked at: a shell run inside the shell is named by
    /// its first prompt when the look after the line came before it had the terminal. At work, only the start and the end
    /// look (a loop's commands do not blink its name).
    #[test]
    fn a_group_that_took_the_terminal_at_rest_is_looked_at() {
        let pty = crate::pty::Pty::open(rustam_proto::Resize { cols: 20, rows: 5, cell_w: 8, cell_h: 16 }).unwrap();
        let t = Instant::now();
        let mut a = Activity::new(Kind::Shell);
        // Read by lines, a group that took the terminal is not looked at (its first output is work and the start looks).
        a.reader(&pty.master, std::process::id());
        assert_eq!(a.news(t, || unreachable!("by lines")), None);
        a.seen_group = None;
        // SAFETY: tcgetattr and tcsetattr on the test's own terminal.
        unsafe {
            let mut termios = std::mem::zeroed::<libc::termios>();
            assert_eq!(libc::tcgetattr(pty.master.as_raw_fd(), &raw mut termios), 0);
            termios.c_lflag &= !libc::ICANON;
            assert_eq!(libc::tcsetattr(pty.master.as_raw_fd(), libc::TCSANOW, &raw const termios), 0);
        }
        a.reader(&pty.master, std::process::id());
        assert_eq!(a.news(t, || Holder::Shell), None, "key by key, the first read looks: the shell, no change");
        a.reader(&pty.master, std::process::id());
        assert_eq!(a.news(t, || unreachable!("the same group: no look")), None);
        // The same terminal stands for another group: what the look finds is named (here the inner shell after its one
        // more look).
        a.seen_group = Some(Some(1));
        a.reader(&pty.master, std::process::id());
        assert_eq!(a.news(t, || fork("bash", 42)), None, "a fork: no name yet");
        a.due(t + LINE_SETTLE);
        assert_eq!(a.news(t + LINE_SETTLE, || fork("bash", 42)), told(false, Some("bash")));
        // At work no read looks.
        a.output(&b"x\r\n".repeat(50), t + Duration::from_secs(1), LINES);
        assert_eq!(a.news(t + Duration::from_secs(1), || command("yes")), told(true, Some("yes")));
        a.seen_group = Some(Some(1));
        a.reader(&pty.master, std::process::id());
        assert_eq!(a.news(t + Duration::from_secs(1), || unreachable!("no look at work")), None);
    }

    #[test]
    fn a_program_that_tells_nothing_works_while_it_writes_and_rests_after_a_quiet_spell() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Output);
        assert_eq!(a.deadline(), None, "nothing to wait for at rest");
        a.output(b"drawing", t, LINES);
        assert_eq!(a.news(t, || unreachable!()), told(true, None));
        assert_eq!(a.deadline(), Some(t + QUIET));
        a.output(b"more", t + Duration::from_secs(1), LINES);
        assert_eq!(a.news(t, || unreachable!()), None);
        // The deadline armed for the first output comes: the later output keeps the work on and moves the deadline.
        a.due(t + QUIET);
        assert_eq!(a.news(t + QUIET, || unreachable!()), None);
        assert_eq!(a.deadline(), Some(t + Duration::from_secs(1) + QUIET));
        a.due(t + Duration::from_secs(1) + QUIET);
        assert_eq!(a.news(t, || unreachable!()), told(false, None));
        assert_eq!(a.deadline(), None, "at rest nothing more is looked at");
        input(&mut a,b"q\r", t);
        assert_eq!(a.deadline(), None, "input alone is not work");
        a.output(b"q\r\n", t + MS, LINES);
        assert_eq!(a.news(t, || unreachable!()), None, "nor its echo");
        assert_eq!(a.ended(), None, "at rest already");
    }

    #[test]
    fn claude_code_is_left_to_tell_its_own_status() {
        let t = Instant::now();
        let mut a = Activity::new(Kind::Claude);
        assert_eq!(a.now(), None);
        a.output(b"x", t, LINES);
        input(&mut a,b"\r", t);
        assert_eq!((a.deadline(), a.news(t, || command("x")), a.ended()), (None, None, None));
    }

    #[test]
    fn the_foreground_group_of_a_fresh_terminal_is_its_leader() {
        let pty = crate::pty::Pty::open(rustam_proto::Resize { cols: 20, rows: 5, cell_w: 8, cell_h: 16 }).unwrap();
        // No process has the terminal as its controlling one: no foreground group, no command.
        assert_eq!(holder(&pty.master, std::process::id(), || unreachable!("the shell holds")), Holder::Shell);
    }

    /// A line editor takes the terminal out of canonical mode: then, and only then, the shell's own output is not work.
    #[test]
    fn the_line_editor_is_the_shell_holding_a_terminal_out_of_canonical_mode() {
        let pty = crate::pty::Pty::open(rustam_proto::Resize { cols: 20, rows: 5, cell_w: 8, cell_h: 16 }).unwrap();
        // A shell with job control ignores SIGTTOU: a stand-in that ignores it from before its `exec`.
        let mut stand_in = std::process::Command::new("sleep");
        stand_in.arg("30");
        // SAFETY: only signal(2) runs between fork and exec.
        unsafe { std::os::unix::process::CommandExt::pre_exec(&mut stand_in, || { libc::signal(libc::SIGTTOU, libc::SIG_IGN); Ok(()) }); }
        let mut shell = stand_in.spawn().unwrap();
        assert!(job_control(shell.id()) && !job_control(std::process::id()), "only the stand-in shell has job control");
        let line_editor = |master: &std::fs::File| Activity::new(Kind::Shell).reader(master, shell.id()) == Reader::LineEditor;
        assert!(!line_editor(&pty.master), "a fresh terminal is canonical: a shell running a command line");
        assert_eq!(Activity::new(Kind::Output).reader(&pty.master, std::process::id()), Reader::Lines);
        // SAFETY: tcgetattr and tcsetattr on the test's own terminal.
        unsafe {
            let mut termios = std::mem::zeroed::<libc::termios>();
            assert_eq!(libc::tcgetattr(pty.master.as_raw_fd(), &raw mut termios), 0);
            termios.c_lflag &= !libc::ICANON;
            assert_eq!(libc::tcsetattr(pty.master.as_raw_fd(), libc::TCSANOW, &raw const termios), 0);
        }
        assert!(line_editor(&pty.master), "key by key, the shell's own group: its line editor");
        assert_eq!(Activity::new(Kind::Shell).reader(&pty.master, std::process::id()), Reader::Keys,
            "a shell without job control (this process) has no line editor: what it writes is a command's");
        assert_eq!(Activity::new(Kind::Output).reader(&pty.master, std::process::id()), Reader::Keys, "any other program: key by key");
        drop(shell.kill());
        drop(shell.wait());
    }
}
