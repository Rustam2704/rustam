//! The update row of the account menu: finding out whether a newer release exists, downloading and installing it, and
//! restarting on it.
//!
//! Who owns what:
//! - everything about an update this window knows — what it is (a release of the install, a developer build of the
//!   install, or neither), the newest release the last check found, the progress of a download, the build that is ready,
//!   when the last check began — is `Update` (the field `Ui.update`), nobody else. `account.rs` draws the rows it says
//!   (`Update::rows`) and the dot on the avatar (`Update::dot`);
//! - what is outside the window is asked through `Hooks` (the feed and the download, the install's folders, a worker):
//!   the program's own are made by `Update::live`, a test gives its own, so nothing here reaches a network in a test;
//! - a check or a download runs on a thread that makes its own transport; what it says comes through a channel into
//!   `inbox` and is taken in `Ui::wake` (`Ui::take_update`), as the account's reading is. There is no timer: a check is
//!   begun by three events that happen anyway — the window starts, the account menu opens (the last began over an hour
//!   ago), the window comes to the front (the last began over a day ago). One check runs at a time;
//! - the hand-over itself is the window's (`Cx::hand_over`, `takeover.rs`): this file only asks for it, when the owner
//!   clicked "Restart on …" or when a build was installed, the owner has not touched the window since the click on
//!   "Update to …", it is the one in front and nothing in it is unsaved (`Ui::busy`);
//! - the build a download added to the install is held (`Hold`) by this window until it ends, so another install's
//!   clean-up leaves it alone.
use std::any::Any;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use calloop::LoopHandle;
use rustam_proto::build::Build;
use rustam_update::feed::{self, Check, Release};
use rustam_update::fetch::{self, FetchError, Stage};
use rustam_update::layout::{self, Dirs, Lock, Origin};
use rustam_update::net::Net;
use crate::app::{Cx, HandOverAsk};
use crate::wl::Win;
use crate::wl::input::InputEvent;
use super::Ui;
use super::account::{Act, Row, pipe};
use super::dialog::{Button, Dialog, DialogAct};
use super::toast::ToastButton;

/// A check is made at an opening of the menu when the last began more than this ago.
pub const MENU_AGE: Duration = Duration::from_secs(60 * 60);
/// A check is made when the window comes to the front and the last began more than this ago.
pub const FRONT_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// What this window is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Runs from `versions/<id>/` of the install and is a release: it checks and updates.
    Updating,
    /// Runs from `versions/<id>/` and is not a release: it only restarts on the installed build.
    Developer,
    /// Anything else (a build from `target/`, the sample, a test window): none of this.
    Outside,
}
/// The answer to "what am I": the mode and, for the two that run from the install, the id of the build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probe { pub mode: Mode, pub id: Option<String> }

/// A build that was added to the install, with what keeps it there until this window ends.
pub struct Built { pub id: String, keep: Box<dyn Any + Send> }
impl Built {
    pub fn new(id: String, keep: impl Any + Send) -> Self { Self { id, keep: Box::new(keep) } }
}

/// What the window needs to know of an installed build: the name a user reads and whether it can be handed the window
/// (`layout::takes_over`: a build made before the hand-over existed cannot).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Known { pub name: String, pub takes_over: bool }

/// The name of a build as a user reads it: a release by its version alone, a developer build by its full label.
pub fn name(build: &Build) -> String { if build.release { build.version.clone() } else { build.label() } }

/// How far a download is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step { Percent(u8), Installing }
fn step_of(stage: Stage) -> Step {
    match stage {
        Stage::Downloading { done, total } => Step::Percent((done.min(total) * 100).checked_div(total).unwrap_or(0) as u8),
        Stage::Checking | Stage::Unpacking | Stage::Adding => Step::Installing,
    }
}

/// What a worker says to the window.
pub enum Msg {
    Checked { manual: bool, check: Check },
    Step(Step),
    Fetched(Result<Built, FetchError>),
    Switched(Result<(), String>),
}
/// How a worker reaches the window (the channel of the loop; a test's own mailbox).
pub type Mail = Arc<dyn Fn(Msg) + Send + Sync>;
type Job = Box<dyn FnOnce() + Send>;
type FetchFn = dyn Fn(&Release, &mut dyn FnMut(Stage)) -> Result<Built, FetchError> + Send + Sync;
type SessionsFn = dyn Fn(&Ui) -> Vec<Option<Build>> + Send + Sync;
type SwitchFn = dyn Fn(&str) -> Result<(), String> + Send + Sync;

/// Everything the module asks of the outside, in one place.
#[derive(Clone)]
pub struct Hooks {
    /// What this window is, asked once at `attach`.
    pub probe: Arc<dyn Fn() -> Probe + Send + Sync>,
    /// The build the install names as the current one.
    pub current: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    /// One check, on a worker (it makes its own transport).
    pub check: Arc<dyn Fn() -> Check + Send + Sync>,
    /// One download and install, on a worker, with its progress.
    pub fetch: Arc<FetchFn>,
    /// The build the install keeps to go back to: its id and its label (the id again when its `BUILD.json` does not read).
    pub previous: Arc<dyn Fn() -> Option<(String, String)> + Send + Sync>,
    /// What the install says of the build `id`: its name and whether it can take the window over.
    pub known: Arc<dyn Fn(&str) -> Known + Send + Sync>,
    /// Makes a build the install's current one (under the install's lock), on a worker.
    pub switch: Arc<SwitchFn>,
    /// Starts a worker.
    pub spawn: Arc<dyn Fn(Job) + Send + Sync>,
    /// The builds that started the sessions this window is connected to now (`None`: a session from before builds were told).
    pub sessions: Arc<SessionsFn>,
    /// Whether a download of this release was cut and its part is kept (`fetch::paused`): the window goes on with it by
    /// itself.
    pub paused: Arc<dyn Fn(&Release) -> bool + Send + Sync>,
    /// The version of the build that closed unexpectedly on trial and was taken back (`layout::failed`).
    pub crashed: Arc<dyn Fn() -> Option<String> + Send + Sync>,
}

/// What the Settings page says of the build that runs, read when the page opens.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct About {
    /// `rustam <label of this build>`.
    pub own: String,
    /// How this build came to be where it is, and what updates it.
    pub line: String,
    /// The build "Go back" would restart on: its id and its label. Only a window that runs from the install has one.
    pub back: Option<(String, String)>,
    /// The label of the previous build when it is older than the hand-over: "Go back" cannot be offered for it.
    pub stale_back: Option<String>,
    /// How many running sessions were started by a build newer than the one "Go back" restarts on: that build may not
    /// show them (the question says so).
    pub back_newer: usize,
}

/// What the window knows of the newest release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Nothing known, or the last check said up to date.
    Idle,
    Available(Release),
    /// A newer version exists and has no build for this system.
    NoBuild(String),
    Downloading(Release, Step),
    /// The build is in the install; the window did not hand over on its own.
    Ready { id: String, version: String },
}

pub struct Update {
    hooks: Option<Hooks>,
    mode: Mode,
    own: Build,
    /// The build this window runs from (its folder under `versions/`).
    own_id: Option<String>,
    /// The install's current build as it was at the last opening of the menu.
    current: Option<String>,
    /// What the install said of `current` at the same opening (when it is not this window's own build).
    current_known: Option<Known>,
    inbox: Rc<RefCell<VecDeque<Msg>>>,
    mail: Option<Mail>,
    /// When the last check began; a check is under way while `checking`.
    began: Option<Instant>,
    checking: bool,
    /// Why the last check failed, until a check succeeds.
    failed: Option<String>,
    state: State,
    /// A key, a pointer button or the wheel reached the window since the click on "Update to …".
    touched: bool,
    /// The window is the one in front (the compositor's word, `Content::front`).
    in_front: bool,
    /// The percent of the download that was last told on the toast.
    told: u8,
    /// What keeps the builds this window added in the install.
    held: Vec<Box<dyn Any + Send>>,
    /// The version of the build that closed unexpectedly on trial (read at the start and at each opening of the menu): it
    /// is offered with that said, and lights no dot.
    crashed: Option<String>,
    /// The download under way goes on with one that was cut (the window had closed during it): it was not asked for in
    /// this window, so it never hands over by itself and tells no progress; it ends as "installed — restart to use it".
    resumed: bool,
}

impl Default for Update {
    /// A window that is nothing to the install: no rows, no checks.
    fn default() -> Self {
        Self { hooks: None, mode: Mode::Outside, own: Build::own(), own_id: None, current: None, current_known: None, inbox: Rc::default(), mail: None, began: None, checking: false, failed: None, state: State::Idle, touched: false, in_front: true, told: 0, held: Vec::new(), crashed: None, resumed: false }
    }
}

impl Update {
    /// A window with these hooks (a test's), as `own`.
    pub fn with(hooks: Hooks, own: Build) -> Self { Self { hooks: Some(hooks), own, ..Self::default() } }

    /// The program's own hooks: the install of the environment, the network, threads.
    pub fn live() -> Self {
        let lookup = |name: &str| std::env::var_os(name);
        let dirs = Dirs::from_env(&lookup).ok();
        // The one place of a download (`fetch::cache_dir`); without it nothing is fetched and the reason is told.
        let cache = fetch::cache_dir(&lookup).map_err(|e| e.to_string());
        let address = feed::address(&lookup);
        let no_install = || "the install's folders cannot be found".to_owned();
        let probe = {
            let dirs = dirs.clone();
            Arc::new(move || {
                let outside = Probe { mode: Mode::Outside, id: None };
                let (Some(dirs), Ok(exe)) = (&dirs, std::env::current_exe()) else { return outside };
                match layout::origin(dirs, &exe) {
                    Origin::Managed { id, release } => Probe { mode: if release { Mode::Updating } else { Mode::Developer }, id: Some(id) },
                    Origin::Outside => outside,
                }
            })
        };
        let current = { let dirs = dirs.clone(); Arc::new(move || dirs.as_ref().and_then(layout::current)) };
        let previous = { let dirs = dirs.clone(); Arc::new(move || {
            let dirs = dirs.as_ref()?;
            let id = layout::previous(dirs)?;
            // Two developer builds of one commit read the same (`0.1.0-dev (abc1234, …)`): the previous one is then told
            // by its own name, or "Go back to" would name the build that runs.
            let label = match layout::build_of(dirs, &id).map(|build| name(&build)) {
                Some(label) if label != name(&Build::own()) => label,
                _ => id.clone(),
            };
            Some((id, label))
        }) };
        let known = { let dirs = dirs.clone(); Arc::new(move |id: &str| {
            let title = dirs.as_ref().and_then(|dirs| layout::build_of(dirs, id)).map_or_else(|| id.to_owned(), |build| name(&build));
            Known { name: title, takes_over: dirs.as_ref().is_some_and(|dirs| layout::takes_over(dirs, id)) }
        }) };
        let check = Arc::new(move || {
            let net = Net::new();
            feed::check(&net, &address, &feed::compiled_keys(), &Build::own(), feed::platform())
        });
        let fetch = {
            let dirs = dirs.clone();
            Arc::new(move |release: &Release, progress: &mut dyn FnMut(Stage)| {
                let dirs = dirs.as_ref().ok_or_else(|| FetchError::Io(no_install()))?;
                let cache = cache.as_ref().map_err(|why| FetchError::Io(why.clone()))?;
                // one update at a time, the window's and the command line's alike
                let one = fetch::UpdateLock::acquire(cache)?;
                let fetched = fetch::fetch(&Net::new(), release, dirs, cache, &one, progress)?;
                Ok(Built::new(fetched.id, fetched.hold))
            })
        };
        let crashed = { let dirs = dirs.clone(); Arc::new(move || dirs.as_ref().and_then(layout::failed).map(|failed| failed.version)) };
        let switch = Arc::new(move |id: &str| {
            let dirs = dirs.as_ref().ok_or_else(no_install)?;
            let lock = Lock::take(dirs).map_err(|e| format!("the install lock: {e}"))?;
            layout::switch(dirs, &lock, id).map(|_| ()).map_err(|e| e.to_string())
        });
        let spawn = Arc::new(|job: Job| { std::thread::spawn(job); });
        let sessions = Arc::new(|ui: &Ui| {
            let Some(sessions) = ui.data.as_ref().and_then(|data| data.sessions()) else { return Vec::new() };
            sessions.live_ids().iter().filter_map(|id| sessions.get(id)).map(|info| info.build).collect()
        });
        let paused = { let cache = fetch::cache_dir(&lookup).ok(); Arc::new(move |release: &Release| cache.as_ref().is_some_and(|cache| fetch::paused(cache, release).is_some())) };
        Self::with(Hooks { probe, current, previous, known, check, fetch, switch, spawn, sessions, paused, crashed }, Build::own())
    }

    /// Joins the loop: what a worker says comes into the inbox and wakes the window; then `start`.
    pub fn attach(&mut self, handle: &LoopHandle<'static, Win>, now: Instant) {
        let Some(tx) = pipe(handle, self.inbox.clone(), "update") else { return };
        let tx = Mutex::new(tx);
        self.start(Arc::new(move |msg| { if let Ok(tx) = tx.lock() { let _ = tx.send(msg); } }), now);
    }
    /// The window has its way to hear a worker: it finds out what it is and, a release of the install, checks once.
    pub fn start(&mut self, mail: Mail, now: Instant) {
        self.mail = Some(mail);
        if let Some(hooks) = &self.hooks {
            let probe = (hooks.probe)();
            self.mode = probe.mode;
            self.own_id = probe.id;
            self.crashed = (hooks.crashed)();
        }
        if self.mode == Mode::Updating { self.begin_check(false, now); }
    }

    /// Whether `release` is the version that closed unexpectedly on trial.
    fn crashed(&self, release: &Release) -> bool { self.crashed.as_deref() == Some(release.version.as_str()) }

    /// The accent dot on the avatar: a newer release is known and not yet installed, or a restart on another build waits.
    /// The version that closed unexpectedly on trial does not light it: it is offered in the menu, not pressed on.
    pub fn dot(&self) -> bool {
        self.restart_target().is_some() || (self.mode == Mode::Updating && match &self.state {
            State::Available(release) => !self.crashed(release),
            State::Downloading(..) => true,
            _ => false,
        })
    }

    /// The menu opens: the install's current build is read again, and a check begins when the last is old enough.
    pub fn opened(&mut self, now: Instant) {
        if self.mode == Mode::Outside { return; }
        if let Some(hooks) = &self.hooks {
            self.current = (hooks.current)();
            self.current_known = self.current.as_deref().filter(|id| Some(*id) != self.own_id.as_deref()).map(|id| (hooks.known)(id));
            self.crashed = (hooks.crashed)();
        }
        if self.old(MENU_AGE, now) { self.begin_check(false, now); }
    }
    /// The compositor says whether the window is the one in front; coming to the front may begin a check.
    pub fn set_front(&mut self, front: bool, now: Instant) {
        self.in_front = front;
        if front { self.front(now); }
    }
    /// The window came to the front.
    pub fn front(&mut self, now: Instant) {
        if self.old(FRONT_AGE, now) { self.begin_check(false, now); }
    }
    fn old(&self, age: Duration, now: Instant) -> bool {
        self.mode == Mode::Updating && self.began.is_none_or(|began| now.saturating_duration_since(began) > age)
    }
    /// A check begins on a worker; false when none can (not a release of the install, one runs, a build is on its way).
    fn begin_check(&mut self, manual: bool, now: Instant) -> bool {
        let (Some(hooks), Some(mail)) = (self.hooks.clone(), self.mail.clone()) else { return false };
        if self.mode != Mode::Updating || self.checking || matches!(self.state, State::Downloading(..) | State::Ready { .. }) { return false; }
        self.checking = true;
        self.began = Some(now);
        (hooks.spawn.clone())(Box::new(move || { let check = (hooks.check)(); mail(Msg::Checked { manual, check }); }));
        true
    }
    /// A key, a pointer button or the wheel reached the window.
    pub fn input(&mut self, event: &InputEvent) {
        if matches!(event, InputEvent::Key { pressed: true, .. } | InputEvent::PointerButton { pressed: true, .. } | InputEvent::Wheel { .. }) { self.touched = true; }
    }

    /// What the Settings page shows of this window; read once, when the page opens.
    pub fn about(&self) -> About {
        let line = match (self.mode, self.own_id.as_deref()) {
            (Mode::Updating, _) => "Installed from a release; it updates itself from the account menu.".to_owned(),
            (Mode::Developer, id) => format!("A developer build installed by xtask ({}).", id.unwrap_or("unknown")),
            (Mode::Outside, _) => {
                let folder = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|p| p.display().to_string()));
                format!("Not installed: it runs from {}.", folder.as_deref().unwrap_or("an unknown folder"))
            }
        };
        let previous = if self.mode == Mode::Outside { None } else { self.hooks.as_ref().and_then(|hooks| (hooks.previous)().map(|(id, label)| (id.clone(), label, (hooks.known)(&id).takes_over))) };
        let (back, stale_back) = match previous {
            Some((id, label, true)) => (Some((id, label)), None),
            Some((_, label, false)) => (None, Some(label)),
            None => (None, None),
        };
        About { own: format!("rustam {}", name(&self.own)), line, back, stale_back, back_newer: 0 }
    }

    /// The build "Restart on …" would restart on: the one that is ready, or the install's current when it is not the
    /// build this window runs from and can take the window over.
    pub fn restart_target(&self) -> Option<String> {
        if self.mode == Mode::Outside { return None; }
        if let State::Ready { id, .. } = &self.state { return Some(id.clone()); }
        let current = self.current.as_ref()?;
        (Some(current) != self.own_id.as_ref() && self.current_known.as_ref().is_some_and(|known| known.takes_over)).then(|| current.clone())
    }

    /// Whether build `id` can be handed the window; true when the window cannot tell (no hooks).
    pub fn takes_over(&self, id: &str) -> bool { self.hooks.as_ref().is_none_or(|hooks| (hooks.known)(id).takes_over) }

    /// The update rows of the account menu, above "Settings…".
    pub fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        if let Some(id) = self.restart_target() {
            let title = match &self.state {
                State::Ready { version, .. } => version.clone(),
                _ => self.current_known.as_ref().map_or(id, |known| known.name.clone()),
            };
            rows.push(Row::new(format!("Restart on rustam {title}"), Act::Restart, "system-reboot-symbolic"));
        }
        if self.mode != Mode::Updating { return rows; }
        let update = |version: &str| Row::new(format!("Update to {version}"), Act::Update, "folder-download-symbolic");
        let notes = |version: &str| Row::new(format!("What's new in {version}"), Act::Notes, "help-about-symbolic").muted();
        match &self.state {
            State::Idle if self.checking => rows.push(Row::new("Checking for updates…", Act::Check, "view-refresh-symbolic").off(None)),
            State::Idle => {
                rows.push(match &self.failed {
                    Some(why) => Row { tip: Some(format!("The last check failed: {why}")), ..Row::new("Can't check for updates", Act::Check, "view-refresh-symbolic") },
                    None => Row::new("Check for updates", Act::Check, "view-refresh-symbolic"),
                });
            }
            State::Available(release) if self.crashed(release) => {
                let tip = format!("rustam {} closed unexpectedly after the last update, and rustam went back to {}. This tries it again.", release.version, name(&self.own));
                rows.push(Row { tip: Some(tip), ..Row::new(format!("Update to {} (failed last time)", release.version), Act::Update, "folder-download-symbolic") });
                rows.push(notes(&release.version));
            }
            State::Available(release) => { rows.push(update(&release.version)); rows.push(notes(&release.version)); }
            State::NoBuild(version) => rows.push(Row::new(format!("No build of {version} for this system"), Act::Update, "folder-download-symbolic").off(Some(format!("Platform: {}", feed::platform())))),
            State::Downloading(release, step) => {
                let label = match step { Step::Percent(n) => format!("Downloading {}… {n} %", release.version), Step::Installing => "Installing…".to_owned() };
                rows.push(Row::new(label, Act::Update, "folder-download-symbolic").off(None));
                rows.push(notes(&release.version));
            }
            State::Ready { .. } => {}
        }
        rows
    }
}

/// The three numbers of `A.B.C` (a version without a suffix); none for anything else.
fn numbers(version: &str) -> Option<[u64; 3]> {
    let mut parts = version.split('.').map(|part| part.parse::<u64>().ok());
    let found = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(found)
}

/// How many of these sessions were started by a build older than `from`: one from before builds were told is older than
/// anything. A build whose version cannot be read as three numbers is counted too (it cannot be shown to attach). A `from`
/// that is not three numbers counts none.
fn older_than(builds: &[Option<Build>], from: &str) -> usize {
    let Some(from) = numbers(from) else { return 0 };
    builds.iter().filter(|build| build.as_ref().and_then(|build| numbers(&build.version)).is_none_or(|version| version < from)).count()
}


/// How many of these sessions were started by a build newer than version `to` (both read as three numbers; a session
/// from before builds were told, or a version that does not read, is not counted).
fn newer_than(builds: &[Option<Build>], to: &str) -> usize {
    let Some(to) = numbers(to) else { return 0 };
    builds.iter().filter(|build| build.as_ref().and_then(|build| numbers(&build.version)).is_some_and(|version| version > to)).count()
}

impl Ui {
    /// What the Settings page says of the build, with the count of sessions the build of "Go back" may not show.
    pub(super) fn settings_about(&self) -> About {
        let mut about = self.update.about();
        if let (Some((id, _)), Some(hooks)) = (&about.back, &self.update.hooks) {
            about.back_newer = newer_than(&(hooks.sessions)(self), &(hooks.known)(id).name);
        }
        about
    }
    /// "Restart to update": the window hands over to the build, unless something in it would be lost.
    pub(super) fn update_restart(&mut self, cx: &mut Cx) {
        let Some(id) = self.update.restart_target() else { return };
        self.restart_on(id, cx);
    }
    /// The window hands over to build `id`, unless something in it would be lost (the one path of "Restart to update"
    /// and of "Go back" of the Settings page).
    pub(super) fn restart_on(&mut self, id: String, cx: &mut Cx) {
        if let Some(why) = self.busy() { self.toast(format!("Can't restart now: {why}"), cx); return; }
        cx.hand_over(HandOverAsk { id, answer: None, rest: Vec::new() });
    }
    /// "Check for updates": a check now, which answers with a toast.
    pub(super) fn update_check_now(&mut self, cx: &mut Cx) { self.update.begin_check(true, cx.now()); }
    /// "Update to <version>": when the release says it attaches only the sessions of newer builds and some running ones
    /// are older, the owner is asked once; otherwise (and at "Update now") the download starts.
    pub(super) fn update_download(&mut self, cx: &mut Cx) {
        let State::Available(release) = self.update.state.clone() else { return };
        let older = match (&release.attaches_sessions_from, &self.update.hooks) {
            (Some(from), Some(hooks)) => older_than(&(hooks.sessions)(self), from),
            _ => 0,
        };
        if older == 0 { self.update_download_now(cx); return; }
        let version = &release.version;
        let body = if older == 1 {
            format!("1 running session was started by an older rustam and will not be shown by {version} until it is ended and resumed. It keeps running.")
        } else {
            format!("{older} running sessions were started by an older rustam and will not be shown by {version} until they are ended and resumed. They keep running.")
        };
        let buttons = vec![
            Button { label: "Update now".into(), act: DialogAct::UpdateNow, danger: false },
            Button { label: "Later".into(), act: DialogAct::Close, danger: false },
        ];
        self.open_dialog(Dialog::alert(format!("Update to {version}?"), body, buttons), cx);
    }
    /// The download starts on a worker (the click on "Update to <version>", or "Update now" of its question).
    pub(super) fn update_download_now(&mut self, cx: &mut Cx) { self.begin_download(false, cx); }
    /// The download starts on a worker; `resumed`: it goes on with one that was cut, without being asked here (no toast of
    /// its progress, no hand-over by itself).
    fn begin_download(&mut self, resumed: bool, cx: &mut Cx) {
        let State::Available(release) = self.update.state.clone() else { return };
        let (Some(hooks), Some(mail)) = (self.update.hooks.clone(), self.update.mail.clone()) else { return };
        self.update.touched = false;
        self.update.told = 0;
        self.update.resumed = resumed;
        self.update.state = State::Downloading(release.clone(), Step::Percent(0));
        if !resumed { self.toast_step(format!("Downloading rustam {}\u{2026} 0 %", release.version), cx); }
        (hooks.spawn.clone())(Box::new(move || {
            let mut last = None;
            let progress = mail.clone();
            let built = (hooks.fetch)(&release, &mut |stage| {
                let step = step_of(stage);
                if last != Some(step) { last = Some(step); progress(Msg::Step(step)); }
            });
            mail(Msg::Fetched(built));
        }));
    }
    /// The toast of a window that came back because build `id` did not come up (`line` is what it says): its button
    /// "Details" opens the reason, the running build and where the failed build's output is (`takeover::failed_details`).
    pub fn toast_start_failed(&mut self, id: &str, line: String, why: Option<&str>, unit: Option<&str>, cx: &mut Cx) {
        let (title, body) = crate::takeover::failed_details(id, &name(&self.update.own), why, unit);
        let action = move |ui: &mut Ui, cx: &mut Cx| {
            let close = Button { label: "Close".into(), act: DialogAct::Close, danger: false };
            ui.open_dialog(Dialog::alert(title, body, vec![close]), cx);
        };
        self.toast_button_with(line, true, Some(ToastButton { label: "Details".into(), action: Box::new(action) }), cx);
    }
    /// "What's new in …": the page of the release notes opens in the browser.
    pub(super) fn update_notes(&mut self, cx: &mut Cx) {
        let url = match &self.update.state {
            State::Available(release) | State::Downloading(release, _) => release.notes_url.clone(),
            _ => return,
        };
        if !url.starts_with("https://") { self.toast_error("The release notes have no web address to open", cx); return; }
        let mut command = std::process::Command::new("xdg-open");
        command.arg(url);
        if let Err(error) = (self.link.hooks.spawn)(self.handle.as_ref(), command) { self.toast_error(format!("Could not open the release notes: {error}"), cx); }
    }

    /// What the workers said, taken in `wake`; true when the screen changes.
    pub(super) fn take_update(&mut self, cx: &mut Cx) -> bool {
        let mut changed = false;
        loop {
            let next = self.update.inbox.borrow_mut().pop_front();
            let Some(msg) = next else { break };
            changed |= self.update_message(msg, cx);
        }
        changed
    }
    /// One thing a worker said; true when the screen changes.
    pub(super) fn update_message(&mut self, msg: Msg, cx: &mut Cx) -> bool {
        match msg {
            Msg::Checked { manual, check } => {
                self.update.checking = false;
                let on_its_way = matches!(self.update.state, State::Downloading(..) | State::Ready { .. });
                let state = match check {
                    Check::Failed(why) => {
                        let text = why.text();
                        self.update.failed = Some(text.clone());
                        // A failure nobody asked about is not told (the row's tip keeps it).
                        if manual { self.toast_error(format!("Can't check for updates: {text}"), cx); }
                        return true;
                    }
                    Check::UpToDate => {
                        if manual { self.toast(format!("rustam {} is up to date", name(&self.update.own)), cx); }
                        State::Idle
                    }
                    Check::Available(release) => State::Available(release),
                    Check::NoBuildForThisPlatform { version } => State::NoBuild(version),
                };
                self.update.failed = None;
                if !on_its_way {
                    // A download of this release that was cut (the window closed during it) goes on by itself, where it stopped.
                    let paused = matches!(&state, State::Available(release) if self.update.hooks.as_ref().is_some_and(|hooks| (hooks.paused)(release)));
                    self.update.state = state;
                    if paused { self.begin_download(true, cx); }
                }
                true
            }
            Msg::Step(step) => {
                let State::Downloading(release, now) = &mut self.update.state else { return false };
                *now = step;
                let version = release.version.clone();
                // The toast says it at once and then once per 5 %, so each line is a real change.
                let line = match step {
                    _ if self.update.resumed => None,
                    Step::Percent(n) if n >= self.update.told.saturating_add(5) => { self.update.told = n; Some(format!("Downloading rustam {version}\u{2026} {n} %")) }
                    Step::Percent(_) => None,
                    Step::Installing => Some(format!("Installing rustam {version}\u{2026}")),
                };
                if let Some(line) = line { self.toast_step(line, cx); }
                true
            }
            Msg::Fetched(result) => {
                let State::Downloading(release, _) = self.update.state.clone() else { return false };
                let resumed = std::mem::take(&mut self.update.resumed);
                if !resumed { self.toast_progress_end(cx); }
                let built = match result {
                    Ok(built) => built,
                    // A download that went on by itself and broke again stays paused, untold: the row offers it, and the
                    // next start goes on with it.
                    Err(FetchError::Transport(_)) if resumed => { self.update.state = State::Available(release); return true; }
                    Err(error) => {
                        self.update.state = State::Available(release.clone());
                        self.toast_error(format!("Update to {} failed: {}", release.version, error.text()), cx);
                        return true;
                    }
                };
                let Built { id, keep } = built;
                self.update.held.push(keep);
                // Nothing reached the window since the click, it is the one in front and nothing in it is unsaved: it goes at
                // once. A download that went on by itself was not clicked in this window: it waits for "Restart now".
                let quiet = !resumed && !self.update.touched && self.update.in_front && self.busy().is_none();
                self.update.state = State::Ready { id: id.clone(), version: release.version.clone() };
                if quiet {
                    cx.hand_over(HandOverAsk { id, answer: None, rest: Vec::new() });
                    return true;
                }
                // The window stays: the build becomes the install's current one, so "Restart to update" is simply true.
                if let (Some(hooks), Some(mail)) = (self.update.hooks.clone(), self.update.mail.clone()) {
                    (hooks.spawn.clone())(Box::new(move || mail(Msg::Switched((hooks.switch)(&id)))));
                }
                let button = ToastButton { label: "Restart now".into(), action: Box::new(|ui, cx| ui.update_restart(cx)) };
                self.toast_button_with(format!("rustam {} is installed \u{2014} restart to use it", release.version), false, Some(button), cx);
                true
            }
            Msg::Switched(result) => {
                let State::Ready { version, .. } = &self.update.state else { return false };
                if let Err(why) = result { let text = format!("Could not make rustam {version} the installed build: {why}"); self.toast_error(text, cx); }
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use rustam_update::feed::{Artifact, Trouble, Why};
    use super::*;
    use super::super::model::Model;
    use super::super::toast::{ERROR, PLAIN, Toasts};
    use super::super::{ScriptAction, UiStats, account};
    use crate::app::{Content, Size};

    const START: Duration = Duration::from_secs(1);
    fn build(version: &str, release: bool) -> Build { Build { version: version.into(), release, commit: None, commit_time: None, dirty: false } }
    fn release(version: &str) -> Release {
        Release { version: version.into(), date: "2026-12-01".into(), notes_url: format!("https://example.test/{version}"), attaches_sessions_from: None, artifact: Artifact { url: "https://example.test/a.tar.gz".into(), size: 1, sha256: "0".into(), unpacked: 1 } }
    }
    /// What the hooks answer and what they were asked, shared with the test.
    #[derive(Default)]
    struct World { check: Option<Check>, fetch: Option<Result<(), FetchError>>, stages: Vec<Stage>, current: Option<String>, previous: Option<(String, String)>, switched: Vec<String>, switch_fails: bool, jobs: Vec<Job>, mailbox: VecDeque<Msg>, checks: usize, sessions: Vec<Option<Build>>, fetches: usize, known: HashMap<String, (String, bool)>, paused: bool, crashed: Option<String> }
    type Shared = Arc<Mutex<World>>;
    struct Rig { ui: Ui, cx: Cx, world: Shared, t0: Instant }
    fn mail_of(world: &Shared) -> Mail { let world = world.clone(); Arc::new(move |msg| world.lock().unwrap().mailbox.push_back(msg)) }
    fn hooks(world: &Shared, mode: Mode, own_id: &str) -> Hooks {
        let (w_check, w_fetch, w_switch, w_current, w_previous, w_spawn, w_sessions) = (world.clone(), world.clone(), world.clone(), world.clone(), world.clone(), world.clone(), world.clone());
        let (id, w_known) = (own_id.to_owned(), world.clone());
        Hooks {
            probe: Arc::new(move || Probe { mode, id: (mode != Mode::Outside).then(|| id.clone()) }),
            current: Arc::new(move || w_current.lock().unwrap().current.clone()),
            previous: Arc::new(move || w_previous.lock().unwrap().previous.clone()),
            check: Arc::new(move || { let mut w = w_check.lock().unwrap(); w.checks += 1; w.check.clone().expect("a check was not expected") }),
            fetch: Arc::new(move |release, progress| {
                let (stages, result) = { let mut w = w_fetch.lock().unwrap(); w.fetches += 1; (w.stages.clone(), w.fetch.clone().expect("a download was not expected")) };
                for stage in stages { progress(stage); }
                result.map(|()| Built::new(release.version.clone(), ()))
            }),
            known: Arc::new(move |id| match w_known.lock().unwrap().known.get(id) { Some((name, takes_over)) => Known { name: name.clone(), takes_over: *takes_over }, None => Known { name: id.to_owned(), takes_over: true } }),
            switch: Arc::new(move |id| { let mut w = w_switch.lock().unwrap(); w.switched.push(id.to_owned()); if w.switch_fails { Err("no lock".into()) } else { Ok(()) } }),
            spawn: Arc::new(move |job| w_spawn.lock().unwrap().jobs.push(job)),
            sessions: Arc::new(move |_| w_sessions.lock().unwrap().sessions.clone()),
            paused: { let w = world.clone(); Arc::new(move |_| w.lock().unwrap().paused) },
            crashed: { let w = world.clone(); Arc::new(move || w.lock().unwrap().crashed.clone()) },
        }
    }
    /// A window of this mode; the first check, when it makes one, has begun but not run.
    fn rig(mode: Mode, own_id: &str) -> Rig {
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        let world: Shared = Arc::default();
        let t0 = Instant::now();
        ui.update = Update::with(hooks(&world, mode, own_id), build("0.1.0", true));
        ui.update.start(mail_of(&world), t0);
        Rig { ui, cx, world, t0 }
    }
    #[test]
    fn about_says_the_build_and_how_it_got_there_and_offers_the_previous_build_to_a_window_of_the_install() {
        let label = |r: &Rig| r.ui.update.about();
        let r = rig(Mode::Updating, "aaa");
        r.world.lock().unwrap().previous = Some(("bbb".into(), "0.0.9 (1234567, 2026-10-01)".into()));
        let about = label(&r);
        assert_eq!(about.own, "rustam 0.1.0");
        assert_eq!(about.line, "Installed from a release; it updates itself from the account menu.");
        assert_eq!(about.back, Some(("bbb".to_owned(), "0.0.9 (1234567, 2026-10-01)".to_owned())));
        let r = rig(Mode::Developer, "aaa");
        r.world.lock().unwrap().previous = Some(("bbb".into(), "x".into()));
        assert_eq!(label(&r).line, "A developer build installed by xtask (aaa).");
        assert!(label(&r).back.is_some());
        let r = rig(Mode::Outside, "aaa");
        r.world.lock().unwrap().previous = Some(("bbb".into(), "x".into()));
        assert!(label(&r).line.starts_with("Not installed: it runs from "));
        assert_eq!(label(&r).back, None, "a build outside the install does not go back");
        let r = rig(Mode::Updating, "aaa");
        assert_eq!(label(&r).back, None, "no previous build");
    }
    impl Rig {
        /// The workers that were started run, in order, and what they said is taken by the window.
        fn settle(&mut self) {
            loop {
                let jobs = std::mem::take(&mut self.world.lock().unwrap().jobs);
                for job in jobs { job(); }
                self.take();
                if self.world.lock().unwrap().jobs.is_empty() { break; }
            }
        }
        fn take(&mut self) {
            loop {
                let msg = self.world.lock().unwrap().mailbox.pop_front();
                let Some(msg) = msg else { break };
                self.ui.update_message(msg, &mut self.cx);
            }
            self.ui.rebuild(&mut self.cx);
        }
        fn answer(&mut self, check: Check) { self.world.lock().unwrap().check = Some(check); self.settle(); }
        fn at(&self, after: Duration) -> Instant { self.t0 + after }
        fn labels(&self) -> Vec<(String, bool)> { self.ui.update.rows().into_iter().map(|row| (row.label, row.works)).collect() }
        fn open(&mut self, after: Duration) { self.ui.open_account_menu(self.at(after)); self.ui.rebuild(&mut self.cx); }
        fn item(&mut self, k: usize) { self.ui.run_script(ScriptAction::AccountItem(k), &mut self.cx); }
        fn toast(&self) -> Option<(String, bool)> { self.ui.toasts.current().map(|(t, e)| (t.to_owned(), e)) }
        fn state(&self) -> State { self.ui.update.state.clone() }
        fn checks(&self) -> usize { self.world.lock().unwrap().checks }
    }
    fn failed(why: Why) -> Check { Check::Failed(why) }
    fn offline() -> Why { Why::Transport(Trouble::Offline("no route".into())) }

    #[test]
    fn the_row_says_the_state_and_takes_the_click_only_when_it_can_act() {
        let mut r = rig(Mode::Updating, "a");
        assert_eq!(r.labels(), [("Checking for updates…".to_owned(), false)], "the check of the start runs");
        r.answer(Check::UpToDate);
        assert_eq!(r.labels(), [("Check for updates".to_owned(), true)]);
        r.ui.update.state = State::Available(release("0.2.0"));
        assert_eq!(r.labels(), [("Update to 0.2.0".to_owned(), true), ("What's new in 0.2.0".to_owned(), true)]);
        assert!(r.ui.update.rows()[1].muted && r.ui.update.dot());
        assert_eq!(r.ui.update.rows()[0].icon, "folder-download-symbolic");
        r.ui.update.state = State::Downloading(release("0.2.0"), Step::Percent(42));
        assert_eq!(r.labels(), [("Downloading 0.2.0… 42 %".to_owned(), false), ("What's new in 0.2.0".to_owned(), true)]);
        r.ui.update.state = State::Downloading(release("0.2.0"), Step::Installing);
        assert_eq!(r.labels()[0], ("Installing…".to_owned(), false));
        r.ui.update.state = State::NoBuild("0.3.0".into());
        assert_eq!(r.labels(), [("No build of 0.3.0 for this system".to_owned(), false)]);
        assert!(r.ui.update.rows()[0].tip.as_deref().unwrap().contains(feed::platform()), "the tooltip names the platform");
        assert!(!r.ui.update.dot());
        r.ui.update.state = State::Ready { id: "0.2.0".into(), version: "0.2.0".into() };
        assert_eq!(r.labels(), [("Restart on rustam 0.2.0".to_owned(), true)]);
        assert!(r.ui.update.dot(), "a restart that waits keeps the dot");
        // The progress changes the label as the worker says it.
        r.ui.update.state = State::Downloading(release("0.2.0"), Step::Percent(0));
        assert!(r.ui.update_message(Msg::Step(Step::Percent(7)), &mut r.cx));
        assert_eq!(r.labels()[0].0, "Downloading 0.2.0… 7 %");
        assert_eq!(step_of(Stage::Downloading { done: 5, total: 20 }), Step::Percent(25));
        assert_eq!(step_of(Stage::Downloading { done: 5, total: 0 }), Step::Percent(0));
        assert_eq!(step_of(Stage::Unpacking), Step::Installing);
        // A developer build and a window outside the install have no check row.
        assert!(rig(Mode::Developer, "a").labels().is_empty());
        let outside = rig(Mode::Outside, "");
        assert!(outside.labels().is_empty() && outside.checks() == 0 && outside.world.lock().unwrap().jobs.is_empty());
    }

    #[test]
    fn the_menu_keeps_its_height_and_its_indices_with_one_two_and_three_rows_above_settings() {
        for (count, state, current) in [(1, State::Idle, None), (2, State::Available(release("0.2.0")), None), (3, State::Available(release("0.2.0")), Some("b"))] {
            let mut r = rig(Mode::Updating, "a");
            r.answer(Check::UpToDate);
            r.world.lock().unwrap().current = current.map(str::to_owned);
            r.ui.update.state = state;
            r.open(START);
            let rows = r.ui.account_rows();
            assert_eq!(rows.len(), count + 1, "{rows:?}");
            assert_eq!(rows.last().map(|row| row.act), Some(account::Act::Settings), "Settings… is the last of them");
            let header = r.ui.header_items().len();
            assert_eq!(account::item_index(account::item_key(count), rows.len() + header), Some(count));
            assert_eq!(account::item_index(account::item_key(rows.len() + header), rows.len() + header), None);
            let menu = r.ui.laid.get(account::menu_key()).unwrap().rect;
            let last = r.ui.laid.get(account::item_key(rows.len() + header - 1)).unwrap().rect;
            let settings = r.ui.laid.get(account::item_key(count)).unwrap().rect;
            assert!(menu.y >= 0 && last.bottom() <= menu.bottom() && menu.bottom() <= r.ui.state.viewport.h, "{count}: {menu:?} {last:?}");
            assert!(settings.bottom() <= last.y, "Settings… above the header's items");
            for k in 0..rows.len() { assert!(r.ui.laid.get(account::item_key(k)).is_some(), "row {k} is laid out"); }
            r.item(count);
            assert!(!r.ui.account.open && r.ui.dialog.is_some(), "Settings… opens Settings ({count})");
        }
    }

    #[test]
    fn a_manual_check_answers_with_a_toast_and_an_automatic_one_keeps_quiet() {
        let mut r = rig(Mode::Updating, "a");
        r.answer(failed(offline()));
        assert!(r.toast().is_none(), "the start's check failed and nobody asked");
        let row = &r.ui.update.rows()[0];
        assert_eq!(row.label, "Can't check for updates");
        assert_eq!(row.tip.as_deref(), Some("The last check failed: No connection (no route)"));
        r.open(START);
        let k = 0;
        r.world.lock().unwrap().check = Some(Check::UpToDate);
        r.item(k);
        assert_eq!(r.labels()[0], ("Checking for updates…".to_owned(), false));
        r.item(k);
        assert!(r.world.lock().unwrap().jobs.len() == 1, "a running check is not clickable: one worker");
        r.settle();
        assert_eq!(r.toast(), Some(("rustam 0.1.0 is up to date".to_owned(), false)));
        assert!(r.ui.update.rows()[0].tip.is_none() && r.labels()[0].0 == "Check for updates", "a good check clears the failure");
        r.ui.toasts.dismiss(r.at(START));
        r.open(START);
        r.world.lock().unwrap().check = Some(failed(Why::BadSignature));
        r.item(0);
        r.settle();
        assert_eq!(r.toast(), Some(("Can't check for updates: The update list is not signed by a release key".to_owned(), true)));
        r.ui.toasts.dismiss(r.at(START));
        r.open(START);
        r.world.lock().unwrap().check = Some(Check::Available(release("0.2.0")));
        r.item(0);
        r.settle();
        assert!(r.toast().is_none(), "no toast when a release appears");
        assert_eq!(r.labels()[0].0, "Update to 0.2.0");
        assert!(r.ui.update.dot());
        r.ui.rebuild(&mut r.cx);
        let dot = r.ui.laid.get(account::dot_key()).expect("the dot is drawn").rect;
        let avatar = r.ui.laid.get(account::bar_key().child_text("badge")).expect("the avatar").rect;
        assert!(dot.x >= avatar.x && dot.right() <= avatar.right() && dot.y >= avatar.y && dot.bottom() <= avatar.bottom() && dot.x > avatar.x + avatar.w / 2 && dot.y < avatar.y + avatar.h / 2, "{dot:?} in the top right of {avatar:?}");
    }

    #[test]
    fn a_check_is_begun_by_the_start_the_menu_after_an_hour_and_the_front_after_a_day() {
        let mut r = rig(Mode::Updating, "a");
        r.answer(Check::UpToDate);
        assert_eq!(r.checks(), 1, "once at the start");
        r.open(MENU_AGE);
        assert_eq!(r.checks(), 1, "an hour is not over an hour");
        r.ui.close_chrome();
        r.open(MENU_AGE + START);
        r.settle();
        assert_eq!(r.checks(), 2, "the menu, an hour after the last began");
        r.ui.update.front(r.at(MENU_AGE + START + FRONT_AGE));
        r.settle();
        assert_eq!(r.checks(), 2, "a day after the last began is not over a day");
        r.ui.update.front(r.at(MENU_AGE + START + FRONT_AGE + START));
        r.settle();
        assert_eq!(r.checks(), 3, "the front, over a day after the last");
        r.ui.update.front(r.at(MENU_AGE + START + FRONT_AGE + START + Duration::from_secs(5)));
        assert!(r.world.lock().unwrap().jobs.is_empty());
        // One at a time.
        r.ui.update.front(r.at(Duration::from_secs(10 * 24 * 3600)));
        r.ui.update.front(r.at(Duration::from_secs(10 * 24 * 3600 + 1)));
        assert_eq!(r.world.lock().unwrap().jobs.len(), 1);
        // A developer build and a window outside never check.
        let mut developer = rig(Mode::Developer, "a");
        developer.ui.update.front(developer.at(FRONT_AGE * 3));
        developer.open(FRONT_AGE * 3);
        assert!(developer.world.lock().unwrap().jobs.is_empty());
    }

    fn available(r: &mut Rig) {
        r.answer(Check::Available(release("0.2.0")));
        r.world.lock().unwrap().stages = vec![Stage::Downloading { done: 1, total: 4 }, Stage::Downloading { done: 2, total: 4 }, Stage::Downloading { done: 3, total: 4 }, Stage::Checking, Stage::Unpacking, Stage::Adding];
    }

    #[test]
    fn a_download_with_no_input_hands_over_at_once() {
        let mut r = rig(Mode::Updating, "a");
        available(&mut r);
        r.world.lock().unwrap().fetch = Some(Ok(()));
        r.open(START);
        r.item(0);
        assert_eq!(r.labels()[0], ("Downloading 0.2.0… 0 %".to_owned(), false));
        let jobs = std::mem::take(&mut r.world.lock().unwrap().jobs);
        for job in jobs { job(); }
        let steps: Vec<_> = r.world.lock().unwrap().mailbox.iter().filter_map(|m| if let Msg::Step(s) = m { Some(*s) } else { None }).collect();
        assert_eq!(steps, [Step::Percent(25), Step::Percent(50), Step::Percent(75), Step::Installing], "a step is told once");
        r.take();
        assert_eq!(r.ui.update.held.len(), 1, "the build is held by this window");
        let ask = r.cx.take_hand_over().expect("the window hands over");
        assert_eq!(ask.id, "0.2.0");
        assert!(ask.answer.is_none() && ask.rest.is_empty() && r.toast().is_none());
        assert!(r.world.lock().unwrap().switched.is_empty(), "nothing is made current before the new build has the window");
    }

    #[test]
    fn go_back_counts_the_sessions_of_newer_builds() {
        let builds = [Some(build("0.3.0", true)), Some(build("0.2.0", true)), None, Some(build("x", false)), Some(build("0.2.1", true))];
        assert_eq!(newer_than(&builds, "0.2.0"), 2, "0.3.0 and 0.2.1; the same, an untold and an unreadable one are not");
        assert_eq!(newer_than(&builds, "0.3.0"), 0);
        assert_eq!(newer_than(&builds, "0.2.0-dev (abc)"), 0, "a label that does not read counts none");
        let mut r = rig(Mode::Updating, "a");
        { let mut w = r.world.lock().unwrap(); w.previous = Some(("old".into(), "0.1.0".into())); w.known.insert("old".into(), ("0.1.0".into(), true)); w.sessions = vec![Some(build("0.2.0", true))]; }
        r.open(START);
        assert_eq!(r.ui.settings_about().back_newer, 1);
    }

    #[test]
    fn a_cut_download_goes_on_by_itself_quietly_and_ends_offering_the_restart() {
        let mut r = rig(Mode::Updating, "a");
        { let mut w = r.world.lock().unwrap(); w.paused = true; w.fetch = Some(Ok(())); }
        // The check's answer is taken and every worker run to its end (`settle`).
        available(&mut r);
        assert_eq!(r.world.lock().unwrap().fetches, 1, "no click and no question: the cut download went on");
        assert!(r.cx.take_hand_over().is_none(), "it was not asked for in this window: no hand-over by itself");
        assert!(matches!(r.state(), State::Ready { .. }));
        assert!(r.toast().is_some_and(|(text, _)| text.contains("is installed")), "{:?}", r.toast());
        assert_eq!(r.world.lock().unwrap().switched, ["0.2.0".to_owned()], "made current, so the next start is it");
        // Broken again: it stays paused and untold.
        let mut r = rig(Mode::Updating, "a");
        { let mut w = r.world.lock().unwrap(); w.paused = true; w.fetch = Some(Err(FetchError::Transport(Trouble::Offline("cut".into())))); }
        available(&mut r);
        assert_eq!(r.world.lock().unwrap().fetches, 1);
        assert!(matches!(r.state(), State::Available(_)) && r.toast().is_none());
        // Not paused: nothing starts without the click.
        let mut r = rig(Mode::Updating, "a");
        available(&mut r);
        assert_eq!(r.world.lock().unwrap().fetches, 0);
    }

    #[test]
    fn the_version_that_closed_on_trial_is_offered_with_that_said_and_lights_no_dot() {
        let mut r = rig(Mode::Updating, "a");
        r.world.lock().unwrap().crashed = Some("0.2.0".into());
        r.open(START);
        available(&mut r);
        assert!(!r.ui.update.dot());
        assert_eq!(r.labels()[0], ("Update to 0.2.0 (failed last time)".to_owned(), true));
        r.world.lock().unwrap().crashed = Some("0.1.9".into());
        r.open(START);
        assert!(r.ui.update.dot());
        assert_eq!(r.labels()[0].0, "Update to 0.2.0");
    }

    #[test]
    fn a_download_after_input_or_while_busy_stays_and_offers_the_restart() {
        // A key pressed after the click.
        let mut r = rig(Mode::Updating, "a");
        available(&mut r);
        r.world.lock().unwrap().fetch = Some(Ok(()));
        r.open(START);
        r.item(0);
        r.ui.update.input(&InputEvent::Key { raw: 30, keysym: 0x61, unshifted: 0x61, base: 0x61, keypad: false, text: None, mods: Default::default(), pressed: true, repeat: false });
        r.settle();
        assert!(r.cx.take_hand_over().is_none());
        assert_eq!(r.toast(), Some(("rustam 0.2.0 is installed \u{2014} restart to use it".to_owned(), false)));
        assert_eq!(r.ui.toasts.button(), Some("Restart now"));
        assert_eq!(r.world.lock().unwrap().switched, ["0.2.0"], "the build is made current on a worker");
        assert_eq!(r.labels()[0], ("Restart on rustam 0.2.0".to_owned(), true));
        assert!(r.ui.toast_button(&mut r.cx), "the button of the toast");
        assert_eq!(r.cx.take_hand_over().map(|ask| ask.id), Some("0.2.0".to_owned()), "its action asks the hand-over");
        // A pointer button does the same; a release alone does not.
        let mut r = rig(Mode::Updating, "a");
        available(&mut r);
        r.world.lock().unwrap().fetch = Some(Ok(()));
        r.open(START);
        r.item(0);
        r.ui.update.input(&InputEvent::PointerButton { x: 1.0, y: 1.0, button: 0x110, pressed: false });
        r.settle();
        assert!(r.cx.take_hand_over().is_some(), "a release is no input of the owner's");
        let mut r = rig(Mode::Updating, "a");
        available(&mut r);
        r.world.lock().unwrap().fetch = Some(Ok(()));
        r.open(START);
        r.item(0);
        r.ui.update.input(&InputEvent::PointerButton { x: 1.0, y: 1.0, button: 0x110, pressed: true });
        r.settle();
        assert!(r.cx.take_hand_over().is_none() && r.labels()[0].0 == "Restart on rustam 0.2.0");
        // Busy: a dictation or typed text.
        let mut r = rig(Mode::Updating, "a");
        available(&mut r);
        r.world.lock().unwrap().fetch = Some(Ok(()));
        r.ui.batch = Some(super::super::header_menu::Batch::waiting());
        r.open(START);
        r.item(0);
        r.settle();
        assert!(r.cx.take_hand_over().is_none(), "busy: it stays");
        assert_eq!(r.toast(), Some(("rustam 0.2.0 is installed \u{2014} restart to use it".to_owned(), false)), "and says nothing it is not");
        // A switch that failed is said.
        let mut r = rig(Mode::Updating, "a");
        available(&mut r);
        r.world.lock().unwrap().fetch = Some(Ok(()));
        r.world.lock().unwrap().switch_fails = true;
        r.ui.batch = Some(super::super::header_menu::Batch::waiting());
        r.open(START);
        r.item(0);
        r.settle();
        r.ui.toasts.dismiss(r.at(START));
        assert!(r.toast().is_some_and(|(t, e)| e && t.contains("Could not make rustam 0.2.0 the installed build: no lock")));
        assert_eq!(r.labels()[0].0, "Restart on rustam 0.2.0", "the build is still the one to restart on");
    }

    #[test]
    fn a_failed_download_says_why_and_the_row_asks_again() {
        let mut r = rig(Mode::Updating, "a");
        available(&mut r);
        r.world.lock().unwrap().fetch = Some(Err(FetchError::WrongHash));
        r.open(START);
        r.item(0);
        r.settle();
        assert_eq!(r.toast(), Some(("Update to 0.2.0 failed: The download does not match its checksum in the update list".to_owned(), true)));
        assert_eq!(r.labels()[0], ("Update to 0.2.0".to_owned(), true));
        assert!(r.cx.take_hand_over().is_none() && r.state() == State::Available(release("0.2.0")));
    }

    #[test]
    fn restart_to_update_appears_when_the_install_names_another_build_and_asks_the_hand_over() {
        let mut r = rig(Mode::Updating, "a");
        r.answer(Check::UpToDate);
        r.world.lock().unwrap().current = Some("a".into());
        r.open(START);
        assert_eq!(r.labels(), [("Check for updates".to_owned(), true)], "the build is the current one");
        r.ui.close_chrome();
        r.world.lock().unwrap().current = Some("b".into());
        r.open(START);
        assert_eq!(r.labels()[0], ("Restart on rustam b".to_owned(), true), "read at the opening");
        r.item(0);
        assert_eq!(r.cx.take_hand_over().map(|ask| ask.id), Some("b".to_owned()));
        // Busy: the reason, no hand-over.
        r.ui.batch = Some(super::super::header_menu::Batch::waiting());
        r.open(START);
        r.item(0);
        assert!(r.cx.take_hand_over().is_none());
        assert_eq!(r.toast(), Some(("Can't restart now: summaries are being generated".to_owned(), false)));
        // A developer build has this row alone.
        let mut d = rig(Mode::Developer, "a");
        d.world.lock().unwrap().current = Some("b".into());
        d.open(START);
        assert_eq!(d.labels(), [("Restart on rustam b".to_owned(), true)]);
        // A window outside the install never has it.
        let mut o = rig(Mode::Outside, "");
        o.world.lock().unwrap().current = Some("b".into());
        o.open(START);
        assert!(o.labels().is_empty());
    }

    #[test]
    fn the_release_notes_open_in_the_browser_and_only_from_a_web_address() {
        let mut r = rig(Mode::Updating, "a");
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let log = seen.clone();
        r.ui.link.hooks.spawn = Box::new(move |_, command| { log.lock().unwrap().push(format!("{command:?}")); Ok(0) });
        r.ui.update.state = State::Available(release("0.2.0"));
        r.open(START);
        r.item(1);
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert!(seen.lock().unwrap()[0].contains("xdg-open") && seen.lock().unwrap()[0].contains("https://example.test/0.2.0"));
        let mut odd = release("0.3.0");
        odd.notes_url = "--help".into();
        r.ui.update.state = State::Available(odd);
        r.ui.update_notes(&mut r.cx);
        assert_eq!(seen.lock().unwrap().len(), 1, "not a web address: nothing is started");
        assert!(r.toast().is_some_and(|(_, error)| error));
    }

    fn asking(from: Option<&str>) -> Rig {
        let mut r = rig(Mode::Updating, "a");
        r.answer(Check::Available(Release { attaches_sessions_from: from.map(str::to_owned), ..release("0.2.0") }));
        r.world.lock().unwrap().fetch = Some(Ok(()));
        r.open(START);
        r
    }
    fn alert(r: &Rig) -> Option<(String, String, Vec<String>)> {
        match &r.ui.dialog { Some(Dialog::Alert { title, body, buttons, .. }) => Some((title.clone(), body.clone(), buttons.iter().map(|b| b.label.clone()).collect())), _ => None }
    }
    fn downloading(r: &Rig) -> bool { matches!(r.state(), State::Downloading(..)) && !r.world.lock().unwrap().jobs.is_empty() }

    #[test]
    fn the_numbers_of_a_version_and_the_sessions_older_than_it() {
        assert_eq!(numbers("0.2.10"), Some([0, 2, 10]));
        assert_eq!((numbers("0.2"), numbers("0.2.x"), numbers("1.2.3.4"), numbers("")), (None, None, None, None));
        let builds = [None, Some(build("0.1.9", true)), Some(build("0.2.0", true)), Some(build("0.10.0", true)), Some(build("", true))];
        assert_eq!(older_than(&builds, "0.2.0"), 3, "no build, a lower version and an unreadable one; equal and higher are not counted");
        assert_eq!(older_than(&builds, "x"), 0);
    }

    #[test]
    fn no_question_without_the_field_or_without_older_sessions_and_the_download_begins() {
        // No field: the sessions are not even looked at.
        let mut r = asking(None);
        r.world.lock().unwrap().sessions = vec![None, None];
        r.item(0);
        assert!(r.ui.dialog.is_none() && downloading(&r));
        // The field and no older session (equal and higher are not older).
        let mut r = asking(Some("0.2.0"));
        r.world.lock().unwrap().sessions = vec![Some(build("0.2.0", true)), Some(build("0.3.0", true))];
        r.item(0);
        assert!(r.ui.dialog.is_none() && downloading(&r));
        let mut r = asking(Some("0.2.0"));
        r.item(0);
        assert!(r.ui.dialog.is_none() && downloading(&r), "no sessions at all");
    }

    #[test]
    fn older_sessions_are_asked_about_once_and_update_now_starts_the_download_and_later_does_not() {
        let older = vec![None, Some(build("0.1.9", true)), Some(build("0.2.0", true)), Some(build("0.3.0", true))];
        let mut r = asking(Some("0.2.0"));
        r.world.lock().unwrap().sessions = older.clone();
        r.item(0);
        assert_eq!(alert(&r), Some((
            "Update to 0.2.0?".to_owned(),
            "2 running sessions were started by an older rustam and will not be shown by 0.2.0 until they are ended and resumed. They keep running.".to_owned(),
            vec!["Update now".to_owned(), "Later".to_owned()],
        )));
        assert!(r.world.lock().unwrap().jobs.is_empty() && r.state() == State::Available(Release { attaches_sessions_from: Some("0.2.0".into()), ..release("0.2.0") }), "nothing begins before the answer");
        assert!(r.ui.dialog_button(0, &mut r.cx));
        assert!(r.ui.dialog.is_none() && downloading(&r) && r.labels()[0].0.starts_with("Downloading 0.2.0"), "Update now: as the click did without the question");
        r.settle();
        assert_eq!(r.world.lock().unwrap().fetches, 1);
        // Later: nothing begins and the row stays.
        let mut r = asking(Some("0.2.0"));
        r.world.lock().unwrap().sessions = older;
        r.item(0);
        assert!(r.ui.dialog_button(1, &mut r.cx));
        assert!(r.ui.dialog.is_none() && r.world.lock().unwrap().jobs.is_empty());
        r.settle();
        assert_eq!((r.world.lock().unwrap().fetches, r.labels()[0].clone()), (0, ("Update to 0.2.0".to_owned(), true)));
        // One session is told in the singular.
        let mut r = asking(Some("0.2.0"));
        r.world.lock().unwrap().sessions = vec![None];
        r.item(0);
        assert_eq!(alert(&r).map(|a| a.1), Some("1 running session was started by an older rustam and will not be shown by 0.2.0 until it is ended and resumed. It keeps running.".to_owned()));
    }

    #[test]
    fn the_toast_of_the_way_back_has_details_that_open_the_reason_the_build_and_the_output() {
        let mut r = rig(Mode::Updating, "a");
        r.ui.toast_start_failed("b-2", "rustam b-2 did not start".into(), Some("exited before its window was ready"), Some("app-rustam-1-2.service"), &mut r.cx);
        assert_eq!(r.toast(), Some(("rustam b-2 did not start".to_owned(), true)));
        assert_eq!(r.ui.toasts.button(), Some("Details"));
        assert!(r.ui.toast_button(&mut r.cx));
        assert_eq!(alert(&r), Some((
            "rustam b-2 did not start".to_owned(),
            "Exited before its window was ready.\nStill running rustam 0.1.0.\nIts output: journalctl --user -u app-rustam-1-2.service".to_owned(),
            vec!["Close".to_owned()],
        )));
        assert!(r.ui.dialog_button(0, &mut r.cx) && r.ui.dialog.is_none());
        // No unit: two lines.
        let mut r = rig(Mode::Updating, "a");
        r.ui.toast_start_failed("b-2", "x".into(), Some("exited after taking over"), None, &mut r.cx);
        assert!(r.ui.toast_button(&mut r.cx));
        assert_eq!(alert(&r).map(|a| a.1), Some("Exited after taking over.\nStill running rustam 0.1.0.".to_owned()));
    }

    fn known(r: &Rig, id: &str, name: &str, takes_over: bool) { r.world.lock().unwrap().known.insert(id.into(), (name.into(), takes_over)); }
    const WHEEL: InputEvent = InputEvent::Wheel { x: 1.0, y: 1.0, horizontal_steps: 0.0, vertical_steps: 1.0, horizontal_pixels: 0.0, vertical_pixels: 0.0 };

    #[test]
    fn a_build_older_than_the_hand_over_gets_no_button_no_row_and_a_refusal() {
        // Settings, About: no way back for it, the line that says why takes its place.
        let r = rig(Mode::Updating, "a");
        r.world.lock().unwrap().previous = Some(("bbb".into(), "0.0.9".into()));
        known(&r, "bbb", "0.0.9", false);
        let about = r.ui.update.about();
        assert_eq!((about.back, about.stale_back), (None, Some("0.0.9".to_owned())));
        known(&r, "bbb", "0.0.9", true);
        let about = r.ui.update.about();
        assert_eq!((about.back, about.stale_back), (Some(("bbb".to_owned(), "0.0.9".to_owned())), None));
        // The row "Restart on …" and the dot are not for it either.
        let mut r = rig(Mode::Updating, "a");
        r.answer(Check::UpToDate);
        r.world.lock().unwrap().current = Some("old".into());
        known(&r, "old", "0.0.9", false);
        r.open(START);
        assert!(r.labels().iter().all(|(label, _)| !label.starts_with("Restart")) && !r.ui.update.dot());
        r.ui.close_chrome();
        known(&r, "old", "0.1.5", true);
        r.open(START);
        assert_eq!(r.labels()[0], ("Restart on rustam 0.1.5".to_owned(), true), "named by the target build");
        assert_eq!(r.ui.update.rows()[0].icon, "system-reboot-symbolic");
        assert!(r.ui.update.dot(), "a restart that waits keeps the dot");
        // A hand-over to it is refused like a build that is not installed.
        known(&r, "old", "0.0.9", false);
        assert_eq!(r.ui.can_take_over("old"), Err("build old cannot take the window over (it is older than the hand-over)".to_owned()));
        assert_eq!(r.ui.can_take_over("new"), Ok(()));
    }

    #[test]
    fn the_click_on_update_is_answered_by_a_toast_that_follows_the_download() {
        let mut r = rig(Mode::Updating, "a");
        available(&mut r);
        r.world.lock().unwrap().fetch = Some(Ok(()));
        r.open(START);
        r.item(0);
        assert_eq!(r.toast(), Some(("Downloading rustam 0.2.0\u{2026} 0 %".to_owned(), false)));
        // Told at most once per 5 %.
        for (percent, said) in [(3, "0 %"), (5, "5 %"), (9, "5 %"), (10, "10 %"), (14, "10 %")] {
            assert!(r.ui.update_message(Msg::Step(Step::Percent(percent)), &mut r.cx));
            assert_eq!(r.toast(), Some((format!("Downloading rustam 0.2.0\u{2026} {said}"), false)), "at {percent} %");
        }
        assert_eq!(r.labels()[0].0, "Downloading 0.2.0\u{2026} 14 %", "the row keeps its own label");
        r.ui.update_message(Msg::Step(Step::Installing), &mut r.cx);
        assert_eq!(r.toast(), Some(("Installing rustam 0.2.0\u{2026}".to_owned(), false)));
        assert_eq!(r.labels()[0].0, "Installing\u{2026}");
        // The run is over: its line goes with the hand-over.
        r.settle();
        assert!(r.cx.take_hand_over().is_some() && r.toast().is_none());
    }

    #[test]
    fn the_wheel_and_a_window_not_in_front_keep_the_window_and_a_quiet_one_in_front_goes() {
        let quiet = |touch: &dyn Fn(&mut Rig)| {
            let mut r = rig(Mode::Updating, "a");
            available(&mut r);
            r.world.lock().unwrap().fetch = Some(Ok(()));
            r.open(START);
            r.item(0);
            touch(&mut r);
            r.settle();
            r
        };
        let mut r = quiet(&|r| r.ui.update.input(&WHEEL));
        assert!(r.cx.take_hand_over().is_none() && r.labels()[0].0 == "Restart on rustam 0.2.0", "the wheel is the owner's");
        let mut r = quiet(&|r| Content::front(&mut r.ui, false));
        assert!(r.cx.take_hand_over().is_none() && !r.ui.update.in_front, "behind another window it stays");
        assert_eq!(r.toast(), Some(("rustam 0.2.0 is installed \u{2014} restart to use it".to_owned(), false)));
        assert_eq!(r.ui.toasts.button(), Some("Restart now"));
        assert!(r.ui.update.dot());
        let mut r = quiet(&|r| { Content::front(&mut r.ui, false); Content::front(&mut r.ui, true); });
        assert!(r.cx.take_hand_over().is_some(), "in front again and nothing touched");
    }

    #[test]
    fn a_failed_check_is_told_by_the_row_until_a_check_succeeds() {
        let mut r = rig(Mode::Updating, "a");
        r.answer(failed(offline()));
        assert_eq!(r.labels()[0], ("Can't check for updates".to_owned(), true));
        assert_eq!(r.ui.update.rows()[0].tip.as_deref(), Some("The last check failed: No connection (no route)"));
        assert_eq!(r.ui.update.rows()[0].icon, "view-refresh-symbolic");
        r.open(START);
        r.world.lock().unwrap().check = Some(failed(Why::BadSignature));
        r.item(0);
        assert_eq!(r.labels()[0].0, "Checking for updates\u{2026}");
        r.settle();
        assert_eq!(r.labels()[0].0, "Can't check for updates", "a failed manual check leaves it too");
        assert!(r.toast().is_some_and(|(text, error)| error && text.starts_with("Can't check for updates: ")));
        r.ui.toasts.dismiss(r.at(START));
        r.open(START);
        r.world.lock().unwrap().check = Some(Check::UpToDate);
        r.item(0);
        r.settle();
        assert_eq!(r.labels()[0].0, "Check for updates");
    }

    #[test]
    fn a_release_is_named_by_its_version_and_a_developer_build_by_its_label_and_the_arrival_stays_8_s() {
        let released = Build { commit: Some("306a774abc".into()), commit_time: Some(1_764_460_800), ..build("0.2.1", true) };
        let developer = Build { release: false, ..released.clone() };
        assert_eq!(name(&released), "0.2.1");
        assert!(released.label().contains("306a774"), "the label has what the name leaves out");
        assert_eq!(name(&developer), developer.label());
        assert!(name(&developer).starts_with("0.2.1-dev (306a774"));
        let old = build("0.2.0", true);
        assert_eq!(crate::takeover::arrival_line(&old, &released), "Updated to rustam 0.2.1");
        assert_eq!(crate::takeover::arrival_line(&released, &old), "Went back to rustam 0.2.0");
        assert!(crate::takeover::arrival_line(&old, &developer).contains("rustam 0.2.1-dev (306a774"));
        let mut r = rig(Mode::Updating, "a");
        r.ui.update.own = released;
        assert_eq!(r.ui.update.about().own, "rustam 0.2.1");
        r.answer(Check::UpToDate);
        r.open(START);
        r.world.lock().unwrap().check = Some(Check::UpToDate);
        r.item(0);
        r.settle();
        assert_eq!(r.toast(), Some(("rustam 0.2.1 is up to date".to_owned(), false)));
        // The arrival toast stays as long as an error does.
        let t0 = Instant::now();
        let mut toasts = Toasts::default();
        toasts.push_long("Updated to rustam 0.2.1", t0);
        assert_eq!(toasts.due(), Some(t0 + ERROR));
        toasts.dismiss(t0);
        toasts.push("Plain", false, t0);
        assert_eq!(toasts.due(), Some(t0 + PLAIN));
        toasts.dismiss(t0);
        toasts.push_step("Downloading rustam 0.2.1\u{2026} 5 %", t0);
        assert_eq!(toasts.due(), Some(t0 + ERROR), "a step of a download stays through the gap to the next");
    }
}
