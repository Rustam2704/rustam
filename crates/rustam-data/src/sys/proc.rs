//! Child processes. "Ask it to exit, then make it" (owner 11.11: a program that does not leave on SIGTERM gets 3
//! seconds and is then killed) has the owner of the wait: for a session's program, the session process
//! (`rustam-session`, its grace timer), which outlives the window; for the window's helpers, `stop_helpers`, which the
//! window waits on as it leaves. The window keeps no SIGKILL timer of its own, which its leaving would drop. One owner for
//! the helpers the hub starts: `spawn_detached` for those it does not wait for (collected when they exit, never left
//! `<defunct>`), `run_bounded` for those whose output it wants (a time limit and an output limit, both enforced here),
//! `spawn_answering` for a helper of an instant whose one line the loop itself wants (handed over on the event of its
//! exit, the loop waits for nothing).
use std::{io::{self, Read, Write}, os::fd::{AsRawFd, FromRawFd, OwnedFd}, process::{Command, ExitStatus, Stdio}, time::{Duration, Instant}};
use calloop::{generic::Generic, Interest, LoopHandle, Mode, PostAction};

/// How long a process gets to exit on SIGTERM before SIGKILL.
pub const GRACE: Duration = Duration::from_secs(3);

/// A handle on the process `pid` names right now: signals sent through it never reach another process that got the
/// same number later. `None`: no such process.
pub fn pidfd(pid: i32) -> Option<OwnedFd> {
    // SAFETY: plain syscall with integer arguments; a non-negative result is a new descriptor owned by nobody else.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    i32::try_from(fd).ok().filter(|fd| *fd >= 0).map(|fd| unsafe { OwnedFd::from_raw_fd(fd) })
}

/// The one rule for "this recorded process is running": `pid` exists, is not a zombie, and — when the record says when
/// its process started (`start`: clock ticks since boot, field 22 of /proc/<pid>/stat, what Claude Code writes as
/// `procStart`) — it is that process and not a later one that got the same number.
pub fn alive(pid: u32, start: Option<u64>) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| stat_alive(&stat, start))
}

fn stat_alive(stat: &str, start: Option<u64>) -> bool {
    // the command name (field 2) may hold spaces and parentheses: the fields are counted from its last ')'
    let Some((_, rest)) = stat.rsplit_once(')') else { return false };
    let mut fields = rest.split_ascii_whitespace();
    if matches!(fields.next(), None | Some("Z" | "X" | "x")) { return false; }
    // after the state (field 3) the iterator stands at field 4; the start time is field 22
    start.is_none_or(|start| fields.nth(18).and_then(|v| v.parse::<u64>().ok()) == Some(start))
}

/// Run `then` on `handle` when the current process for `pid` has ended.
/// The pidfd is owned by the source, and the source removes itself after the event.
pub fn when_gone<'l, Data>(handle: &LoopHandle<'l, Data>, pid: i32, then: impl FnOnce() + 'l) {
    let Some(process) = pidfd(pid) else { then(); return; };
    let mut then = Some(then);
    if let Err(error) = handle.insert_source(Generic::new(process, Interest::READ, Mode::Level), move |_, _, _| {
        if let Some(then) = then.take() { then(); }
        Ok(PostAction::Remove)
    }) { eprintln!("watch process exit: {error}"); }
}

/// Start and collect a helper on its pidfd event so no zombie remains.
pub fn spawn_detached<'l, Data>(handle: &LoopHandle<'l, Data>, mut command: Command) -> io::Result<u32> {
    let mut child = command.stdin(Stdio::null()).spawn()?;
    let pid = child.id();
    let Some(process) = pidfd(pid as i32) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other("no handle on the helper process"));
    };
    let held = std::rc::Rc::new(std::cell::RefCell::new(Some(child)));
    let on_exit = held.clone();
    if let Err(error) = handle.insert_source(Generic::new(process, Interest::READ, Mode::Level), move |_, _, _| {
        if let Some(mut child) = on_exit.borrow_mut().take() { let _ = child.wait(); }
        Ok(PostAction::Remove)
    }) {
        if let Some(mut child) = held.borrow_mut().take() { let _ = child.kill(); let _ = child.wait(); }
        return Err(io::Error::other(error.to_string()));
    }
    Ok(pid)
}

/// The most a helper of `spawn_answering` may say.
const ANSWER_CAP: usize = 64 * 1024;

/// Start a helper whose short answer the loop wants, and give `then` the answer on the event of its exit: what it
/// printed when it exited with success, `None` otherwise (also when it printed more than a helper's answer is, or no
/// text). The loop waits for nothing: the pipe is read once the helper has exited and without blocking, so a process
/// it left behind that holds the pipe open delays nobody; what such a process writes later is not read. The helper is
/// collected here whatever happens — an error leaves no process and `then` is not called.
pub fn spawn_answering<'l, Data>(handle: &LoopHandle<'l, Data>, mut command: Command, then: impl FnOnce(Option<String>) + 'l) -> io::Result<u32> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).spawn()?;
    let pid = child.id();
    let end = |child: &mut std::process::Child| { let _ = child.kill(); let _ = child.wait(); };
    let Some(process) = pidfd(pid as i32) else {
        end(&mut child);
        return Err(io::Error::other("no handle on the helper process"));
    };
    let held = std::rc::Rc::new(std::cell::RefCell::new(Some((child, then))));
    let on_exit = held.clone();
    if let Err(error) = handle.insert_source(Generic::new(process, Interest::READ, Mode::Level), move |_, _, _| {
        if let Some((mut child, then)) = on_exit.borrow_mut().take() {
            let mut said = Pipe::new(child.stdout.take());
            said.drain(ANSWER_CAP);
            let answered = child.wait().is_ok_and(|status| status.success()) && !said.over;
            then(answered.then(|| String::from_utf8(said.bytes).ok()).flatten());
        }
        Ok(PostAction::Remove)
    }) {
        if let Some((mut child, _)) = held.borrow_mut().take() { end(&mut child); }
        return Err(io::Error::other(error.to_string()));
    }
    Ok(pid)
}

/// What a helper left when it exited.
#[derive(Debug)]
pub struct Finished { pub status: ExitStatus, pub stdout: Vec<u8>, pub stderr: Vec<u8> }

/// One end of a helper's output: what was read so far, and whether it wrote more than the limit.
struct Pipe { file: Option<std::fs::File>, bytes: Vec<u8>, over: bool }
impl Pipe {
    fn new(end: Option<impl Into<OwnedFd>>) -> Self {
        let file = end.map(|end| std::fs::File::from(end.into()));
        if let Some(file) = &file {
            // SAFETY: fcntl on a descriptor this struct owns; non-blocking, so `take` never waits for a writer.
            unsafe { let flags = libc::fcntl(file.as_raw_fd(), libc::F_GETFL); libc::fcntl(file.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK); }
        }
        Self { file, bytes: Vec::new(), over: false }
    }
    fn fd(&self) -> i32 { self.file.as_ref().map_or(-1, |f| f.as_raw_fd()) }
    /// One read of what is in the pipe now; keep at most `cap` bytes (the rest is read and dropped, so the helper is
    /// never blocked on a full pipe). `true`: something was read and more may be waiting. One read and not "until the
    /// pipe is empty": a helper that writes as fast as it is read would keep such a loop — and the caller's time
    /// limit with it — going for ever.
    fn read_some(&mut self, cap: usize) -> bool {
        let mut chunk = [0u8; 65536];
        loop {
            let Some(file) = &mut self.file else { return false };
            match file.read(&mut chunk) {
                Ok(0) => self.file = None,
                Ok(n) => { let room = cap - self.bytes.len(); self.bytes.extend_from_slice(&chunk[..n.min(room)]); self.over |= n > room; return true; }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return false,
                Err(_) => self.file = None,
            }
        }
    }
    /// What is left in the pipe after the helper has exited — up to the limit: past it the result is an error anyway,
    /// and a process the helper left behind may go on writing.
    fn drain(&mut self, cap: usize) { while !self.over && self.read_some(cap) {} }
}

/// What a helper had written when its time ran out: the payload of `run_bounded`'s `TimedOut` error
/// (`error.get_ref()` → `downcast_ref::<Unfinished>()`). A helper that waits for a person says what it waits for here.
#[derive(Debug)]
pub struct Unfinished { pub stdout: Vec<u8>, pub stderr: Vec<u8> }
impl std::fmt::Display for Unfinished {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("the helper did not finish in time") }
}
impl std::error::Error for Unfinished {}

/// Run a helper to its end and return its output. Blocks the calling thread (call it from a worker), but only inside
/// one `poll` on the helper's exit and its two pipes — no sleeping loop, no reader threads.
///
/// * `input` is written to its stdin first (a few lines: more than a pipe holds would block).
/// * Not finished within `timeout`: its whole process group is asked to exit (SIGTERM) and the result is `TimedOut`.
///   The helper is the leader of its own group, so what it started goes with it: the group is killed when the helper
///   itself has left, or after `GRACE` if it has not.
/// * More than `cap` bytes on stdout or stderr: `InvalidData` (the helper still runs to its end).
/// * What the helper wrote is complete when it has exited: a process it left behind that still holds the pipe open
///   (a daemon it started) is not waited for.
pub fn run_bounded(mut command: Command, input: Option<&[u8]>, timeout: Duration, cap: usize) -> io::Result<Finished> {
    use std::os::unix::process::CommandExt;
    command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
    // The helper is put in the list under the lock it is started under: `stop_helpers` either runs before it exists or
    // finds it listed, never a helper that has started and is not yet listed.
    let mut child = {
        let mut list = running();
        let child = command.spawn()?;
        list.push((child.id() as i32, None));
        child
    };
    let group = child.id() as i32;
    if let (Some(mut stdin), Some(bytes)) = (child.stdin.take(), input) { let _ = stdin.write_all(bytes); }
    let mut pipes = [Pipe::new(child.stdout.take()), Pipe::new(child.stderr.take())];
    let stop = |signal: i32| unsafe { libc::killpg(group, signal); }; // SAFETY: plain syscall; the group is the helper's own
    let Some(process) = pidfd(group) else { stop(libc::SIGKILL); let _ = reap(&mut child, group); return Err(io::Error::other("no handle on the helper process")); };
    #[derive(PartialEq)]
    enum Stage { Running, Asked, Killed }
    let (mut stage, mut deadline) = (Stage::Running, Instant::now() + timeout);
    loop {
        let mut fds = [process.as_raw_fd(), pipes[0].fd(), pipes[1].fd()].map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
        let wait = deadline.saturating_duration_since(Instant::now()).as_millis().min(i32::MAX as u128 - 1) as i32 + 1;
        // SAFETY: `fds` is a valid array of three pollfd for the duration of the call; a negative fd is skipped by poll.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 3, wait) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted { continue; }
            stop(libc::SIGKILL); let _ = reap(&mut child, group);
            return Err(error);
        }
        // one read per pipe and turn: poll reports a pipe that still holds data again at once, and the time limit
        // below is looked at between the reads
        for (pipe, fd) in pipes.iter_mut().zip(&fds[1..]) { if fd.revents != 0 { pipe.read_some(cap); } }
        if fds[0].revents != 0 { break; }
        if Instant::now() >= deadline {
            match stage {
                Stage::Running => { stop(libc::SIGTERM); stage = Stage::Asked; }
                Stage::Asked | Stage::Killed => { stop(libc::SIGKILL); stage = Stage::Killed; }
            }
            deadline = Instant::now() + GRACE;
        }
    }
    // A helper that was told to stop has left; what it started may have ignored the request. The group is killed
    // before the helper is collected: until then its number — the group's — cannot name anything else.
    if stage != Stage::Running { stop(libc::SIGKILL); }
    let status = reap(&mut child, group)?;
    for pipe in &mut pipes { pipe.drain(cap); }
    if stage != Stage::Running {
        let [out, err] = pipes;
        return Err(io::Error::new(io::ErrorKind::TimedOut, Unfinished { stdout: out.bytes, stderr: err.bytes }));
    }
    if pipes.iter().any(|p| p.over) { return Err(io::Error::new(io::ErrorKind::InvalidData, "the helper wrote more than expected")); }
    let [out, err] = pipes;
    Ok(Finished { status, stdout: out.bytes, stderr: err.bytes })
}

/// The process groups of the helpers `run_bounded` is waiting for now. A group is put here when its helper has started
/// and taken out (under the same lock) just before the helper is collected: until then the number cannot name anything
/// else, so `stop_helpers` never signals a stranger.
/// Each entry is `(group, told)`: `told` is the instant until which `stop_helpers` gave the group to leave (it has been
/// sent SIGTERM), `None` while nobody has asked. The worker that waits for the helper is the one owner of its entry: only
/// `reap` takes it out, and it does so under the lock, just before the leader is collected.
static RUNNING: std::sync::Mutex<Vec<(i32, Option<Instant>)>> = std::sync::Mutex::new(Vec::new());
fn running() -> std::sync::MutexGuard<'static, Vec<(i32, Option<Instant>)>> { RUNNING.lock().unwrap_or_else(std::sync::PoisonError::into_inner) }
/// Notified by `reap` each time a group leaves `RUNNING`: the event `stop_helpers` waits for.
static LEFT: std::sync::Condvar = std::sync::Condvar::new();

/// Pidfds of the live (not zombie) processes of `group`, other than its leader: the members that may have outlived it.
/// A pidfd names the process it was opened on, so waiting on it can never be fooled by a number that is reused.
fn members(group: i32) -> Vec<OwnedFd> {
    let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
    dir.flatten().filter_map(|entry| {
        let pid: i32 = entry.file_name().to_str()?.parse().ok()?;
        let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
        // after the command name (it may hold ')'): state, ppid, pgrp
        let mut fields = stat.rsplit_once(')')?.1.split_ascii_whitespace();
        let (state, _, pgrp) = (fields.next()?, fields.next()?, fields.next()?);
        (pid != group && pgrp.parse() == Ok(group) && !matches!(state, "Z" | "X" | "x")).then(|| pidfd(pid)).flatten()
    }).collect()
}

/// Wait, on the members' own exit events, until every member of `group` has gone or `until` has come.
fn follow_group(group: i32, until: Instant) {
    let mut pending = members(group);
    while !pending.is_empty() {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() { return; }
        let mut fds: Vec<libc::pollfd> = pending.iter().map(|fd| libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 }).collect();
        // SAFETY: `fds` is a valid array of `fds.len()` pollfd for the duration of the call.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, left.as_millis().min(i32::MAX as u128 - 1) as i32 + 1) };
        if ready < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted { continue; }
            return;
        }
        if ready == 0 { return; }
        let mut at = 0;
        pending.retain(|_| { let gone = fds[at].revents != 0; at += 1; !gone });
    }
}

/// Collect the helper of `group`; the group leaves the list first. A group nobody has told to stop leaves at once
/// (what a helper left behind on a normal exit is by design not waited for). A group `stop_helpers` has told is first
/// followed by its members to the end of its grace and then killed whole — the leader is not collected yet, so its
/// number still names this group and nothing else — and only then does it leave the list.
fn reap(child: &mut std::process::Child, group: i32) -> io::Result<ExitStatus> {
    let mut list = running();
    let told = list.iter().find(|(g, _)| *g == group).and_then(|(_, told)| *told);
    if let Some(until) = told {
        drop(list);
        follow_group(group, until);
        list = running();
        // SAFETY: plain syscall; the leader is not collected, so the number names no other group.
        unsafe { libc::killpg(group, libc::SIGKILL); }
    }
    list.retain(|(g, _)| *g != group);
    drop(list);
    LEFT.notify_all();
    child.wait()
}
/// The process that started the helpers is leaving: every helper of `run_bounded` that is still running is asked to go
/// with its whole group (SIGTERM, so it can remove its temporary files), and this waits until the workers have taken
/// the groups out of the list (`reap`, signalled by `LEFT`) — at most `GRACE`; the groups still in the list after that
/// are killed (SIGKILL, under the lock: a group in the list is not yet collected, so its number names nobody else).
/// The worker that waits for a helper sees it gone and ends as it ends after any helper. Programs started with
/// `spawn_detached` (what the owner opened, a session's launcher) are not touched. Returns how many groups were told.
/// With no helper running it returns at once.
pub fn stop_helpers() -> usize {
    let mut groups = running();
    let told = groups.len();
    let until = Instant::now() + GRACE;
    // SAFETY: plain syscall; each group is a helper's own and is not collected while it is in the list (the lock is held).
    for (group, at) in groups.iter_mut() { unsafe { libc::killpg(*group, libc::SIGTERM); } at.get_or_insert(until); }
    let (groups, _) = LEFT.wait_timeout_while(groups, GRACE, |groups| !groups.is_empty())
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // SAFETY: as above; the lock is held again.
    for (group, _) in groups.iter() { unsafe { libc::killpg(*group, libc::SIGKILL); } }
    told
}

/// Ends the helpers when it is dropped, a panic's unwinding included: the owner of the helpers keeps one for as long as
/// it may start them, and what a broken pass leaves behind is stopped by the unwinding itself. `stop_helpers` is
/// idempotent, so the ordered way out may call it too.
pub struct StopHelpersOnDrop;
impl Drop for StopHelpersOnDrop { fn drop(&mut self) { stop_helpers(); } }


#[cfg(test)]
mod tests {
    use super::*;
    use std::{process::Command, time::Instant};

    #[test]
    fn alive_needs_a_running_process_with_the_recorded_start() {
        let stat = "4186 (dw (x) y) S 1 4186 4186 0 -1 4194304 1 2 3 4 5 6 7 8 20 0 34 0 3735264 1000 2000 18446744073709551615";
        assert!(stat_alive(stat, None) && stat_alive(stat, Some(3735264)));
        assert!(!stat_alive(stat, Some(3735265)), "another process with the same pid");
        assert!(!stat_alive(&stat.replace(") S ", ") Z "), None), "a zombie is not running");
        assert!(!stat_alive("garbage", None));
        let own = std::fs::read_to_string("/proc/self/stat").unwrap();
        let start: u64 = own.rsplit_once(')').unwrap().1.split_ascii_whitespace().nth(19).unwrap().parse().unwrap();
        assert!(alive(std::process::id(), None) && alive(std::process::id(), Some(start)) && !alive(std::process::id(), Some(start + 1)));
        assert!(!alive(u32::MAX - 7, None));
    }

    #[test]
    fn a_helper_is_bounded_in_time_and_output_and_a_process_it_leaves_is_not_waited_for() {
        let sh = |script: &str| { let mut c = Command::new("sh"); c.args(["-c", script]); c };
        // output and exit status of a plain run; stdin reaches it
        let done = run_bounded(sh("cat; echo err >&2; exit 3"), Some(b"in\n"), Duration::from_secs(5), 1000).unwrap();
        assert_eq!((done.status.code(), done.stdout.as_slice(), done.stderr.as_slice()), (Some(3), b"in\n".as_slice(), b"err\n".as_slice()));
        // a background process that keeps the pipe open does not hold the result back
        let start = Instant::now();
        let done = run_bounded(sh("sleep 4 & echo hi"), None, Duration::from_secs(10), 1000).unwrap();
        assert_eq!(done.stdout, b"hi\n");
        assert!(start.elapsed() < Duration::from_secs(2), "waited for the process left behind");
        // too slow: asked to stop, with everything it started
        let start = Instant::now();
        let slow = run_bounded(sh("sleep 30; echo late"), None, Duration::from_millis(300), 1000).unwrap_err();
        assert_eq!(slow.kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(2), "SIGTERM ended the group at once");
        // too much output: read to the end (the helper is not blocked), reported
        let loud = run_bounded(sh("head -c 300000 /dev/zero"), None, Duration::from_secs(5), 1000).unwrap_err();
        assert_eq!(loud.kind(), io::ErrorKind::InvalidData);
        // exactly the limit is fine
        assert_eq!(run_bounded(sh("head -c 1000 /dev/zero"), None, Duration::from_secs(5), 1000).unwrap().stdout.len(), 1000);
        assert!(run_bounded(Command::new("/nonexistent/helper"), None, Duration::from_secs(1), 10).is_err());
    }

    #[test]
    fn a_pipe_is_read_one_piece_at_a_time_so_the_time_limit_is_looked_at_between() {
        let (reader, mut writer) = io::pipe().unwrap();
        // SAFETY: fcntl on a descriptor owned here; a pipe large enough to hold three pieces at once
        assert!(unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_SETPIPE_SZ, 1 << 20) } >= 200_000);
        writer.write_all(&vec![7u8; 200_000]).unwrap();
        let mut pipe = Pipe::new(Some(reader));
        assert!(pipe.read_some(1 << 20), "something was read");
        assert!(pipe.bytes.len() <= 65536, "one piece, not the whole pipe: {}", pipe.bytes.len());
        // after the helper's exit the rest is taken, but not past the limit
        pipe.drain(100_000);
        assert!(pipe.over && pipe.bytes.len() == 100_000);
        drop(writer);
        let mut rest = Pipe::new(None::<OwnedFd>);
        assert!(!rest.read_some(10) && rest.fd() == -1);
    }

    #[test]
    fn what_a_stopped_helper_started_goes_with_it_even_if_it_ignores_sigterm() {
        let dir = crate::test_dir::TestDir::new("proc", "stopped-helper-children");
        let note = dir.join("child.pid");
        // The helper ignores SIGTERM from its start, so a timeout that comes before it has written the note (a loaded
        // machine) cannot end it first: the note is always written. The background sleep inherits "ignore SIGTERM"; the
        // helper then obeys it (`env --default-signal`) — or, if the timeout came earlier, is killed after the grace.
        // Either way what it started must go with it.
        let mut helper = Command::new("sh");
        helper.arg("-c").arg(format!("sleep 30 & echo $! > '{}'; exec env --default-signal=TERM sleep 30", note.display()));
        // SAFETY: only `signal`, async-signal-safe, runs between fork and exec.
        unsafe { std::os::unix::process::CommandExt::pre_exec(&mut helper, || { libc::signal(libc::SIGTERM, libc::SIG_IGN); Ok(()) }); }
        assert_eq!(run_bounded(helper, None, Duration::from_millis(300), 10).unwrap_err().kind(), io::ErrorKind::TimedOut);
        let left: u32 = std::fs::read_to_string(&note).unwrap().trim().parse().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while alive(left, None) {
            assert!(Instant::now() < deadline, "the process the helper started outlived it");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn an_answering_helper_hands_its_line_over_on_its_exit_and_a_failed_one_hands_none() {
        let mut event_loop = calloop::EventLoop::<()>::try_new().unwrap();
        let handle = event_loop.handle();
        let answers = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        // the third leaves a process behind that keeps the pipe open: its answer comes at its own exit all the same
        for (n, script) in ["printf 'a\\tb\\n'", "printf said; exit 3", "sleep 30 & printf left"].into_iter().enumerate() {
            let mut helper = Command::new("sh");
            helper.args(["-c", script]);
            let got = answers.clone();
            let pid = spawn_answering(&handle, helper, move |answer| got.borrow_mut().push(answer)).unwrap();
            let start = Instant::now();
            while answers.borrow().len() <= n {
                assert!(start.elapsed() < Duration::from_secs(20), "no answer: {script}");
                event_loop.dispatch(Some(Duration::from_millis(50)), &mut ()).unwrap();
            }
            assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists(), "collected: {script}");
        }
        assert_eq!(*answers.borrow(), [Some("a\tb\n".to_owned()), None, Some("left".to_owned())]);
        let mut none = Command::new("/nonexistent/helper");
        none.arg("x");
        assert!(spawn_answering(&handle, none, |_| panic!("no helper, no answer")).is_err());
    }

    #[test]
    fn a_helper_that_ignores_sigterm_is_killed_after_the_grace() {
        let mut stubborn = Command::new("sh"); stubborn.args(["-c", "trap '' TERM; while :; do sleep 0.2; done"]);
        let start = Instant::now();
        assert_eq!(run_bounded(stubborn, None, Duration::from_millis(200), 10).unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() >= GRACE && start.elapsed() < GRACE + Duration::from_secs(2));
    }
    #[test]
    fn exit_events_fire_and_collect_detached_children() {
        let mut event_loop = calloop::EventLoop::<()>::try_new().unwrap();
        let handle = event_loop.handle();
        let seen = std::rc::Rc::new(std::cell::Cell::new(false));
        let mut child = Command::new("sh").args(["-c", "exit 0"]).spawn().unwrap();
        let event_seen = seen.clone();
        when_gone(&handle, child.id() as i32, move || event_seen.set(true));
        event_loop.dispatch(None, &mut ()).unwrap();
        assert!(seen.get());
        child.wait().unwrap();

        let mut helper = Command::new("sh");
        helper.args(["-c", "exit 0"]);
        let pid = spawn_detached(&handle, helper).unwrap();
        event_loop.dispatch(None, &mut ()).unwrap();
        assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
    }

}
