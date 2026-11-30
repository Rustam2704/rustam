//! `rustam-ctl update [--check] [--back [--from-launcher]]`: the command line of `rustam_update`. The library owns what is true (the feed,
//! the download, the install layout); this reads the arguments, takes the one-update-at-a-time lock and tells each step,
//! one line each. The functions below take everything that is outside the program (the folders, this program's own build
//! and origin, the check, the transport, the question to the window) as parameters, so a test passes fakes.

use crate::install::{self, Asker, Went};
use rustam_proto::build::Build;
use rustam_update::feed::{self, Check, Release, Transport};
use rustam_update::fetch::{self, Stage};
use rustam_update::layout::{self, Dirs, Lock, Origin, Package};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

/// Which of the things the command line asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `update`: check, download, install, make it the running build.
    Update,
    /// `update --check`: only say whether there is a newer build.
    Check,
    /// `update --back`: make the previous build the running one.
    Back,
    /// `update --back --from-launcher`: the launcher's action. The same as `Back`, and no terminal reads it: the outcome is
    /// posted as one desktop notification, and when no window was running the window of the build that is current starts.
    BackFromLauncher,
}

/// Exit code: the command cannot run here.
const NOT_HERE: i32 = 2;
/// Exit code: it failed.
const FAILED: i32 = 1;

/// What outside the program the update runs on.
pub struct Setup<'a> {
    pub dirs: &'a Dirs,
    /// `<XDG cache>/rustam/update`: the downloads and the update lock.
    pub cache: &'a Path,
    /// This program, as it names itself before a message.
    pub exe: &'a Path,
    pub own: &'a Build,
    pub origin: &'a Origin,
    /// Whether the progress may be one line rewritten in place.
    pub tty: bool,
}

/// `<XDG cache>/rustam/update`: `$XDG_CACHE_HOME` when it is absolute, else `$HOME/.cache`.
pub fn cache_dir(lookup: &dyn Fn(&str) -> Option<OsString>) -> Result<PathBuf, String> {
    let base = match lookup("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()) {
        Some(base) => base,
        None => lookup("HOME").map(PathBuf::from).filter(|p| p.is_absolute()).ok_or("update: neither XDG_CACHE_HOME nor HOME names a folder")?.join(".cache"),
    };
    Ok(base.join("rustam").join("update"))
}

fn tell(err: &mut impl Write, setup: &Setup<'_>, text: &str) {
    let _ = writeln!(err, "{}: update: {text}", setup.exe.display());
}

/// The one line `--check` (and the start of `update`) tells for a check, and the exit code it ends with when the
/// check is not `Available` (`None`: it is, and the caller goes on).
fn say_check(setup: &Setup<'_>, check: &Check, platform: &str, out: &mut impl Write, err: &mut impl Write) -> Option<i32> {
    let label = setup.own.label();
    match check {
        Check::Available(_) => None,
        Check::UpToDate => { let _ = writeln!(out, "rustam {label} is up to date"); Some(0) }
        Check::NoBuildForThisPlatform { version } => { let _ = writeln!(out, "rustam {version} has no build for this system ({platform})"); Some(0) }
        Check::Failed(why) => { tell(err, setup, &format!("cannot check for updates: {}", why.text())); Some(FAILED) }
    }
}

/// `update --check`: one line, for any build.
pub fn check_only(setup: &Setup<'_>, check: &Check, platform: &str, out: &mut impl Write, err: &mut impl Write) -> i32 {
    if let Some(code) = say_check(setup, check, platform, out, err) { return code }
    if let Check::Available(release) = check {
        let _ = writeln!(out, "rustam {} is available (this is {}): {}", release.version, setup.own.label(), release.notes_url);
    }
    0
}

/// The lock of the update while it is held. Let go by saying so and not by closing the file alone (see
/// `rustam_update::layout::Lock`: a program being started on another thread holds a copy of the descriptor for a moment).
struct OneAtATime(File);
impl Drop for OneAtATime {
    fn drop(&mut self) { let _ = self.0.unlock(); }
}

/// Takes the lock of the update: one at a time, `Ok(None)` when another holds it.
fn one_at_a_time(cache: &Path) -> Result<Option<OneAtATime>, String> {
    fs::create_dir_all(cache).map_err(|e| format!("{}: {e}", cache.display()))?;
    let path = cache.join("lock");
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(OneAtATime(file))),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => Err(format!("{}: locking: {e}", path.display())),
    }
}

/// The progress of a fetch on `out`: one line rewritten in place on a terminal, else a line per stage and per 10 %.
struct Progress<'a, W: Write> {
    out: &'a mut W,
    tty: bool,
    version: &'a str,
    /// A rewritten line is on screen and has no newline yet.
    open: bool,
    told: Option<u64>,
}

impl<W: Write> Progress<'_, W> {
    fn stage(&mut self, stage: Stage) {
        match stage {
            Stage::Downloading { done, total } => {
                let percent = done.saturating_mul(100).checked_div(total).map_or(100, |p| p.min(100));
                if self.tty {
                    let _ = write!(self.out, "\rDownloading {}… {percent} %", self.version);
                    let _ = self.out.flush();
                    self.open = true;
                } else if self.told != Some(percent / 10) {
                    self.told = Some(percent / 10);
                    let _ = writeln!(self.out, "Downloading {}… {percent} %", self.version);
                }
            }
            other => {
                if std::mem::take(&mut self.open) { let _ = writeln!(self.out); }
                let _ = writeln!(self.out, "{}", match other {
                    Stage::Checking => "Checking…",
                    Stage::Unpacking => "Unpacking…",
                    _ => "Installing…",
                });
            }
        }
    }
}

/// The label of the installed build `id`, or the id itself when its manifest does not read.
fn label_of(dirs: &Dirs, id: &str) -> String {
    Package::open(&dirs.version(id)).map(|p| p.build.label()).unwrap_or_else(|_| id.to_owned())
}

/// Makes `id` the running build, one line per step on `out`.
fn make_running(setup: &Setup<'_>, id: &str, asker: Option<Asker<'_>>, out: &mut impl Write, err: &mut impl Write) -> Result<Went, String> {
    Lock::take(setup.dirs).map_err(|e| e.to_string())
        .and_then(|lock| install::activate(setup.dirs, lock, id, &label_of(setup.dirs, id), asker, Vec::new(), out, err))
}

/// `make_running` for `update`: an error is told and is the exit code.
fn make_running_told(setup: &Setup<'_>, id: &str, asker: Option<Asker<'_>>, out: &mut impl Write, err: &mut impl Write) -> i32 {
    match make_running(setup, id, asker, out, err) {
        Ok(_) => 0,
        Err(why) => { tell(err, setup, &why); FAILED }
    }
}

/// `update`: the build must update itself, one update at a time; then check, fetch and make the new build the running one.
/// `check` is the question to the feed (a closure over the real network in the program), `transport` the download.
#[allow(clippy::too_many_arguments)]
pub fn update(
    setup: &Setup<'_>,
    check: &dyn Fn() -> Check,
    transport: &dyn Transport,
    platform: &str,
    asker: Option<Asker<'_>>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let label = setup.own.label();
    let why = match setup.origin {
        Origin::Managed { release: true, .. } => None,
        Origin::Managed { release: false, .. } => Some("it is a developer build — install the new one with xtask".to_owned()),
        Origin::Outside => Some(format!("it does not run from {}", setup.dirs.versions().display())),
    };
    if let Some(why) = why {
        tell(err, setup, &format!("this rustam ({label}) was not installed from a release, so it does not update itself: {why}"));
        return NOT_HERE;
    }
    let _one = match one_at_a_time(setup.cache) {
        Ok(Some(file)) => file,
        Ok(None) => { tell(err, setup, "another update is running"); return FAILED }
        Err(why) => { tell(err, setup, &why); return FAILED }
    };
    let checked = check();
    if let Some(code) = say_check(setup, &checked, platform, out, err) { return code }
    let Check::Available(release) = checked else { return 0 };
    // the fetched build is held (`Fetched::hold`) until it is current or given up: through `activate`
    let fetched = match download(setup, transport, &release, out) {
        Ok(fetched) => fetched,
        Err(why) => { tell(err, setup, &why); return FAILED }
    };
    make_running_told(setup, &fetched.id, asker, out, err)
}

fn download(setup: &Setup<'_>, transport: &dyn Transport, release: &Release, out: &mut impl Write) -> Result<fetch::Fetched, String> {
    let mut progress = Progress { out, tty: setup.tty, version: &release.version, open: false, told: None };
    fetch::fetch(transport, release, setup.dirs, setup.cache, &mut |stage| progress.stage(stage)).map_err(|e| e.text())
}

/// How `update --back` ended, before it is told to anyone.
enum Back {
    /// The previous build is the running one now (`label`); `went` says how.
    Went { label: String, went: Went },
    /// No previous build: nothing was done.
    NoPrevious,
    /// Another update holds the lock, or the work failed: `why` is the reason.
    Failed(String),
}

/// `update --back` without telling: no network, no release guard.
fn go_back(setup: &Setup<'_>, asker: Option<Asker<'_>>, out: &mut impl Write, err: &mut impl Write) -> Back {
    let _one = match one_at_a_time(setup.cache) {
        Ok(Some(file)) => file,
        Ok(None) => return Back::Failed("another update is running".into()),
        Err(why) => return Back::Failed(why),
    };
    let Some(previous) = layout::previous(setup.dirs) else { return Back::NoPrevious };
    let label = label_of(setup.dirs, &previous);
    match make_running(setup, &previous, asker, out, err) {
        Ok(went) => Back::Went { label, went },
        Err(why) => Back::Failed(why),
    }
}

/// What the terminal gets of a `Back` that did not work: the line on `err` and the exit code.
fn tell_back(back: &Back, setup: &Setup<'_>, err: &mut impl Write) -> i32 {
    match back {
        Back::Went { .. } => 0,
        Back::NoPrevious => { let _ = writeln!(err, "{}: update: there is no previous build to go back to", setup.exe.display()); FAILED }
        Back::Failed(why) => { tell(err, setup, why); FAILED }
    }
}

/// `update --back`: the previous build becomes the running one (the hand-over swaps the two). No network, no release guard.
pub fn back(setup: &Setup<'_>, asker: Option<Asker<'_>>, out: &mut impl Write, err: &mut impl Write) -> i32 {
    let done = go_back(setup, asker, out, err);
    tell_back(&done, setup, err)
}

/// The launcher's action: `back`, and its outcome is also ONE desktop notification (`post(body)`, the line a terminal would
/// get). When no window was running (the switch was made without one) the program that is the installed build now is then
/// started in place of this one (`start(program)`; it returns only when it could not start, with the reason): the click ends
/// with rustam open on the previous build. An error starts nothing.
pub fn back_from_launcher(
    setup: &Setup<'_>,
    asker: Option<Asker<'_>>,
    post: &dyn Fn(&str) -> Result<(), String>,
    start: &dyn Fn(&Path) -> Result<(), String>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let done = go_back(setup, asker, out, err);
    let code = tell_back(&done, setup, err);
    let body = match &done {
        Back::Went { went: Went::Switched { note: Some(note), .. }, .. } => note.clone(),
        Back::Went { label, .. } => format!("Went back to rustam {label}"),
        Back::NoPrevious => "There is no previous build to go back to".to_owned(),
        Back::Failed(why) => why.clone(),
    };
    if let Err(why) = post(&body) { tell(err, setup, &format!("the notification was not posted: {why}")) }
    if let Back::Went { went: Went::Switched { no_window: true, .. }, .. } = done {
        let program = setup.dirs.bin.join("rustam");
        if let Err(why) = start(&program) {
            tell(err, setup, &format!("{}: not started: {why}", program.display()));
            return FAILED;
        }
    }
    code
}

/// One desktop notification (summary `rustam`, application name and icon `rustam`) through the session bus.
fn post_notification(body: &str) -> Result<(), String> {
    use std::collections::HashMap;
    use zbus::zvariant::Value;
    let connection = zbus::blocking::Connection::session().map_err(|e| e.to_string())?;
    let hints: HashMap<&str, Value<'_>> = HashMap::from([("desktop-entry", Value::from("rustam"))]);
    connection
        .call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &("rustam", 0u32, "rustam", "rustam", body, Vec::<&str>::new(), hints, -1i32),
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Replaces this program with `program`; returns only when it could not.
fn exec_program(program: &Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    Err(std::process::Command::new(program).exec().to_string())
}

/// The command as the program runs it: the real folders, the real network, the real window.
pub fn command(mode: Mode) -> Result<i32, String> {
    let lookup = |key: &str| env_var(key);
    let dirs = install::dirs_for(None, &lookup)?;
    let cache = cache_dir(&lookup)?;
    let exe = std::env::current_exe().map_err(|e| format!("update: the running program: {e}"))?;
    let (own, origin) = (Build::own(), layout::origin(&dirs, &exe));
    let stdout = std::io::stdout();
    let setup = Setup { dirs: &dirs, cache: &cache, exe: &exe, own: &own, origin: &origin, tty: stdout.is_terminal() };
    let (mut out, mut err) = (stdout.lock(), std::io::stderr());
    let asker: Option<Asker<'_>> = Some(&install::ask_window);
    let (address, keys, platform) = (feed::address(&lookup), feed::compiled_keys(), feed::platform());
    Ok(match mode {
        Mode::Back => back(&setup, asker, &mut out, &mut err),
        Mode::BackFromLauncher => back_from_launcher(&setup, asker, &post_notification, &exec_program, &mut out, &mut err),
        Mode::Check => check_only(&setup, &feed::check(&rustam_update::net::Net::new(), &address, &keys, &own, platform), platform, &mut out, &mut err),
        Mode::Update => {
            let net = rustam_update::net::Net::new();
            update(&setup, &|| feed::check(&net, &address, &keys, &own, platform), &net, platform, asker, &mut out, &mut err)
        }
    })
}

fn env_var(key: &str) -> Option<OsString> { std::env::var_os(key) }

#[cfg(test)]
mod tests {
    use super::*;
    use feed::{Artifact, Trouble, Why};
    use rustam_instance::Sent;
    use rustam_testdir::TestDir;
    use std::cell::RefCell;
    use std::io;
    use std::process::Command;

    const GOOD_CTL: &str = "#!/bin/sh\necho \"rustam-ctl 9.9.9\"\n";

    /// Serves one body.
    struct Memory(Vec<u8>);

    impl Transport for Memory {
        fn get(&self, _url: &str, _limit: u64, sink: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<(), Trouble> {
            for chunk in self.0.chunks(7000) { sink(chunk).map_err(|e| Trouble::Other(e.to_string()))? }
            Ok(())
        }
    }

    /// A transport that must not be used.
    struct Nothing;

    impl Transport for Nothing {
        fn get(&self, url: &str, _: u64, _: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<(), Trouble> { panic!("fetched {url}") }
    }

    fn build(version: &str, release: bool) -> Build { Build { version: version.into(), release, commit: None, commit_time: None, dirty: false } }

    /// A sealed package folder with the four programs (the script of `rustam-ctl` is `ctl`).
    fn package(parent: &Path, version: &str, release: bool, ctl: &str) -> Package {
        use std::os::unix::fs::PermissionsExt;
        let dir = parent.join(format!("src-{version}-{release}"));
        fs::create_dir_all(dir.join("share/applications")).unwrap();
        for name in layout::BINARIES {
            let script = if name == "rustam-ctl" { ctl.to_string() } else { format!("#!/bin/sh\nexit 0 # {name}\n") };
            fs::write(dir.join(name), script).unwrap();
            fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(dir.join("share/applications/rustam.desktop"), "[Desktop Entry]\n").unwrap();
        Package::seal(&dir, &build(version, release)).unwrap()
    }

    /// The release that offers `package`, and its archive made by the system's `tar` and `sha256sum`.
    fn release_of(package: &Package) -> (Release, Vec<u8>) {
        let archive = package.dir.with_extension("tar.gz");
        let mut names: Vec<String> = package.files.iter().map(|f| f.path.clone()).collect();
        names.push("BUILD.json".into());
        let status = Command::new("tar").arg("-czf").arg(&archive).arg("-C").arg(&package.dir).args(&names).status().unwrap();
        assert!(status.success());
        let body = fs::read(&archive).unwrap();
        let sum = Command::new("sha256sum").arg(&archive).output().unwrap();
        let sha256 = String::from_utf8(sum.stdout).unwrap().split_whitespace().next().unwrap().to_owned();
        let unpacked = names.iter().map(|n| fs::metadata(package.dir.join(n)).unwrap().len()).sum();
        let release = Release {
            version: package.build.version.clone(),
            date: "2026-12-01".into(),
            notes_url: "https://example.test/notes".into(),
            attaches_sessions_from: None,
            artifact: Artifact { url: "https://example.test/a.tar.gz".into(), size: body.len() as u64, sha256, unpacked },
        };
        (release, body)
    }

    /// An install with `old` (version 1.0.0, a release) as the running build; `exe` is its `rustam-ctl`.
    struct Stand {
        td: TestDir,
        dirs: Dirs,
        cache: PathBuf,
        exe: PathBuf,
        old: String,
        own: Build,
    }

    fn stand(name: &str) -> Stand {
        let td = TestDir::new("ctl-update", name);
        let dirs = Dirs::under(&td.join("prefix"));
        let old = package(&td, "1.0.0", true, GOOD_CTL);
        let lock = Lock::take(&dirs).unwrap();
        layout::add(&dirs, &lock, &old).unwrap();
        layout::switch(&dirs, &lock, &old.id).unwrap();
        drop(lock);
        let exe = dirs.version(&old.id).join("rustam-ctl");
        let cache = td.join("cache/rustam/update");
        Stand { td, dirs, cache, exe, old: old.id, own: build("1.0.0", true) }
    }

    impl Stand {
        fn setup<'a>(&'a self, origin: &'a Origin) -> Setup<'a> {
            Setup { dirs: &self.dirs, cache: &self.cache, exe: &self.exe, own: &self.own, origin, tty: false }
        }
        fn managed(&self, release: bool) -> Origin { Origin::Managed { id: self.old.clone(), release } }
        fn current(&self) -> Option<String> { layout::current(&self.dirs) }
    }

    /// What a run said: the exit code, stdout lines, stderr text.
    type Said = (i32, Vec<String>, String);

    fn said(code: i32, out: Vec<u8>, err: Vec<u8>) -> Said {
        (code, String::from_utf8(out).unwrap().lines().map(str::to_owned).collect(), String::from_utf8(err).unwrap())
    }

    fn run_update(stand: &Stand, origin: &Origin, check: &dyn Fn() -> Check, transport: &dyn Transport, sent: Result<Sent, String>) -> (Said, Vec<String>) {
        let calls = RefCell::new(Vec::new());
        let ask = |id: &str| { calls.borrow_mut().push(id.to_owned()); sent.clone() };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = update(&stand.setup(origin), check, transport, "test-linux", Some(&ask), &mut out, &mut err);
        (said(code, out, err), calls.into_inner())
    }

    fn run_back(stand: &Stand, sent: Result<Sent, String>) -> (Said, Vec<String>) {
        let calls = RefCell::new(Vec::new());
        let ask = |id: &str| { calls.borrow_mut().push(id.to_owned()); sent.clone() };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let origin = stand.managed(false);
        let code = back(&stand.setup(&origin), Some(&ask), &mut out, &mut err);
        (said(code, out, err), calls.into_inner())
    }

    fn never() -> Check { panic!("the feed was asked") }

    #[test]
    fn check_tells_one_line_for_each_answer() {
        let s = stand("check");
        let origin = Origin::Outside;
        let setup = s.setup(&origin);
        let exe = s.exe.display();
        let release = release_of(&package(&s.td, "2.0.0", true, GOOD_CTL)).0;
        let run = |check: Check| { let (mut out, mut err) = (Vec::new(), Vec::new()); let code = check_only(&setup, &check, "test-linux", &mut out, &mut err); said(code, out, err) };
        assert_eq!(run(Check::Available(release)), (0, vec!["rustam 2.0.0 is available (this is 1.0.0): https://example.test/notes".into()], String::new()));
        assert_eq!(run(Check::UpToDate), (0, vec!["rustam 1.0.0 is up to date".into()], String::new()));
        assert_eq!(run(Check::NoBuildForThisPlatform { version: "2.0.0".into() }), (0, vec!["rustam 2.0.0 has no build for this system (test-linux)".into()], String::new()));
        assert_eq!(run(Check::Failed(Why::Transport(Trouble::Refused(404)))), (1, vec![], format!("{exe}: update: cannot check for updates: GitHub answered 404\n")));
        // the real check of a build with no key
        let real = feed::check(&Memory(br#"{"manifest":"{}","signature":"x"}"#.to_vec()), "https://example.test/update.json", &[], &s.own, "test-linux");
        assert_eq!(real, Check::Failed(Why::NoKeys));
        let (code, _, text) = run(real);
        assert!(code == 1 && text.contains("has no release key"), "{text}");
    }

    #[test]
    fn a_build_that_does_not_update_itself_stops_before_the_feed_and_the_lock() {
        let s = stand("guard");
        let (a, calls) = run_update(&s, &Origin::Outside, &never, &Nothing, Ok(Sent::NoWindow));
        assert_eq!(a.0, 2);
        assert!(a.1.is_empty() && calls.is_empty());
        assert!(a.2.contains("this rustam (1.0.0) was not installed from a release, so it does not update itself: it does not run from "), "{}", a.2);
        assert!(a.2.contains(&s.dirs.versions().display().to_string()));
        let (b, _) = run_update(&s, &s.managed(false), &never, &Nothing, Ok(Sent::NoWindow));
        assert_eq!(b.0, 2);
        assert!(b.2.ends_with("it is a developer build — install the new one with xtask\n"), "{}", b.2);
        assert!(!s.cache.exists(), "the update lock is taken after the guard");
    }

    #[test]
    fn nothing_is_fetched_unless_a_newer_build_is_offered() {
        let s = stand("quiet");
        let origin = s.managed(true);
        let (a, calls) = run_update(&s, &origin, &|| Check::UpToDate, &Nothing, Ok(Sent::NoWindow));
        assert_eq!((a.0, a.1), (0, vec!["rustam 1.0.0 is up to date".to_string()]));
        assert!(calls.is_empty());
        let (b, _) = run_update(&s, &origin, &|| Check::Failed(Why::NoKeys), &Nothing, Ok(Sent::NoWindow));
        assert_eq!(b.0, 1);
        assert!(b.2.starts_with(&format!("{}: update: cannot check for updates: ", s.exe.display())), "{}", b.2);
        assert_eq!(s.current().as_deref(), Some(s.old.as_str()));
    }

    #[test]
    fn the_good_path_downloads_installs_and_hands_the_running_build_to_the_new_one() {
        let s = stand("good");
        let new = package(&s.td, "2.0.0", true, GOOD_CTL);
        let (release, body) = release_of(&new);
        let origin = s.managed(true);

        let (said, calls) = run_update(&s, &origin, &|| Check::Available(release.clone()), &Memory(body.clone()), Ok(Sent::NoWindow));
        assert_eq!(said.0, 0, "{}", said.2);
        assert_eq!(calls, vec![new.id.clone()]);
        let lines = said.1;
        let at = |text: &str| lines.iter().position(|l| l == text).unwrap_or_else(|| panic!("{text}: {lines:?}"));
        assert_eq!(lines[0], "Downloading 2.0.0… 0 %");
        assert!(at("Checking…") < at("Unpacking…") && at("Unpacking…") < at("Installing…"), "{lines:?}");
        assert!(at("Installing…") < at(&format!("rustam 2.0.0 is installed ({})", new.id)), "{lines:?}");
        assert_eq!(lines.last().unwrap(), &format!("the previous build is {}", s.old));
        assert_eq!(s.current().as_deref(), Some(new.id.as_str()));
        assert_eq!(layout::previous(&s.dirs).as_deref(), Some(s.old.as_str()));
        assert!(said.2.is_empty(), "{}", said.2);
    }

    #[test]
    fn progress_is_one_line_rewritten_on_a_terminal() {
        let mut out = Vec::new();
        let mut progress = Progress { out: &mut out, tty: true, version: "0.3.0", open: false, told: None };
        progress.stage(Stage::Downloading { done: 0, total: 200 });
        progress.stage(Stage::Downloading { done: 86, total: 200 });
        progress.stage(Stage::Checking);
        assert_eq!(String::from_utf8(out).unwrap(), "\rDownloading 0.3.0… 0 %\rDownloading 0.3.0… 43 %\nChecking…\n");
        let mut out = Vec::new();
        let mut progress = Progress { out: &mut out, tty: false, version: "0.3.0", open: false, told: None };
        for done in [0, 5, 19, 20, 100, 200] { progress.stage(Stage::Downloading { done, total: 200 }) }
        assert_eq!(String::from_utf8(out).unwrap(), "Downloading 0.3.0… 0 %\nDownloading 0.3.0… 10 %\nDownloading 0.3.0… 50 %\nDownloading 0.3.0… 100 %\n");
    }

    #[test]
    fn a_failed_fetch_leaves_the_running_build_and_asks_nobody() {
        let s = stand("broken");
        let (release, mut body) = release_of(&package(&s.td, "2.0.0", true, GOOD_CTL));
        body[20] ^= 0xff;
        let (said, calls) = run_update(&s, &s.managed(true), &|| Check::Available(release.clone()), &Memory(body), Ok(Sent::NoWindow));
        assert_eq!(said.0, 1);
        assert!(said.2.starts_with(&format!("{}: update: ", s.exe.display())) && said.2.contains("does not match"), "{}", said.2);
        assert!(calls.is_empty());
        assert_eq!(s.current().as_deref(), Some(s.old.as_str()));
        assert!(layout::previous(&s.dirs).is_none());
    }

    #[test]
    fn a_window_that_went_away_unanswered_is_an_error_of_the_update() {
        let s = stand("unconfirmed");
        let (release, body) = release_of(&package(&s.td, "2.0.0", true, GOOD_CTL));
        let (said, calls) = run_update(&s, &s.managed(true), &|| Check::Available(release.clone()), &Memory(body), Ok(Sent::Delivered));
        assert_eq!(said.0, 1);
        assert_eq!(calls.len(), 1);
        assert!(said.2.contains("the window went away before it answered"), "{}", said.2);
        assert_eq!(s.current().as_deref(), Some(s.old.as_str()));
    }

    #[test]
    fn one_update_at_a_time() {
        let s = stand("lock");
        fs::create_dir_all(&s.cache).unwrap();
        let other = File::create(s.cache.join("lock")).unwrap();
        other.lock().unwrap();
        let (said, _) = run_update(&s, &s.managed(true), &never, &Nothing, Ok(Sent::NoWindow));
        assert_eq!(said.0, 1);
        assert_eq!(said.2, format!("{}: update: another update is running\n", s.exe.display()));
        let (back, _) = run_back(&s, Ok(Sent::NoWindow));
        assert_eq!((back.0, back.2.contains("another update is running")), (1, true));
        drop(other);
        let (said, _) = run_update(&s, &s.managed(true), &|| Check::UpToDate, &Nothing, Ok(Sent::NoWindow));
        assert_eq!(said.0, 0);
    }

    #[test]
    fn back_makes_the_previous_build_the_running_one_and_swaps_the_two() {
        let s = stand("back");
        let (none, calls) = run_back(&s, Ok(Sent::NoWindow));
        assert_eq!(none.0, 1);
        assert_eq!(none.2, format!("{}: update: there is no previous build to go back to\n", s.exe.display()));
        assert!(calls.is_empty());

        let new = package(&s.td, "2.0.0", true, GOOD_CTL);
        let lock = Lock::take(&s.dirs).unwrap();
        layout::add(&s.dirs, &lock, &new).unwrap();
        layout::switch(&s.dirs, &lock, &new.id).unwrap();
        drop(lock);
        assert_eq!(layout::previous(&s.dirs).as_deref(), Some(s.old.as_str()));

        let (said, calls) = run_back(&s, Ok(Sent::NoWindow));
        assert_eq!(said.0, 0, "{}", said.2);
        assert_eq!(calls, vec![s.old.clone()]);
        assert_eq!(said.1.last().unwrap(), &format!("the previous build is {}", new.id));
        assert!(said.1.contains(&format!("rustam 1.0.0 is installed ({})", s.old)), "{:?}", said.1);
        assert_eq!(s.current().as_deref(), Some(s.old.as_str()));
        assert_eq!(layout::previous(&s.dirs).as_deref(), Some(new.id.as_str()));
    }

    /// `back_from_launcher`: what it said, what it posted, what it asked to start, and what the window was asked.
    fn run_launcher(stand: &Stand, sent: Result<Sent, String>, during: &dyn Fn()) -> (Said, Vec<String>, Vec<PathBuf>, Vec<String>) {
        let (asked, posted, started) = (RefCell::new(Vec::new()), RefCell::new(Vec::new()), RefCell::new(Vec::new()));
        let ask = |id: &str| { asked.borrow_mut().push(id.to_owned()); during(); sent.clone() };
        let post = |body: &str| { posted.borrow_mut().push(body.to_owned()); Ok(()) };
        let start = |program: &Path| { started.borrow_mut().push(program.to_path_buf()); Ok(()) };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let origin = stand.managed(false);
        let code = back_from_launcher(&stand.setup(&origin), Some(&ask), &post, &start, &mut out, &mut err);
        (said(code, out, err), posted.into_inner(), started.into_inner(), asked.into_inner())
    }

    /// The stand with a second build (2.0.0) installed and current, so that the first one is the previous.
    fn with_newer(s: &Stand) -> Package {
        let new = package(&s.td, "2.0.0", true, GOOD_CTL);
        let lock = Lock::take(&s.dirs).unwrap();
        layout::add(&s.dirs, &lock, &new).unwrap();
        layout::switch(&s.dirs, &lock, &new.id).unwrap();
        new
    }

    #[test]
    fn the_launchers_action_posts_one_notification_and_starts_the_window_only_when_there_was_none() {
        let s = stand("launcher");
        let rustam = s.dirs.bin.join("rustam");

        // no previous build: the notification, nothing started
        let (said, posted, started, asked) = run_launcher(&s, Ok(Sent::NoWindow), &|| {});
        assert_eq!(said.0, 1);
        assert_eq!(posted, vec!["There is no previous build to go back to".to_owned()]);
        assert!(started.is_empty() && asked.is_empty());
        assert_eq!(said.2, format!("{}: update: there is no previous build to go back to\n", s.exe.display()));

        let new = with_newer(&s);
        // a window that was running and handed over: the notification, nothing started
        let hand_over = { let (dirs, id) = (s.dirs.clone(), s.old.clone()); move || {
            let lock = Lock::try_take(&dirs).unwrap().expect("the lock is let go for the window");
            layout::switch(&dirs, &lock, &id).unwrap();
        } };
        let (said, posted, started, asked) = run_launcher(&s, Ok(Sent::Delivered), &hand_over);
        assert_eq!(said.0, 0, "{}", said.2);
        assert_eq!(posted, vec!["Went back to rustam 1.0.0".to_owned()]);
        assert!(started.is_empty());
        assert_eq!(asked, vec![s.old.clone()]);
        assert_eq!(s.current().as_deref(), Some(s.old.as_str()));

        // a busy window: the busy line is the notification, nothing started, the switch is made
        let busy = format!("{}a hand-over is under way", rustam_instance::BUSY);
        let (said, posted, started, _) = run_launcher(&s, Err(busy), &|| {});
        assert_eq!(said.0, 0, "{}", said.2);
        assert_eq!(posted, vec!["a hand-over is under way: the window was not restarted; it runs the new build after its next start".to_owned()]);
        assert!(started.is_empty());
        assert_eq!(s.current().as_deref(), Some(new.id.as_str()));

        // no window: switched, the notification, the start of <bin>/rustam asked
        let (said, posted, started, _) = run_launcher(&s, Ok(Sent::NoWindow), &|| {});
        assert_eq!(said.0, 0, "{}", said.2);
        assert_eq!(posted, vec!["Went back to rustam 1.0.0".to_owned()]);
        assert_eq!(started, vec![rustam]);
        assert_eq!(s.current().as_deref(), Some(s.old.as_str()));

        // a failure: its reason is the notification, nothing started
        let (said, posted, started, _) = run_launcher(&s, Err("the running window does not answer".into()), &|| {});
        assert_eq!(said.0, 1);
        assert_eq!(posted, vec!["the running window does not answer".to_owned()]);
        assert!(started.is_empty());
        assert_eq!(s.current().as_deref(), Some(s.old.as_str()));
    }

    #[test]
    fn the_launcher_goes_back_to_a_build_that_does_not_take_over_without_asking_the_window() {
        let s = stand("launcher-old");
        with_newer(&s);
        let manifest = s.dirs.version(&s.old).join("BUILD.json");
        let text = fs::read_to_string(&manifest).unwrap();
        fs::write(&manifest, text.replace("\"hand_over\": 1", "\"hand_over\": 0")).unwrap();
        let (said, posted, started, asked) = run_launcher(&s, Err("must not be asked".into()), &|| {});
        assert_eq!(said.0, 0, "{}", said.2);
        assert!(asked.is_empty() && started.is_empty());
        let line = "rustam 1.0.0 is older than restart-in-place: it is the installed build now and runs after the window's next start";
        assert_eq!(posted, vec![line.to_owned()]);
        assert_eq!(said.1.last().unwrap(), line);
        assert_eq!(s.current().as_deref(), Some(s.old.as_str()));
    }

    #[test]
    fn a_notification_that_cannot_be_posted_and_a_start_that_fails_are_told() {
        let s = stand("launcher-fail");
        with_newer(&s);
        let post = |_: &str| Err("no bus".to_owned());
        let start = |_: &Path| Err("no such file".to_owned());
        let ask = |_: &str| Ok(Sent::NoWindow);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let origin = s.managed(false);
        let code = back_from_launcher(&s.setup(&origin), Some(&ask), &post, &start, &mut out, &mut err);
        let err = String::from_utf8(err).unwrap();
        assert_eq!(code, 1);
        assert!(err.contains("the notification was not posted: no bus") && err.contains("not started: no such file"), "{err}");
    }

    #[test]
    fn the_cache_is_under_the_xdg_cache_home_or_home() {
        let env = |name: &str| match name { "XDG_CACHE_HOME" => Some("/c".into()), "HOME" => Some("/home/u".into()), _ => None };
        assert_eq!(cache_dir(&env).unwrap(), Path::new("/c/rustam/update"));
        let relative = |name: &str| match name { "XDG_CACHE_HOME" => Some("c".into()), "HOME" => Some("/home/u".into()), _ => None };
        assert_eq!(cache_dir(&relative).unwrap(), Path::new("/home/u/.cache/rustam/update"));
        assert!(cache_dir(&|_| None).is_err());
    }
}
