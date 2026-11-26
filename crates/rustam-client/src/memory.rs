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
/// the swap it may use, and the fence (`MemoryMax`, where the kernel stops the largest heavy process).
pub fn slice_properties(limits: &MemoryLimits) -> Vec<(String, PropValue)> {
    vec![("MemoryHigh".into(), PropValue::Bytes(limits.all_high)), ("MemoryMax".into(), PropValue::Bytes(limits.all_max)),
        ("MemorySwapMax".into(), PropValue::Bytes(limits.all_swap))]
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
    #[test]
    fn the_slice_gets_the_budget_the_swap_and_the_fence() {
        let limits = MemoryLimits::for_machine(16 << 30, 8 << 30);
        let props = slice_properties(&limits);
        assert_eq!(props, vec![("MemoryHigh".into(), PropValue::Bytes(limits.all_high)), ("MemoryMax".into(), PropValue::Bytes(limits.all_max)),
            ("MemorySwapMax".into(), PropValue::Bytes(limits.all_swap))]);
        let signatures = crate::units::dbus_properties(props).unwrap().iter().map(|(name, value)| (name.clone(), value.value_signature().to_string())).collect::<Vec<_>>();
        assert_eq!(signatures, vec![("MemoryHigh".into(), "t".into()), ("MemoryMax".into(), "t".into()), ("MemorySwapMax".into(), "t".into())]);
    }
}
