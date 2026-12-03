//! The old window as the supervisor of a hand-over.
//!
//! The old window (the parent) leaves its event loop but keeps the bus name, and starts the new build (the child) in
//! a window of its own that has one end of a socket pair as its standard input. The child writes two marks on it:
//! [`READY`] (its window is shown and its sessions are attached) and [`COMMITTED`] (it made itself the installed build).
//! On `READY` the parent lets the bus name go to the child, which queued for it. The one deadline bounds only the time
//! with no window on the screen: the wait for [`SHOWN`] (the child's first frame), or for `READY` from a child that does
//! not say `SHOWN`. After `SHOWN` every outcome is an event: `READY`, [`UNREADY`], or the end of the child's process,
//! which is the end of the stream: the parent sees EOF a moment after it.
//! When the target does not come up, the build that was running is started the same way and gets the window back. The
//! parent stands in the bus queue behind every window it lets the name go to, so the name is never free until the last
//! window it started has it: a launch that comes in between is never a window of its own beside it.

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
/// The marks are the whole alphabet of this stream; it is an interface between two different builds, and a release only
/// adds to it (a supervisor that does not know a mark takes it as a failure of the target and returns, as at its end).
pub const NOT_INSTALLED: u8 = b'F';
/// The child's window was closed at the user's word (Quit, a signal) after `R` and before its commit was done: it left on
/// purpose, nothing is to be returned to.
pub const LEFT: u8 = b'Q';
/// Before `R`: the child's first frame is on the screen. Written only to a supervisor that reads it (`Windows::start`
/// tells the first start so); an older one would take it for an unknown mark.
pub const SHOWN: u8 = b'W';
/// Before `R`: the child can never be ready (every session of its list answered and none could be attached, or the
/// session bus could not be reached). Written only to a supervisor that reads `SHOWN`.
pub const UNREADY: u8 = b'N';

/// How the supervisor starts and stops a build's window; the window crate implements it with systemd, tests with
/// threads.
pub trait Windows {
    /// Starts `exe --take-over` with `socket` as its standard input. `failed`: on the way back, the id of the build
    /// that did not come up (the returning window tells the user). Returns the name of what it started. A first start
    /// (`failed` none) of a build that says it writes `SHOWN` and `UNREADY` (`layout::says_shown`) is told that this
    /// supervisor reads them.
    ///
    /// `held`: the name is held for this window (the caller of `supervise` holds it, or stands next in line for it), so a
    /// window of the way back says `READY` at its first frame and gets the name when it is let go at that mark. Not held
    /// (`restore`: nothing holds the name), a window of the way back says `READY` only once it has the name: a launch may
    /// have taken the free name meanwhile, and that launch's window is the one that stays.
    fn start(&mut self, exe: &Path, socket: OwnedFd, failed: Option<&str>, held: bool) -> Result<String, String>;
    /// Asks what `start` named to end; returns at once (the supervisor waits for EOF on the socket).
    fn stop(&mut self, started: &str);
}

pub struct Plan<'a> {
    pub dirs: &'a Dirs,
    /// The id to hand over to (its program is `<versions>/<target>/<window>`).
    pub target: &'a str,
    /// The running window's executable, started again when the target does not come up.
    pub own_exe: &'a Path,
    /// Its id when it runs from `<versions>/`.
    pub own_id: Option<&'a str>,
    /// Bounds the wait for the first of `SHOWN` and `READY` only: the time no window is on the screen.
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
    /// The window that was started was closed at the user's word before it had made itself the installed build: no
    /// window is wanted. A switch it made is taken back unless it was the installed build before.
    Closed,
}

/// How one attempt failed.
enum Failure {
    /// The reason it did not come up, one phrase.
    Failed(String),
    /// It was closed at the user's word (`LEFT`).
    Closed,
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
/// `Err` is the reason it did not come up, one phrase. `release`: the name is held for the window (`Windows::start`), and
/// this lets it go at `READY`; `None`: nothing holds it.
fn attempt(plan: &Plan, windows: &mut dyn Windows, exe: &Path, failed: Option<&str>,
    release: Option<&mut dyn FnMut() -> Result<(), String>>, say: &mut dyn FnMut(&str)) -> Result<bool, Failure> {
    let fail = |text: String| Failure::Failed(text);
    let (mut parent, child) = UnixStream::pair().map_err(|e| fail(format!("could not make the socket pair: {e}")))?;
    let began = Instant::now();
    // `start` takes the child's end: the parent keeps no copy of it, or EOF would never come.
    let started = windows.start(exe, child.into(), failed, release.is_some()).map_err(|e| fail(format!("could not be started: {e}")))?;
    say(&format!("started {started} for {}", exe.display()));
    let ms = |began: Instant| began.elapsed().as_millis();
    // The deadline is for the time with nothing on the screen; once the child says its window is shown, what is left
    // before `READY` ends in an event: `READY`, `UNREADY`, or the end of its process (it died, or the user closed it).
    let mut deadline = Some(began + plan.deadline);
    let first = loop {
        match read_mark(&mut parent, deadline) {
            Mark::Byte(SHOWN) if deadline.is_some() => {
                say(&format!("{started}: shown after {} ms", ms(began)));
                deadline = None;
            }
            mark => break mark,
        }
    };
    match first {
        Mark::Byte(UNREADY) => {
            say(&format!("{started}: could attach none of its sessions (after {} ms)", ms(began)));
            windows.stop(&started);
            wait_for_end(&mut parent);
            Err(fail("could attach none of its sessions".into()))
        }
        Mark::Byte(READY) => {
            say(&format!("{started}: ready after {} ms", ms(began)));
            if let Some(release) = release && let Err(e) = release() { say(&format!("letting the bus name go: {e} (it leaves with this process anyway)")) }
            match read_mark(&mut parent, None) {
                Mark::Byte(COMMITTED) => { say(&format!("{started}: installed after {} ms", ms(began))); Ok(true) }
                Mark::Byte(NOT_INSTALLED) => { say(&format!("{started}: has the window but did not make itself the installed build (after {} ms)", ms(began))); Ok(false) }
                Mark::Byte(LEFT) => { say(&format!("{started}: was closed at the user's word before it was installed (after {} ms)", ms(began))); wait_for_end(&mut parent); Err(Failure::Closed) }
                // the wait has no deadline here, so `Deadline` cannot come; it reads like the end of the stream
                Mark::Eof | Mark::Deadline => Err(fail("exited after taking over".into())),
                Mark::Byte(other) => { windows.stop(&started); wait_for_end(&mut parent); Err(fail(format!("answered with an unknown mark ({other:#04x}) after taking over"))) }
                Mark::Failed(e) => Err(fail(e)),
            }
        }
        Mark::Eof => Err(fail("exited before its window was ready".into())),
        Mark::Deadline => {
            windows.stop(&started);
            wait_for_end(&mut parent);
            Err(fail(format!("was not ready within {} s (it shows its window and attaches a session before it takes over)", secs(plan.deadline))))
        }
        Mark::Byte(other) => {
            windows.stop(&started);
            wait_for_end(&mut parent);
            Err(fail(format!("answered with an unknown mark ({other:#04x})")))
        }
        Mark::Failed(e) => { windows.stop(&started); wait_for_end(&mut parent); Err(fail(e)) }
    }
}

/// After a failed attempt of the target: a build that made itself current and then died is not left as the installed
/// one. Said in the journal; an error is also returned for the reason of the failure.
fn undo(dirs: &Dirs, lock: &Lock, target: &str, say: &mut dyn FnMut(&str)) -> Option<String> {
    match layout::undo_switch(dirs, lock, target) {
        Ok(true) => { say(&format!("{target} had made itself current: current is back on the previous build")); None }
        Ok(false) => { say(&format!("{target} is not current: nothing to undo")); None }
        Err(e) => { say(&format!("undoing the switch to {target} failed: {e}")); Some(e.to_string()) }
    }
}

/// A target that did not come up (it died, never showed its window or was not ready in time) is taken back (`undo`) and
/// recorded as failed, under one lock, as the guard does with a build that closed on trial (`restore`): the menu then
/// says it failed and does not press it, and the record of a downloaded build waiting for a start goes with it, so no
/// later start tries it again. `Some`: the trouble, when the switch could not be undone or the lock taken.
fn fail(dirs: &Dirs, target: &str, say: &mut dyn FnMut(&str)) -> Option<String> {
    let lock = match Lock::take(dirs) {
        Ok(lock) => lock,
        Err(e) => { say(&format!("the install lock: {e}")); return Some(e.to_string()) }
    };
    let trouble = undo(dirs, &lock, target, say);
    if let Err(e) = layout::mark_failed(dirs, &lock, target) { say(&format!("recording {target} as failed: {e}")) }
    trouble
}

/// A target that has the window but could not make itself the installed build is no longer the downloaded build that
/// waits for a start: the record that names it goes (under the lock), or every later start would hand over to it again
/// and end the same way. It is not recorded as failed: it came up, and what failed was the install's own step (a full
/// disk, a lock), which a later "Update" may get past.
fn wait_no_more(dirs: &Dirs, target: &str, say: &mut dyn FnMut(&str)) {
    let cleared = Lock::take(dirs).and_then(|lock| layout::clear_pending(dirs, &lock, Some(target)));
    match cleared {
        Ok(true) => say(&format!("{target} no longer waits for a start")),
        Ok(false) => {}
        Err(e) => say(&format!("removing the record of {target} as the build that waits: {e}")),
    }
}

/// Hands the window to `plan.target` and watches it come up. `release`: called at the `READY` of each window that is
/// started; lets the bus name go to that window, which queued for it, and leaves the caller standing in the queue behind
/// it, so the name comes back to the caller when that window ends before it has taken over. The caller holds the name, or
/// stands next in line for it, until the last window started says `READY`: a launch that comes meanwhile never finds
/// the name free. `say`: one line per step for the journal (what was started, how many ms until `READY`, until
/// `COMMITTED`, every failure).
pub fn supervise(plan: &Plan, windows: &mut dyn Windows, release: &mut dyn FnMut() -> Result<(), String>, say: &mut dyn FnMut(&str)) -> Verdict {
    let target_exe = plan.dirs.version(plan.target).join(plan.dirs.app.window);
    // The target was the installed build before the attempt (the same build restarted): its failure is not a switch
    // there is to take back.
    let was_current = layout::current(plan.dirs).as_deref() == Some(plan.target);
    let first = match attempt(plan, windows, &target_exe, None, Some(&mut *release), say) {
        Ok(true) => return Verdict::TookOver,
        Ok(false) => {
            wait_no_more(plan.dirs, plan.target, say);
            return Verdict::TookOverNotInstalled;
        }
        Err(Failure::Closed) => {
            if !was_current {
                match Lock::take(plan.dirs) {
                    Ok(lock) => { undo(plan.dirs, &lock, plan.target, say); }
                    Err(e) => say(&format!("the install lock: {e}")),
                }
            }
            return Verdict::Closed;
        }
        Err(Failure::Failed(reason)) => reason,
    };
    say(&format!("{}: {first}", plan.target));
    let trouble = if was_current { None } else { fail(plan.dirs, plan.target, say) };
    let first = match trouble {
        Some(trouble) => format!("{first} (and the switch could not be undone: {trouble})"),
        None => first,
    };
    let own = plan.own_id.map_or_else(|| plan.own_exe.display().to_string(), str::to_owned);
    say(&format!("returning to {own}"));
    // The name is the caller's still (the target never said `R`), or again (it ended after `R`, and the name came back
    // to the caller, who stood behind it): the window of the way back says `R` at its first frame and gets the name then
    // (`Windows::start`).
    match attempt(plan, windows, plan.own_exe, Some(plan.target), Some(release), say) {
        Ok(_) => Verdict::Returned { why: format!("Build {} {first}; build {own} has the window again.", plan.target) },
        Err(Failure::Closed) => Verdict::Closed,
        Err(Failure::Failed(second)) => {
            say(&format!("{own}: {second}"));
            Verdict::Lost { why: format!("Build {} {first}, and build {own} {second}.", plan.target) }
        }
    }
}

/// The way back of the guard of a build on trial (`rustam --guard`): build `failed` had made itself the installed one,
/// and its window ended before it was confirmed (no clean exit, not used yet). Under the lock `current` goes back to the
/// previous build (`undo_switch`) and `failed` is recorded (`mark_failed`, so the menu does not offer it as a plain
/// update again); then the window of the build that is current again is started as a hand-over returns, told which build
/// did not come up, and watched up to its `R` as a hand-over's way back is. When `current` names another build
/// (somebody switched since), nothing is taken back and that build's window is the one started.
pub fn restore(dirs: &Dirs, failed: &str, deadline: Duration, windows: &mut dyn Windows, say: &mut dyn FnMut(&str)) -> Verdict {
    let lost = |why: String| Verdict::Lost { why };
    let back = {
        let lock = match Lock::take(dirs) {
            Ok(lock) => lock,
            Err(e) => { say(&format!("the install lock: {e}")); return lost(format!("Build {failed} closed unexpectedly, and the install lock could not be taken: {e}.")) }
        };
        match layout::undo_switch(dirs, &lock, failed) {
            Ok(true) => {}
            // Somebody switched since (`rustam-ctl update`): that build is the one whose window is started.
            Ok(false) => say(&format!("{failed} is not current: nothing to take back")),
            Err(e) => { say(&format!("taking back {failed} failed: {e}")); return lost(format!("Build {failed} closed unexpectedly, and it could not be taken back: {e}.")) }
        }
        if let Err(e) = layout::mark_failed(dirs, &lock, failed) { say(&format!("recording {failed} as failed: {e}")) }
        layout::current(dirs)
    };
    let Some(back) = back else { return lost(format!("Build {failed} closed unexpectedly, and no build is current after taking it back.")) };
    say(&format!("{failed} closed unexpectedly: current is {back} again; starting its window"));
    let exe = dirs.version(&back).join(dirs.app.window);
    let plan = Plan { dirs, target: failed, own_exe: &exe, own_id: Some(&back), deadline };
    // Nothing holds the name: the window that had it is gone.
    match attempt(&plan, windows, &exe, Some(failed), None, say) {
        Ok(_) | Err(Failure::Closed) => Verdict::Returned { why: format!("Build {failed} closed unexpectedly after it started; build {back} has the window again.") },
        Err(Failure::Failed(e)) => { say(&format!("{back}: {e}")); lost(format!("Build {failed} closed unexpectedly after it started, and build {back} {e}.")) }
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
        /// Writes `R`, waits for the release, writes `Q` (closed at the user's word) and drops the socket.
        Leaves,
        /// Drops the socket at once.
        Dies,
        /// Writes nothing and holds the socket until it is stopped.
        Silent,
        /// Writes `X` and holds the socket until it is stopped.
        Unknown,
        /// Writes `R`, waits for the release, drops the socket.
        ReadyThenDies,
        /// Writes `R`, waits for the release, writes `F` without switching (its switch failed) and holds the socket until
        /// it is stopped.
        NotInstalled,
        /// Writes `R`, waits for the release, makes `id` current, writes `F` and holds the socket until it is stopped.
        SwitchesThenNotInstalled { dirs: Dirs, id: String },
        /// Writes `R`, waits for the release, makes `id` current, drops the socket without `C`.
        SwitchesThenDies { dirs: Dirs, id: String },
        /// Writes `W`, waits `slow` (a start under load), then comes as `Comes`.
        ShownThenSlow { slow: Duration },
        /// Writes `W` then `N`, and holds the socket until it is stopped.
        ShownThenUnready,
        /// Writes `W` and drops the socket.
        ShownThenDies,
    }

    struct Stand {
        script: Vec<Child>,
        started: Vec<(String, Option<String>)>,
        stopped: Vec<String>,
        began: Vec<Instant>,
        stop_tx: Arc<Mutex<Option<Sender<()>>>>,
        release_tx: Arc<Mutex<Option<Sender<()>>>>,
        /// Per start: whether the name was held for that window (`Windows::start`).
        held: Vec<bool>,
        threads: Vec<JoinHandle<()>>,
    }

    impl Stand {
        fn new(script: Vec<Child>) -> Stand {
            Stand { script, started: vec![], stopped: vec![], began: vec![], stop_tx: Arc::default(), release_tx: Arc::default(), held: vec![], threads: vec![] }
        }
        fn join(self) { for t in self.threads { t.join().unwrap(); } }
    }

    /// A stand-in waits for the name: a supervisor that never lets it go fails the test instead of hanging it.
    fn wait(rx: &Receiver<()>) { rx.recv_timeout(Duration::from_secs(20)).expect("the supervisor released"); }

    impl Windows for Stand {
        fn start(&mut self, exe: &Path, socket: OwnedFd, failed: Option<&str>, held: bool) -> Result<String, String> {
            let n = self.started.len();
            let name = format!("stand-in-{n}");
            self.started.push((exe.display().to_string(), failed.map(str::to_owned)));
            self.held.push(held);
            self.began.push(Instant::now());
            let child = self.script.get(n).cloned().ok_or("no more stand-ins")?;
            let (stop_tx, stop_rx) = channel();
            let (release_tx, release_rx) = channel();
            *self.stop_tx.lock().unwrap() = Some(stop_tx);
            // Nothing holds the name: the stand-in has it at once.
            if !held { release_tx.send(()).unwrap(); }
            *self.release_tx.lock().unwrap() = Some(release_tx);
            let mut stream = UnixStream::from(socket);
            self.threads.push(thread::spawn(move || match child {
                Child::Comes => { stream.write_all(&[READY]).unwrap(); wait(&release_rx); stream.write_all(&[COMMITTED]).unwrap(); }
                Child::Leaves => { stream.write_all(&[READY]).unwrap(); wait(&release_rx); stream.write_all(&[LEFT]).unwrap(); }
                Child::Dies => drop(stream),
                Child::Silent => { let _ = stop_rx.recv(); }
                Child::Unknown => { stream.write_all(b"X").unwrap(); let _ = stop_rx.recv(); }
                Child::ReadyThenDies => { stream.write_all(&[READY]).unwrap(); wait(&release_rx); }
                Child::NotInstalled => {
                    stream.write_all(&[READY]).unwrap();
                    wait(&release_rx);
                    stream.write_all(&[NOT_INSTALLED]).unwrap();
                    let _ = stop_rx.recv();
                }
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
                Child::ShownThenSlow { slow } => {
                    stream.write_all(&[SHOWN]).unwrap();
                    thread::sleep(slow);
                    stream.write_all(&[READY]).unwrap();
                    wait(&release_rx);
                    stream.write_all(&[COMMITTED]).unwrap();
                }
                Child::ShownThenUnready => { stream.write_all(&[SHOWN, UNREADY]).unwrap(); let _ = stop_rx.recv(); }
                Child::ShownThenDies => stream.write_all(&[SHOWN]).unwrap(),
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
        let dirs = Dirs::under(&crate::app::RUSTAM, td.root());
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
            let mut release = || {
                released += 1;
                if let Some(tx) = release_tx.lock().unwrap().take() { let _ = tx.send(()); }
                Ok(())
            };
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
    fn a_target_whose_window_is_shown_is_waited_for_past_the_deadline_until_an_event() {
        // Slow after its window is shown (a machine under load): no deadline, it takes over.
        let td = TestDir::new("handover", "shown-slow");
        let dirs = layout_with(&td);
        let r = run(&dirs, vec![Child::ShownThenSlow { slow: Duration::from_millis(600) }], Duration::from_millis(200));
        assert_eq!(r.verdict, Verdict::TookOver, "{:?}", r.said);
        assert!(r.stand.stopped.is_empty());
        assert!(r.said.iter().any(|l| l.starts_with("stand-in-0: shown after")), "{:?}", r.said);
        r.stand.join();
        // It says it can never be ready: stopped at once, the old build returns, and the reason says why.
        let td = TestDir::new("handover", "shown-unready");
        let dirs = layout_with(&td);
        waiting(&dirs);
        let r = run(&dirs, vec![Child::ShownThenUnready, Child::Comes], LONG);
        let Verdict::Returned { why } = &r.verdict else { panic!("{:?}", r.verdict) };
        assert!(why.contains("could attach none of its sessions"), "{why}");
        assert_eq!(r.stand.stopped, vec!["stand-in-0".to_owned()]);
        assert_eq!(layout::failed(&dirs).map(|record| record.id).as_deref(), Some("new"), "it did not come up");
        r.stand.join();
        // It dies after its window was shown (or the user closed it): the end of the stream, the old build returns.
        let td = TestDir::new("handover", "shown-dies");
        let dirs = layout_with(&td);
        let r = run(&dirs, vec![Child::ShownThenDies, Child::Comes], LONG);
        let Verdict::Returned { why } = &r.verdict else { panic!("{:?}", r.verdict) };
        assert!(why.contains("exited before its window was ready"), "{why}");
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
    fn the_name_is_held_for_the_way_back_and_let_go_at_its_ready() {
        // The target never said R: the name was never let go, and the way back gets it at its own R (its stand-in writes
        // C only after the release).
        let td = TestDir::new("handover", "name-held-back");
        let dirs = layout_with(&td);
        let r = run(&dirs, vec![Child::Dies, Child::Comes], LONG);
        assert!(matches!(r.verdict, Verdict::Returned { .. }), "{:?}", r.verdict);
        assert_eq!(r.released, 1, "once, at the R of the way back: not before it starts");
        assert_eq!(r.stand.held, [true, true], "both windows are told the name is held for them");
        let at = r.said.iter().position(|l| l == "returning to old").unwrap();
        assert!(r.said[at + 1].starts_with("started stand-in-1") && r.said[at + 2].starts_with("stand-in-1: ready after"), "{:?}", r.said);
        r.stand.join();
        // The target said R and got the name, then died: the name came back to the caller, who stood behind it, and is let
        // go again at the R of the way back.
        let td = TestDir::new("handover", "name-back-again");
        let dirs = layout_with(&td);
        let r = run(&dirs, vec![Child::ReadyThenDies, Child::Comes], LONG);
        assert!(matches!(r.verdict, Verdict::Returned { .. }), "{:?}", r.verdict);
        assert_eq!(r.released, 2, "at each window's R");
        r.stand.join();
    }

    #[test]
    fn a_target_that_has_the_window_but_could_not_switch_waits_for_no_later_start() {
        let td = TestDir::new("handover", "not-installed-waiting");
        let dirs = layout_with(&td);
        waiting(&dirs);
        let r = run(&dirs, vec![Child::NotInstalled], LONG);
        assert_eq!(r.verdict, Verdict::TookOverNotInstalled);
        assert_eq!(layout::pending(&dirs), None, "the next plain start does not hand over to it again");
        assert_eq!(layout::failed(&dirs), None, "it came up: it is not recorded as a build that failed");
        assert_eq!(layout::current(&dirs).as_deref(), Some("old"));
        assert!(r.said.iter().any(|l| l == "new no longer waits for a start"), "{:?}", r.said);
        let mut stand = r.stand;
        stand.stop("stand-in-0");
        stand.join();
        // The record of another build stays: only the target's goes.
        let td = TestDir::new("handover", "not-installed-other");
        let dirs = layout_with(&td);
        std::fs::write(dirs.root().join("pending"), r#"{"id":"other","version":"other","release":true}"#).unwrap();
        let r = run(&dirs, vec![Child::NotInstalled], LONG);
        assert_eq!(r.verdict, Verdict::TookOverNotInstalled);
        assert_eq!(layout::pending(&dirs).map(|p| p.id).as_deref(), Some("other"));
        let mut stand = r.stand;
        stand.stop("stand-in-0");
        stand.join();
    }

    #[test]
    fn a_target_closed_at_the_users_word_is_not_followed_by_the_way_back() {
        let td = TestDir::new("handover", "closed");
        let dirs = layout_with(&td);
        let r = run(&dirs, vec![Child::Leaves], LONG);
        assert_eq!(r.verdict, Verdict::Closed);
        assert_eq!(r.stand.started.len(), 1, "no window is started again: the user closed it");
        assert_eq!(layout::current(&dirs).as_deref(), Some("old"));
        r.stand.join();
    }

    /// `new` recorded as the downloaded build that waits for a start (its folder has no BUILD.json here).
    fn waiting(dirs: &Dirs) { std::fs::write(dirs.root().join("pending"), r#"{"id":"new","version":"new","release":true}"#).unwrap(); }

    #[test]
    fn a_target_that_never_came_up_is_recorded_as_failed_and_waits_no_more() {
        for (name, child, deadline) in [
            ("dies", Child::Dies, LONG),
            ("silent", Child::Silent, Duration::from_millis(200)),
            ("ready-then-dies", Child::ReadyThenDies, LONG),
        ] {
            let td = TestDir::new("handover", &format!("failed-{name}"));
            let dirs = layout_with(&td);
            waiting(&dirs);
            let r = run(&dirs, vec![child, Child::Comes], deadline);
            assert!(matches!(r.verdict, Verdict::Returned { .. }), "{name}: {:?}", r.verdict);
            assert_eq!(layout::failed(&dirs).map(|record| record.id).as_deref(), Some("new"), "{name}: as the guard records a build that closed on trial");
            assert_eq!(layout::pending(&dirs), None, "{name}: no later start tries it again");
            assert_eq!(layout::current(&dirs).as_deref(), Some("old"), "{name}");
            r.stand.join();
        }
    }

    #[test]
    fn a_restart_of_the_same_build_or_a_window_closed_at_the_users_word_is_no_failure() {
        let td = TestDir::new("handover", "no-failure-same");
        let dirs = layout_with(&td);
        let lock = Lock::take(&dirs).unwrap();
        layout::switch(&dirs, &lock, "new").unwrap();
        drop(lock);
        let r = run(&dirs, vec![Child::Dies, Child::Comes], LONG);
        assert!(matches!(r.verdict, Verdict::Returned { .. }));
        assert_eq!(layout::failed(&dirs), None);
        r.stand.join();
        let td = TestDir::new("handover", "no-failure-closed");
        let dirs = layout_with(&td);
        waiting(&dirs);
        let r = run(&dirs, vec![Child::Leaves], LONG);
        assert_eq!(r.verdict, Verdict::Closed);
        assert_eq!(layout::failed(&dirs), None);
        assert!(layout::pending(&dirs).is_some(), "the owner closed it: it still waits for the next start");
        r.stand.join();
    }

    /// A trial: `new` made itself current over `old` and its window is gone.
    fn trial(td: &TestDir) -> Dirs {
        let dirs = layout_with(td);
        let lock = Lock::take(&dirs).unwrap();
        layout::switch(&dirs, &lock, "new").unwrap();
        dirs
    }

    fn run_restore(dirs: &Dirs, script: Vec<Child>) -> (Verdict, Stand, Vec<String>) {
        let mut stand = Stand::new(script);
        let mut said = Vec::new();
        let verdict = restore(dirs, "new", LONG, &mut stand, &mut |line| said.push(line.to_owned()));
        (verdict, stand, said)
    }

    #[test]
    fn the_guard_takes_a_failed_trial_back_records_it_and_starts_the_previous_window() {
        let td = TestDir::new("handover", "restore");
        let dirs = trial(&td);
        assert!(layout::failed(&dirs).is_none());
        let (verdict, stand, said) = run_restore(&dirs, vec![Child::Comes]);
        let Verdict::Returned { why } = &verdict else { panic!("{verdict:?} {said:?}") };
        assert!(why.contains("closed unexpectedly"), "{why}");
        assert_eq!(layout::current(&dirs).as_deref(), Some("old"));
        assert!(layout::previous(&dirs).is_none(), "the failed build is never the one to go back to");
        assert_eq!(layout::failed(&dirs).map(|f| f.id).as_deref(), Some("new"));
        assert_eq!(stand.started, vec![(dirs.version("old").join("rustam").display().to_string(), Some("new".to_owned()))], "the way back is told which build failed");
        assert_eq!(stand.held, [false], "nothing holds the name for the guard's way back: that window waits for it before R");
        // The record goes when any build is confirmed later (its guard), and once only.
        let lock = Lock::take(&dirs).unwrap();
        assert!(layout::clear_failed(&dirs, &lock).unwrap());
        assert!(layout::failed(&dirs).is_none());
        assert!(!layout::clear_failed(&dirs, &lock).unwrap());
        drop(lock);
        stand.join();
    }

    #[test]
    fn the_guard_starts_the_window_of_another_build_that_was_made_current_meanwhile() {
        let td = TestDir::new("handover", "restore-else");
        let dirs = layout_with(&td);
        let (verdict, stand, _) = run_restore(&dirs, vec![Child::Comes]);
        assert!(matches!(verdict, Verdict::Returned { .. }), "{verdict:?}");
        assert_eq!(layout::current(&dirs).as_deref(), Some("old"), "nothing is taken back");
        assert_eq!(stand.started, vec![(dirs.version("old").join("rustam").display().to_string(), Some("new".to_owned()))], "a window is there again");
        assert_eq!(layout::failed(&dirs).map(|f| f.id).as_deref(), Some("new"));
        stand.join();
    }

    #[test]
    fn the_guard_says_lost_when_the_previous_window_does_not_come_up_either() {
        let td = TestDir::new("handover", "restore-lost");
        let dirs = trial(&td);
        let (verdict, stand, _) = run_restore(&dirs, vec![Child::Dies]);
        assert!(matches!(&verdict, Verdict::Lost { why } if why.contains("exited before its window was ready")), "{verdict:?}");
        assert_eq!(layout::current(&dirs).as_deref(), Some("old"), "the taking back stays");
        stand.join();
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
