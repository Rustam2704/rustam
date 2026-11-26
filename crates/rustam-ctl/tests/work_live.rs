//! `rustam-work` run as Claude Code runs it. The plain tests start nothing on systemd; the live one (`--ignored`) starts
//! units of its own only (`pmem-c1-*`) and stops them all at its end, whatever happens.
use rustam_client::budget::{consumers, pause_unit, read_budget};
use std::{path::{Path, PathBuf}, process::{Child, Command, Stdio}, time::{Duration, Instant}};

const WORK: &str = env!("CARGO_BIN_EXE_rustam-work");

fn plain(command: &str, extra: &[&str]) -> std::process::Output {
    Command::new(WORK).arg(command).args(extra).env_remove("RUSTAM_SESSION").env_remove("RUSTAM_WORK_BIND").env_remove("RUSTAM_WORK_SLICE").output().unwrap()
}

#[test]
fn without_a_session_the_command_runs_all_the_same_with_one_line_that_says_why() {
    let out = plain("echo hello; echo oops >&2; exit 3", &[]);
    assert_eq!(out.status.code(), Some(3), "the command's own exit status");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hello\n");
    assert_eq!(String::from_utf8_lossy(&out.stderr), "rustam-work: not under the memory budget: RUSTAM_SESSION is not set\noops\n");
}
#[test]
fn the_extra_arguments_are_passed_on_to_the_shell_as_its_own() {
    let out = plain("echo \"$0 $1\"", &["name", "one"]);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "name one\n");
    let usage = Command::new(WORK).output().unwrap();
    assert_eq!(usage.status.code(), Some(2));
}

fn systemctl(args: &[&str]) -> std::process::Output { Command::new("systemctl").arg("--user").args(args).output().unwrap() }
fn cgroup_of(unit: &str) -> PathBuf {
    let out = systemctl(&["show", "-p", "ControlGroup", "--value", unit]);
    let path = String::from_utf8(out.stdout).unwrap();
    assert!(!path.trim().is_empty(), "{unit} has no cgroup");
    Path::new("/sys/fs/cgroup").join(path.trim().trim_start_matches('/'))
}
/// Everything the test started, stopped at its end (a failed assertion included).
struct Units { slice: String, bind: String, child: Option<Child> }
impl Drop for Units {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child { let _ = child.kill(); let _ = child.wait(); }
        // The parents systemd made of the dashes in the name (`pmem-c1.slice`) are this test's too.
        for unit in [self.bind.as_str(), self.slice.as_str(), "pmem-c1.slice"] { let _ = systemctl(&["stop", unit]); }
    }
}
/// Take `megabytes` of memory and touch every page; the time it took.
fn touch(megabytes: usize) -> Duration {
    let start = Instant::now();
    let mut block = vec![0u8; megabytes << 20];
    for page in block.chunks_mut(4096) { page[0] = 1; }
    let took = start.elapsed();
    assert_eq!(block.iter().step_by(4096).map(|b| u64::from(*b)).sum::<u64>(), (megabytes as u64) << 8);
    took
}

#[test]
#[ignore = "starts units on the user's systemd (pmem-c1-<pid>.slice, pmem-c1-sess-<pid>.service, a scope of rustam-work); up to 300 MB"]
fn a_heavy_command_is_slowed_in_the_slice_and_the_agent_side_is_not() {
    let id = std::process::id();
    let mut units = Units { slice: format!("pmem-c1-{id}.slice"), bind: format!("pmem-c1-sess-{id}.service"), child: None };
    // The slice with a budget of its own, and the unit the commands are bound to (it stands for the session's unit).
    assert!(systemctl(&["start", &units.slice]).status.success());
    let set = systemctl(&["set-property", "--runtime", &units.slice, "MemoryHigh=150M", "MemorySwapMax=50M"]);
    assert!(set.status.success(), "set-property: {}", String::from_utf8_lossy(&set.stderr));
    let run = Command::new("systemd-run").args(["--user", "--collect", &format!("--unit={}", units.bind), "sleep", "300"]).output().unwrap();
    assert!(run.status.success(), "systemd-run: {}", String::from_utf8_lossy(&run.stderr));
    let slice_cgroup = cgroup_of(&units.slice);

    // a) a heavy command that takes 250 MB, run as Claude Code would run it.
    let command = "python3 -c 'import time; t = time.time(); b = bytearray(b\"x\") * (250 << 20); print(\"allocated\", len(b) >> 20, \"MB in\", round(time.time() - t, 2), \"s\", flush=True); time.sleep(120)'";
    let started = Instant::now();
    let child = Command::new(WORK).arg(command).env("RUSTAM_SESSION", "test").env("RUSTAM_WORK_SLICE", &units.slice).env("RUSTAM_WORK_BIND", &units.bind)
        .stdout(Stdio::null()).spawn().unwrap();
    let pid = child.id();
    units.child = Some(child);

    // b) while that allocation goes on in the slice, a process outside it (this test) takes and touches 50 MB.
    let outside_during = touch(50);
    std::thread::sleep(Duration::from_millis(300));
    let outside_later = touch(50);
    // The slice is slowed once it is over its budget: `high` counts in `memory.events`; the command crawls on, alive. (A
    // command that cannot be reclaimed past `MemoryHigh` is throttled for as long as it asks for more, not killed.)
    let deadline = Instant::now() + Duration::from_secs(60);
    let budget = loop {
        let budget = read_budget(&slice_cgroup).unwrap();
        if budget.high_events > 0 { break budget; }
        assert!(Instant::now() < deadline, "the slice was never slowed: {budget:?}");
        std::thread::sleep(Duration::from_millis(100));
    };
    println!("slowed after {:.2?}: {budget:?}", started.elapsed());
    println!("outside the slice, 50 MB touched: {outside_during:.2?} while the heavy command allocated, {outside_later:.2?} 300 ms later");
    let outside_slowed = touch(50);
    println!("outside the slice, 50 MB touched once the slice is over its budget: {outside_slowed:.2?}");
    assert!(outside_during < Duration::from_secs(1) && outside_later < Duration::from_secs(1) && outside_slowed < Duration::from_secs(1), "the agent side was slowed");

    let scope = format!("rustam-w-test-{pid}.scope");
    assert!(slice_cgroup.join(&scope).is_dir(), "{scope} is not under {}", slice_cgroup.display());
    let budget = read_budget(&slice_cgroup).unwrap();
    println!("budget: {budget:?}, at_limit: {}", budget.at_limit());
    assert!(budget.high_events > 0, "the slice was never slowed: {budget:?}");
    assert_eq!((budget.high, budget.swap_max), (Some(150 << 20), Some(50 << 20)));
    assert!(units.child.as_mut().unwrap().try_wait().unwrap().is_none(), "the heavy command was killed, not slowed");

    // c) the list names the scope with its session; pausing freezes it; stopping the bound unit stops it.
    let listed = consumers(&slice_cgroup);
    println!("consumers: {listed:#?}");
    let mine = listed.iter().find(|c| c.unit == scope).expect("the scope is listed");
    assert_eq!(mine.session.as_deref(), Some("test"));
    assert!(mine.command.starts_with("python3 -c"), "{}", mine.command);
    assert!(!mine.frozen);
    pause_unit(&slice_cgroup, &scope, true).unwrap();
    assert!(consumers(&slice_cgroup).iter().any(|c| c.unit == scope && c.frozen));
    // The freezer takes a moment to stop every task: `frozen 1` in the scope's `cgroup.events` says it is done.
    let events = slice_cgroup.join(&scope).join("cgroup.events");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !std::fs::read_to_string(&events).unwrap().contains("frozen 1") { assert!(Instant::now() < deadline, "the scope never froze"); std::thread::sleep(Duration::from_millis(50)); }
    println!("cgroup.events of the scope after pause: {}", std::fs::read_to_string(&events).unwrap().replace('\n', " "));
    pause_unit(&slice_cgroup, &scope, false).unwrap();
    assert!(consumers(&slice_cgroup).iter().any(|c| c.unit == scope && !c.frozen));
    assert!(pause_unit(&slice_cgroup, "pmem-c1-nothing.scope", true).is_err());

    let stop = systemctl(&["stop", &units.bind]);
    assert!(stop.status.success(), "stop: {}", String::from_utf8_lossy(&stop.stderr));
    // The bound scope goes with its unit: its process ends by the signal the stop sent.
    let mut child = units.child.take().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() { break status; }
        assert!(Instant::now() < deadline, "the scope did not stop with its bound unit");
        std::thread::sleep(Duration::from_millis(100));
    };
    println!("after stopping {}: the heavy command ended with {status}; scope active? {}", units.bind,
        String::from_utf8_lossy(&systemctl(&["is-active", &scope]).stdout).trim());
    assert!(!status.success());
    assert!(!String::from_utf8_lossy(&systemctl(&["is-active", &scope]).stdout).trim().eq("active"));
}
