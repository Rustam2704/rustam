//! The old window as the supervisor of a hand-over.
//!
//! The old window (the parent) leaves its event loop but keeps the bus name, and starts the new build (the child) in
//! a window of its own that has one end of a socket pair as its standard input. The child writes two marks on it:
//! [`READY`] (its window is shown and its sessions are attached) and [`COMMITTED`] (it made itself the installed build).
//! On `READY` the parent lets the bus name go to the child, which queued for it. The one deadline bounds only the wait
//! for `READY`. The end of the child's process is the end of the stream: the parent sees EOF a moment after it.
//! When the target does not come up, the build that was running is started the same way and gets the window back.

use crate::layout::{self, Dirs, Lock};
use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

/// The child's window is shown and its sessions are attached.
pub const READY: u8 = b'R';
/// The child has made itself the installed build (`current`).
pub const COMMITTED: u8 = b'C';
/// The child has the window but could not make itself the installed build (it says why in its own journal).
/// The three marks are the whole alphabet of this stream; it is an interface between two different builds and does not
/// change once a release is out.
pub const NOT_INSTALLED: u8 = b'F';

/// How the supervisor starts and stops a build's window; the window crate implements it with systemd, tests with
/// threads.
pub trait Windows {
    /// Starts `exe --take-over` with `socket` as its standard input. `failed`: on the way back, the id of the build
    /// that did not come up (the returning window tells the user). Returns the name of what it started.
    fn start(&mut self, exe: &Path, socket: OwnedFd, failed: Option<&str>) -> Result<String, String>;
    /// Asks what `start` named to end; returns at once (the supervisor waits for EOF on the socket).
    fn stop(&mut self, started: &str);
}

pub struct Plan<'a> {
    pub dirs: &'a Dirs,
    /// The id to hand over to (its program is `<versions>/<target>/rustam`).
    pub target: &'a str,
    /// The running window's executable, started again when the target does not come up.
    pub own_exe: &'a Path,
    /// Its id when it runs from `<versions>/`.
    pub own_id: Option<&'a str>,
    /// Bounds the wait for `READY` only.
    pub deadline: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The target has the window and is the installed build.
    TookOver,
    /// The target has the window, but it could not make itself the installed build: the next start is the old build again.
    TookOverNotInstalled,
    /// The target did not come up; the old build has the window again. `why` is one sentence for the user.
    Returned { why: String },
    /// Neither came up. `why` names both failures.
    Lost { why: String },
}

/// What one read of a mark came to.
enum Mark { Byte(u8), Eof, Deadline, Failed(String) }

/// One byte of the stream. `deadline`: the moment the wait ends, none = wait as long as it takes. A read interrupted
/// by a signal is repeated with the time that is left.
fn read_mark(stream: &mut UnixStream, deadline: Option<Instant>) -> Mark {
    loop {
        let timeout = match deadline {
            None => None,
            Some(end) => match end.checked_duration_since(Instant::now()).filter(|left| !left.is_zero()) {
                Some(left) => Some(left),
                None => return Mark::Deadline,
            },
        };
        if let Err(e) = stream.set_read_timeout(timeout) { return Mark::Failed(format!("setting the read timeout: {e}")) }
        let mut byte = [0u8];
        match stream.read(&mut byte) {
            Ok(0) => return Mark::Eof,
            Ok(_) => return Mark::Byte(byte[0]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => return Mark::Deadline,
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => return Mark::Eof,
            Err(e) => return Mark::Failed(format!("reading its mark: {e}")),
        }
    }
}

/// Waits, with no timeout, until the other end is gone (what the window was asked to stop does that, bounded by the
/// unit's own stop timeout). Whatever it still writes is read and dropped.
fn wait_for_end(stream: &mut UnixStream) {
    while let Mark::Byte(_) = read_mark(stream, None) {}
}

fn secs(duration: Duration) -> String { format!("{}", duration.as_secs_f64()) }

/// One attempt to hand the window to `exe`. `Ok`: it has the window, and whether it made itself the installed build.
/// `Err` is the reason it did not come up, one phrase.
fn attempt(plan: &Plan, windows: &mut dyn Windows, exe: &Path, failed: Option<&str>,
    release: &mut dyn FnMut() -> Result<(), String>, say: &mut dyn FnMut(&str)) -> Result<bool, String> {
    let (mut parent, child) = UnixStream::pair().map_err(|e| format!("could not make the socket pair: {e}"))?;
    let began = Instant::now();
    // `start` takes the child's end: the parent keeps no copy of it, or EOF would never come.
    let started = windows.start(exe, child.into(), failed).map_err(|e| format!("could not be started: {e}"))?;
    say(&format!("started {started} for {}", exe.display()));
    let ms = |began: Instant| began.elapsed().as_millis();
    match read_mark(&mut parent, Some(began + plan.deadline)) {
        Mark::Byte(READY) => {
            say(&format!("{started}: ready after {} ms", ms(began)));
            if let Err(e) = release() { say(&format!("letting the bus name go failed: {e} (it leaves with this process anyway)")) }
            match read_mark(&mut parent, None) {
                Mark::Byte(COMMITTED) => { say(&format!("{started}: installed after {} ms", ms(began))); Ok(true) }
                Mark::Byte(NOT_INSTALLED) => { say(&format!("{started}: has the window but did not make itself the installed build (after {} ms)", ms(began))); Ok(false) }
                // the wait has no deadline here, so `Deadline` cannot come; it reads like the end of the stream
                Mark::Eof | Mark::Deadline => Err("exited after taking over".into()),
                Mark::Byte(other) => { windows.stop(&started); wait_for_end(&mut parent); Err(format!("answered with an unknown mark ({other:#04x}) after taking over")) }
                Mark::Failed(e) => Err(e),
            }
        }
        Mark::Eof => Err("exited before its window was ready".into()),
        Mark::Deadline => {
            windows.stop(&started);
            wait_for_end(&mut parent);
            Err(format!("was not ready within {} s (it shows its window and attaches a session before it takes over)", secs(plan.deadline)))
        }
        Mark::Byte(other) => {
            windows.stop(&started);
            wait_for_end(&mut parent);
            Err(format!("answered with an unknown mark ({other:#04x})"))
        }
        Mark::Failed(e) => { windows.stop(&started); wait_for_end(&mut parent); Err(e) }
    }
}

/// After a failed attempt of the target: a build that made itself current and then died is not left as the installed
/// one. Said in the journal; an error is also returned for the reason of the failure.
fn undo(dirs: &Dirs, target: &str, say: &mut dyn FnMut(&str)) -> Option<String> {
    let result = Lock::take(dirs).and_then(|lock| layout::undo_switch(dirs, &lock, target));
    match result {
        Ok(true) => { say(&format!("{target} had made itself current: current is back on the previous build")); None }
        Ok(false) => { say(&format!("{target} is not current: nothing to undo")); None }
        Err(e) => { say(&format!("undoing the switch to {target} failed: {e}")); Some(e.to_string()) }
    }
}

/// Hands the window to `plan.target` and watches it come up. `release`: called once per attempt at `READY`; lets the bus
/// name go to the queued window. `say`: one line per step for the journal (what was started, how many ms until `READY`,
/// until `COMMITTED`, every failure).
pub fn supervise(plan: &Plan, windows: &mut dyn Windows, release: &mut dyn FnMut() -> Result<(), String>, say: &mut dyn FnMut(&str)) -> Verdict {
    let target_exe = plan.dirs.version(plan.target).join("rustam");
    // The target was the installed build before the attempt (the same build restarted): its failure is not a switch
    // there is to take back.
    let was_current = layout::current(plan.dirs).as_deref() == Some(plan.target);
    let first = match attempt(plan, windows, &target_exe, None, release, say) {
        Ok(true) => return Verdict::TookOver,
        Ok(false) => return Verdict::TookOverNotInstalled,
        Err(reason) => reason,
    };
    say(&format!("{}: {first}", plan.target));
    let trouble = if was_current { None } else { undo(plan.dirs, plan.target, say) };
    let first = match trouble {
        Some(trouble) => format!("{first} (and the switch could not be undone: {trouble})"),
        None => first,
    };
    let own = plan.own_id.map_or_else(|| plan.own_exe.display().to_string(), str::to_owned);
    say(&format!("returning to {own}"));
    match attempt(plan, windows, plan.own_exe, Some(plan.target), release, say) {
        Ok(_) => Verdict::Returned { why: format!("Build {} {first}; build {own} has the window again.", plan.target) },
        Err(second) => {
            say(&format!("{own}: {second}"));
            Verdict::Lost { why: format!("Build {} {first}, and build {own} {second}.", plan.target) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustam_testdir::TestDir;
    use std::io::Write;
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};

    /// What a stand-in child does with its end of the socket.
    #[derive(Clone)]
    enum Child {
        /// Writes `R`, waits for the release, writes `C`.
        Comes,
        /// Drops the socket at once.
        Dies,
        /// Writes nothing and holds the socket until it is stopped.
        Silent,
        /// Writes `X` and holds the socket until it is stopped.
        Unknown,
        /// Writes `R`, waits for the release, drops the socket.
        ReadyThenDies,
        /// Writes `R`, waits for the release, makes `id` current, writes `F` and holds the socket until it is stopped.
        SwitchesThenNotInstalled { dirs: Dirs, id: String },
        /// Writes `R`, waits for the release, makes `id` current, drops the socket without `C`.
        SwitchesThenDies { dirs: Dirs, id: String },
    }

    struct Stand {
        script: Vec<Child>,
        started: Vec<(String, Option<String>)>,
        stopped: Vec<String>,
        began: Vec<Instant>,
        stop_tx: Arc<Mutex<Option<Sender<()>>>>,
        release_tx: Arc<Mutex<Option<Sender<()>>>>,
        threads: Vec<JoinHandle<()>>,
    }

    impl Stand {
        fn new(script: Vec<Child>) -> Stand {
            Stand { script, started: vec![], stopped: vec![], began: vec![], stop_tx: Arc::default(), release_tx: Arc::default(), threads: vec![] }
        }
        fn join(self) { for t in self.threads { t.join().unwrap(); } }
    }

    fn wait(rx: &Receiver<()>) { rx.recv().expect("the supervisor released"); }

    impl Windows for Stand {
        fn start(&mut self, exe: &Path, socket: OwnedFd, failed: Option<&str>) -> Result<String, String> {
            let n = self.started.len();
            let name = format!("stand-in-{n}");
            self.started.push((exe.display().to_string(), failed.map(str::to_owned)));
            self.began.push(Instant::now());
            let child = self.script.get(n).cloned().ok_or("no more stand-ins")?;
            let (stop_tx, stop_rx) = channel();
            let (release_tx, release_rx) = channel();
            *self.stop_tx.lock().unwrap() = Some(stop_tx);
            *self.release_tx.lock().unwrap() = Some(release_tx);
            let mut stream = UnixStream::from(socket);
            self.threads.push(thread::spawn(move || match child {
                Child::Comes => { stream.write_all(&[READY]).unwrap(); wait(&release_rx); stream.write_all(&[COMMITTED]).unwrap(); }
                Child::Dies => drop(stream),
                Child::Silent => { let _ = stop_rx.recv(); }
                Child::Unknown => { stream.write_all(b"X").unwrap(); let _ = stop_rx.recv(); }
                Child::ReadyThenDies => { stream.write_all(&[READY]).unwrap(); wait(&release_rx); }
                Child::SwitchesThenNotInstalled { dirs, id } => {
                    stream.write_all(&[READY]).unwrap();
                    wait(&release_rx);
                    let lock = Lock::take(&dirs).unwrap();
                    layout::switch(&dirs, &lock, &id).unwrap();
                    drop(lock);
                    stream.write_all(&[NOT_INSTALLED]).unwrap();
                    let _ = stop_rx.recv();
                }
                Child::SwitchesThenDies { dirs, id } => {
                    stream.write_all(&[READY]).unwrap();
                    wait(&release_rx);
                    let lock = Lock::take(&dirs).unwrap();
                    layout::switch(&dirs, &lock, &id).unwrap();
                    drop(lock);
                }
            }));
            Ok(name)
        }
        fn stop(&mut self, started: &str) {
            self.stopped.push(started.to_owned());
            if let Some(tx) = self.stop_tx.lock().unwrap().take() { let _ = tx.send(()); }
        }
    }

    /// Two installed builds, `old` current.
    fn layout_with(td: &TestDir) -> Dirs {
        let dirs = Dirs::under(td.root());
        for id in ["old", "new"] { std::fs::create_dir_all(dirs.version(id)).unwrap(); }
        let lock = Lock::take(&dirs).unwrap();
        layout::switch(&dirs, &lock, "old").unwrap();
        dirs
    }

    struct Run { verdict: Verdict, stand: Stand, released: u32, said: Vec<String> }

    fn run(dirs: &Dirs, script: Vec<Child>, deadline: Duration) -> Run {
        let mut stand = Stand::new(script);
        let own = dirs.version("old").join("rustam");
        let plan = Plan { dirs, target: "new", own_exe: &own, own_id: Some("old"), deadline };
        let release_tx = stand.release_tx.clone();
        let mut released = 0;
        let mut said = Vec::new();
        let verdict = {
            let stand_ptr = &mut stand;
            let mut release = || { released += 1; if let Some(tx) = release_tx.lock().unwrap().take() { let _ = tx.send(()); } Ok(()) };
            let mut say = |line: &str| said.push(line.to_owned());
            supervise(&plan, stand_ptr, &mut release, &mut say)
        };
        Run { verdict, stand, released, said }
    }

    const LONG: Duration = Duration::from_secs(30);

    #[test]
    fn target_comes_up_and_commits() {
        let td = TestDir::new("handover", "took-over");
        let dirs = layout_with(&td);
        let r = run(&dirs, vec![Child::Comes], LONG);
        assert_eq!(r.verdict, Verdict::TookOver);
        assert_eq!(r.released, 1, "released once, before C was awaited (the child writes C only after the release)");
        assert_eq!(r.stand.started.len(), 1);
        assert_eq!(r.stand.started[0], (dirs.version("new").join("rustam").display().to_string(), None));
        assert!(r.said.iter().any(|l| l.contains("ready after")) && r.said.iter().any(|l| l.contains("installed after")), "{:?}", r.said);
        r.stand.join();
    }

    #[test]
    fn a_target_that_has_the_window_but_is_not_installed_is_left_alone() {
        let td = TestDir::new("handover", "not-installed");
        let dirs = layout_with(&td);
        let r = run(&dirs, vec![Child::SwitchesThenNotInstalled { dirs: dirs.clone(), id: "new".into() }], LONG);
        assert_eq!(r.verdict, Verdict::TookOverNotInstalled);
        assert_eq!(r.released, 1);
        assert_eq!(r.stand.started.len(), 1, "no second attempt: the new build has the window");
        assert!(r.stand.stopped.is_empty(), "it is not stopped");
        assert_eq!(layout::current(&dirs).as_deref(), Some("new"), "no switch is undone");
        assert!(r.said.iter().any(|l| l.contains("did not make itself the installed build")), "{:?}", r.said);
        assert!(!r.said.iter().any(|l| l.contains("undo") || l.contains("returning")), "{:?}", r.said);
        // `stand.join` would wait for the child that holds its socket: it is let go by stopping it
        let mut stand = r.stand;
        stand.stop("stand-in-0");
        stand.join();
    }

    #[test]
    fn target_dies_at_once_and_the_old_build_returns() {
        let td = TestDir::new("handover", "dies");
        let dirs = layout_with(&td);
        let r = run(&dirs, vec![Child::Dies, Child::Comes], LONG);
        let Verdict::Returned { why } = &r.verdict else { panic!("{:?}", r.verdict) };
        assert!(why.contains("exited before its window was ready"), "{why}");
        assert_eq!(r.released, 1, "released by the second attempt only");
        assert_eq!(r.stand.started.len(), 2);
        assert_eq!(r.stand.started[1], (dirs.version("old").join("rustam").display().to_string(), Some("new".to_owned())));
        r.stand.join();
    }

    #[test]
    fn silent_target_is_stopped_after_the_deadline() {
        let td = TestDir::new("handover", "silent");
        let dirs = layout_with(&td);
        let r = run(&dirs, vec![Child::Silent, Child::Comes], Duration::from_millis(200));
        let Verdict::Returned { why } = &r.verdict else { panic!("{:?}", r.verdict) };
        assert!(why.contains("was not ready within 0.2 s"), "{why}");
        assert_eq!(r.stand.stopped, vec!["stand-in-0".to_owned()]);
        let spent = r.stand.began[1].duration_since(r.stand.began[0]);
        assert!(spent >= Duration::from_millis(200) && spent < Duration::from_millis(2200), "{spent:?}");
        assert_eq!(r.released, 1);
        r.stand.join();
    }

    #[test]
    fn target_that_switched_and_died_is_taken_back() {
        let td = TestDir::new("handover", "switched");
        let dirs = layout_with(&td);
        let child = Child::SwitchesThenDies { dirs: dirs.clone(), id: "new".into() };
        let r = run(&dirs, vec![child, Child::Comes], LONG);
        let Verdict::Returned { why } = &r.verdict else { panic!("{:?}", r.verdict) };
        assert!(why.contains("exited after taking over"), "{why}");
        assert_eq!(layout::current(&dirs).as_deref(), Some("old"));
        assert!(std::fs::symlink_metadata(dirs.root().join("previous")).is_err(), "no previous link is left");
        r.stand.join();
    }

    #[test]
    fn both_attempts_fail() {
        let td = TestDir::new("handover", "lost");
        let dirs = layout_with(&td);
        let r = run(&dirs, vec![Child::Dies, Child::ReadyThenDies], LONG);
        let Verdict::Lost { why } = &r.verdict else { panic!("{:?}", r.verdict) };
        assert!(why.contains("exited before its window was ready") && why.contains("exited after taking over"), "{why}");
        assert_eq!(r.stand.started.len(), 2, "no third attempt");
        r.stand.join();
    }

    #[test]
    fn unknown_mark_is_a_failure_and_stops_the_window() {
        let td = TestDir::new("handover", "unknown");
        let dirs = layout_with(&td);
        let r = run(&dirs, vec![Child::Unknown, Child::Comes], LONG);
        let Verdict::Returned { why } = &r.verdict else { panic!("{:?}", r.verdict) };
        assert!(why.contains("unknown mark"), "{why}");
        assert_eq!(r.stand.stopped, vec!["stand-in-0".to_owned()]);
        r.stand.join();
    }

    #[test]
    fn a_target_that_was_current_is_not_undone() {
        let td = TestDir::new("handover", "same-build");
        let dirs = layout_with(&td);
        let lock = Lock::take(&dirs).unwrap();
        layout::switch(&dirs, &lock, "new").unwrap();
        drop(lock);
        let r = run(&dirs, vec![Child::Dies, Child::Comes], LONG);
        assert!(matches!(r.verdict, Verdict::Returned { .. }));
        assert_eq!(layout::current(&dirs).as_deref(), Some("new"), "the build that was installed before stays installed");
        assert_eq!(layout::previous(&dirs).as_deref(), Some("old"));
        r.stand.join();
    }

    #[test]
    fn undo_switch_goes_back_when_current_is_the_failed_build() {
        let td = TestDir::new("handover", "undo-back");
        let dirs = layout_with(&td);
        let lock = Lock::take(&dirs).unwrap();
        layout::switch(&dirs, &lock, "new").unwrap();
        assert!(layout::undo_switch(&dirs, &lock, "new").unwrap());
        assert_eq!(layout::current(&dirs).as_deref(), Some("old"));
        assert!(std::fs::symlink_metadata(dirs.root().join("previous")).is_err());
    }

    #[test]
    fn undo_switch_with_nothing_to_return_to_is_an_error() {
        let td = TestDir::new("handover", "undo-none");
        let dirs = layout_with(&td);
        let lock = Lock::take(&dirs).unwrap();
        let e = layout::undo_switch(&dirs, &lock, "old").unwrap_err();
        assert!(e.to_string().contains("no previous build"), "{e}");
        assert_eq!(layout::current(&dirs).as_deref(), Some("old"));
    }

    #[test]
    fn undo_switch_leaves_another_current_alone() {
        let td = TestDir::new("handover", "undo-else");
        let dirs = layout_with(&td);
        let lock = Lock::take(&dirs).unwrap();
        assert!(!layout::undo_switch(&dirs, &lock, "new").unwrap());
        assert_eq!(layout::current(&dirs).as_deref(), Some("old"));
    }
}
