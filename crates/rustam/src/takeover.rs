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
use crate::i18n::trf;
use std::cell::RefCell;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use rustam_client::window_unit::{self, Bus};
use rustam_update::handover::{self, COMMITTED, LEFT as LEFT_MARK, NOT_INSTALLED as NOT_INSTALLED_MARK, Plan, READY, Verdict, Windows};
use rustam_update::layout::{self, Dirs, Lock, Origin};
use rustam_instance::{Command, Request};
use crate::app::HandOverAsk;

/// How long the old window waits with no window on the screen: for the new one's "shown" mark (`handover::SHOWN`, its
/// first frame), or for "ready" from a build that does not say "shown" (an older one, or a window of the way back, whose
/// "ready" is its first frame). While it runs no window is on the screen: the old window is gone before the new build is
/// started ("Restart now", an install), and a plain start on a waiting build has shown none yet. A build that never
/// shows a window gives the screen back after it. What a window does after its first frame and before "ready" (the
/// sessions are listed by systemd and one of them answers) is the part a loaded machine stretches most, and it is no
/// longer under this clock: it ends in an event (ready, "unready", or the end of the process). The supervisor prints the
/// measured times (`hand-over: ... shown after N ms`, `ready after N ms`). Measured to "ready": 34–150 ms in the owner's
/// journal (2.–3.12.2026), 316 ms for a debug build started by a plain start on a waiting build.
pub const READY_DEADLINE: Duration = Duration::from_secs(3);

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
/// The variable (`1`) that tells a window started on the way back that the name is held for it: it says `R` at its first
/// frame and gets the name then (`handover::Windows::start`). A window of a build that does not know it waits for the
/// name before `R`; such a window is never started with it (the way back of a hand-over is the old window's own build).
pub const HELD: &str = "RUSTAM_TAKE_OVER_HELD";
/// The variable (`1`) that tells a first start its supervisor reads `W` and `N` (`handover::SHOWN`, `handover::UNREADY`).
/// Without it (an old window of an older build) the window writes neither: that supervisor would take them for unknown
/// marks. Only a target whose `BUILD.json` says it writes them is told it (`layout::says_shown`): an older build would keep
/// the variable and hand it on to the windows it starts later.
pub const SHOWN: &str = "RUSTAM_TAKE_OVER_SHOWN";

/// The variables of one hand-over: the new window removes each from its environment at its start (`receive`), so a value
/// lives for exactly one hand-over and never reaches a window that window starts later.
const HAND_OVER_VARIABLES: [&str; 6] = [FAILED, WHY, UNIT, FROM, HELD, SHOWN];

/// The variables that go to a new window besides the environment of this one: the token of the first start only (the
/// compositor honours it once); on a first start, `SHOWN` when the target build says it writes `W` and `N` (`shown`,
/// `layout::says_shown`); and, on the way back, the id of the build that did not come up with why and the unit it
/// ran in (what the old window knows of the first attempt; each only when it is known), and whether the name is held for it.
fn extra_environment(token: Option<String>, failed: Option<&str>, held: bool, shown: bool, story: &Story) -> Vec<(String, String)> {
    let mut extra = Vec::new();
    if let Some(token) = token.filter(|token| !token.is_empty()) { extra.push((TOKEN.to_owned(), token)); }
    if failed.is_none() && shown { extra.push((SHOWN.to_owned(), "1".to_owned())); }
    if let Some(id) = failed {
        extra.push((FAILED.to_owned(), id.to_owned()));
        if let Some(why) = &story.why { extra.push((WHY.to_owned(), why.clone())); }
        if let Some(unit) = &story.unit { extra.push((UNIT.to_owned(), unit.clone())); }
        if held { extra.push((HELD.to_owned(), "1".to_owned())); }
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
    lines.push(trf("Still running rustam {0}.", &[&own_label]));
    if let Some(unit) = unit { lines.push(trf("Its output: journalctl --user -u {0}", &[&unit])); }
    (trf("rustam {0} did not start", &[&id]), lines.join("\n"))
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

/// Starts and stops windows as transient units of the user's systemd (`rustam_client::window_unit`). `shown`: the target
/// of the first start writes `W` and `N` (`layout::says_shown`).
struct Units { connection: Bus, token: Option<String>, starts: u32, shown: bool, story: Rc<RefCell<Story>> }

impl Windows for Units {
    fn start(&mut self, exe: &Path, socket: OwnedFd, failed: Option<&str>, held: bool) -> Result<String, String> {
        let mut extra = extra_environment(self.token.take(), failed, held, self.shown, &self.story.borrow());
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
        Ok(Verdict::Closed) => Err(format!("build {id} was closed before it had made itself the installed build; no window is open")),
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
    pass_on(&verdict, rest, &mut send_to_window);
}

/// One request to the window that has the name now.
fn send_to_window(request: Request) -> Result<(), String> {
    match rustam_instance::send(None, &request)? {
        rustam_instance::Sent::Delivered => Ok(()),
        rustam_instance::Sent::NoWindow => Err("no window has the name".to_owned()),
    }
}

/// The downloaded build a plain start goes over to (`layout::take_pending`), held (`layout::Hold`) while this value
/// lives, so no clean-up removes it and no second start goes over to it at the same time.
struct Waiting { id: String, _hold: layout::Hold }

/// The waiting build of a plain start of `own`, the install's current build: only when nobody holds the install's lock (an
/// install under way decides itself) or the build's hold.
fn take_waiting(dirs: &Dirs, own: &str) -> Option<Waiting> {
    let lock = Lock::try_take(dirs).ok()??;
    let id = layout::take_pending(dirs, &lock, own).inspect_err(|e| eprintln!("rustam: the downloaded build that waits: {e}")).ok()??;
    let hold = layout::hold(dirs, &lock, &id).ok()?;
    Some(Waiting { id, _hold: hold })
}

/// A plain start of the install's current build (not `--take-over`, not `--instance`) with a downloaded build waiting
/// (`<root>/pending`, written by whoever downloaded it and removed by any switch) goes over to it before it shows anything:
/// the same guarded hand-over as "Restart now" (`run`). As "Restart now" keeps the name in the window that leaves, this
/// start claims the bus name before it looks at the record and holds it, closed to requests, until the waiting build says
/// it is ready: a second launch meanwhile is told the owner is closing, waits for the name to change hands and then goes
/// to whichever window got it. `Ok`: a window has the name (the waiting build, or this build on the way back; or another
/// window had it already and took `commands`), and `commands` went to it. `Err`: nothing waits, or nothing came up;
/// this start goes on with its own window and keeps its commands.
pub fn start_waiting(token: Option<String>, commands: Vec<Command>) -> Result<(), Vec<Command>> {
    let Ok(dirs) = Dirs::from_env(&rustam_update::app::RUSTAM, &|name| std::env::var_os(name)) else { return Err(commands) };
    let Ok(exe) = std::env::current_exe() else { return Err(commands) };
    let Origin::Managed { id: own, .. } = layout::origin(&dirs, &exe) else { return Err(commands) };
    // The usual start reads one missing file and goes on.
    if layout::pending(&dirs).is_none() { return Err(commands) }
    let event_loop = match calloop::EventLoop::<()>::try_new() {
        Ok(event_loop) => event_loop,
        Err(e) => { eprintln!("rustam: start on the waiting build: {e}"); return Err(commands) }
    };
    let own_request = Request { commands: commands.clone(), activation_token: token.clone() };
    let mut instance = match rustam_instance::claim(&event_loop.handle(), None, own_request, |_, _| {}, |_: &mut ()| {}) {
        Ok(rustam_instance::Claim::First(instance)) => instance,
        // A window took the name meanwhile, and this launch's commands with it.
        Ok(rustam_instance::Claim::Forwarded) => return Ok(()),
        Err(e) => { eprintln!("rustam: start on the waiting build: {e}"); return Err(commands) }
    };
    // No request is taken here: a launch that comes is told this owner is closing, and asks the window that gets the name.
    instance.closing();
    let Some(waiting) = take_waiting(&dirs, &own) else { return Err(commands) };
    eprintln!("rustam: build {} was downloaded and waits: going over to it", waiting.id);
    let verdict = run(&waiting.id, token, &mut || instance.release());
    drop(waiting);
    match &verdict {
        Ok(Verdict::Lost { why }) | Err(why) => {
            eprintln!("rustam: start on the waiting build: {why}");
            return Err(commands);
        }
        Ok(Verdict::TookOverNotInstalled) => eprintln!("rustam: start on the waiting build: it has the window but could not make itself the installed build"),
        Ok(Verdict::Returned { why }) => eprintln!("rustam: start on the waiting build: {why}"),
        Ok(Verdict::TookOver | Verdict::Closed) => {}
    }
    pass_on(&verdict, commands, &mut send_to_window);
    Ok(())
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
        Ok(Verdict::Lost { .. } | Verdict::Closed) | Err(_) => eprintln!("rustam: hand-over: no window is left; these commands are lost: {rest:?}"),
    }
}

/// How the guard starts the window of the build it goes back to (`crate::guard`): as a hand-over's way back, told the
/// failed build's unit and `why`.
pub(crate) fn way_back_windows(failed: &str, unit: Option<String>, why: String) -> Result<impl Windows, String> {
    let story = Story { target: failed.to_owned(), unit, why: Some(why) };
    Ok(Units { connection: window_unit::connect()?, token: None, starts: 0, shown: false, story: Rc::new(RefCell::new(story)) })
}

/// The supervisor's verdict, or why it could not start.
fn run(id: &str, token: Option<String>, release: &mut dyn FnMut() -> Result<(), String>) -> Result<Verdict, String> {
    let dirs = Dirs::from_env(&rustam_update::app::RUSTAM, &|name| std::env::var_os(name)).map_err(|e| e.to_string())?;
    let own_exe = std::env::current_exe().map_err(|e| format!("this program: {e}"))?;
    let own = layout::origin(&dirs, &own_exe);
    let own_id = match &own { Origin::Managed { id, .. } => Some(id.as_str()), Origin::Outside => None };
    let connection = window_unit::connect()?;
    let story = Rc::new(RefCell::new(Story { target: id.to_owned(), ..Story::default() }));
    // An older build (ebeb433, the release 0.3.0) knows nothing of `SHOWN`: told it, it would keep it and hand it on, and
    // the next build it starts would write `W` to a supervisor that takes it for an unknown mark.
    let shown = layout::says_shown(&dirs, id);
    let mut windows = Units { connection, token, starts: 0, shown, story: story.clone() };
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
    /// `RUSTAM_TAKE_OVER_HELD`: on the way back, the name is held for this window (`R` at its first frame).
    pub held: bool,
    /// `RUSTAM_TAKE_OVER_FROM`: the build of the window that handed over (none from a window of an older build).
    pub from: Option<rustam_proto::build::Build>,
    /// `RUSTAM_TAKE_OVER_SHOWN`: the old window reads `W` and `N`.
    pub shown: bool,
}

/// The error of a `--take-over` that was not started by a window.
const NOT_A_COMMAND: &str = "--take-over is how rustam starts its next window; it is not a command";

/// The first thing a `--take-over` start does, before any thread exists and before anything is started: the socket on
/// standard input moves to a descriptor of its own that no program started later inherits (any helper holding it would keep
/// the window that waits from seeing the end of this process), `/dev/null` takes its place on descriptor 0, and the
/// variables of the hand-over leave the environment.
pub fn receive() -> Result<Received, String> {
    let stream = dup_socket(0)?;
    let null = std::fs::File::open("/dev/null").map_err(|e| format!("/dev/null: {e}"))?;
    // SAFETY: plain calls on descriptors this function owns; the file is closed on drop, descriptor 0 stays on /dev/null.
    if unsafe { libc::dup2(null.as_raw_fd(), 0) } < 0 { return Err(format!("standard input: {}", io::Error::last_os_error())); }
    let failed = std::env::var(FAILED).ok().filter(|id| !id.is_empty());
    let text = |name: &str| std::env::var(name).ok().filter(|text| !text.is_empty());
    let (why, unit) = (text(WHY), text(UNIT));
    let from = std::env::var(FROM).ok().and_then(|json| serde_json::from_str(&json).ok());
    let held = std::env::var(HELD).is_ok_and(|value| value == "1");
    let shown = std::env::var(SHOWN).is_ok_and(|value| value == "1");
    // SAFETY: called at the start of `start`, before this process has started any thread.
    unsafe { for name in HAND_OVER_VARIABLES { std::env::remove_var(name); } }
    Ok(Received { stream, failed, why, unit, held, from, shown })
}

/// A copy of the socket on `fd` with close-on-exec set, on a descriptor above 2. Anything that is not a socket (a
/// terminal, a pipe, a file: the owner typed the key) is the error that says what the key is for.
pub(crate) fn dup_socket(fd: RawFd) -> Result<UnixStream, String> {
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
    trf("rustam {0} did not start — still on {1}", &[&id, &crate::ui::update::name(&rustam_proto::build::Build::own())])
}

/// The line the window shows once it has come up after a hand-over from the build `from`: newer, older, or the same or
/// not to be told apart (`Build::age`).
pub fn arrival_line(from: &rustam_proto::build::Build, own: &rustam_proto::build::Build) -> String {
    let label = crate::ui::update::name(own);
    match own.age(from) {
        Some(std::cmp::Ordering::Greater) => trf("Updated to rustam {0}", &[&label]),
        Some(std::cmp::Ordering::Less) => trf("Went back to rustam {0}", &[&label]),
        _ => trf("Restarted on rustam {0}", &[&label]),
    }
}

/// Makes this build the installed one, when it runs from the install (`versions/<id>/`): `current` names it, the links
/// and the desktop entry are true for it, the builds nothing uses are removed. The lock is taken (it waits for an
/// install that holds it). A build that runs from elsewhere has nothing to make true. `Err`: `switch` or `make_true` failed
/// (the build is not the installed one); a failing `collect` only prints a warning.
pub fn commit_layout() -> Result<(), String> {
    let dirs = match Dirs::from_env(&rustam_update::app::RUSTAM, &|name| std::env::var_os(name)) {
        Err(error) if error.kind() == io::ErrorKind::Unsupported => return Ok(()),
        dirs => dirs.map_err(|e| e.to_string())?,
    };
    let exe = std::env::current_exe().map_err(|e| format!("this program: {e}"))?;
    let Origin::Managed { id, .. } = layout::origin(&dirs, &exe) else { return Ok(()) };
    let lock = Lock::take(&dirs).map_err(|e| format!("the install lock: {e}"))?;
    layout::switch(&dirs, &lock, &id).map_err(|e| format!("making {id} current: {e}"))?;
    layout::make_true(&dirs, &lock).map_err(|e| format!("the links: {e}"))?;
    // A build that is current and true is installed; failing to remove the unused ones is a warning, not a failure of it.
    match layout::collect(&dirs, &lock) {
        // the plugin folders of the removed builds go with them
        Ok(removed) => if let Err(error) = rustam_client::plugin::forget(&removed) { eprintln!("rustam: install: {error}"); },
        Err(error) => eprintln!("rustam: install: removing unused builds: {error}"),
    }
    Ok(())
}

/// The work of the commit: what `C` or `F` waits for. It runs on a thread of its own.
type Commit = Box<dyn FnOnce() -> Result<(), String> + Send>;
/// Starts the guard of this build on trial when there is one to start (`start_guard`), after a commit that made the build
/// the installed one; returns this window's end of the guard's socket.
type Arm = Box<dyn FnOnce() -> Option<UnixStream> + Send>;

/// The guard of a build on trial as this window sees it: the one owner of "confirmed" is `Child` (on the window's
/// thread); the install thread hands it the guard's socket once the guard runs.
enum Guarding {
    /// No guard yet, and not confirmed.
    Unknown,
    /// The guard runs and waits for the window's word.
    Watching(UnixStream),
    /// Confirmed (or left cleanly): a guard that comes later is told so at once.
    Done,
}

/// Starts `rustam --guard <id> <unit>` of this build in a transient unit of its own, when this window runs from the
/// install as its current build and a previous build that can take the window over is there to go back to. The guard
/// gets the other end of the socket as its standard input (`crate::guard`). `None`: nothing to guard, or the guard could
/// not be started (said in the journal).
pub fn start_guard() -> Option<UnixStream> {
    let dirs = Dirs::from_env(&rustam_update::app::RUSTAM, &|name| std::env::var_os(name)).ok()?;
    let exe = std::env::current_exe().ok()?;
    let Origin::Managed { id, .. } = layout::origin(&dirs, &exe) else { return None };
    if layout::current(&dirs).as_deref() != Some(id.as_str()) { return None }
    let previous = layout::previous(&dirs)?;
    if !layout::comes_back(&dirs, &previous) {
        eprintln!("rustam: guard: the previous build {previous} cannot be started on a way back: this build is not guarded");
        return None;
    }
    let unit = own_unit().unwrap_or_default();
    let started = (|| -> Result<UnixStream, String> {
        let (ours, theirs) = UnixStream::pair().map_err(|e| format!("the socket pair: {e}"))?;
        let connection = window_unit::connect()?;
        let seconds = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let name = format!("rustam-guard-{seconds}-{}.service", std::process::id());
        window_unit::start(&connection, &name, &dirs.version(&id).join("rustam"), &["--guard", &id, &unit], &[], theirs.into())?;
        Ok(ours)
    })();
    started.inspect_err(|e| eprintln!("rustam: guard: could not be started: {e}")).ok()
}

/// The systemd unit this process runs in: the last part of its cgroup path, when it names a service.
fn own_unit() -> Option<String> {
    unit_of_cgroup(&std::fs::read_to_string("/proc/self/cgroup").ok()?)
}

fn unit_of_cgroup(text: &str) -> Option<String> {
    let path = text.lines().find_map(|line| line.strip_prefix("0::"))?;
    path.rsplit('/').find(|part| part.ends_with(".service")).map(str::to_owned)
}

/// One byte to the guard; a guard that is gone is no error.
fn tell_guard(stream: &UnixStream, byte: u8) { write_mark(stream, byte) }

/// The new window's side of the marks. It is told three facts, in any order, each when it becomes true: the first frame is
/// drawn and committed to the compositor (`frame_drawn`), the content says it is ready (`content_ready`), and the bus gave
/// this window the name (`name_acquired`). `R` is written once, when the first two hold; a window on the way back (the
/// build it replaced did not come up) needs no content (`ReadyOn`). The commit starts when `R` is written and the name is acquired, on a thread named `install`, and its outcome is
/// the last mark: `C` when the build is the installed one (or has nothing to install), `F` when it could not make itself
/// that (the old window waits for the mark or for the end of this process, and the window is up). A peer that is gone (the
/// old window died first) is not an error: the window goes on alone.
///
/// A build that made itself the installed one is on trial until it is confirmed: its guard (`crate::guard`, started by
/// the commit when there is a previous build to go back to) takes it back and starts the previous window if this process
/// ends before that. Confirmed = every session of the start's list is settled (`Content::settled`) and the user has done
/// something (a key, a click, the wheel) whose pass was drawn; or the window left through `leave` (Quit, the close
/// button, a signal, a hand-over). This struct is the one owner of that state; the guard only hears it.
pub struct Child {
    /// The window's end of the marks; the commit's thread holds it too. It closes with the process.
    stream: Option<Arc<UnixStream>>,
    /// The commit, until it starts. Only the window's thread takes it: either `advance` starts it, or `left` drops it and
    /// says `Q`; never both.
    commit: Option<Commit>,
    arm: Option<Arm>,
    /// The install thread, once the commit has started: its mark (`C` or `F`) is the outcome the old window waits for.
    install: Option<std::thread::JoinHandle<()>>,
    guard: Arc<Mutex<Guarding>>,
    frame: bool,
    content: bool,
    name: bool,
    ready_sent: bool,
    /// The old window reads `W` and `N` (`SHOWN`); only a build taking over writes them.
    tells: bool,
    shown_sent: bool,
    unready_sent: bool,
    /// What `R` waits for besides the first frame.
    ready_on: ReadyOn,
    acted: bool,
    settled: bool,
    confirmed: bool,
    /// The hand-over came to this window (`R` is written and the bus gave it the name: the old window has let go, and the
    /// commit has started) and the content has not been told yet (`take_arrived`).
    arrived: bool,
}

/// What `R` waits for besides the first frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadyOn {
    /// A build taking over: its content (one session attached).
    Content,
    /// The old build coming back, with nobody holding the name for it (the guard's way back): the name. A launch that
    /// took the free name meanwhile keeps its window, and this one never says it is ready.
    Name,
    /// The old build coming back, with the name held for it (`HELD`): nothing more; the name comes at `R`. It needs no
    /// content either: it ran a moment ago, and whatever is wrong with a session is not its fault.
    Frame,
}

impl Child {
    /// The window of `--take-over`: `commit_layout` is its commit, `start_guard` its guard (none on the way back: that
    /// build ran a moment ago).
    pub fn new(received: Received) -> Child {
        let ready_on = match (received.failed.is_some(), received.held) {
            (false, _) => ReadyOn::Content,
            (true, false) => ReadyOn::Name,
            (true, true) => ReadyOn::Frame,
        };
        let arm: Arm = if ready_on == ReadyOn::Content { Box::new(start_guard) } else { Box::new(|| None) };
        let child = Child::with_commit(received.stream, ready_on, commit_layout, arm);
        if received.shown { child.telling() } else { child }
    }

    /// The old window reads `W` and `N`: a build taking over writes them (a window of the way back says `R` at its first
    /// frame or with the name, and never waits for its content).
    fn telling(mut self) -> Child { self.tells = self.ready_on == ReadyOn::Content; self }

    fn with_commit(stream: UnixStream, ready_on: ReadyOn, commit: impl FnOnce() -> Result<(), String> + Send + 'static, arm: Arm) -> Child {
        Child {
            stream: Some(Arc::new(stream)), commit: Some(Box::new(commit)), arm: Some(arm), install: None,
            guard: Arc::new(Mutex::new(Guarding::Unknown)), frame: false, content: false, name: false, ready_sent: false,
            tells: false, shown_sent: false, unready_sent: false, ready_on,
            acted: false, settled: false, confirmed: false, arrived: false,
        }
    }

    /// Whether the hand-over has come to this window since the last call: true once, at the start of the commit. The line
    /// "Updated to rustam …" belongs to this moment, not to the first frame: a window that is shown and waits for its
    /// sessions may still be refused (critic 6, C1).
    pub fn take_arrived(&mut self) -> bool { std::mem::take(&mut self.arrived) }
    /// Whether the hand-over has come and `take_arrived` has not said it yet.
    pub fn arrival_untold(&self) -> bool { self.arrived }

    /// The user did something and its pass is drawn.
    pub fn acted(&mut self) { self.acted = true; self.check_confirmed(); }
    /// Every session of the start's list is settled.
    pub fn settled(&mut self) { self.settled = true; self.check_confirmed(); }
    fn check_confirmed(&mut self) { if self.acted && self.settled { self.confirm(); } }

    /// The build is proven: the guard (now or once it runs) is told and ends.
    fn confirm(&mut self) {
        if self.confirmed { return }
        self.confirmed = true;
        let Ok(mut slot) = self.guard.lock() else { return };
        if let Guarding::Watching(stream) = std::mem::replace(&mut *slot, Guarding::Done) { tell_guard(&stream, crate::guard::CONFIRMED); }
    }

    /// The window leaves through `leave` (Quit, the close button, a signal, a hand-over), and the build counts as confirmed
    /// (it ended by its own door). A window that said `R` and whose commit has not started tells the old window it was
    /// closed on purpose (`Q`: nothing is to be returned to), and the commit never starts. A commit that has started is
    /// let finish (the install thread is joined): its `C` or `F` is what the old window hears, never a `Q` after a
    /// completed install, and a guard it starts is told `K` at once.
    pub fn left(&mut self) {
        let unstarted = self.commit.take();
        if self.ready_sent && unstarted.is_some() && let Some(stream) = &self.stream { write_mark(stream, LEFT_MARK); }
        if let Some(install) = self.install.take() && install.join().is_err() { eprintln!("rustam: install: the thread panicked"); }
        self.confirm();
    }

    /// The first frame is drawn and committed to the compositor.
    pub fn frame_drawn(&mut self) { self.frame = true; self.advance(); }
    /// The content is ready (its sessions are attached).
    pub fn content_ready(&mut self) { self.content = true; self.advance(); }
    /// The bus gave this window the name.
    pub fn name_acquired(&mut self) { self.name = true; self.advance(); }
    /// Whether the window still has to ask its content (`R` is not written, and the content has not said it yet). A window
    /// on the way back never does.
    pub fn waits_for_content(&self) -> bool { self.ready_on == ReadyOn::Content && !self.content && !self.ready_sent }
    /// The content can never be ready: every session of the start's list answered and none could be attached, or the
    /// session bus could not be reached. An old window that reads it (`tells`) hears `N` once, and stops this window
    /// and brings its own build back at once; one that does not waits for its deadline, as before.
    pub fn never_ready(&mut self) {
        if !self.tells || self.ready_sent || self.unready_sent { return }
        self.unready_sent = true;
        if let Some(stream) = &self.stream { write_mark(stream, handover::UNREADY); }
    }

    fn advance(&mut self) {
        // The first frame is on the screen: the old window's clock stops here (`READY_DEADLINE`).
        if self.tells && self.frame && !self.shown_sent && !self.ready_sent {
            self.shown_sent = true;
            if let Some(stream) = &self.stream { write_mark(stream, handover::SHOWN); }
        }
        let besides = match self.ready_on { ReadyOn::Content => self.content, ReadyOn::Name => self.name, ReadyOn::Frame => true };
        if !self.ready_sent && self.frame && besides {
            self.ready_sent = true;
            if let Some(stream) = &self.stream { write_mark(stream, READY); }
        }
        if self.ready_sent && self.name && let Some(commit) = self.commit.take() {
            self.arrived = true;
            self.commit(commit);
        }
    }

    fn commit(&mut self, commit: Commit) {
        let Some(stream) = self.stream.clone() else { return };
        let theirs = stream.clone();
        let arm = self.arm.take();
        let slot = self.guard.clone();
        let job = move || {
            let installed = match commit() {
                Ok(()) => true,
                Err(error) => { eprintln!("rustam: install: {error}"); false }
            };
            // A guard, when there is one, is handed this end of the old window's stream and writes `C` itself
            // (`guard::hand`): the act that lets the old window go is the act that makes the guard the owner of a
            // failure. A window that dies before the hand is the old window's to bring back (no `C`), one that dies after
            // it the guard's; never both, and never neither.
            let guard = if installed { arm.and_then(|arm| arm()) } else { None };
            let guard = guard.and_then(|guard| match crate::guard::hand(&guard, &theirs) {
                Ok(()) => Some(guard),
                Err(error) => { eprintln!("rustam: guard: {error}: this build is not guarded"); None }
            });
            // With no guard the window lets the old one go itself (a second `C` after a guard's that died before it
            // answered is read by nobody: the old window leaves at the first).
            if guard.is_none() { write_mark(&theirs, if installed { COMMITTED } else { NOT_INSTALLED_MARK }); }
            let Some(guard) = guard else { return };
            #[cfg(debug_assertions)]
            if std::env::var_os("RUSTAM_TEST_CRASH_ON_TRIAL").is_some() {
                eprintln!("rustam: RUSTAM_TEST_CRASH_ON_TRIAL: this build ends itself now");
                std::process::abort();
            }
            let Ok(mut slot) = slot.lock() else { return };
            match &*slot {
                Guarding::Done => tell_guard(&guard, crate::guard::CONFIRMED),
                _ => *slot = Guarding::Watching(guard),
            }
        };
        // The window's loop does not wait for the thread; only a window that leaves does (`left`).
        match std::thread::Builder::new().name("install".into()).spawn(job) {
            Ok(install) => self.install = Some(install),
            Err(error) => {
                // The commit did not run: the build is not the installed one.
                eprintln!("rustam: install: {error}");
                write_mark(&stream, NOT_INSTALLED_MARK);
            }
        }
    }
}

/// How a window that took over leaves (`wl::window::leave`): before anything else, its child is told (`Child::left`),
/// so the guard hears `K` and the old window `Q` (or the commit's own mark) while the process is surely alive; then
/// `rest` (the content's close, the wait for the helpers, a hand-over) runs. A clean-up that takes longer than the stop
/// timeout of the window's unit, and is killed, is then never taken for a crash of the build on trial.
pub fn leaving<T>(child: Option<&mut Child>, rest: impl FnOnce() -> T) -> T {
    if let Some(child) = child { child.left(); }
    rest()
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
        let shown = || ("RUSTAM_TAKE_OVER_SHOWN".to_owned(), "1".to_owned());
        assert_eq!(extra_environment(Some("t0k".into()), None, false, true, &none), [("XDG_ACTIVATION_TOKEN".to_owned(), "t0k".to_owned()), shown()]);
        assert_eq!(extra_environment(None, Some("b-2"), false, true, &none), [("RUSTAM_TAKE_OVER_FAILED".to_owned(), "b-2".to_owned())], "the way back is not told SHOWN: its R is its first frame");
        assert_eq!(extra_environment(Some("t0k".into()), Some("b-2"), false, true, &none).len(), 2);
        assert_eq!(extra_environment(None, None, false, true, &none), [shown()]);
        assert_eq!(extra_environment(Some(String::new()), None, false, true, &none), [shown()], "an empty token is none");
    }

    /// Critic 6, A1: `SHOWN` went to every first start, the start of ebeb433 on `update --back` too; that build kept it and
    /// handed it to the next window it started, which wrote `W` to it (an unknown mark) and was recorded as failed.
    #[test]
    fn a_first_start_of_a_build_that_does_not_say_it_writes_w_is_not_told_shown() {
        let none = Story::default();
        assert_eq!(extra_environment(Some("t0k".into()), None, false, false, &none), [("XDG_ACTIVATION_TOKEN".to_owned(), "t0k".to_owned())]);
        assert!(extra_environment(None, None, false, false, &none).is_empty());
    }

    /// Each variable of a hand-over lives for one hand-over: the new window removes every one it can be given (`receive`),
    /// so none reaches a window it starts later (critic 6, A1: an older build that kept `SHOWN` handed it on).
    #[test]
    fn every_variable_a_hand_over_passes_is_one_the_new_window_removes() {
        let story = Story { target: "b-2".into(), unit: Some("u.service".into()), why: Some("why".into()) };
        let mut passed: Vec<String> = Vec::new();
        for (failed, held) in [(None, false), (Some("b-2"), false), (Some("b-2"), true)] {
            passed.extend(extra_environment(None, failed, held, true, &story).into_iter().map(|(name, _)| name));
        }
        passed.extend(from_variable(&rustam_proto::build::Build::own()).map(|(name, _)| name));
        passed.sort();
        passed.dedup();
        assert_eq!(passed.len(), HAND_OVER_VARIABLES.len(), "{passed:?}");
        for name in &passed { assert!(HAND_OVER_VARIABLES.contains(&name.as_str()), "{name} stays in the new window's environment"); }
    }

    #[test]
    fn a_way_back_with_the_name_held_for_it_is_told_so_and_a_first_start_never_is() {
        let none = Story::default();
        assert_eq!(extra_environment(None, Some("b-2"), true, true, &none), [
            ("RUSTAM_TAKE_OVER_FAILED".to_owned(), "b-2".to_owned()),
            ("RUSTAM_TAKE_OVER_HELD".to_owned(), "1".to_owned()),
        ]);
        assert!(extra_environment(None, None, true, true, &none).iter().all(|(name, _)| name != "RUSTAM_TAKE_OVER_HELD"), "the build taking over does not wait for the name before R anyway");
    }

    #[test]
    fn the_way_back_carries_why_and_the_unit_of_the_first_attempt_and_a_first_start_carries_neither() {
        let mut story = Story { target: "b-2".into(), ..Story::default() };
        story.unit = Some("app-rustam-1-2.service".into());
        for line in ["started app-rustam-1-2.service for /x/rustam", "app-rustam-1-2.service: ready after 5 ms", "b-2: exited before its window was ready", "returning to a-1", "b-2: a later line"] { story.said(line); }
        assert_eq!(story.why.as_deref(), Some("exited before its window was ready"), "the first line of the target is the reason");
        let back = extra_environment(None, Some("b-2"), false, true, &story);
        assert_eq!(back, [
            ("RUSTAM_TAKE_OVER_FAILED".to_owned(), "b-2".to_owned()),
            ("RUSTAM_TAKE_OVER_WHY".to_owned(), "exited before its window was ready".to_owned()),
            ("RUSTAM_TAKE_OVER_UNIT".to_owned(), "app-rustam-1-2.service".to_owned()),
        ]);
        assert!(extra_environment(Some("t".into()), None, false, true, &story).iter().all(|(name, _)| name == "XDG_ACTIVATION_TOKEN" || name == "RUSTAM_TAKE_OVER_SHOWN"), "a first start has no reason and no unit");
        let only_unit = Story { unit: Some("u.service".into()), ..Story::default() };
        assert_eq!(extra_environment(None, Some("b-2"), false, true, &only_unit).len(), 2, "what is not known is not passed");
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
    fn pair(commit: Result<(), String>) -> (Child, UnixStream, mpsc::Receiver<Option<String>>) { pair_on(ReadyOn::Content, commit) }
    fn pair_on(ready_on: ReadyOn, commit: Result<(), String>) -> (Child, UnixStream, mpsc::Receiver<Option<String>>) {
        let (ours, peer) = UnixStream::pair().unwrap();
        let (told, ran) = mpsc::channel();
        let child = Child::with_commit(ours, ready_on, move || { told.send(std::thread::current().name().map(str::to_owned)).unwrap(); commit }, Box::new(|| None));
        (child, peer, ran)
    }

    /// A child whose commit succeeds and whose guard is a stand-in (`guard::play`): what it hears comes on the receiver.
    fn guarded() -> (Child, UnixStream, mpsc::Receiver<u8>, mpsc::Receiver<()>) {
        let (ours, peer) = UnixStream::pair().unwrap();
        let (window_end, guard_end) = UnixStream::pair().unwrap();
        let (told, ran) = mpsc::channel();
        let child = Child::with_commit(ours, ReadyOn::Content, move || { told.send(()).unwrap(); Ok(()) }, Box::new(move || Some(window_end)));
        (child, peer, crate::guard::play(guard_end), ran)
    }

    /// The next byte the stand-in guard hears; a byte that never comes fails the test instead of hanging it.
    fn next(heard: &mpsc::Receiver<u8>) -> u8 { heard.recv_timeout(std::time::Duration::from_secs(20)).expect("the guard heard a byte") }

    fn up(child: &mut Child) { child.frame_drawn(); child.content_ready(); child.name_acquired(); }

    /// Critic 6, C1: "Restarted on rustam …" showed at the first frame, and stayed on a window that was shown, waited for
    /// its sessions and was then refused. The arrival is told once, when `R` is written and the name is this window's.
    #[test]
    fn the_arrival_is_told_once_when_the_window_is_ready_and_has_the_name_not_at_its_first_frame() {
        let (child, _peer, _ran) = pair(Ok(()));
        let mut child = child.telling();
        child.frame_drawn();
        assert!(!child.take_arrived(), "shown (W), not ready: the old window may still refuse it");
        child.content_ready();
        assert!(!child.take_arrived(), "ready (R), the old window still has the name");
        child.name_acquired();
        assert!(child.take_arrived());
        child.frame_drawn();
        assert!(!child.take_arrived(), "told once");
        child.left();
    }

    #[test]
    fn the_guard_is_armed_and_writes_c_itself_and_is_told_when_the_build_is_confirmed() {
        let (mut child, mut peer, heard, ran) = guarded();
        up(&mut child);
        ran.recv().unwrap();
        let mut mark = [0u8; 2];
        peer.read_exact(&mut mark).unwrap();
        assert_eq!(&mark, b"RC", "C, written by the guard once it has the stream");
        assert_eq!(next(&heard), crate::guard::ARM);
        // The install thread hands the guard over; then the two halves of "confirmed" come, in either order.
        while matches!(*child.guard.lock().unwrap(), Guarding::Unknown) { std::thread::yield_now(); }
        child.acted();
        assert!(heard.recv_timeout(std::time::Duration::from_millis(100)).is_err(), "used, but the sessions are not all settled yet");
        child.settled();
        assert_eq!(next(&heard), crate::guard::CONFIRMED);
        child.acted();
        child.left();
        drop(child);
        assert_eq!(heard.iter().collect::<Vec<u8>>(), Vec::<u8>::new(), "told once");
        assert!(available(&mut peer).is_empty(), "the old window heard one C");
    }

    #[test]
    fn a_window_that_dies_unconfirmed_leaves_the_guard_armed_with_no_word() {
        let (mut child, _peer, heard, ran) = guarded();
        up(&mut child);
        ran.recv().unwrap();
        while matches!(*child.guard.lock().unwrap(), Guarding::Unknown) { std::thread::yield_now(); }
        drop(child);
        assert_eq!(heard.iter().collect::<Vec<_>>(), [crate::guard::ARM], "the end of the stream after A: the guard takes the build back");
    }

    #[test]
    fn a_window_whose_guard_is_gone_lets_the_old_window_go_itself() {
        let (ours, mut peer) = UnixStream::pair().unwrap();
        let (window_end, guard_end) = UnixStream::pair().unwrap();
        drop(guard_end);
        let (told, ran) = mpsc::channel();
        let mut child = Child::with_commit(ours, ReadyOn::Content, move || { told.send(()).unwrap(); Ok(()) }, Box::new(move || Some(window_end)));
        up(&mut child);
        ran.recv().unwrap();
        child.left();
        drop(child);
        let mut got = Vec::new();
        peer.read_to_end(&mut got).unwrap();
        assert_eq!(got, b"RC", "the old window still hears C: from the window, with no guard behind it");
    }

    #[test]
    fn confirmed_before_the_guard_runs_is_told_to_it_at_once() {
        let (mut child, _peer, heard, _ran) = guarded();
        child.settled();
        child.acted();
        up(&mut child);
        assert_eq!([next(&heard), next(&heard)], [crate::guard::ARM, crate::guard::CONFIRMED]);
    }

    #[test]
    fn closing_between_ready_and_the_commit_says_q_and_after_it_nothing() {
        let (mut child, mut peer, _ran) = pair(Ok(()));
        child.frame_drawn();
        child.content_ready();
        child.left();
        assert_eq!(available(&mut peer), b"RQ", "closed on purpose: the old window starts nothing again");
        let (mut child, mut peer, ran) = pair(Ok(()));
        up(&mut child);
        ran.recv().unwrap();
        child.left();
        drop(child);
        let mut got = Vec::new();
        peer.read_to_end(&mut got).unwrap();
        assert_eq!(got, b"RC", "after the commit's mark nothing more");
        // A window that never said R says nothing either (the old window sees its end).
        let (mut child, mut peer, _ran) = pair(Ok(()));
        child.left();
        assert!(available(&mut peer).is_empty());
    }

    #[test]
    fn a_quit_right_after_the_commit_started_never_says_q_and_confirms_the_guard() {
        // The window leaves at once after the name came: the install thread may not have run its commit, started the
        // guard or written C yet. Whatever it had done, the old window hears C and nothing else (a Q there would undo
        // a completed install), and the guard hears A then K.
        for _ in 0..20 {
            let (mut child, mut peer, heard, ran) = guarded();
            up(&mut child);
            child.left();
            assert!(ran.try_recv().is_ok(), "the commit has run when `left` returns");
            drop(child);
            let mut marks = Vec::new();
            peer.read_to_end(&mut marks).unwrap();
            assert_eq!(marks, b"RC");
            assert_eq!(heard.iter().collect::<Vec<_>>(), [crate::guard::ARM, crate::guard::CONFIRMED]);
        }
    }

    #[test]
    fn a_window_that_leaves_confirms_its_build_before_any_clean_up() {
        let (mut child, _peer, heard, ran) = guarded();
        up(&mut child);
        ran.recv().unwrap();
        // What the clean-up hears at its start: the guard already has its K (a clean-up killed by the unit's stop
        // timeout is no crash of the build).
        let heard = leaving(Some(&mut child), || [next(&heard), next(&heard)]);
        assert_eq!(heard, [crate::guard::ARM, crate::guard::CONFIRMED]);
        assert_eq!(leaving(None, || 7), 7, "a window that did not take over just cleans up");
    }

    #[test]
    fn the_unit_is_read_from_the_cgroup() {
        assert_eq!(unit_of_cgroup("0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-rustam@1-2.service\n").as_deref(), Some("app-rustam@1-2.service"));
        assert_eq!(unit_of_cgroup("0::/user.slice/user@1000.service/app.slice/app-rustam@1-2.service/main\n").as_deref(), Some("app-rustam@1-2.service"));
        assert_eq!(unit_of_cgroup("0::/\n"), None);
        assert_eq!(unit_of_cgroup("12:pids:/x\n"), None);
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
    fn a_window_on_the_way_back_writes_ready_at_its_first_frame_with_the_name_and_never_asks_its_content() {
        let (mut child, mut peer, ran) = pair_on(ReadyOn::Name, Ok(()));
        assert!(!child.waits_for_content(), "the way back is never gated on sessions");
        assert!(available(&mut peer).is_empty());
        child.frame_drawn();
        assert!(available(&mut peer).is_empty(), "not before it has the name: a launch may have taken the free name");
        child.name_acquired();
        // `R` is written on this thread before the commit starts; `C` follows from the install thread at any moment, so
        // exactly one byte is read here (a read of whatever is there could hold both).
        let mut first = [0u8];
        peer.read_exact(&mut first).unwrap();
        assert_eq!(&first, b"R", "R at the first frame and the name, with no content ready");
        ran.recv().unwrap();
        drop(child);
        let mut rest = Vec::new();
        peer.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"C");
        // The name alone is not enough: without a frame nothing is written.
        let (mut child, mut peer, _ran) = pair_on(ReadyOn::Name, Ok(()));
        child.name_acquired();
        assert!(available(&mut peer).is_empty());
        // A first start still waits for its content.
        let (mut child, mut peer, _ran) = pair_on(ReadyOn::Content, Ok(()));
        child.frame_drawn();
        assert!(available(&mut peer).is_empty() && child.waits_for_content());
    }

    #[test]
    fn a_way_back_with_the_name_held_for_it_writes_ready_at_its_first_frame_and_commits_when_the_name_comes() {
        let (mut child, mut peer, ran) = pair_on(ReadyOn::Frame, Ok(()));
        assert!(!child.waits_for_content());
        child.frame_drawn();
        assert_eq!(available(&mut peer), b"R", "the name is let go to it at this mark: it cannot wait for the name first");
        assert!(ran.try_recv().is_err(), "no commit before the name");
        child.name_acquired();
        assert_eq!(ran.recv().unwrap().as_deref(), Some("install"));
        drop(child);
        let mut rest = Vec::new();
        peer.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"C");
        // Closed between its R and the name: Q, as any window that said R.
        let (mut child, mut peer, _ran) = pair_on(ReadyOn::Frame, Ok(()));
        child.frame_drawn();
        child.left();
        assert_eq!(available(&mut peer), b"RQ");
    }

    #[test]
    fn a_window_whose_old_window_reads_w_says_it_at_its_first_frame_and_n_when_no_session_can_be_attached() {
        // Shown, then ready.
        let (child, mut peer, _ran) = pair(Ok(()));
        let mut child = child.telling();
        child.frame_drawn();
        assert_eq!(available(&mut peer), b"W", "the old window's clock stops at the first frame");
        child.frame_drawn();
        assert!(available(&mut peer).is_empty(), "once");
        child.content_ready();
        assert_eq!(available(&mut peer), b"R");
        child.never_ready();
        assert!(available(&mut peer).is_empty(), "after R, never N");
        // Shown, then every session answered and none could be attached.
        let (child, mut peer, _ran) = pair(Ok(()));
        let mut child = child.telling();
        child.frame_drawn();
        child.never_ready();
        child.never_ready();
        assert_eq!(available(&mut peer), b"WN", "N once");
        // An old window of an older build does not read them: neither is written, R comes as before.
        let (mut child, mut peer, _ran) = pair(Ok(()));
        child.frame_drawn();
        child.never_ready();
        assert!(available(&mut peer).is_empty());
        child.content_ready();
        assert_eq!(available(&mut peer), b"R");
        // A window of the way back never writes them: its R is its first frame.
        let (child, mut peer, _ran) = pair_on(ReadyOn::Frame, Ok(()));
        let mut child = child.telling();
        child.frame_drawn();
        child.never_ready();
        assert_eq!(available(&mut peer), b"R");
    }

    #[test]
    fn a_build_that_dies_after_its_first_session_and_before_the_rest_is_the_guards_to_take_back() {
        // "Ready" needs one session; the build is confirmed only when every session of its list is settled and the user
        // acted. One that dies on its second session (after C, used or not) leaves the guard armed with no word: the
        // guard's `listen` reads that as a failure on trial and takes the build back (`crate::guard`, `handover::restore`).
        let (mut child, _peer, heard, ran) = guarded();
        up(&mut child);
        ran.recv().unwrap();
        while matches!(*child.guard.lock().unwrap(), Guarding::Unknown) { std::thread::yield_now(); }
        child.acted();
        drop(child);
        let heard: Vec<u8> = heard.iter().collect();
        assert_eq!(heard, [crate::guard::ARM]);
        let (mut window, guard) = UnixStream::pair().unwrap();
        window.write_all(&heard).unwrap();
        drop(window);
        assert_eq!(crate::guard::listen(&guard), crate::guard::Heard::Failed, "the guard takes it back");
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
