//! What a session's unit uses and what it is held to: the cgroup files of the unit read once per change (inotify on
//! `memory.events` and `job/cgroup.events`, one descriptor on the window's loop, no timers), the freeze of the program's
//! group, and the limits set on live units over the window's bus connection.
use calloop::{generic::Generic, Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use rustam_proto::{names, unit::{MemoryLimits, PropValue}};
use std::{cell::{Cell, RefCell}, collections::{HashMap, VecDeque}, fs, io, os::fd::{AsRawFd, FromRawFd, OwnedFd}, path::{Path, PathBuf}, rc::Rc};
use zbus::{blocking::{Connection, Proxy}, zvariant::OwnedValue};

/// One reading of a session's memory. The limit is the program's group's (`job/`: the program and all its children —
/// `rustam-session` in `main/` is never held by it), so `current`, `high`, `swap`, `swap_max` and `stall_pct` are `job`'s
/// once the unit gives its children the memory controller (`job_limits`); before that (a unit nobody limited yet) they are
/// the unit's. The counters are the unit's `memory.events`, which counts its children's events too.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct MemState {
    pub current: u64,
    /// `memory.high`; `None` is "max" (no limit).
    pub high: Option<u64>,
    pub swap: u64,
    /// `memory.swap.max`; `None` is "max".
    pub swap_max: Option<u64>,
    /// How many times the unit was throttled for passing `high` (`memory.events`), since the unit started.
    pub high_events: u64,
    pub max_events: u64,
    pub oom_kills: u64,
    pub frozen: bool,
    /// The share of the last 10 seconds in which some task of the unit stalled for memory (`memory.pressure`, `some avg10`).
    pub stall_pct: f32,
}
impl MemState {
    /// The unit is within a twentieth of its `high` (or past it).
    pub fn at_limit(&self) -> bool { self.high.is_some_and(|high| self.current >= high - high / 20) }
}

fn invalid(what: &str, text: &str) -> io::Error { io::Error::new(io::ErrorKind::InvalidData, format!("{what}: {:?}", text.trim())) }
/// A file of one number.
pub fn parse_number(text: &str) -> Option<u64> { text.trim().parse().ok() }
/// `memory.high`, `memory.swap.max`: a number, or `max` (`Some(None)`); anything else is `None`.
pub fn parse_limit(text: &str) -> Option<Option<u64>> {
    match text.trim() { "max" => Some(None), other => other.parse().ok().map(Some) }
}
/// The counters of `memory.events` this module knows: `(high, max, oom_kill)`; a missing one is 0.
pub fn parse_events(text: &str) -> (u64, u64, u64) {
    let count = |name: &str| text.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(' ')?.trim().parse().ok()).unwrap_or(0);
    (count("high"), count("max"), count("oom_kill"))
}
/// `some avg10=` of `memory.pressure`.
pub fn parse_pressure(text: &str) -> Option<f32> {
    let line = text.lines().find(|line| line.starts_with("some "))?;
    line.split_whitespace().find_map(|field| field.strip_prefix("avg10=")?.parse().ok())
}
/// `VmRSS` and `VmSwap` (bytes) of the text of `/proc/<pid>/status`; a process with no `VmRSS` (a kernel thread) is `None`.
pub fn parse_status(text: &str) -> Option<(u64, u64)> {
    let field = |name: &str| text.lines().find_map(|line| {
        let kb = line.strip_prefix(name)?.strip_prefix(':')?.trim().strip_suffix("kB")?.trim();
        kb.parse::<u64>().ok()?.checked_mul(1024)
    });
    Some((field("VmRSS")?, field("VmSwap").unwrap_or(0)))
}
/// What a process holds: resident memory and swap, in bytes.
pub fn process_memory(pid: u32) -> Option<(u64, u64)> { parse_status(&fs::read_to_string(format!("/proc/{pid}/status")).ok()?) }

impl MemState {
    /// Read the unit's files. `memory.current` must be there (a unit without memory accounting is an error); a file the
    /// kernel does not give (`memory.pressure` without PSI) reads as nothing.
    pub fn read(cgroup: &Path) -> io::Result<Self> {
        let unit = |name: &str| fs::read_to_string(cgroup.join(name));
        // `job`'s own files exist only once the unit hands the memory controller down (`job_limits`).
        let held = if cgroup.join("job/memory.high").exists() { cgroup.join("job") } else { cgroup.to_owned() };
        let file = |name: &str| fs::read_to_string(held.join(name));
        let optional = |name: &str| match file(name) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        };
        let current = file("memory.current")?;
        let (high_events, max_events, oom_kills) = match unit("memory.events") {
            Ok(text) => parse_events(&text),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (0, 0, 0),
            Err(e) => return Err(e),
        };
        Ok(Self {
            current: parse_number(&current).ok_or_else(|| invalid("memory.current", &current))?,
            high: optional("memory.high")?.and_then(|text| parse_limit(&text)).flatten(),
            swap: optional("memory.swap.current")?.and_then(|text| parse_number(&text)).unwrap_or(0),
            swap_max: optional("memory.swap.max")?.and_then(|text| parse_limit(&text)).flatten(),
            high_events, max_events, oom_kills,
            frozen: match unit("job/cgroup.freeze") { Ok(text) => text.trim() == "1", Err(e) if e.kind() == io::ErrorKind::NotFound => false, Err(e) => return Err(e) },
            stall_pct: optional("memory.pressure")?.and_then(|text| parse_pressure(&text)).unwrap_or(0.0),
        })
    }
}
/// `MemState::read`.
pub fn read(cgroup: &Path) -> io::Result<MemState> { MemState::read(cgroup) }

/// Freeze (`on`) or thaw the program's group of the unit (`job/cgroup.freeze`): its processes and all their children
/// stop where they are. Needs no privilege for a group of the user's own unit.
pub fn freeze(cgroup: &Path, on: bool) -> io::Result<()> { fs::write(cgroup.join("job/cgroup.freeze"), if on { "1" } else { "0" }) }

// --- the watch -------------------------------------------------------------------------------------------------------

fn new_inotify() -> io::Result<OwnedFd> {
    // SAFETY: inotify_init1 reads no caller memory.
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if fd < 0 { return Err(io::Error::last_os_error()); }
    // SAFETY: the descriptor is new and nothing else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}
fn add_watch(fd: &OwnedFd, path: &Path) -> io::Result<i32> {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    // SAFETY: `fd` is a live inotify descriptor and `name` a nul-terminated path that outlives the call.
    let wd = unsafe { libc::inotify_add_watch(fd.as_raw_fd(), name.as_ptr(), libc::IN_MODIFY) };
    if wd < 0 { Err(io::Error::last_os_error()) } else { Ok(wd) }
}
/// The `(watch, mask)` of each event in what one `read` of an inotify descriptor gave.
pub fn parse_inotify(buffer: &[u8]) -> Vec<(i32, u32)> {
    const HEAD: usize = 16;
    let mut events = Vec::new();
    let mut at = 0;
    while let Some(head) = buffer.get(at..at + HEAD) {
        let word = |i: usize| <[u8; 4]>::try_from(&head[i..i + 4]).unwrap_or_default();
        events.push((i32::from_ne_bytes(word(0)), u32::from_ne_bytes(word(4))));
        at += HEAD + u32::from_ne_bytes(word(12)) as usize;
    }
    events
}
/// Everything that is ready on the descriptor.
fn drain(fd: &OwnedFd) -> io::Result<Vec<(i32, u32)>> {
    let mut events = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        // SAFETY: `buffer` is writable for its whole length, which is passed.
        let n = unsafe { libc::read(fd.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
        if n < 0 {
            let error = io::Error::last_os_error();
            return match error.kind() { io::ErrorKind::WouldBlock => Ok(events), io::ErrorKind::Interrupted => continue, _ => Err(error) };
        }
        if n == 0 { return Ok(events); }
        events.extend(parse_inotify(&buffer[..n as usize]));
    }
}

struct Entry { cgroup: PathBuf, watches: Vec<i32>, last: Option<MemState> }
struct Inner { fd: Rc<OwnedFd>, ids: HashMap<String, Entry>, watches: HashMap<i32, String> }
/// The state shared by the handle and the loop's callback. Reports are queued and told with `inner` released, one at a
/// time, so a report's handler may call `watch`, `unwatch` and `refresh` (their reports come after it).
struct Shared<'l> { inner: RefCell<Inner>, sink: RefCell<Box<dyn FnMut(String, MemState) + 'l>>, queue: RefCell<VecDeque<(String, MemState)>>, telling: Cell<bool> }
impl Shared<'_> {
    /// Read `id`'s unit; queue the reading when it differs from the last (the first reading always). A unit that cannot be
    /// read (it is going away) says nothing.
    fn read(&self, id: &str) {
        let mut inner = self.inner.borrow_mut();
        let Some(entry) = inner.ids.get_mut(id) else { return };
        let Ok(state) = MemState::read(&entry.cgroup) else { return };
        if entry.last == Some(state) { return; }
        entry.last = Some(state);
        self.queue.borrow_mut().push_back((id.to_owned(), state));
    }
    fn tell(&self) {
        if self.telling.replace(true) { return; }
        loop {
            let Some((id, state)) = self.queue.borrow_mut().pop_front() else { break };
            (self.sink.borrow_mut())(id, state);
        }
        self.telling.set(false);
    }
    /// What the loop does when the descriptor is readable: take every event, read each unit it touched once, tell the changes.
    fn ready(&self) -> io::Result<()> {
        let fd = self.inner.borrow().fd.clone();
        let events = drain(&fd)?;
        let mut touched: Vec<String> = Vec::new();
        {
            let mut inner = self.inner.borrow_mut();
            for (wd, mask) in events {
                // The watch ended (its file went with the unit's cgroup, or `unwatch` removed it): it is not a name any more.
                let id = if mask & libc::IN_IGNORED != 0 { inner.watches.remove(&wd) } else { inner.watches.get(&wd).cloned() };
                if let Some(id) = id && !touched.contains(&id) { touched.push(id); }
            }
        }
        for id in touched { self.read(&id); }
        self.tell();
        Ok(())
    }
}

/// The memory of the sessions' units, followed by events: one inotify descriptor on the window's loop, two watched files
/// per session (`memory.events` of the unit, `job/cgroup.events`). A reading is told (`report`) only when it differs from
/// the last one of that session. Nothing here reads on a timer.
pub struct MemWatch<'l, D> { shared: Rc<Shared<'l>>, handle: LoopHandle<'l, D>, token: RegistrationToken }
impl<'l, D: 'l> MemWatch<'l, D> {
    /// `report` gets `(session id, reading)` on the window's loop.
    pub fn new(handle: &LoopHandle<'l, D>, report: impl FnMut(String, MemState) + 'l) -> Result<Self, String> {
        let fd = Rc::new(new_inotify().map_err(|e| e.to_string())?);
        let shared = Rc::new(Shared { inner: RefCell::new(Inner { fd: fd.clone(), ids: HashMap::new(), watches: HashMap::new() }),
            sink: RefCell::new(Box::new(report)), queue: RefCell::default(), telling: Cell::new(false) });
        let on_ready = shared.clone();
        let token = handle.insert_source(Generic::new(fd, Interest::READ, Mode::Level), move |_, _, _| on_ready.ready().map(|()| PostAction::Continue))
            .map_err(|e| e.to_string())?;
        Ok(Self { shared, handle: handle.clone(), token })
    }
    /// Follow `id`'s unit cgroup `cgroup`: watch its two files, read it once and tell it. Watching an id again moves it.
    pub fn watch(&self, id: &str, cgroup: &Path) -> io::Result<()> {
        self.unwatch(id);
        {
            let mut inner = self.shared.inner.borrow_mut();
            let mut watches = Vec::new();
            for file in ["memory.events", "job/cgroup.events"] {
                match add_watch(&inner.fd, &cgroup.join(file)) {
                    Ok(wd) => watches.push(wd),
                    Err(e) => {
                        for wd in watches { Self::remove_watch(&inner.fd, wd); }
                        return Err(e);
                    }
                }
            }
            for wd in &watches { inner.watches.insert(*wd, id.to_owned()); }
            inner.ids.insert(id.to_owned(), Entry { cgroup: cgroup.to_owned(), watches, last: None });
        }
        self.shared.read(id);
        self.shared.tell();
        Ok(())
    }
    fn remove_watch(fd: &OwnedFd, wd: i32) {
        // SAFETY: `fd` is a live inotify descriptor; a watch that is gone already is an error that is not told.
        unsafe { libc::inotify_rm_watch(fd.as_raw_fd(), wd) };
    }
    /// Stop following `id`. Its last reading is gone with it.
    pub fn unwatch(&self, id: &str) {
        let mut inner = self.shared.inner.borrow_mut();
        let Some(entry) = inner.ids.remove(id) else { return };
        for wd in entry.watches { inner.watches.remove(&wd); Self::remove_watch(&inner.fd, wd); }
    }
    /// Read `id` now (its session said something): told when it differs from the last reading.
    pub fn refresh(&self, id: &str) { self.shared.read(id); self.shared.tell(); }
    /// The last reading of `id`.
    pub fn state(&self, id: &str) -> Option<MemState> { self.shared.inner.borrow().ids.get(id)?.last }
    /// The unit cgroup `id` is followed at.
    pub fn cgroup(&self, id: &str) -> Option<PathBuf> { Some(self.shared.inner.borrow().ids.get(id)?.cgroup.clone()) }
}
impl<D> Drop for MemWatch<'_, D> { fn drop(&mut self) { self.handle.remove(self.token); } }

// --- limits on live units ---------------------------------------------------------------------------------------------

/// Which sessions' limits a change of the common limits takes along.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Replace {
    /// Those with no limit (`job/memory.high` is `max`, or the unit has not handed the memory controller down yet):
    /// sessions that were started before there were limits, and every session when the window first sees it.
    Unlimited,
    /// Those whose limit is this value: sessions that still have the limit the settings gave them before.
    Equal(u64),
}
impl Replace {
    /// Whether a session whose limit is `high` (`None`: none) is taken along.
    pub fn matches(self, high: Option<u64>) -> bool { match self { Self::Unlimited => high.is_none(), Self::Equal(value) => high == Some(value) } }
}

/// The limit of a session's program group (`job/memory.high`); `None` when it has none.
pub fn job_high(cgroup: &Path) -> Option<u64> { parse_limit(&fs::read_to_string(cgroup.join("job/memory.high")).ok()?).flatten() }
/// A limit as the kernel takes it: bytes, or `max` for none.
fn limit_text(bytes: u64) -> String { if bytes == u64::MAX { "max".into() } else { bytes.to_string() } }
/// Hand the memory controller down to the unit's children (`+memory` in its `cgroup.subtree_control`), once: then
/// `job/` and `main/` have limits of their own. The unit is delegated (`Delegate=yes`), so its owner, the user, may.
fn hand_memory_down(cgroup: &Path) -> io::Result<()> {
    let control = cgroup.join("cgroup.subtree_control");
    if fs::read_to_string(&control)?.split_whitespace().any(|c| c == "memory") { return Ok(()); }
    fs::write(&control, "+memory")
}
/// Hold the session's program group (`job/`: the program and all its children) to `high` and `swap` (`u64::MAX`: no
/// limit). `main/` (`rustam-session`, the terminal the owner acts through) is never limited. Later groups under `job/`
/// (the agent apart from its commands) would sit inside this limit.
pub fn job_limits(cgroup: &Path, high: u64, swap: u64) -> io::Result<()> {
    hand_memory_down(cgroup)?;
    fs::write(cgroup.join("job/memory.swap.max"), limit_text(swap))?;
    fs::write(cgroup.join("job/memory.high"), limit_text(high))
}
/// Hold one session's program group to `high`, its swap left as it is.
pub fn job_high_set(cgroup: &Path, high: u64) -> io::Result<()> {
    hand_memory_down(cgroup)?;
    fs::write(cgroup.join("job/memory.high"), limit_text(high))
}

/// What the slice of all sessions is given (`app-rustam.slice`).
pub fn slice_properties(limits: &MemoryLimits) -> Vec<(String, PropValue)> {
    vec![("MemoryHigh".into(), PropValue::Bytes(limits.all_high)), ("MemoryMax".into(), PropValue::Bytes(limits.all_max)),
        ("MemorySwapMax".into(), PropValue::Bytes(limits.all_swap))]
}
fn set_properties(manager: &Proxy<'_>, unit: &str, properties: Vec<(String, PropValue)>) -> Result<(), String> {
    let properties: Vec<(String, OwnedValue)> = crate::units::dbus_properties(properties)?;
    manager.call::<_, _, ()>("SetUnitProperties", &(unit, true, properties)).map_err(|e| e.to_string())
}
/// The answer to a change of the limits: each session it was asked of with its own result; the error is the slice's.
pub type LimitsResult = Result<Vec<(String, Result<(), String>)>, String>;
/// Set the limits of the sessions slice (`runtime`: until the next boot; the main window sets them at each start).
/// Blocking: a worker thread's, on the window's bus connection.
pub fn set_slice_limits_on(connection: &Connection, limits: &MemoryLimits) -> Result<(), String> {
    set_properties(&crate::units::proxy(connection)?, names::SESSIONS_SLICE, slice_properties(limits)).map_err(|e| format!("{}: {e}", names::SESSIONS_SLICE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cgroup_files_parse() {
        assert_eq!(parse_number("123456\n"), Some(123_456));
        assert_eq!(parse_number("max\n"), None);
        assert_eq!(parse_limit("max\n"), Some(None));
        assert_eq!(parse_limit("8589934592\n"), Some(Some(8_589_934_592)));
        assert_eq!(parse_limit("x"), None);
        assert_eq!(parse_events("low 0\nhigh 7\nmax 2\noom 1\noom_kill 1\noom_group_kill 0\n"), (7, 2, 1));
        assert_eq!(parse_events("low 0\n"), (0, 0, 0));
        let pressure = "some avg10=12.50 avg60=1.00 avg300=0.10 total=1234\nfull avg10=3.00 avg60=0.00 avg300=0.00 total=5\n";
        assert_eq!(parse_pressure(pressure), Some(12.5));
        assert_eq!(parse_pressure("full avg10=3.00\n"), None);
        assert_eq!(parse_status("Name:\tbash\nVmRSS:\t    2048 kB\nVmSwap:\t     512 kB\n"), Some((2_048 * 1024, 512 * 1024)));
        assert_eq!(parse_status("Name:\tbash\nVmRSS:\t 100 kB\n"), Some((100 * 1024, 0)));
        assert_eq!(parse_status("Name:\tkthreadd\n"), None);
    }
    #[test]
    fn the_inotify_buffer_parses() {
        let mut buffer = Vec::new();
        for (wd, mask, name) in [(3i32, libc::IN_MODIFY, &b""[..]), (4, libc::IN_IGNORED, b"abc\0\0\0\0\0")] {
            for word in [wd as u32, mask, 0, name.len() as u32] { buffer.extend(word.to_ne_bytes()); }
            buffer.extend(name);
        }
        assert_eq!(parse_inotify(&buffer), vec![(3, libc::IN_MODIFY), (4, libc::IN_IGNORED)]);
        assert_eq!(parse_inotify(&buffer[..10]), vec![]);
    }
    #[test]
    fn at_limit_is_within_a_twentieth_of_high() {
        let state = |current, high| MemState { current, high, ..Default::default() };
        assert!(state(95, Some(100)).at_limit());
        assert!(state(200, Some(100)).at_limit());
        assert!(!state(94, Some(100)).at_limit());
        assert!(!state(u64::MAX, None).at_limit());
    }
    #[test]
    fn a_unit_directory_reads_and_a_missing_current_is_an_error() {
        let dir = std::env::temp_dir().join(format!("rustam-memory-read-{}", std::process::id()));
        fs::create_dir_all(dir.join("job")).unwrap();
        assert!(MemState::read(&dir).is_err());
        for (name, text) in [("memory.current", "1000\n"), ("memory.high", "max\n"), ("memory.swap.current", "5\n"), ("memory.swap.max", "64\n"),
            ("memory.events", "high 3\nmax 0\noom_kill 0\n"), ("memory.pressure", "some avg10=1.50 avg60=0 avg300=0 total=0\n"), ("job/cgroup.freeze", "1\n")] {
            fs::write(dir.join(name), text).unwrap();
        }
        assert_eq!(read(&dir).unwrap(), MemState { current: 1000, high: None, swap: 5, swap_max: Some(64), high_events: 3, max_events: 0, oom_kills: 0, frozen: true, stall_pct: 1.5 });
        fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn the_watch_tells_a_change_once_and_a_session_that_is_gone_says_nothing() {
        let mut loop_ = calloop::EventLoop::<()>::try_new().unwrap();
        let dir = std::env::temp_dir().join(format!("rustam-memory-watch-{}", std::process::id()));
        fs::create_dir_all(dir.join("job")).unwrap();
        for (name, text) in [("memory.current", "10\n"), ("memory.events", "high 0\n"), ("job/cgroup.events", "populated 1\nfrozen 0\n")] { fs::write(dir.join(name), text).unwrap(); }
        let told: Rc<RefCell<Vec<(String, MemState)>>> = Rc::default();
        let sink = told.clone();
        let watch = MemWatch::new(&loop_.handle(), move |id, state| sink.borrow_mut().push((id, state))).unwrap();
        watch.watch("a", &dir).unwrap();
        assert_eq!(told.borrow().len(), 1, "the first reading is told at once");
        watch.refresh("a");
        assert_eq!(told.borrow().len(), 1, "an unchanged reading is not told");
        // A change of the file is an event of the loop, with no refresh asked.
        fs::write(dir.join("memory.current"), "20\n").unwrap();
        fs::write(dir.join("memory.events"), "high 1\n").unwrap();
        fs::write(dir.join("memory.events"), "high 2\n").unwrap();
        loop_.dispatch(Some(std::time::Duration::from_secs(2)), &mut ()).unwrap();
        assert_eq!(told.borrow().len(), 2, "two writes, one reading");
        assert_eq!((told.borrow()[1].1.current, told.borrow()[1].1.high_events), (20, 2));
        assert_eq!(watch.state("a").map(|s| s.current), Some(20));
        watch.unwatch("a");
        fs::write(dir.join("memory.events"), "high 3\n").unwrap();
        loop_.dispatch(Some(std::time::Duration::ZERO), &mut ()).unwrap();
        assert_eq!(told.borrow().len(), 2);
        assert_eq!(watch.state("a"), None);
        fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn limits_properties() {
        let limits = MemoryLimits::for_machine(16 << 30, 8 << 30);
        let signatures = |props: Vec<(String, PropValue)>| crate::units::dbus_properties(props).unwrap().iter()
            .map(|(name, value)| (name.clone(), value.value_signature().to_string())).collect::<Vec<_>>();
        assert_eq!(signatures(slice_properties(&limits)), vec![("MemoryHigh".into(), "t".into()), ("MemoryMax".into(), "t".into()), ("MemorySwapMax".into(), "t".into())]);
        assert!(Replace::Unlimited.matches(None) && !Replace::Unlimited.matches(Some(5)));
        assert!(Replace::Equal(5).matches(Some(5)) && !Replace::Equal(5).matches(None));
    }

    /// A real unit of this test's own (`pmem-b1-*`, never a session's): its program is moved into a `job` group, passes its
    /// `MemoryHigh` and holds; the watch tells the throttling through inotify, then the freeze. Run with `--ignored`.
    #[test]
    #[ignore = "starts a transient unit on the user's systemd (pmem-b1-<pid>); up to 300 MB"]
    fn a_live_unit_over_its_high_is_told_by_inotify_and_freezes() {
        use std::process::Command;
        struct Unit(String);
        impl Drop for Unit {
            fn drop(&mut self) { let _ = Command::new("systemctl").args(["--user", "stop", &self.0]).status(); }
        }
        let unit = Unit(format!("pmem-b1-{}.service", std::process::id()));
        // systemd reads a `$` of a command line as its own (`$$` is one literal `$`): each `$` of the shell's is doubled.
        // The program moves itself into `job`, then waits for the limit before it takes its memory (an allocation made
        // before the limit is no throttling). systemd reads a `$` of a command line as its own: each is doubled.
        let script = "cg=/sys/fs/cgroup$$(sed 's/^0:://' /proc/self/cgroup) && mkdir $$cg/job && echo $$$$ > $$cg/job/cgroup.procs && \
            until [ -e $$cg/job/memory.high ] && [ $$(cat $$cg/job/memory.high) != max ]; do sleep 0.1; done && exec python3 -c \
            'import time; b = bytearray(b\"x\") * (280 << 20); print(len(b), flush=True); time.sleep(120)'";
        // The unit's own cgroup, as `systemd-run` says: `--property=Delegate=yes` lets its program make `job`.
        let cgroup_of = |unit: &str| -> Option<PathBuf> {
            let out = Command::new("systemctl").args(["--user", "show", "-p", "ControlGroup", "--value", unit]).output().ok()?;
            let path = String::from_utf8(out.stdout).ok()?;
            let path = path.trim();
            (!path.is_empty()).then(|| Path::new("/sys/fs/cgroup").join(path.trim_start_matches('/')))
        };
        let started = Command::new("systemd-run").args(["--user", "--collect", &format!("--unit={}", unit.0), "-p", "Delegate=yes",
            "-p", "WorkingDirectory=/tmp", "sh", "-c", script]).output().unwrap();
        assert!(started.status.success(), "systemd-run: {}", String::from_utf8_lossy(&started.stderr));
        let cgroup = cgroup_of(&unit.0).expect("the unit has a cgroup");
        // The program makes `job` as its first act: wait for it with the loop's own time, not a sleep.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        // …and is in it (the unit's own group must hold no process before it hands a controller down, as a session's
        // `rustam-session` sits in `main/`).
        while fs::read_to_string(cgroup.join("job/cgroup.procs")).map_or(true, |procs| procs.trim().is_empty()) { assert!(std::time::Instant::now() < deadline, "no job group in {}", cgroup.display()); std::thread::yield_now(); }
        // The limit is the program group's: `job/`, as the window sets it (the unit itself stays unlimited).
        job_limits(&cgroup, 150 << 20, 50 << 20).unwrap();
        assert_eq!(fs::read_to_string(cgroup.join("memory.high")).unwrap().trim(), "max", "the unit itself is not held");
        let mut loop_ = calloop::EventLoop::<()>::try_new().unwrap();
        let told: Rc<RefCell<Vec<MemState>>> = Rc::default();
        let sink = told.clone();
        let watch = MemWatch::new(&loop_.handle(), move |_, state| sink.borrow_mut().push(state)).unwrap();
        watch.watch("live", &cgroup).unwrap();
        let mut wait_for = |what: &str, done: &dyn Fn(&[MemState]) -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while !done(&told.borrow()) {
                assert!(std::time::Instant::now() < deadline, "no {what}; told: {:#?}", told.borrow());
                loop_.dispatch(Some(std::time::Duration::from_millis(500)), &mut ()).unwrap();
            }
        };
        wait_for("high_events > 0", &|states| states.iter().any(|s| s.high_events > 0));
        let over = *told.borrow().iter().find(|s| s.high_events > 0).unwrap();
        println!("over high: {over:?}");
        assert_eq!(over.high, Some(150 << 20));
        assert_eq!(over.swap_max, Some(50 << 20));
        freeze(&cgroup, true).unwrap();
        wait_for("frozen", &|states| states.last().is_some_and(|s| s.frozen));
        assert!(read(&cgroup).unwrap().frozen);
        freeze(&cgroup, false).unwrap();
        wait_for("thawed", &|states| states.last().is_some_and(|s| !s.frozen));
        println!("states told: {}; last: {:?}", told.borrow().len(), told.borrow().last().unwrap());
        drop(unit);
    }
    #[test]
    #[ignore = "starts a transient unit on the user's systemd (pmem-dbus-<pid>, a sleep); sets limits over the bus"]
    fn the_slices_limits_go_over_the_bus_as_systemd_takes_them() {
        use std::process::Command;
        struct Unit(String);
        impl Drop for Unit {
            fn drop(&mut self) { let _ = Command::new("systemctl").args(["--user", "stop", &self.0]).status(); }
        }
        // The slice's three properties, set on a unit of the test's own (the call is the same for a slice).
        let unit = Unit(format!("pmem-dbus-{}.service", std::process::id()));
        let started = Command::new("systemd-run").args(["--user", "--collect", &format!("--unit={}", unit.0), "sleep", "60"]).output().unwrap();
        assert!(started.status.success(), "systemd-run: {}", String::from_utf8_lossy(&started.stderr));
        let connection = crate::units::connection().unwrap();
        let limits = MemoryLimits { session_high: 0, session_swap: 0, all_high: 200 << 20, all_max: 300 << 20, all_swap: 100 << 20 };
        set_properties(&crate::units::proxy(&connection).unwrap(), &unit.0, slice_properties(&limits)).unwrap();
        let out = Command::new("systemctl").args(["--user", "show", "-p", "ControlGroup", "--value", &unit.0]).output().unwrap();
        let cgroup = Path::new("/sys/fs/cgroup").join(String::from_utf8(out.stdout).unwrap().trim().trim_start_matches('/'));
        let state = read(&cgroup).unwrap();
        println!("after SetUnitProperties: {state:?}");
        assert_eq!((state.high, state.swap_max), (Some(200 << 20), Some(100 << 20)));
        assert_eq!(fs::read_to_string(cgroup.join("memory.max")).unwrap().trim(), (300u64 << 20).to_string());
        drop(unit);
    }
}
