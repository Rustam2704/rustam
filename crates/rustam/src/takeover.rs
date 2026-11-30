//! The old window's side of a hand-over to another build (`Command::HandOver`, asked by `rustam-ctl install`).
//!
//! `wl::window::leave` calls [`hand_over`] after the window is gone and the helpers are stopped, and before the claim of the
//! bus name is dropped. This module starts the target in a transient unit of its own (`rustam --take-over`, with a socket as
//! standard input: `rustam_update::handover::supervise` owns the marks and the order), lets the name go to it when it says it
//! is ready (`release`), gives the outcome to the launch that asked and hands the commands that were queued behind the ask to
//! the window that has the name. Nothing here decides how the new window starts
//! (that is `--take-over`).
//!
//! The same module holds the new window's side (`receive`, `Child`, `commit_layout`): `rustam --take-over` is started with
//! the socket as standard input, writes `R` when its window is drawn and one of its sessions is attached (a window on the way
//! back: when it is drawn), and, once the bus has given it the name, makes itself the installed build and writes `C` (`F`
//! when it could not).
use std::cell::RefCell;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use rustam_client::window_unit::{self, Bus};
use rustam_update::handover::{self, COMMITTED, NOT_INSTALLED as NOT_INSTALLED_MARK, Plan, READY, Verdict, Windows};
use rustam_update::layout::{self, Dirs, Lock, Origin};
use rustam_instance::{Command, Request};
use crate::app::HandOverAsk;

/// How long the old window waits for the new one's "ready" mark. It bounds only that wait; the supervisor prints the
/// measured times (`hand-over: ... ready after N ms` in the journal of the window's unit). Measured: 50–100 ms on the
/// stand, 82 ms on the owner's window with 65 tabs and 16 sessions (1.12.2026). Ten seconds is a hundred times that:
/// room for a slow disk and a cold program, and short enough that a build which never shows a window gives the
/// screen back before the owner starts looking for the reason.
pub const READY_DEADLINE: Duration = Duration::from_secs(10);

/// How the outcome of a hand-over begins when the new build has the window and is not the installed one: the launch that
/// asked tells this case from "it did not come up".
pub const NOT_INSTALLED: &str = "not installed: ";
/// The variable the new window reads its activation token from (`take_activation_token` in `main.rs`).
const TOKEN: &str = "XDG_ACTIVATION_TOKEN";
/// The variable that tells a window started on the way back which build did not come up.
pub const FAILED: &str = "RUSTAM_TAKE_OVER_FAILED";
/// The variable that tells the new window which build the old one was (the JSON of its `Build::own()`), for the line it
/// shows when it has come up (`arrival_line`).
pub const FROM: &str = "RUSTAM_TAKE_OVER_FROM";
/// The variable that tells a window started on the way back why the first attempt failed (the supervisor's one phrase).
pub const WHY: &str = "RUSTAM_TAKE_OVER_WHY";
/// The variable that tells a window started on the way back the unit the failed build ran in.
pub const UNIT: &str = "RUSTAM_TAKE_OVER_UNIT";

/// The variables that go to a new window besides the environment of this one: the token of the first start only (the
/// compositor honours it once), and, on the way back, the id of the build that did not come up with why and the unit it
/// ran in (what the old window knows of the first attempt; each only when it is known).
fn extra_environment(token: Option<String>, failed: Option<&str>, story: &Story) -> Vec<(String, String)> {
    let mut extra = Vec::new();
    if let Some(token) = token.filter(|token| !token.is_empty()) { extra.push((TOKEN.to_owned(), token)); }
    if let Some(id) = failed {
        extra.push((FAILED.to_owned(), id.to_owned()));
        if let Some(why) = &story.why { extra.push((WHY.to_owned(), why.clone())); }
        if let Some(unit) = &story.unit { extra.push((UNIT.to_owned(), unit.clone())); }
    }
    extra
}

/// What the old window learns of the first attempt of a hand-over, to tell the window of the way back: the unit the target
/// ran in (`Units::start` sees it) and why it failed (the supervisor's line `<target>: <reason>`, said right after the failed
/// attempt; the first such line is the reason).
#[derive(Default)]
struct Story { target: String, unit: Option<String>, why: Option<String> }

impl Story {
    fn said(&mut self, line: &str) {
        if self.why.is_some() { return; }
        if let Some(reason) = line.strip_prefix(self.target.as_str()).and_then(|rest| rest.strip_prefix(": ")) { self.why = Some(reason.to_owned()); }
    }
}

/// The title and the body of "Details" of the toast of the way back: the reason as a sentence, the build that is running
/// again, and where to read what the failed build printed (the line is left out when its unit is not known).
pub fn failed_details(id: &str, own_label: &str, why: Option<&str>, unit: Option<&str>) -> (String, String) {
    let mut lines = Vec::new();
    if let Some(why) = why.map(|why| why.trim().trim_end_matches('.')).filter(|why| !why.is_empty()) {
        let mut chars = why.chars();
        let first: String = chars.next().into_iter().flat_map(char::to_uppercase).collect();
        lines.push(format!("{first}{}.", chars.as_str()));
    }
    lines.push(format!("Still running rustam {own_label}."));
    if let Some(unit) = unit { lines.push(format!("Its output: journalctl --user -u {unit}")); }
    (format!("rustam {id} did not start"), lines.join("\n"))
}

/// The variable that names this window's own build to the next one (nothing when it cannot be written as JSON).
fn from_variable(own: &rustam_proto::build::Build) -> Option<(String, String)> {
    serde_json::to_string(own).ok().map(|json| (FROM.to_owned(), json))
}

/// The unit names of the starts of one hand-over: they are made from the clock in seconds and the process id, so the
/// second start (the way back, possibly in the same second) gets a mark of its own. Where the mark goes does not depend on
/// the shape of `fresh_name()` beyond its `.service` suffix: before the suffix, and at the end of a name that has none.
fn unit_name(starts: u32) -> String { back_name(window_unit::fresh_name(), starts) }

/// `name` of the start number `starts` of a hand-over: the first start keeps it, a later one carries `-back<starts>`.
fn back_name(name: String, starts: u32) -> String {
    if starts == 0 { return name; }
    match name.strip_suffix(".service") {
        Some(stem) => format!("{stem}-back{starts}.service"),
        None => format!("{name}-back{starts}"),
    }
}

/// Starts and stops windows as transient units of the user's systemd (`rustam_client::window_unit`).
struct Units { connection: Bus, token: Option<String>, starts: u32, story: Rc<RefCell<Story>> }

impl Windows for Units {
    fn start(&mut self, exe: &Path, socket: OwnedFd, failed: Option<&str>) -> Result<String, String> {
        let mut extra = extra_environment(self.token.take(), failed, &self.story.borrow());
        extra.extend(from_variable(&rustam_proto::build::Build::own()));
        let name = unit_name(self.starts);
        self.starts += 1;
        let started = window_unit::start(&self.connection, &name, exe, &["--take-over"], &extra, socket).map(|unit| unit.name)?;
        if failed.is_none() { self.story.borrow_mut().unit = Some(started.clone()); }
        Ok(started)
    }
    fn stop(&mut self, started: &str) {
        if let Err(error) = window_unit::stop(&self.connection, started) { eprintln!("rustam: hand-over: stopping {started}: {error}"); }
    }
}

/// The hand-over `ask` asked for: runs it to its end and gives its outcome to the launch that waits (`Ok`: the new build
/// took over; `Err`: it did not, and why). `token` is the activation token for the new window; `release` lets the bus name go
/// (`Leaving::release`). The caller drops the claim of the name after this returns, and the process ends.
pub fn hand_over(ask: HandOverAsk, token: Option<String>, release: &mut dyn FnMut() -> Result<(), String>) {
    let HandOverAsk { id, answer, rest } = ask;
    let verdict = run(&id, token, release);
    let outcome = match &verdict {
        Ok(Verdict::TookOver) => Ok(()),
        Ok(Verdict::TookOverNotInstalled) => Err(format!("{NOT_INSTALLED}build {id} has the window, but it could not make itself the installed build (its journal says why); the next start is the build before it")),
        Ok(Verdict::Returned { why }) => Err(why.clone()),
        Ok(Verdict::Lost { why }) => {
            eprintln!("rustam: hand-over: no window is left: {why}");
            Err(why.clone())
        }
        Err(why) => {
            eprintln!("rustam: hand-over: {why}");
            Err(why.clone())
        }
    };
    if let Some(answer) = answer { answer.give(outcome); }
    pass_on(&verdict, rest, &mut |request| match rustam_instance::send(None, &request)? {
        rustam_instance::Sent::Delivered => Ok(()),
        rustam_instance::Sent::NoWindow => Err("no window has the name".to_owned()),
    });
}

/// The commands that were queued behind the ask go to the window that has the name now: the new build, or the old one that
/// came back. `send` hands one request to it. When no window is left (`Lost`, or the supervisor did not start), the
/// commands are told as lost.
fn pass_on(verdict: &Result<Verdict, String>, rest: Vec<Command>, send: &mut dyn FnMut(Request) -> Result<(), String>) {
    if rest.is_empty() { return; }
    match verdict {
        Ok(Verdict::TookOver | Verdict::TookOverNotInstalled | Verdict::Returned { .. }) => {
            if let Err(error) = send(Request { commands: rest, activation_token: None }) { eprintln!("rustam: hand-over: the commands queued behind it were not delivered: {error}"); }
        }
        Ok(Verdict::Lost { .. }) | Err(_) => eprintln!("rustam: hand-over: no window is left; these commands are lost: {rest:?}"),
    }
}

/// The supervisor's verdict, or why it could not start.
fn run(id: &str, token: Option<String>, release: &mut dyn FnMut() -> Result<(), String>) -> Result<Verdict, String> {
    let dirs = Dirs::from_env(&|name| std::env::var_os(name)).map_err(|e| e.to_string())?;
    let own_exe = std::env::current_exe().map_err(|e| format!("this program: {e}"))?;
    let own = layout::origin(&dirs, &own_exe);
    let own_id = match &own { Origin::Managed { id, .. } => Some(id.as_str()), Origin::Outside => None };
    let connection = window_unit::connect()?;
    let story = Rc::new(RefCell::new(Story { target: id.to_owned(), ..Story::default() }));
    let mut windows = Units { connection, token, starts: 0, story: story.clone() };
    let plan = Plan { dirs: &dirs, target: id, own_exe: &own_exe, own_id, deadline: READY_DEADLINE };
    Ok(handover::supervise(&plan, &mut windows, release, &mut |line| {
        story.borrow_mut().said(line);
        eprintln!("rustam: hand-over: {line}");
    }))
}


/// What `--take-over` is told at its start: the socket of the marks, and the build it replaces when this window is that
/// build coming back.
pub struct Received {
    pub stream: UnixStream,
    /// `RUSTAM_TAKE_OVER_FAILED`: the build that did not come up.
    pub failed: Option<String>,
    /// `RUSTAM_TAKE_OVER_WHY`: why the first attempt failed (the old window's phrase; none from an older build).
    pub why: Option<String>,
    /// `RUSTAM_TAKE_OVER_UNIT`: the unit the build that did not come up ran in.
    pub unit: Option<String>,
    /// `RUSTAM_TAKE_OVER_FROM`: the build of the window that handed over (none from a window of an older build).
    pub from: Option<rustam_proto::build::Build>,
}

/// The error of a `--take-over` that was not started by a window.
const NOT_A_COMMAND: &str = "--take-over is how rustam starts its next window; it is not a command";

/// The first thing a `--take-over` start does, before any thread exists and before anything is started: the socket on
/// standard input moves to a descriptor of its own that no program started later inherits (any helper holding it would keep
/// the window that waits from seeing the end of this process), `/dev/null` takes its place on descriptor 0, and the
/// variable of the way back leaves the environment.
pub fn receive() -> Result<Received, String> {
    let stream = dup_socket(0)?;
    let null = std::fs::File::open("/dev/null").map_err(|e| format!("/dev/null: {e}"))?;
    // SAFETY: plain calls on descriptors this function owns; the file is closed on drop, descriptor 0 stays on /dev/null.
    if unsafe { libc::dup2(null.as_raw_fd(), 0) } < 0 { return Err(format!("standard input: {}", io::Error::last_os_error())); }
    let failed = std::env::var(FAILED).ok().filter(|id| !id.is_empty());
    let text = |name: &str| std::env::var(name).ok().filter(|text| !text.is_empty());
    let (why, unit) = (text(WHY), text(UNIT));
    let from = std::env::var(FROM).ok().and_then(|json| serde_json::from_str(&json).ok());
    // SAFETY: called at the start of `start`, before this process has started any thread.
    unsafe { std::env::remove_var(FAILED); std::env::remove_var(WHY); std::env::remove_var(UNIT); std::env::remove_var(FROM); }
    Ok(Received { stream, failed, why, unit, from })
}

/// A copy of the socket on `fd` with close-on-exec set, on a descriptor above 2. Anything that is not a socket (a
/// terminal, a pipe, a file: the owner typed the key) is the error that says what the key is for.
fn dup_socket(fd: RawFd) -> Result<UnixStream, String> {
    // SAFETY: `stat` is plain data that `fstat` fills; `fcntl` only reads the descriptor and returns a new one that is owned here.
    unsafe {
        let mut stat: libc::stat = std::mem::zeroed();
        if libc::fstat(fd, &mut stat) < 0 || stat.st_mode & libc::S_IFMT != libc::S_IFSOCK { return Err(NOT_A_COMMAND.into()); }
        let copy = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3);
        if copy < 0 { return Err(format!("the socket of the old window: {}", io::Error::last_os_error())); }
        Ok(UnixStream::from(OwnedFd::from_raw_fd(copy)))
    }
}

/// The line the window that came back shows (and prints) when `id` did not come up.
pub fn failed_line(id: &str) -> String {
    format!("rustam {id} did not start \u{2014} still on {}", crate::ui::update::name(&rustam_proto::build::Build::own()))
}

/// The line the window shows once it has come up after a hand-over from the build `from`: newer, older, or the same or
/// not to be told apart (`Build::age`).
pub fn arrival_line(from: &rustam_proto::build::Build, own: &rustam_proto::build::Build) -> String {
    let label = crate::ui::update::name(own);
    match own.age(from) {
        Some(std::cmp::Ordering::Greater) => format!("Updated to rustam {label}"),
        Some(std::cmp::Ordering::Less) => format!("Went back to rustam {label}"),
        _ => format!("Restarted on rustam {label}"),
    }
}

/// Makes this build the installed one, when it runs from the install (`versions/<id>/`): `current` names it, the links
/// and the desktop entry are true for it, the builds nothing uses are removed. The lock is taken (it waits for an
/// install that holds it). A build that runs from elsewhere has nothing to make true. `Err`: `switch` or `make_true` failed
/// (the build is not the installed one); a failing `collect` only prints a warning.
pub fn commit_layout() -> Result<(), String> {
    let dirs = match Dirs::from_env(&|name| std::env::var_os(name)) {
        Err(error) if error.kind() == io::ErrorKind::Unsupported => return Ok(()),
        dirs => dirs.map_err(|e| e.to_string())?,
    };
    let exe = std::env::current_exe().map_err(|e| format!("this program: {e}"))?;
    let Origin::Managed { id, .. } = layout::origin(&dirs, &exe) else { return Ok(()) };
    let lock = Lock::take(&dirs).map_err(|e| format!("the install lock: {e}"))?;
    layout::switch(&dirs, &lock, &id).map_err(|e| format!("making {id} current: {e}"))?;
    layout::make_true(&dirs, &lock).map_err(|e| format!("the links: {e}"))?;
    // A build that is current and true is installed; failing to remove the unused ones is a warning, not a failure of it.
    if let Err(error) = layout::collect(&dirs, &lock) { eprintln!("rustam: install: removing unused builds: {error}"); }
    Ok(())
}

/// The work of the commit: what `C` or `F` waits for. It runs on a thread of its own.
type Commit = Box<dyn FnOnce() -> Result<(), String> + Send>;

/// The new window's side of the marks. It is told three facts, in any order, each when it becomes true: the first frame is
/// drawn and committed to the compositor (`frame_drawn`), the content says it is ready (`content_ready`), and the bus gave
/// this window the name (`name_acquired`). `R` is written once, when the first two hold; a window on the way back (`back`: the
/// build it replaced did not come up) needs no content, it ran a moment ago and whatever is wrong with a session is not its
/// fault. The commit starts when `R` is written and the name is acquired, on a thread named `install`, and its outcome is
/// the last mark: `C` when the build is the installed one (or has nothing to install), `F` when it could not make itself
/// that (the old window waits for the mark or for the end of this process, and the window is up). A peer that is gone (the
/// old window died first) is not an error: the window goes on alone.
pub struct Child {
    /// Both ends of the commit hold it; the socket closes when the thread that wrote `C` is done.
    stream: Option<Arc<UnixStream>>,
    commit: Option<Commit>,
    frame: bool,
    content: bool,
    name: bool,
    ready_sent: bool,
    /// This window is the old build coming back: `R` does not wait for the content.
    back: bool,
}

impl Child {
    /// The window of `--take-over`: `commit_layout` is its commit.
    pub fn new(received: Received) -> Child { Child::with_commit(received.stream, received.failed.is_some(), commit_layout) }

    fn with_commit(stream: UnixStream, back: bool, commit: impl FnOnce() -> Result<(), String> + Send + 'static) -> Child {
        Child { stream: Some(Arc::new(stream)), commit: Some(Box::new(commit)), frame: false, content: false, name: false, ready_sent: false, back }
    }

    /// The first frame is drawn and committed to the compositor.
    pub fn frame_drawn(&mut self) { self.frame = true; self.advance(); }
    /// The content is ready (its sessions are attached).
    pub fn content_ready(&mut self) { self.content = true; self.advance(); }
    /// The bus gave this window the name.
    pub fn name_acquired(&mut self) { self.name = true; self.advance(); }
    /// Whether the window still has to ask its content (`R` is not written, and the content has not said it yet). A window
    /// on the way back never does.
    pub fn waits_for_content(&self) -> bool { !self.back && !self.content && !self.ready_sent }

    fn advance(&mut self) {
        if !self.ready_sent && self.frame && (self.content || self.back) {
            self.ready_sent = true;
            if let Some(stream) = &self.stream { write_mark(stream, READY); }
        }
        if self.ready_sent && self.name && let Some(commit) = self.commit.take() { self.commit(commit); }
    }

    fn commit(&mut self, commit: Commit) {
        let Some(stream) = self.stream.take() else { return };
        let theirs = stream.clone();
        let job = move || match commit() {
            Ok(()) => write_mark(&theirs, COMMITTED),
            Err(error) => {
                eprintln!("rustam: install: {error}");
                write_mark(&theirs, NOT_INSTALLED_MARK);
            }
        };
        // The thread is not waited for: it ends with this process at the latest.
        if let Err(error) = std::thread::Builder::new().name("install".into()).spawn(job) {
            // The commit did not run: the build is not the installed one.
            eprintln!("rustam: install: {error}");
            write_mark(&stream, NOT_INSTALLED_MARK);
        }
    }
}

/// One mark on the socket. A peer that has gone (`EPIPE`, a reset) is the normal end of a hand-over whose old window died.
fn write_mark(stream: &UnixStream, mark: u8) {
    match (&*stream).write_all(&[mark]) {
        Ok(()) => {}
        Err(error) if matches!(error.kind(), io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset) => {}
        Err(error) => eprintln!("rustam: hand-over: the mark {}: {error}", mark as char),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_new_window_says_which_way_the_hand_over_went() {
        use rustam_proto::build::Build;
        let build = |version: &str, release: bool| Build { version: version.into(), release, commit: None, commit_time: None, dirty: false };
        let (old, new) = (build("0.1.0", true), build("0.2.0", true));
        assert_eq!(super::arrival_line(&old, &new), "Updated to rustam 0.2.0");
        assert_eq!(super::arrival_line(&new, &old), "Went back to rustam 0.1.0");
        assert_eq!(super::arrival_line(&new, &new), "Restarted on rustam 0.2.0");
        assert_eq!(super::arrival_line(&build("0.2.0", false), &build("x", false)), "Restarted on rustam x-dev", "cannot tell");
        let (name, json) = super::from_variable(&old).unwrap();
        assert_eq!(name, "RUSTAM_TAKE_OVER_FROM");
        assert_eq!(serde_json::from_str::<Build>(&json).unwrap(), old);
    }
    use super::*;

    #[test]
    fn the_first_start_carries_the_token_and_the_way_back_names_the_build_that_failed() {
        let none = Story::default();
        assert_eq!(extra_environment(Some("t0k".into()), None, &none), [("XDG_ACTIVATION_TOKEN".to_owned(), "t0k".to_owned())]);
        assert_eq!(extra_environment(None, Some("b-2"), &none), [("RUSTAM_TAKE_OVER_FAILED".to_owned(), "b-2".to_owned())]);
        assert_eq!(extra_environment(Some("t0k".into()), Some("b-2"), &none).len(), 2);
        assert!(extra_environment(None, None, &none).is_empty());
        assert!(extra_environment(Some(String::new()), None, &none).is_empty(), "an empty token is none");
    }

    #[test]
    fn the_way_back_carries_why_and_the_unit_of_the_first_attempt_and_a_first_start_carries_neither() {
        let mut story = Story { target: "b-2".into(), ..Story::default() };
        story.unit = Some("app-rustam-1-2.service".into());
        for line in ["started app-rustam-1-2.service for /x/rustam", "app-rustam-1-2.service: ready after 5 ms", "b-2: exited before its window was ready", "returning to a-1", "b-2: a later line"] { story.said(line); }
        assert_eq!(story.why.as_deref(), Some("exited before its window was ready"), "the first line of the target is the reason");
        let back = extra_environment(None, Some("b-2"), &story);
        assert_eq!(back, [
            ("RUSTAM_TAKE_OVER_FAILED".to_owned(), "b-2".to_owned()),
            ("RUSTAM_TAKE_OVER_WHY".to_owned(), "exited before its window was ready".to_owned()),
            ("RUSTAM_TAKE_OVER_UNIT".to_owned(), "app-rustam-1-2.service".to_owned()),
        ]);
        assert!(extra_environment(Some("t".into()), None, &story).iter().all(|(name, _)| name == "XDG_ACTIVATION_TOKEN"), "a first start has no reason and no unit");
        let only_unit = Story { unit: Some("u.service".into()), ..Story::default() };
        assert_eq!(extra_environment(None, Some("b-2"), &only_unit).len(), 2, "what is not known is not passed");
    }

    #[test]
    fn the_details_of_the_way_back_say_why_what_runs_and_where_the_output_is() {
        let (title, body) = failed_details("b-2", "0.1.0", Some("was not ready within 30 s (the window did not draw)"), Some("app-rustam-1-2.service"));
        assert_eq!(title, "rustam b-2 did not start");
        assert_eq!(body, "Was not ready within 30 s (the window did not draw).\nStill running rustam 0.1.0.\nIts output: journalctl --user -u app-rustam-1-2.service");
        let (_, body) = failed_details("b-2", "0.1.0", Some("exited before its window was ready."), None);
        assert_eq!(body, "Exited before its window was ready.\nStill running rustam 0.1.0.", "no unit, no last line");
        assert_eq!(failed_details("b-2", "0.1.0", None, None).1, "Still running rustam 0.1.0.");
    }

    #[test]
    fn two_starts_of_one_hand_over_never_share_a_unit_name() {
        let (first, back) = (unit_name(0), unit_name(1));
        assert_ne!(first, back);
        assert!(first.starts_with("app-rustam") && first.ends_with(".service"));
        assert!(back.starts_with("app-rustam") && back.ends_with("-back1.service"), "{back}");
    }

    #[test]
    fn the_mark_of_the_way_back_goes_before_the_suffix_whatever_the_shape_of_the_name() {
        for name in ["app-rustam-1700000000-42.service", "app-rustam@1700000000-42.service"] {
            assert_eq!(back_name(name.into(), 0), name);
            assert_eq!(back_name(name.into(), 2), name.replace(".service", "-back2.service"));
        }
        assert_eq!(back_name("app-rustam@7-1".into(), 1), "app-rustam@7-1-back1", "a name without the suffix still differs");
    }

    use std::io::Read;
    use std::sync::mpsc;

    /// A child on one end of a pair whose commit reports the name of its thread, in the order it ran.
    fn pair(commit: Result<(), String>) -> (Child, UnixStream, mpsc::Receiver<Option<String>>) { pair_on(false, commit) }
    fn pair_on(back: bool, commit: Result<(), String>) -> (Child, UnixStream, mpsc::Receiver<Option<String>>) {
        let (ours, peer) = UnixStream::pair().unwrap();
        let (told, ran) = mpsc::channel();
        let child = Child::with_commit(ours, back, move || { told.send(std::thread::current().name().map(str::to_owned)).unwrap(); commit });
        (child, peer, ran)
    }
    fn available(peer: &mut UnixStream) -> Vec<u8> {
        peer.set_nonblocking(true).unwrap();
        let mut got = Vec::new();
        let mut chunk = [0u8; 8];
        loop {
            match peer.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => got.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("{e}"),
            }
        }
        peer.set_nonblocking(false).unwrap();
        got
    }

    #[test]
    fn ready_is_written_once_when_the_frame_and_the_content_hold_and_the_commit_follows_the_name_in_every_order() {
        const FACTS: [fn(&mut Child); 3] = [Child::frame_drawn, Child::content_ready, Child::name_acquired];
        for order in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
            let (mut child, mut peer, ran) = pair(Ok(()));
            let mut written = Vec::new();
            for (step, fact) in order.into_iter().enumerate() {
                FACTS[fact](&mut child);
                // After the third fact the commit may be done and `C` written already: only the first two steps are read here.
                if step == 2 { break; }
                written.extend(available(&mut peer));
                let told = &order[..=step];
                let ready = told.contains(&0) && told.contains(&1);
                assert_eq!(written, if ready { b"R".to_vec() } else { Vec::new() }, "{order:?} after {step}: R once, and only when the frame and the content hold");
                assert!(ran.try_recv().is_err(), "{order:?} after {step}: no commit before all three");
            }
            // Said again: nothing is written twice.
            for fact in FACTS { fact(&mut child); }
            assert_eq!(ran.recv().unwrap().as_deref(), Some("install"), "{order:?}: the commit runs on the install thread");
            drop(child);
            peer.read_to_end(&mut written).unwrap();
            assert_eq!(written, b"RC", "{order:?}: R once, then C after the commit, and the socket closes after it");
            assert!(ran.try_recv().is_err(), "{order:?}: the commit ran once");
        }
    }

    #[test]
    fn the_last_mark_tells_the_outcome_of_the_commit() {
        // Done, or nothing to commit (`commit_layout` is `Ok` for a build that does not run from `versions/`): C.
        // Failed: F, and the failure is the build's, not a reason to withhold the window.
        for (commit, mark) in [(Ok(()), b"RC"), (Err("the lock".to_owned()), b"RF")] {
            let (mut child, mut peer, ran) = pair(commit);
            child.name_acquired();
            child.content_ready();
            child.frame_drawn();
            ran.recv().unwrap();
            drop(child);
            let mut got = Vec::new();
            peer.read_to_end(&mut got).unwrap();
            assert_eq!(got, mark);
        }
    }

    #[test]
    fn a_window_on_the_way_back_writes_ready_at_its_first_frame_and_never_asks_its_content() {
        let (mut child, mut peer, ran) = pair_on(true, Ok(()));
        assert!(!child.waits_for_content(), "the way back is never gated on sessions");
        assert!(available(&mut peer).is_empty());
        child.frame_drawn();
        assert_eq!(available(&mut peer), b"R", "R at the first frame, with no content ready");
        child.name_acquired();
        ran.recv().unwrap();
        drop(child);
        let mut rest = Vec::new();
        peer.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"C");
        // The name alone is not enough: without a frame nothing is written.
        let (mut child, mut peer, _ran) = pair_on(true, Ok(()));
        child.name_acquired();
        assert!(available(&mut peer).is_empty());
        // A first start still waits for its content.
        let (mut child, mut peer, _ran) = pair_on(false, Ok(()));
        child.frame_drawn();
        assert!(available(&mut peer).is_empty() && child.waits_for_content());
    }

    #[test]
    fn what_was_queued_behind_the_hand_over_goes_to_the_window_that_has_the_name() {
        let queued = || vec![Command::Select("/a".into()), Command::OpenNew("/b".into())];
        for verdict in [Ok(Verdict::TookOver), Ok(Verdict::TookOverNotInstalled), Ok(Verdict::Returned { why: "no".into() })] {
            let mut sent = Vec::new();
            pass_on(&verdict, queued(), &mut |request| { sent.push(request); Ok(()) });
            assert_eq!(sent.len(), 1, "{verdict:?}");
            assert_eq!(sent[0].commands, queued());
            assert!(sent[0].activation_token.is_none());
        }
        for verdict in [Ok(Verdict::Lost { why: "both".into() }), Err("no manager".to_owned())] {
            pass_on(&verdict, queued(), &mut |_| panic!("no window is there to take them: {verdict:?}"));
        }
        pass_on(&Ok(Verdict::TookOver), Vec::new(), &mut |_| panic!("nothing to send"));
        // A send that fails is printed and nothing more.
        pass_on(&Ok(Verdict::TookOver), queued(), &mut |_| Err("no bus".into()));
    }

    #[test]
    fn a_peer_that_is_gone_breaks_nothing() {
        let (mut child, peer, ran) = pair(Ok(()));
        drop(peer);
        child.frame_drawn();
        child.content_ready();
        child.name_acquired();
        assert!(ran.recv().is_ok(), "the commit still runs: the window goes on alone");
        assert!(!child.waits_for_content());
    }

    #[test]
    fn the_window_asks_its_content_only_until_ready_is_written() {
        let (mut child, _peer, _ran) = pair(Ok(()));
        assert!(child.waits_for_content());
        child.content_ready();
        assert!(!child.waits_for_content());
        let (mut child, _peer, _ran) = pair(Ok(()));
        child.frame_drawn();
        child.content_ready();
        assert!(!child.waits_for_content());
    }

    #[test]
    fn a_socket_is_copied_with_close_on_exec_and_nothing_else_is_taken() {
        let flags = |fd: RawFd| unsafe { libc::fcntl(fd, libc::F_GETFD) };
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        // The original is made inheritable, so the copy's flag is the function's own doing.
        assert!(unsafe { libc::fcntl(ours.as_raw_fd(), libc::F_SETFD, 0) } >= 0);
        let copy = dup_socket(ours.as_raw_fd()).unwrap();
        assert_ne!(copy.as_raw_fd(), ours.as_raw_fd());
        assert!(copy.as_raw_fd() > 2);
        assert_ne!(flags(copy.as_raw_fd()) & libc::FD_CLOEXEC, 0);
        // It is the same socket: what the copy writes comes out at the other end.
        (&copy).write_all(b"R").unwrap();
        let mut got = [0u8; 1];
        theirs.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"R");
        let (reader, _writer) = io::pipe().unwrap();
        assert_eq!(dup_socket(reader.as_raw_fd()).err().as_deref(), Some(NOT_A_COMMAND));
        let file = std::fs::File::open("/dev/null").unwrap();
        assert_eq!(dup_socket(file.as_raw_fd()).err().as_deref(), Some(NOT_A_COMMAND));
        assert!(dup_socket(-1).is_err());
    }

    #[test]
    fn the_line_of_the_way_back_names_the_build_that_did_not_come_up() {
        let line = failed_line("b-2");
        assert!(line.starts_with("rustam b-2 did not start \u{2014} still on "), "{line}");
        assert!(line.ends_with(&rustam_proto::build::Build::own().label()));
    }

}
