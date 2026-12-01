//! The pieces the memory budget (`budget`) is made of: the parsers of the cgroup files, the inotify descriptor the budget is
//! followed with (one descriptor on the window's loop, no timers), what the work slice is given over the bus, and what one
//! process holds (`process_memory`, which the window shows for a session's program).
use rustam_proto::{names, unit::{MemoryLimits, PropValue}};
use std::{fs, io, os::fd::{AsRawFd, FromRawFd, OwnedFd}, path::Path};
use zbus::{blocking::{Connection, Proxy}, zvariant::OwnedValue};

pub(crate) fn invalid(what: &str, text: &str) -> io::Error { io::Error::new(io::ErrorKind::InvalidData, format!("{what}: {:?}", text.trim())) }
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

// --- inotify -------------------------------------------------------------------------------------------------------------

pub(crate) fn new_inotify() -> io::Result<OwnedFd> {
    // SAFETY: inotify_init1 reads no caller memory.
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if fd < 0 { return Err(io::Error::last_os_error()); }
    // SAFETY: the descriptor is new and nothing else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}
/// Watch a file for writes (`IN_MODIFY`).
pub(crate) fn add_watch(fd: &OwnedFd, path: &Path) -> io::Result<i32> { add_watch_mask(fd, path, libc::IN_MODIFY) }
/// Watch `path` for the events in `mask` (`IN_*`).
pub(crate) fn add_watch_mask(fd: &OwnedFd, path: &Path, mask: u32) -> io::Result<i32> {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    // SAFETY: `fd` is a live inotify descriptor and `name` a nul-terminated path that outlives the call.
    let wd = unsafe { libc::inotify_add_watch(fd.as_raw_fd(), name.as_ptr(), mask) };
    if wd < 0 { Err(io::Error::last_os_error()) } else { Ok(wd) }
}
pub(crate) fn remove_watch(fd: &OwnedFd, wd: i32) {
    // SAFETY: `fd` is a live inotify descriptor; a watch that is gone already is an error that is not told.
    unsafe { libc::inotify_rm_watch(fd.as_raw_fd(), wd) };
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
pub(crate) fn drain(fd: &OwnedFd) -> io::Result<Vec<(i32, u32)>> {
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

// --- what the work slice is given over the bus ---------------------------------------------------------------------------

/// What the work slice (`names::WORK_SLICE`) is given: the budget (`MemoryHigh`, over it the heavy work is slowed down),
/// the swap it may use, the fence (`MemoryMax`, where the kernel stops the largest heavy process), and its CPU class
/// (`CPUWeight=idle`: the heavy work runs on what the rest of the user's programs leave free — the desktop goes first,
/// the owner's word of 27.11). The class counts among the slice's siblings, which is why the slice is where it is.
pub fn slice_properties(limits: &MemoryLimits) -> Vec<(String, PropValue)> {
    vec![("MemoryHigh".into(), PropValue::Bytes(limits.all_high)), ("MemoryMax".into(), PropValue::Bytes(limits.all_max)),
        ("MemorySwapMax".into(), PropValue::Bytes(limits.all_swap)), ("CPUWeight".into(), PropValue::Weight(rustam_proto::unit::CPU_WEIGHT_IDLE))]
}
pub(crate) fn set_properties(manager: &Proxy<'_>, unit: &str, properties: Vec<(String, PropValue)>) -> Result<(), String> {
    let properties: Vec<(String, OwnedValue)> = crate::units::dbus_properties(properties)?;
    manager.call::<_, _, ()>("SetUnitProperties", &(unit, true, properties)).map_err(|e| e.to_string())
}
/// The cgroup of a unit as systemd says it: `GetUnit` and the `ControlGroup` of its interface (`interface`: `Slice`, `Service`,
/// `Scope`), under `/sys/fs/cgroup`. An error when the unit is not loaded or has no cgroup (it is not running).
pub(crate) fn unit_cgroup_on(connection: &Connection, unit: &str, interface: &str) -> Result<std::path::PathBuf, String> {
    let manager = crate::units::proxy(connection)?;
    let path: zbus::zvariant::OwnedObjectPath = manager.call("GetUnit", &(unit,)).map_err(|e| e.to_string())?;
    let properties = zbus::blocking::fdo::PropertiesProxy::builder(connection).destination("org.freedesktop.systemd1").map_err(|e| e.to_string())?
        .path(path).map_err(|e| e.to_string())?.build().map_err(|e| e.to_string())?;
    let interface = zbus::names::InterfaceName::try_from(format!("org.freedesktop.systemd1.{interface}")).map_err(|e| e.to_string())?;
    let value = properties.get(interface, "ControlGroup").map_err(|e| e.to_string())?;
    let group = String::try_from(value).map_err(|e| e.to_string())?;
    if group.is_empty() { return Err(format!("{unit} has no control group (it is not running)")); }
    Ok(Path::new("/sys/fs/cgroup").join(group.trim_start_matches('/')))
}
/// Give the work slice its budget, start it (it stays active, so its cgroup exists) and say where its cgroup is. `limits`
/// `None`: only look whether the slice is there. Blocking: a worker thread's, on the window's bus connection.
pub(crate) fn work_slice_on(connection: &Connection, limits: Option<&MemoryLimits>) -> Result<std::path::PathBuf, String> {
    slice_on(connection, names::WORK_SLICE, limits)
}
/// The work slice gets its class and `limits` and is started, on a connection of its own: what a start of a session
/// outside the window (`rustam-ctl run`) does first, so its heavy work never runs in a slice nobody set up (after a
/// reboot the slice has none until the main window starts). The same idempotent properties the window sets.
pub fn apply_work_slice(limits: &MemoryLimits) -> Result<(), String> {
    let connection = crate::units::connection()?;
    work_slice_on(&connection, Some(limits)).map(|_| ())
}
/// `work_slice_on` for the slice `slice` (a test uses a slice of its own).
fn slice_on(connection: &Connection, slice: &str, limits: Option<&MemoryLimits>) -> Result<std::path::PathBuf, String> {
    if let Some(limits) = limits {
        let manager = crate::units::proxy(connection)?;
        // `runtime`: until the next boot; the main window sets them at each start.
        set_properties(&manager, slice, slice_properties(limits)).map_err(|e| format!("{slice}: {e}"))?;
        let _job: zbus::zvariant::OwnedObjectPath = manager.call("StartUnit", &(slice, "replace")).map_err(|e| format!("{slice}: {e}"))?;
    }
    unit_cgroup_on(connection, slice, "Slice")
}

/// A child's own brake back to `max` (`infinity` over the bus): a whole session's at its program group `job/`, a command's
/// on its scope.
fn release(manager: &Proxy<'_>, slice_cgroup: &Path, unit: &str) -> Result<(), String> {
    if unit.is_empty() || unit.contains('/') || unit.starts_with('.') { return Err(format!("{unit:?} is not a unit of the work slice")); }
    if unit.ends_with(".service") {
        let file = slice_cgroup.join(unit).join("job").join("memory.high");
        fs::write(&file, "max").map_err(|e| format!("{}: {e}", file.display()))
    } else {
        set_properties(manager, unit, vec![("MemoryHigh".into(), PropValue::Bytes(u64::MAX))]).map_err(|e| format!("{unit}: {e}"))
    }
}
/// Stop a child of the work slice the way it can end at once: its brake is let go first, then it is thawed, then stopped. A
/// child held at its `memory.high` with no swap left sleeps in the kernel on every allocation, and that sleep gives way only
/// to SIGKILL: a program that handles SIGTERM (cleans up, flushes) did not get to its handler and the stop waited out the
/// unit's whole `TimeoutStopSec` (p-int3 stand: 8.06 s and 8.23 s with the brake on, 32 ms twice with it let go first).
pub(crate) fn stop_child_on(connection: &Connection, slice_cgroup: &Path, unit: &str) -> Result<(), String> {
    let manager = crate::units::proxy(connection)?;
    if let Err(why) = release(&manager, slice_cgroup, unit) { eprintln!("rustam: {unit}: its brake could not be let go before the stop: {why}"); }
    if let Err(why) = crate::budget::pause_unit(slice_cgroup, unit, false) { eprintln!("rustam: {unit}: could not be thawed before the stop: {why}"); }
    crate::units::stop_unit_on(connection, unit)
}
/// Put `hold` in place (the main window's targeted brake, `budget::hold`): each held child gets its own `memory.high` — a
/// command's scope by `SetUnitProperties(runtime)` (systemd owns its cgroup attributes, so a reload keeps it), a whole
/// session's unit at its program group `job/` (delegated to its `rustam-session`; systemd never writes inside it, and
/// `rustam-session` in `main/` stays free) — and the slice gets its high (`hold.slice_high`). The slice's unit name is its
/// cgroup directory's name. Every step is tried; the first failure is the answer.
pub(crate) fn hold_on(connection: &Connection, slice_cgroup: &Path, hold: &crate::budget::Hold) -> Result<(), String> {
    let manager = crate::units::proxy(connection)?;
    let mut first: Option<String> = None;
    let mut note = |result: Result<(), String>| if let Err(why) = result && first.is_none() { first = Some(why); };
    for (unit, level) in &hold.caps {
        if unit.is_empty() || unit.contains('/') || unit.starts_with('.') { note(Err(format!("{unit:?} is not a unit of the work slice"))); continue; }
        if unit.ends_with(".service") {
            let file = slice_cgroup.join(unit).join("job").join("memory.high");
            note(fs::write(&file, level.to_string()).map_err(|e| format!("{}: {e}", file.display())));
        } else {
            note(set_properties(&manager, unit, vec![("MemoryHigh".into(), PropValue::Bytes(*level))]).map_err(|e| format!("{unit}: {e}")));
        }
    }
    // Let go: the child's own brake back to `max` (`infinity` over the bus).
    for unit in &hold.release { note(release(&manager, slice_cgroup, unit)); }
    match slice_cgroup.file_name().and_then(|name| name.to_str()) {
        Some(slice) => note(set_properties(&manager, slice, vec![("MemoryHigh".into(), PropValue::Bytes(hold.slice_high))]).map_err(|e| format!("{slice}: {e}"))),
        None => note(Err(format!("{} names no slice", slice_cgroup.display()))),
    }
    first.map_or(Ok(()), Err)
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
    /// The set path as `Sessions::set_budget` goes it, on a slice of this test's own (`pmem-c1-api-<pid>.slice`, never the work
    /// slice): properties, start, the cgroup from systemd, the files as the kernel holds them. Run with `--ignored`.
    #[test]
    #[ignore = "starts a transient slice on the user's systemd (pmem-c1-api-<pid>.slice); no memory"]
    fn a_live_slice_takes_the_budget_over_the_bus_and_says_where_its_cgroup_is() {
        use std::process::Command;
        struct Slice(String);
        impl Drop for Slice {
            // The parents systemd made of the dashes in the name (`pmem-c1-api.slice`, `pmem-c1.slice`) are this test's too.
            fn drop(&mut self) { let _ = Command::new("systemctl").args(["--user", "stop", &self.0, "pmem-c1-api.slice", "pmem-c1.slice"]).status(); }
        }
        let slice = Slice(format!("pmem-c1-api-{}.slice", std::process::id()));
        let connection = crate::units::connection().unwrap();
        assert!(unit_cgroup_on(&connection, &slice.0, "Slice").is_err(), "a slice nobody started has no cgroup to look at");
        let limits = MemoryLimits { session_high: 0, session_swap: 0, all_high: 200 << 20, all_max: 300 << 20, all_swap: 100 << 20 };
        let cgroup = slice_on(&connection, &slice.0, Some(&limits)).unwrap();
        println!("cgroup of {}: {}", slice.0, cgroup.display());
        let budget = crate::budget::read_budget(&cgroup).unwrap();
        println!("budget read back: {budget:?}");
        assert_eq!((budget.high, budget.swap_max), (Some(200 << 20), Some(100 << 20)));
        assert_eq!(fs::read_to_string(cgroup.join("memory.max")).unwrap().trim(), (300u64 << 20).to_string());
        assert_eq!(slice_on(&connection, &slice.0, None).unwrap(), cgroup, "a look finds the slice that is started");
        // Set again with a raised budget: the live slice takes it.
        let raised = MemoryLimits { all_high: 250 << 20, ..limits };
        slice_on(&connection, &slice.0, Some(&raised)).unwrap();
        assert_eq!(crate::budget::read_budget(&cgroup).unwrap().high, Some(250 << 20));
    }
    /// The targeted brake on a live slice of its own: a 300 MB eater in its own scope pushes the slice (budget 150 MB, swap
    /// 50 MB) past its high with the swap used up — then every command of the slice crawls. The decision holds the eater
    /// alone and lifts the slice's high: a small command of the same slice runs at once again. Run with `--ignored`.
    #[test]
    #[ignore = "starts a transient slice and a 300 MB scope on the user's systemd (pmem2t-*); about 0.3 GB of memory"]
    fn a_live_hold_slows_the_eater_and_not_a_small_command_of_the_same_slice() {
        use std::{process::{Command, Stdio}, time::{Duration, Instant}};
        struct Units;
        impl Drop for Units {
            fn drop(&mut self) {
                // One by one: a scope that ended already would fail a stop of all of them together.
                for unit in ["pmem2t-eater.scope", "pmem2t-work.slice", "pmem2t.slice"] { let _ = Command::new("systemctl").args(["--user", "stop", unit]).stderr(Stdio::null()).status(); }
            }
        }
        let _units = Units;
        let small = || {
            let at = Instant::now();
            let ok = Command::new("timeout").args(["60", "systemd-run", "--user", "--quiet", "--scope", "--slice=pmem2t-work.slice", "git", "--version"])
                .stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success();
            assert!(ok, "the small command ran");
            at.elapsed()
        };
        let connection = crate::units::connection().unwrap();
        let mib = 1u64 << 20;
        let limits = MemoryLimits { session_high: 0, session_swap: 0, all_high: 150 * mib, all_max: 400 * mib, all_swap: 50 * mib };
        let cgroup = slice_on(&connection, "pmem2t-work.slice", Some(&limits)).unwrap();
        assert_eq!(fs::read_to_string(cgroup.join("cpu.idle")).unwrap().trim(), "1", "the slice's work yields the CPU to its siblings");
        let mut eater = Command::new("systemd-run").args(["--user", "--quiet", "--scope", "--unit=pmem2t-eater", "--slice=pmem2t-work.slice", "python3", "-c",
            "a=bytearray(300<<20)\nfor i in range(0,len(a),4096): a[i]=1\nimport time; time.sleep(600)"]).spawn().unwrap();
        // The eater fills its share: past the high, with the swap used up.
        let start = Instant::now();
        while !(fs::read_to_string(cgroup.join("memory.swap.current")).is_ok_and(|t| parse_number(&t).is_some_and(|n| n >= 48 * mib))
            && crate::budget::read_budget(&cgroup).unwrap().current > 150 * mib) {
            assert!(start.elapsed() < Duration::from_secs(60), "the eater did not fill the slice: {:?}", crate::budget::read_budget(&cgroup));
            std::thread::sleep(Duration::from_millis(200));
        }
        let before = small();
        let rule = crate::budget::Rule { budget: limits.all_high, fence: limits.all_max };
        let list = crate::budget::consumers(&cgroup);
        let want = crate::budget::hold(rule, &list);
        let change = crate::budget::changes(&want, &list, crate::budget::read_budget(&cgroup).unwrap().high).expect("something to hold");
        println!("slice {:?}; hold {change:?}", crate::budget::read_budget(&cgroup).unwrap());
        assert_eq!(change.caps.iter().map(|(unit, _)| unit.as_str()).collect::<Vec<_>>(), ["pmem2t-eater.scope"]);
        hold_on(&connection, &cgroup, &change).unwrap();
        let eater_high = fs::read_to_string(cgroup.join("pmem2t-eater.scope/memory.high")).unwrap();
        assert_eq!(parse_limit(&eater_high).flatten().map(|n| n / mib), Some(change.caps[0].1 / mib), "the eater has its own brake");
        assert_eq!(crate::budget::read_budget(&cgroup).unwrap().high.map(|n| n / mib), Some(change.slice_high / mib), "the slice's high is lifted");
        let after = small();
        println!("a small command of the slice: {before:?} before the hold, {after:?} after it");
        assert!(after < Duration::from_millis(1500), "{after:?}");
        assert!(crate::budget::changes(&crate::budget::hold(rule, &crate::budget::consumers(&cgroup)), &crate::budget::consumers(&cgroup),
            crate::budget::read_budget(&cgroup).unwrap().high).is_none(), "once in place, nothing is left to do");
        let _ = eater.kill();
        let _ = eater.wait();
    }
    /// Critic 3's three cases on a live slice of its own (budget 200 MB, fence 300, swap 150): a held eater that shrinks is let
    /// go and the slice goes back to the budget; an idle shell that kept a cap is let go with it; then a new eater growing past
    /// the budget is told by the slice's event (inotify, no timer) and held. Run with `--ignored`.
    #[test]
    #[ignore = "starts a transient slice and scopes on the user's systemd (pmem2r-*); about 0.5 GB of memory"]
    fn a_live_hold_is_let_go_when_its_child_shrinks_and_a_new_grower_is_seen_by_an_event() {
        use std::{cell::RefCell, process::{Child, Command}, rc::Rc, time::{Duration, Instant}};
        struct Units(Vec<Child>);
        impl Drop for Units {
            fn drop(&mut self) {
                for child in &mut self.0 { let _ = child.kill(); let _ = child.wait(); }
                // One by one: a scope that ended already would fail a stop of all of them together.
                for unit in ["pmem2r-eater.scope", "pmem2r-shell.scope", "pmem2r-grower.scope", "pmem2r-work.slice", "pmem2r.slice"] {
                    let _ = Command::new("systemctl").args(["--user", "stop", unit]).stderr(std::process::Stdio::null()).status();
                }
            }
        }
        let mut units = Units(Vec::new());
        let mib = 1u64 << 20;
        let connection = crate::units::connection().unwrap();
        let limits = MemoryLimits { session_high: 0, session_swap: 0, all_high: 200 * mib, all_max: 300 * mib, all_swap: 150 * mib };
        let rule = crate::budget::Rule { budget: limits.all_high, fence: limits.all_max };
        let cgroup = slice_on(&connection, "pmem2r-work.slice", Some(&limits)).unwrap();
        let scope = |name: &str, code: &str| Command::new("systemd-run").args(["--user", "--quiet", "--scope", &format!("--unit={name}"), "--slice=pmem2r-work.slice", "python3", "-c", code]).spawn().unwrap();
        let read = || crate::budget::read_budget(&cgroup).unwrap();
        let cap = |unit: &str| parse_limit(&fs::read_to_string(cgroup.join(unit).join("memory.high")).unwrap()).flatten();
        let decide = || {
            let list = crate::budget::consumers(&cgroup);
            let change = crate::budget::changes(&crate::budget::hold(rule, &list), &list, read().high);
            if let Some(change) = &change { hold_on(&connection, &cgroup, change).unwrap(); }
            change
        };
        let wait_for = |what: &str, done: &dyn Fn() -> bool| {
            let start = Instant::now();
            while !done() { assert!(start.elapsed() < Duration::from_secs(60), "{what}: {:?}", read()); std::thread::sleep(Duration::from_millis(100)); }
        };
        // 1. An eater of 230 MB: past the target (190), it is held; an idle shell gets a cap as if it was held before.
        let ready = std::env::temp_dir().join(format!("pmem2r-ready-{}", std::process::id()));
        let _ = fs::remove_file(&ready);
        let eater = format!("import signal,time\na=bytearray(230<<20)\nfor i in range(0,len(a),4096): a[i]=1\ndef drop(*_):\n  global a\n  a=None\nsignal.signal(signal.SIGUSR1,drop)\nopen({:?},'w').close()\nwhile True: time.sleep(1)", ready.display().to_string());
        units.0.push(scope("pmem2r-eater", &eater));
        units.0.push(scope("pmem2r-shell", "import time\nwhile True: time.sleep(1)"));
        wait_for("the eater fills the slice", &|| ready.exists() && read().current >= 190 * mib && cgroup.join("pmem2r-shell.scope").is_dir());
        let _ = fs::remove_file(&ready);
        Command::new("systemctl").args(["--user", "set-property", "--runtime", "pmem2r-shell.scope", "MemoryHigh=100M"]).status().unwrap();
        let first = decide().expect("the eater is held");
        println!("held: {first:?}; slice {:?}", read());
        assert!(cap("pmem2r-eater.scope").is_some(), "the eater has its own brake");
        assert!(first.release.contains(&"pmem2r-shell.scope".to_string()), "the idle shell (1 MB under a 100 MB cap) is let go at once");
        assert_eq!(cap("pmem2r-shell.scope"), None);
        // 2. The eater drops its memory: it is let go, and the slice is the sensor at the budget again.
        let eater_pid: u32 = fs::read_to_string(cgroup.join("pmem2r-eater.scope/cgroup.procs")).unwrap().lines().next().unwrap().trim().parse().unwrap();
        Command::new("kill").args(["-USR1", &eater_pid.to_string()]).status().unwrap();
        wait_for("the eater shrinks", &|| read().current < 100 * mib);
        let second = decide().unwrap_or_else(|| panic!("the eater is let go: {:?} {:?}", read(), crate::budget::consumers(&cgroup)));
        println!("let go: {second:?}; slice {:?}", read());
        assert_eq!((cap("pmem2r-eater.scope"), read().high, read().held), (None, Some(200 * mib), 0));
        assert!(decide().is_none(), "nothing more to do: no flapping");
        // 3. A new grower: the slice's high at the budget tells it by an event of the watch.
        let mut event_loop = calloop::EventLoop::<()>::try_new().unwrap();
        let told: Rc<RefCell<Vec<crate::budget::Budget>>> = Rc::default();
        let sink = told.clone();
        let watch = crate::budget::BudgetWatch::new(&event_loop.handle(), move |b| sink.borrow_mut().push(b)).unwrap();
        watch.watch(&cgroup).unwrap();
        let events_before = read().high_events;
        let start = Instant::now();
        units.0.push(scope("pmem2r-grower", "import time\na=bytearray(260<<20)\nfor i in range(0,len(a),4096): a[i]=1\nwhile True: time.sleep(1)"));
        while !told.borrow().iter().any(|b| b.high_events > events_before) {
            assert!(start.elapsed() < Duration::from_secs(30), "no event for the grower: {:?}", read());
            event_loop.dispatch(Some(Duration::from_secs(1)), &mut ()).unwrap();
        }
        println!("the grower was told by an event after {:?}", start.elapsed());
        let third = decide().expect("the grower is held");
        println!("held: {third:?}");
        assert!(third.caps.iter().any(|(unit, _)| unit == "pmem2r-grower.scope"));
        assert!(!third.caps.iter().any(|(unit, _)| unit == "pmem2r-eater.scope"), "the shrunk eater is not held again");
    }
    /// The pause before the fence on a live slice of its own (budget 200 MB, fence 300, swap share 50 MB): an eater that keeps
    /// growing is held, its swap share runs out, and — as the window does on each reading told by the watch — it is frozen
    /// before the fence instead of being killed at it; a small command of the slice still runs at once. Run with `--ignored`.
    #[test]
    #[ignore = "starts a transient slice and scopes on the user's systemd (pmem2f-*); about 0.4 GB of memory"]
    fn a_live_eater_that_outgrows_its_hold_is_paused_before_the_fence_not_killed() {
        use std::{cell::RefCell, process::{Child, Command, Stdio}, rc::Rc, time::{Duration, Instant}};
        struct Units(Vec<Child>);
        impl Drop for Units {
            fn drop(&mut self) {
                for child in &mut self.0 { let _ = child.kill(); let _ = child.wait(); }
                for unit in ["pmem2f-eater.scope", "pmem2f-work.slice", "pmem2f.slice"] { let _ = Command::new("systemctl").args(["--user", "stop", unit]).stderr(Stdio::null()).status(); }
            }
        }
        let mut units = Units(Vec::new());
        let mib = 1u64 << 20;
        let connection = crate::units::connection().unwrap();
        let limits = MemoryLimits { session_high: 0, session_swap: 0, all_high: 200 * mib, all_max: 300 * mib, all_swap: 50 * mib };
        let rule = crate::budget::Rule { budget: limits.all_high, fence: limits.all_max };
        let cgroup = slice_on(&connection, "pmem2f-work.slice", Some(&limits)).unwrap();
        let mut event_loop = calloop::EventLoop::<()>::try_new().unwrap();
        let told: Rc<RefCell<Vec<crate::budget::Budget>>> = Rc::default();
        let sink = told.clone();
        let watch = crate::budget::BudgetWatch::new(&event_loop.handle(), move |b| sink.borrow_mut().push(b)).unwrap();
        watch.watch(&cgroup).unwrap();
        // Grows by 8 MB every 50 ms up to 600 MB: past the budget, the swap share and the fence if nothing stops it.
        units.0.push(Command::new("systemd-run").args(["--user", "--quiet", "--scope", "--unit=pmem2f-eater", "--slice=pmem2f-work.slice", "python3", "-c",
            "import time\nb=[]\nfor _ in range(75):\n  a=bytearray(8<<20)\n  for i in range(0,len(a),4096): a[i]=1\n  b.append(a); time.sleep(0.05)\nwhile True: time.sleep(1)"]).spawn().unwrap());
        let start = Instant::now();
        let mut paused = None;
        let mut sizes = std::collections::HashMap::new();
        while paused.is_none() {
            assert!(start.elapsed() < Duration::from_secs(90), "never paused: {:?}", crate::budget::read_budget(&cgroup));
            event_loop.dispatch(Some(Duration::from_secs(1)), &mut ()).unwrap();
            let readings: Vec<_> = told.borrow_mut().drain(..).collect();
            let Some(budget) = readings.last() else { continue };
            assert_eq!(budget.oom_kills, 0, "killed at the fence: {budget:?}");
            let list = crate::budget::consumers(&cgroup);
            let before = std::mem::replace(&mut sizes, list.iter().map(|c| (c.unit.clone(), c.current)).collect());
            if let Some(unit) = crate::budget::to_pause(rule, budget, &list, &before) {
                crate::budget::pause_unit(&cgroup, &unit, true).unwrap();
                println!("paused {unit} after {:?} at {budget:?}", start.elapsed());
                paused = Some(unit);
            } else if let Some(change) = crate::budget::changes(&crate::budget::hold(rule, &list), &list, budget.high) {
                hold_on(&connection, &cgroup, &change).unwrap();
                println!("{:?} hold {change:?} at {budget:?}", start.elapsed());
            }
        }
        // Frozen, not killed, for a while; the small ones of the slice are quick.
        std::thread::sleep(Duration::from_secs(3));
        let after = crate::budget::read_budget(&cgroup).unwrap();
        println!("3 s later: {after:?}");
        assert_eq!((after.oom_kills, after.frozen), (0, 1), "frozen and alive");
        assert_eq!(fs::read_to_string(cgroup.join("pmem2f-eater.scope/cgroup.events")).unwrap().lines().find(|l| l.starts_with("frozen")), Some("frozen 1"));
        let at = Instant::now();
        let ok = Command::new("timeout").args(["60", "systemd-run", "--user", "--quiet", "--scope", "--slice=pmem2f-work.slice", "git", "--version"]).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success();
        println!("a small command of the slice beside the paused eater: {:?}", at.elapsed());
        assert!(ok && at.elapsed() < Duration::from_millis(1500));
    }
    #[test]
    fn the_slice_gets_the_budget_the_swap_the_fence_and_the_idle_cpu_class() {
        let limits = MemoryLimits::for_machine(16 << 30, 8 << 30);
        let props = slice_properties(&limits);
        assert_eq!(props, vec![("MemoryHigh".into(), PropValue::Bytes(limits.all_high)), ("MemoryMax".into(), PropValue::Bytes(limits.all_max)),
            ("MemorySwapMax".into(), PropValue::Bytes(limits.all_swap)), ("CPUWeight".into(), PropValue::Weight(0))]);
        let signatures = crate::units::dbus_properties(props).unwrap().iter().map(|(name, value)| (name.clone(), value.value_signature().to_string())).collect::<Vec<_>>();
        assert_eq!(signatures, vec![("MemoryHigh".into(), "t".into()), ("MemoryMax".into(), "t".into()), ("MemorySwapMax".into(), "t".into()),
            ("CPUWeight".into(), "t".into())]);
    }
    /// The CPU class is the slice's against its siblings: the work slice must be a child of the user manager itself, beside
    /// `app.slice` and `session.slice`, or the desktop does not go first.
    #[test]
    fn the_work_slice_is_a_child_of_the_user_manager() {
        assert!(names::WORK_SLICE.ends_with(".slice") && !names::WORK_SLICE.contains('-'), "systemd nests a slice by the dashes of its name");
    }
}
