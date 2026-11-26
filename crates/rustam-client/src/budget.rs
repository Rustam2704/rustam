//! The one memory budget of rustam: the work slice (`names::WORK_SLICE`) holds all heavy work of all sessions — the commands
//! of Claude Code sessions (`rustam-work`, one scope each) and the whole units of Codex and shell sessions — and its cgroup
//! files say how much of the budget is used (`Budget`) and by whom (`Consumer`). Over `MemoryHigh` the heavy work is slowed
//! down, never killed; the agents (the Claude Code sessions' own units) are outside the slice and never slowed.
//! The slice is followed by inotify on its `memory.events`: one descriptor on the window's loop, no timers.
use crate::memory::{add_watch, add_watch_mask, drain, invalid, new_inotify, parse_events, parse_limit, parse_number, parse_pressure, remove_watch};
use calloop::{generic::Generic, Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use rustam_proto::names;
use std::{cell::{Cell, RefCell}, collections::VecDeque, fs, io, os::fd::OwnedFd, path::{Path, PathBuf}, rc::Rc};

/// One reading of the work slice. `current` and `swap` are what all heavy work uses now; `high` is the budget (`None`:
/// none), `swap_max` the swap it may use; `high_events` counts how many times the work was slowed for passing `high`,
/// `oom_kills` the heavy processes the kernel killed at the fence (`MemoryMax`), both since the slice started;
/// `stall_pct` is the share of the last 10 seconds in which some heavy task stalled for memory (`some avg10`); `children` is
/// how many children `consumers` lists, so a command that starts or ends is always a new reading.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Budget {
    pub current: u64,
    pub high: Option<u64>,
    pub swap: u64,
    pub swap_max: Option<u64>,
    pub high_events: u64,
    pub oom_kills: u64,
    pub stall_pct: f32,
    pub children: u32,
    /// How many children are held now (have a `memory.high` of their own: `hold`).
    pub held: u32,
}
impl Budget {
    /// The heavy work is within a twentieth of the budget (or past it).
    pub fn at_limit(&self) -> bool { self.high.is_some_and(|high| self.current >= high - high / 20) }
}

/// One child of the work slice: a heavy command of a Claude Code session (`rustam-w-<id>-<pid>.scope`) or a whole Codex or
/// shell session (`rustam-s-<id>.service`).
#[derive(Debug, Clone, PartialEq)]
pub struct Consumer {
    /// The unit's name: what `pause_unit` and `Sessions::stop_unit_named` take.
    pub unit: String,
    /// The session it belongs to (from the unit's name).
    pub session: Option<String>,
    /// What runs in it: the command line of the group's first process — a command's `bash -c` string as Claude Code gave it,
    /// the program of a whole session; the unit's name when the group is empty or its process is gone.
    pub command: String,
    pub current: u64,
    pub swap: u64,
    pub frozen: bool,
    /// The child's own brake: `memory.high` of its program's group (`None`: `max`, none set).
    pub cap: Option<u64>,
}

impl Budget {
    /// Read the slice's files. `memory.current` must be there (a slice without memory accounting is an error); a file the
    /// kernel does not give (`memory.pressure` without PSI) reads as nothing.
    pub fn read(cgroup: &Path) -> io::Result<Self> {
        let optional = |name: &str| match fs::read_to_string(cgroup.join(name)) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        };
        let current = fs::read_to_string(cgroup.join("memory.current"))?;
        let children = child_dirs(cgroup);
        let (high_events, _max, oom_kills) = optional("memory.events")?.map_or((0, 0, 0), |text| parse_events(&text));
        Ok(Self {
            current: parse_number(&current).ok_or_else(|| invalid("memory.current", &current))?,
            high: optional("memory.high")?.and_then(|text| parse_limit(&text)).flatten(),
            swap: optional("memory.swap.current")?.and_then(|text| parse_number(&text)).unwrap_or(0),
            swap_max: optional("memory.swap.max")?.and_then(|text| parse_limit(&text)).flatten(),
            high_events, oom_kills,
            stall_pct: optional("memory.pressure")?.and_then(|text| parse_pressure(&text)).unwrap_or(0.0),
            children: u32::try_from(children.len()).unwrap_or(u32::MAX),
            held: u32::try_from(children.iter().filter(|(_, dir)| cap_of(&program_group(dir)).is_some()).count()).unwrap_or(u32::MAX),
        })
    }
}
/// `Budget::read`.
pub fn read_budget(slice_cgroup: &Path) -> io::Result<Budget> { Budget::read(slice_cgroup) }

/// The command a group runs, from the text of its first process's `/proc/<pid>/cmdline` (NUL-separated): for `bash -c <text>`
/// (what `rustam-work` runs, while the shell has not replaced itself with a single command) the text, else the arguments
/// joined by spaces. At most 120 characters.
pub fn parse_cmdline(raw: &[u8]) -> String {
    let args: Vec<String> = raw.split(|byte| *byte == 0).filter(|arg| !arg.is_empty()).map(|arg| String::from_utf8_lossy(arg).into_owned()).collect();
    let shell = args.first().is_some_and(|program| matches!(program.rsplit('/').next(), Some("bash" | "sh" | "zsh")));
    // Claude Code's wrapper around a command (`source <snapshot> … && eval '<command>' …`) is shown as the command.
    let text = match args.as_slice() { [_, flag, command, ..] if shell && flag == "-c" => names::shown_command(command), _ => args.join(" ") };
    text.chars().take(120).collect()
}
/// The processes of a group (`cgroup.procs`), lowest pid first.
fn pids(group: &Path) -> Vec<u32> {
    let mut pids: Vec<u32> = fs::read_to_string(group.join("cgroup.procs")).map(|text| text.lines().filter_map(|line| line.trim().parse().ok()).collect()).unwrap_or_default();
    pids.sort_unstable();
    pids
}
/// Where the program of a unit is: a command's scope holds it directly; a session's unit holds it in `job/` (`main/` is
/// `rustam-session`, the terminal the owner acts through, which is not what freezing a session means).
fn program_group(unit_dir: &Path) -> PathBuf {
    let job = unit_dir.join("job");
    if unit_dir.extension().is_some_and(|ext| ext == "service") && job.is_dir() { job } else { unit_dir.to_owned() }
}
/// The group's own brake (`memory.high`); none when it is `max` or unreadable.
fn cap_of(group: &Path) -> Option<u64> { fs::read_to_string(group.join("memory.high")).ok().and_then(|text| parse_limit(&text)).flatten() }
fn consumer(dir: &Path, unit: String) -> Consumer {
    let number = |name: &str| fs::read_to_string(dir.join(name)).ok().and_then(|text| parse_number(&text)).unwrap_or(0);
    let group = program_group(dir);
    let command = pids(&group).into_iter().find_map(|pid| fs::read(format!("/proc/{pid}/cmdline")).ok()).map(|raw| parse_cmdline(&raw)).filter(|text| !text.is_empty()).unwrap_or_else(|| unit.clone());
    let cap = cap_of(&group);
    Consumer { session: names::session_of_work_unit(&unit).map(str::to_owned), command, current: number("memory.current"), swap: number("memory.swap.current"),
        frozen: fs::read_to_string(group.join("cgroup.freeze")).is_ok_and(|text| text.trim() == "1"), cap, unit }
}
/// The children of the slice that count as consumers: directories `*.scope` and `*.service` with a `memory.current`, as
/// `(unit, directory)`. A group that goes away while the slice is read is not listed.
fn child_dirs(slice_cgroup: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = fs::read_dir(slice_cgroup) else { return Vec::new() };
    entries.filter_map(Result::ok).filter_map(|entry| {
        let unit = entry.file_name().into_string().ok()?;
        (unit.ends_with(".scope") || unit.ends_with(".service")).then_some(())?;
        let dir = entry.path();
        dir.join("memory.current").exists().then_some((unit, dir))
    }).collect()
}
/// The children of the slice, largest first (memory plus swap).
pub fn consumers(slice_cgroup: &Path) -> Vec<Consumer> {
    let mut list: Vec<Consumer> = child_dirs(slice_cgroup).into_iter().map(|(unit, dir)| consumer(&dir, unit)).collect();
    list.sort_by_key(|c| std::cmp::Reverse(c.current + c.swap));
    list
}

// --- the targeted brake --------------------------------------------------------------------------------------------------

/// What the budget is: `budget` (`MemoryHigh` of the slice, where heavy work is to be held) and `fence` (`MemoryMax`, never
/// to be raised past).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rule { pub budget: u64, pub fence: u64 }
/// Who is held at what level: `slice_high` is what the slice's own `MemoryHigh` is to be, `caps` the `memory.high` of each
/// held child by unit name. No caps: nobody is held and the slice's own high is the sensor.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Hold { pub slice_high: u64, pub caps: Vec<(String, u64)> }

/// The decision. Below a twentieth short of the budget (`target`) and with no child held, nobody is held and the slice keeps
/// the budget as its high. Otherwise the memory (`target`) is shared by max-min water filling: a child that is held already
/// stays held until it ends and wants without end, the others want what they use now; the level `L` solves
/// `held·L + Σ_free min(current, L) = target` and is never below a twentieth of the budget (the floor). Each held child and
/// each free child above `L` gets `L` as its own `memory.high`; the rest are not held, so the small commands are not slowed.
/// The slice's high is put a tenth above what is used (at least above the budget, at most at the fence), so the slice itself
/// does not slow the small ones; reaching it again is the next event.
pub fn hold(rule: Rule, list: &[Consumer]) -> Hold {
    let room = rule.budget / 10;
    let floor = rule.budget / 20;
    let target = rule.budget - floor;
    let total: u64 = list.iter().map(|c| c.current).sum();
    if total < target && list.iter().all(|c| c.cap.is_none()) { return Hold { slice_high: rule.budget, caps: Vec::new() }; }
    let slice_high = rule.fence.min(rule.budget.max(total).saturating_add(room));
    let capped = list.iter().filter(|c| c.cap.is_some()).count() as u64;
    let mut free: Vec<u64> = list.iter().filter(|c| c.cap.is_none()).map(|c| c.current).collect();
    free.sort_unstable();
    let mut unsettled = capped + free.len() as u64;
    let mut left = target;
    for current in free {
        if current > left / unsettled { break; }
        left -= current;
        unsettled -= 1;
    }
    let level = left.checked_div(unsettled).map_or(u64::MAX, |level| level.max(floor));
    let caps = list.iter().filter(|c| c.cap.is_some() || c.current > level).map(|c| (c.unit.clone(), level)).collect();
    Hold { slice_high, caps }
}

/// What of `want` is not so yet, or `None` when nothing is: a child (of `list`) whose cap is none or differs from the wanted
/// one by more than the tolerance — 16 MiB or a hundredth of its present cap, the larger — and the slice's high likewise
/// against `slice_high_now`. The result holds only the caps to set; its `slice_high` is always the wanted one (setting it
/// again is no change). Children not in `want.caps` are left alone: a cap is never removed, it goes with its scope.
pub fn changes(want: &Hold, list: &[Consumer], slice_high_now: Option<u64>) -> Option<Hold> {
    const SLACK: u64 = 16 << 20;
    let differs = |now: Option<u64>, wanted: u64| now.is_none_or(|now| now.abs_diff(wanted) > SLACK.max(now / 100));
    // The slice's high follows the usage while someone is held: it is set again only when it is off by more than a twentieth,
    // not at every command that starts or ends.
    let slice_differs = slice_high_now.is_none_or(|now| now.abs_diff(want.slice_high) > SLACK.max(want.slice_high / 20));
    let caps: Vec<(String, u64)> = want.caps.iter()
        .filter(|(unit, level)| list.iter().find(|c| c.unit == *unit).is_some_and(|c| differs(c.cap, *level)))
        .cloned().collect();
    (!caps.is_empty() || slice_differs).then_some(Hold { slice_high: want.slice_high, caps })
}
/// Freeze (`on`) or thaw one child of the slice: its processes and all their children stop where they are (`cgroup.freeze`,
/// no privilege needed for the user's own units). A session's unit is frozen at its program (`job/`), never at
/// `rustam-session`. `unit` must be a direct child of the slice.
pub fn pause_unit(slice_cgroup: &Path, unit: &str, on: bool) -> Result<(), String> {
    if unit.is_empty() || unit.contains('/') || unit.starts_with('.') { return Err(format!("{unit:?} is not a unit of the work slice")); }
    let dir = slice_cgroup.join(unit);
    if !dir.is_dir() { return Err(format!("{unit} is not in the work slice")); }
    let file = program_group(&dir).join("cgroup.freeze");
    fs::write(&file, if on { "1" } else { "0" }).map_err(|e| format!("{}: {e}", file.display()))
}

// --- the watch -------------------------------------------------------------------------------------------------------

/// `wd` watches the slice's `memory.events`, `dir_wd` the slice's directory (a child created or removed).
struct Inner { fd: Rc<OwnedFd>, cgroup: Option<PathBuf>, wd: Option<i32>, dir_wd: Option<i32>, last: Option<Budget> }
/// The state shared by the handle and the loop's callback. Readings are queued and told with `inner` released, one at a time,
/// so a report's handler may call `watch`, `unwatch` and `refresh` (their reports come after it).
struct Shared<'l> { inner: RefCell<Inner>, sink: RefCell<Box<dyn FnMut(Budget) + 'l>>, queue: RefCell<VecDeque<Budget>>, telling: Cell<bool> }
impl Shared<'_> {
    /// Read the slice; queue the reading when it differs from the last (the first reading always). A slice that cannot be read
    /// (it is going away) says nothing.
    fn read(&self) {
        let mut inner = self.inner.borrow_mut();
        let Some(cgroup) = &inner.cgroup else { return };
        let Ok(state) = Budget::read(cgroup) else { return };
        if inner.last == Some(state) { return; }
        inner.last = Some(state);
        self.queue.borrow_mut().push_back(state);
    }
    fn tell(&self) {
        if self.telling.replace(true) { return; }
        loop {
            let next = self.queue.borrow_mut().pop_front();
            let Some(state) = next else { break };
            (self.sink.borrow_mut())(state);
        }
        self.telling.set(false);
    }
    /// What the loop does when the descriptor is readable: take every event, read the slice once, tell the change.
    fn ready(&self) -> io::Result<()> {
        let fd = self.inner.borrow().fd.clone();
        let events = drain(&fd)?;
        {
            let mut inner = self.inner.borrow_mut();
            // A watch ended (its file or directory went with the slice's cgroup): it is not followed any more.
            let ended = |wd: Option<i32>| events.iter().any(|(event, mask)| mask & libc::IN_IGNORED != 0 && Some(*event) == wd);
            if ended(inner.wd) { inner.wd = None; }
            if ended(inner.dir_wd) { inner.dir_wd = None; }
        }
        if !events.is_empty() { self.read(); }
        self.tell();
        Ok(())
    }
}

/// The budget followed by events: one inotify descriptor on the window's loop, two watches (`memory.events` of the slice, and
/// the slice's directory for children that appear or go away). A reading is told (`report`) only when it differs from the last. Nothing here reads on a timer.
pub struct BudgetWatch<'l, D> { shared: Rc<Shared<'l>>, handle: LoopHandle<'l, D>, token: RegistrationToken }
impl<'l, D: 'l> BudgetWatch<'l, D> {
    /// `report` gets each reading on the window's loop.
    pub fn new(handle: &LoopHandle<'l, D>, report: impl FnMut(Budget) + 'l) -> Result<Self, String> {
        let fd = Rc::new(new_inotify().map_err(|e| e.to_string())?);
        let shared = Rc::new(Shared { inner: RefCell::new(Inner { fd: fd.clone(), cgroup: None, wd: None, dir_wd: None, last: None }),
            sink: RefCell::new(Box::new(report)), queue: RefCell::default(), telling: Cell::new(false) });
        let on_ready = shared.clone();
        let token = handle.insert_source(Generic::new(fd, Interest::READ, Mode::Level), move |_, _, _| on_ready.ready().map(|()| PostAction::Continue))
            .map_err(|e| e.to_string())?;
        Ok(Self { shared, handle: handle.clone(), token })
    }
    /// Follow the slice at `cgroup`: watch its `memory.events` and its directory (a child created or removed), read it once
    /// and tell it. Watching again moves it (and tells the first reading again).
    pub fn watch(&self, cgroup: &Path) -> io::Result<()> {
        self.unwatch();
        {
            let mut inner = self.shared.inner.borrow_mut();
            let wd = add_watch(&inner.fd, &cgroup.join("memory.events"))?;
            match add_watch_mask(&inner.fd, cgroup, libc::IN_CREATE | libc::IN_DELETE | libc::IN_ONLYDIR) {
                Ok(dir_wd) => inner.dir_wd = Some(dir_wd),
                Err(e) => { remove_watch(&inner.fd, wd); return Err(e); }
            }
            inner.wd = Some(wd);
            inner.cgroup = Some(cgroup.to_owned());
        }
        self.shared.read();
        self.shared.tell();
        Ok(())
    }
    /// Stop following. The last reading is gone with it.
    pub fn unwatch(&self) {
        let mut inner = self.shared.inner.borrow_mut();
        if let Some(wd) = inner.wd.take() { remove_watch(&inner.fd, wd); }
        if let Some(wd) = inner.dir_wd.take() { remove_watch(&inner.fd, wd); }
        inner.cgroup = None;
        inner.last = None;
    }
    /// Read now (an action of this window changed the slice): told when it differs from the last reading.
    pub fn refresh(&self) { self.shared.read(); self.shared.tell(); }
    /// The last reading.
    pub fn state(&self) -> Option<Budget> { self.shared.inner.borrow().last }
    /// The slice cgroup that is followed.
    pub fn cgroup(&self) -> Option<PathBuf> { self.shared.inner.borrow().cgroup.clone() }
}
impl<D> Drop for BudgetWatch<'_, D> { fn drop(&mut self) { self.handle.remove(self.token); } }

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, files: &[(&str, &str)]) {
        fs::create_dir_all(dir).unwrap();
        for (name, text) in files { fs::write(dir.join(name), text).unwrap(); }
    }
    #[test]
    fn at_limit_is_within_a_twentieth_of_high() {
        let state = |current, high| Budget { current, high, ..Default::default() };
        assert!(state(95, Some(100)).at_limit());
        assert!(state(200, Some(100)).at_limit());
        assert!(!state(94, Some(100)).at_limit());
        assert!(!state(u64::MAX, None).at_limit());
    }
    #[test]
    fn a_slice_directory_reads_and_a_missing_current_is_an_error() {
        let dir = rustam_testdir::TestDir::new("budget", "read");
        let dir: &Path = &dir;
        assert!(read_budget(dir).is_err());
        write(dir, &[("memory.current", "1000\n"), ("memory.high", "2000\n"), ("memory.swap.current", "5\n"), ("memory.swap.max", "64\n"),
            ("memory.events", "low 0\nhigh 3\nmax 0\noom 1\noom_kill 1\n"), ("memory.pressure", "some avg10=1.50 avg60=0 avg300=0 total=0\n")]);
        assert_eq!(read_budget(dir).unwrap(), Budget { current: 1000, high: Some(2000), swap: 5, swap_max: Some(64), high_events: 3, oom_kills: 1, stall_pct: 1.5, children: 0, held: 0 });
        write(dir, &[("memory.high", "max\n")]);
        fs::remove_file(dir.join("memory.pressure")).unwrap();
        let budget = read_budget(dir).unwrap();
        assert_eq!((budget.high, budget.stall_pct), (None, 0.0));
        assert!(!budget.at_limit());
    }
    #[test]
    fn a_command_line_is_the_command_it_runs() {
        assert_eq!(parse_cmdline(b"/bin/bash\0-c\0cargo build && cargo test\0"), "cargo build && cargo test");
        assert_eq!(parse_cmdline(b"sleep\x00300\x00"), "sleep 300");
        assert_eq!(parse_cmdline(b"/bin/bash\0-c\0source /s.sh 2>/dev/null || true && eval 'cargo test' < /dev/null && pwd -P >| /tmp/c\0"), "cargo test");
        assert_eq!(parse_cmdline(b"codex\0--model\0x\0"), "codex --model x");
        assert_eq!(parse_cmdline(b"bash\0--norc\0"), "bash --norc");
        assert_eq!(parse_cmdline(b""), "");
        assert_eq!(parse_cmdline(format!("sh\0-c\0{}\0", "x".repeat(300)).as_bytes()).chars().count(), 120);
    }
    #[test]
    fn the_consumers_of_a_slice_are_read_largest_first_and_name_their_sessions() {
        let slice = rustam_testdir::TestDir::new("budget", "consumers");
        let slice: &Path = &slice;
        let me = std::process::id().to_string();
        // A command's scope (its process is this test), a whole session with its program in `job/`, a frozen empty scope, a
        // directory that is no unit, a unit that is half gone.
        write(&slice.join("rustam-w-abc123def456-77.scope"), &[("memory.current", "100\n"), ("memory.swap.current", "10\n"), ("cgroup.freeze", "0\n"), ("cgroup.procs", &format!("{me}\n")), ("memory.high", "max\n")]);
        write(&slice.join("rustam-s-aaaaaaaaaaaa.service"), &[("memory.current", "5000\n"), ("memory.swap.current", "0\n")]);
        write(&slice.join("rustam-s-aaaaaaaaaaaa.service/job"), &[("cgroup.freeze", "1\n"), ("cgroup.procs", "4294967294\n"), ("memory.high", "4000\n")]);
        write(&slice.join("rustam-w-zzzzzzzzzzzz-9.scope"), &[("memory.current", "50\n"), ("cgroup.freeze", "1\n"), ("cgroup.procs", "")]);
        write(&slice.join("other.d"), &[("memory.current", "9\n")]);
        fs::create_dir_all(slice.join("rustam-w-gone00000000-1.scope")).unwrap();
        let list = consumers(slice);
        let units: Vec<&str> = list.iter().map(|c| c.unit.as_str()).collect();
        assert_eq!(units, vec!["rustam-s-aaaaaaaaaaaa.service", "rustam-w-abc123def456-77.scope", "rustam-w-zzzzzzzzzzzz-9.scope"]);
        assert_eq!(list[0], Consumer { unit: "rustam-s-aaaaaaaaaaaa.service".into(), session: Some("aaaaaaaaaaaa".into()),
            command: "rustam-s-aaaaaaaaaaaa.service".into(), current: 5000, swap: 0, frozen: true, cap: Some(4000) });
        assert_eq!(list[1].cap, None, "`max` is no cap");
        assert_eq!((list[1].session.as_deref(), list[1].current, list[1].swap, list[1].frozen), (Some("abc123def456"), 100, 10, false));
        assert_eq!(list[1].command, parse_cmdline(&fs::read(format!("/proc/{me}/cmdline")).unwrap()));
        assert_eq!((list[2].session.as_deref(), list[2].command.as_str(), list[2].frozen), (Some("zzzzzzzzzzzz"), "rustam-w-zzzzzzzzzzzz-9.scope", true));
        assert!(consumers(&slice.join("no-such")).is_empty());
    }
    #[test]
    fn pause_writes_the_freeze_of_a_child_of_the_slice_and_nothing_else() {
        let slice = rustam_testdir::TestDir::new("budget", "pause");
        let slice: &Path = &slice;
        write(&slice.join("rustam-w-abc123def456-1.scope"), &[("cgroup.freeze", "0\n")]);
        write(&slice.join("rustam-s-aaaaaaaaaaaa.service/job"), &[("cgroup.freeze", "0\n")]);
        write(&slice.join("rustam-s-aaaaaaaaaaaa.service"), &[("cgroup.freeze", "0\n")]);
        pause_unit(slice, "rustam-w-abc123def456-1.scope", true).unwrap();
        assert_eq!(fs::read_to_string(slice.join("rustam-w-abc123def456-1.scope/cgroup.freeze")).unwrap(), "1");
        pause_unit(slice, "rustam-w-abc123def456-1.scope", false).unwrap();
        assert_eq!(fs::read_to_string(slice.join("rustam-w-abc123def456-1.scope/cgroup.freeze")).unwrap(), "0");
        // A whole session is frozen at its program, `rustam-session` (in `main/`) keeps running.
        pause_unit(slice, "rustam-s-aaaaaaaaaaaa.service", true).unwrap();
        assert_eq!(fs::read_to_string(slice.join("rustam-s-aaaaaaaaaaaa.service/job/cgroup.freeze")).unwrap(), "1");
        assert_eq!(fs::read_to_string(slice.join("rustam-s-aaaaaaaaaaaa.service/cgroup.freeze")).unwrap(), "0\n");
        for bad in ["", "..", "../x", "a/b", ".hidden", "rustam-w-nothere-1.scope"] { assert!(pause_unit(slice, bad, true).is_err(), "{bad:?}"); }
    }
    #[test]
    fn the_watch_tells_a_change_once_and_a_slice_that_is_gone_says_nothing() {
        let mut loop_ = calloop::EventLoop::<()>::try_new().unwrap();
        let dir = rustam_testdir::TestDir::new("budget", "watch");
        let dir: &Path = &dir;
        write(dir, &[("memory.current", "10\n"), ("memory.events", "high 0\n")]);
        let told: Rc<RefCell<Vec<Budget>>> = Rc::default();
        let sink = told.clone();
        let watch = BudgetWatch::new(&loop_.handle(), move |state| sink.borrow_mut().push(state)).unwrap();
        assert_eq!((watch.state(), watch.cgroup()), (None, None));
        watch.watch(dir).unwrap();
        assert_eq!(told.borrow().len(), 1, "the first reading is told at once");
        watch.refresh();
        assert_eq!(told.borrow().len(), 1, "an unchanged reading is not told");
        // A change of the file is an event of the loop, with no refresh asked.
        fs::write(dir.join("memory.current"), "20\n").unwrap();
        fs::write(dir.join("memory.events"), "high 1\n").unwrap();
        fs::write(dir.join("memory.events"), "high 2\n").unwrap();
        loop_.dispatch(Some(std::time::Duration::from_secs(2)), &mut ()).unwrap();
        assert_eq!(told.borrow().len(), 2, "two writes, one reading");
        assert_eq!((told.borrow()[1].current, told.borrow()[1].high_events), (20, 2));
        assert_eq!(watch.state().map(|s| s.current), Some(20));
        assert_eq!(watch.cgroup().as_deref(), Some(dir));
        watch.unwatch();
        fs::write(dir.join("memory.events"), "high 3\n").unwrap();
        loop_.dispatch(Some(std::time::Duration::ZERO), &mut ()).unwrap();
        assert_eq!(told.borrow().len(), 2);
        assert_eq!(watch.state(), None);
        // Watching again tells the first reading again.
        watch.watch(dir).unwrap();
        assert_eq!(told.borrow().len(), 3);
        // A child that comes is a new reading, and so is one that goes: the slice's directory is watched too.
        let child = dir.join("rustam-w-abc123def456-5.scope");
        write(&child, &[("memory.current", "5\n")]);
        loop_.dispatch(Some(std::time::Duration::from_secs(2)), &mut ()).unwrap();
        assert_eq!(told.borrow().len(), 4, "a new child is told");
        assert_eq!(told.borrow()[3].children, 1);
        fs::remove_dir_all(&child).unwrap();
        loop_.dispatch(Some(std::time::Duration::from_secs(2)), &mut ()).unwrap();
        assert_eq!(told.borrow().len(), 5, "a child that ended is told");
        assert_eq!(told.borrow()[4].children, 0);
        watch.unwatch();
        write(&child, &[("memory.current", "5\n")]);
        loop_.dispatch(Some(std::time::Duration::ZERO), &mut ()).unwrap();
        assert_eq!(told.borrow().len(), 5, "an unwatched slice says nothing");
    }

    const GIB: u64 = 1 << 30;
    const RULE: Rule = Rule { budget: 24 * GIB, fence: 28 * GIB };
    fn child(unit: &str, current: u64, cap: Option<u64>) -> Consumer {
        Consumer { unit: unit.into(), session: None, command: unit.into(), current, swap: 0, frozen: false, cap }
    }
    fn target() -> u64 { RULE.budget - RULE.budget / 20 }

    #[test]
    fn under_the_target_and_with_nobody_held_nothing_is_held() {
        let list = [child("big", 20 * GIB, None), child("small", GIB, None)];
        assert_eq!(hold(RULE, &list), Hold { slice_high: RULE.budget, caps: Vec::new() });
        assert_eq!(hold(RULE, &[]), Hold { slice_high: RULE.budget, caps: Vec::new() });
    }
    #[test]
    fn one_hog_is_held_at_the_target_less_the_small_ones() {
        let small = [GIB / 10, GIB / 5, GIB / 2];
        let mut list = vec![child("hog", 23 * GIB, None)];
        for (i, current) in small.into_iter().enumerate() { list.push(child(&format!("small{i}"), current, None)); }
        let total: u64 = list.iter().map(|c| c.current).sum();
        assert_eq!(hold(RULE, &list), Hold { slice_high: total.max(RULE.budget) + RULE.budget / 10, caps: vec![("hog".into(), target() - small.iter().sum::<u64>())] });
    }
    #[test]
    fn two_equal_hogs_get_the_same_level() {
        let list = [child("a", 15 * GIB, None), child("b", 15 * GIB, None), child("tiny", GIB / 10, None)];
        let held = hold(RULE, &list);
        let level = (target() - GIB / 10) / 2;
        assert_eq!(held.caps, vec![("a".to_string(), level), ("b".to_string(), level)]);
    }
    #[test]
    fn a_held_child_keeps_a_cap_that_follows_the_room_after_a_sibling_ends() {
        // `b` ended; `a` is held still (at its old level) and is now alone: its level is raised to the whole target.
        let list = [child("a", 8 * GIB, Some(11 * GIB))];
        assert_eq!(hold(RULE, &list), Hold { slice_high: RULE.budget + RULE.budget / 10, caps: vec![("a".into(), target())] });
        // Held ones want without end: a held child of 1 GiB takes its share beside a free hog.
        let list = [child("a", GIB, Some(4 * GIB)), child("hog", 30 * GIB, None)];
        assert_eq!(hold(RULE, &list).caps, vec![("a".to_string(), target() / 2), ("hog".to_string(), target() / 2)]);
    }
    #[test]
    fn the_floor_protects_a_small_child_and_holds_the_rest_no_lower() {
        let rule = Rule { budget: 10 * GIB, fence: 12 * GIB };
        let floor = rule.budget / 20;
        // Twenty held children share (target - 0.4 GiB) / 20 < floor: they sit at the floor; the 0.4 GiB child is never held.
        let mut list: Vec<Consumer> = (0..20).map(|i| child(&format!("held{i}"), GIB, Some(2 * GIB))).collect();
        list.push(child("small", GIB / 2 - 1, None));
        list.push(child("mid", GIB, None));
        let held = hold(rule, &list);
        assert_eq!(held.caps.len(), 21);
        assert!(held.caps.iter().all(|(unit, level)| *level == floor && unit != "small"));
        assert!(held.caps.iter().any(|(unit, _)| unit == "mid"), "a child above the floor is held at it");
    }
    #[test]
    fn the_fence_clamps_the_slice_high() {
        let list = [child("hog", 40 * GIB, None)];
        assert_eq!(hold(RULE, &list).slice_high, RULE.fence);
        let list = [child("hog", 25 * GIB, None)];
        assert_eq!(hold(RULE, &list).slice_high, 25 * GIB + RULE.budget / 10);
    }
    #[test]
    fn changes_ignore_a_difference_within_the_tolerance() {
        let mib = 1 << 20;
        // Under 1.6 GiB the tolerance is the 16 MiB; above it a hundredth of the present value (10 GiB: about 102 MiB).
        let want = |level| Hold { slice_high: GIB, caps: vec![("a".into(), level)] };
        let list = [child("a", 20 * GIB, Some(GIB))];
        assert_eq!(changes(&want(GIB + 15 * mib), &list, Some(GIB)), None);
        assert_eq!(changes(&want(GIB - 15 * mib), &list, Some(GIB)), None);
        assert_eq!(changes(&want(GIB + 17 * mib), &list, Some(GIB)), Some(Hold { slice_high: GIB, caps: vec![("a".into(), GIB + 17 * mib)] }));
        let big = [child("a", 20 * GIB, Some(10 * GIB))];
        assert_eq!(changes(&Hold { slice_high: GIB, caps: vec![("a".into(), 10 * GIB + 50 * mib)] }, &big, Some(GIB)), None);
        // The slice's high likewise; a child with no cap is always to be set; a child that is gone is left alone.
        // The slice's high is set again only when off by more than a twentieth (51 MiB of 1 GiB), so commands that come and go do not move it.
        assert_eq!(changes(&want(GIB), &list, Some(GIB + 50 * mib)), None);
        assert_eq!(changes(&want(GIB), &list, Some(GIB + 60 * mib)), Some(Hold { slice_high: GIB, caps: Vec::new() }));
        assert_eq!(changes(&want(GIB), &list, None), Some(Hold { slice_high: GIB, caps: Vec::new() }));
        let free = [child("a", 20 * GIB, None), child("b", GIB, Some(GIB))];
        assert_eq!(changes(&want(GIB), &free, Some(GIB)).map(|h| h.caps.len()), Some(1));
        assert_eq!(changes(&want(GIB), &[], Some(GIB)), None);
    }
}
