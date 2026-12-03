//! `rustam-ctl package` and `rustam-ctl install`: the command line of `rustam_update::layout`, which owns what is
//! installed. These two only read the arguments and tell what the library did, one line each.

use rustam_instance::{BUSY, Command, OLDER_BUILD, Request, Sent};
use rustam_proto::build::Build;
use rustam_update::command;
use rustam_update::layout::{self, Dirs, Lock, Package};
use std::io::Write;
use std::path::{Path, PathBuf};

/// `package DIR`: writes `BUILD.json` for the files in `DIR` as the build of this very program; prints the id.
/// A build that is sealed without its commit says so on stderr (`unordered`); it is still sealed: `xtask install` from
/// a tree without git (a source archive) makes such a build on purpose and says so itself.
pub fn package(dir: &Path, out: &mut impl Write) -> Result<(), String> {
    let build = Build::own();
    if let Some(warning) = unordered(&build) { eprintln!("{warning}"); }
    let package = Package::seal(&rustam_update::app::RUSTAM, dir, &build).map_err(|e| e.to_string())?;
    writeln!(out, "{}", package.id).map_err(|e| e.to_string())
}

/// The warning of a developer build that does not know its commit time (this program was built by a plain `cargo
/// build`, without the `RUSTAM_BUILD_COMMIT*` variables `xtask` gives): such a build is neither older nor newer than
/// another developer build of its version (`Build::age`). The commit is not taken from a git tree here: the tree at
/// packing time is not what the programs in the folder were built from, and `BUILD.json` must say the latter.
fn unordered(build: &Build) -> Option<String> {
    if build.release || build.commit_time.is_some() { return None }
    Some(format!(
        "rustam-ctl: warning: this rustam-ctl was built without RUSTAM_BUILD_COMMIT and RUSTAM_BUILD_COMMIT_TIME (a plain cargo build), so the package is \
         sealed as {} with no commit: no other developer build of {} counts as older or newer than it (a start never goes over to it as a \
         downloaded build, and its window says \"Restarted\", not \"Updated\"). `cargo run --release -p xtask -- install` builds with the commit.",
        build.label(), build.version,
    ))
}

/// The folders of the install: under `prefix` when one is given, else the user's own.
pub fn dirs_for(prefix: Option<&Path>, env: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> Result<Dirs, String> {
    match prefix {
        Some(prefix) => {
            let prefix = if prefix.is_absolute() { prefix.to_path_buf() } else { std::env::current_dir().map_err(|e| e.to_string())?.join(prefix) };
            Ok(Dirs::under(&rustam_update::app::RUSTAM, &prefix))
        }
        None => Dirs::from_env(&rustam_update::app::RUSTAM, env).map_err(|e| e.to_string()),
    }
}

/// The directory the running program is in, the package an `install` without a directory installs.
pub fn own_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().and_then(std::fs::canonicalize).map_err(|e| format!("the running program: {e}"))?;
    exe.parent().map(Path::to_path_buf).ok_or_else(|| format!("{}: no directory", exe.display()))
}

fn word(changed: bool, path: &Path) -> String {
    // a step that changed something and left nothing there removed it
    let gone = changed && std::fs::symlink_metadata(path).is_err();
    format!("{} {}", if gone { "removed" } else if changed { "installed" } else { "unchanged" }, path.display())
}

/// What `install` asks the running window to hand over to the build with this id, and what came of it (`rustam_instance::send`).
pub type Asker<'a> = &'a dyn Fn(&str) -> Result<Sent, String>;

/// The real question to the running window: `Command::HandOver(id)`, answered when the new window has the name or has not.
pub fn ask_window(id: &str) -> Result<Sent, String> {
    rustam_instance::send(None, &Request { commands: vec![Command::HandOver(id.to_owned())], activation_token: None })
}

/// The asker `install` is given: with a `--prefix` no window is asked, the folders are not the running window's.
pub fn asker_for<'a>(prefix: Option<&Path>, asker: Asker<'a>) -> Option<Asker<'a>> {
    prefix.is_none().then_some(asker)
}

/// The prefix of the answer of a window whose new build took the window but could not make itself the installed build
/// (the text of `NOT_INSTALLED` in `rustam`'s `takeover`; that crate is not a dependency of this one).
const NOT_INSTALLED: &str = "not installed: ";

/// What `install` says when the window was asked, the answer was `Delivered` and `current` did not come to name the new
/// build within `FOLLOW`.
const WENT_AWAY: &str = "the window went away before it answered, and the new build did not make itself the installed build — rustam --version tells which build is installed";

/// How long an install whose answer was lost waits for the new build to make itself current: the window's wait for the
/// new window's "ready" (`READY_DEADLINE` of `rustam`'s `takeover`, 10 s) and room for its commit, which takes the lock.
const FOLLOW: std::time::Duration = if cfg!(test) { std::time::Duration::from_millis(1500) } else { std::time::Duration::from_secs(15) };

/// Whether `current` names `id`, now or before `limit` has passed. A window killed in the middle of a hand-over gives no
/// answer, but the build it started goes on by itself: it takes the free name and makes itself current (`switch`
/// renames the link into the root). The root is watched (inotify) before `current` is read, so that rename cannot be
/// missed; each event of the root reads `current` again. No watch can be made: what `current` names now.
fn became_current(dirs: &Dirs, id: &str, limit: std::time::Duration) -> bool {
    let is_current = || layout::current(dirs).as_deref() == Some(id);
    // SAFETY: plain calls on a descriptor this function owns and closes (`OwnedFd`).
    let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
    if fd < 0 { return is_current() }
    let fd = unsafe { <std::os::fd::OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd) };
    let Ok(root) = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(dirs.root().as_os_str())) else { return is_current() };
    let raw = std::os::fd::AsRawFd::as_raw_fd(&fd);
    if unsafe { libc::inotify_add_watch(raw, root.as_ptr(), libc::IN_MOVED_TO | libc::IN_CREATE) } < 0 { return is_current() }
    let end = std::time::Instant::now() + limit;
    let mut buffer = [0u8; 4096];
    loop {
        if is_current() { return true }
        let left = end.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() { return false }
        let mut poll = libc::pollfd { fd: raw, events: libc::POLLIN, revents: 0 };
        let waited = unsafe { libc::poll(&mut poll, 1, left.as_millis().min(i32::MAX as u128) as i32) };
        if waited < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted { return is_current() }
        // The events are only a reason to look again: they are read off and dropped.
        while unsafe { libc::read(raw, buffer.as_mut_ptr().cast(), buffer.len()) } > 0 {}
    }
}

/// What `install` does after it asked the window.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    /// Nobody to hand over (no window, or one that cannot): the installed build is switched here, with `note` told after.
    /// `no_window`: the question was answered "there is no window" (nothing runs that could show the build).
    Switch { note: Option<String>, no_window: bool },
    /// The window restarted on the new build.
    Restarted,
    /// Nothing was switched here; this is the error.
    Failed(String),
}

/// Pure: whether the window is asked at all. A build that does not take over (`layout::takes_over`: sealed before the hand-over
/// existed) is never handed the window: started with `--take-over` it would open as an ordinary launch and be stopped at
/// the deadline with no window on the screen. It is made the installed build here, the window is left as it is, and the line
/// says so. `Ok(())`: ask the window.
fn asks(takes_over: bool, label: &str) -> Result<(), Next> {
    if takes_over { return Ok(()) }
    Err(Next::Switch { note: Some(format!("rustam {label} is older than restart-in-place: it is the installed build now and runs after the window's next start")), no_window: false })
}

/// Pure: the answer of `send` and the build that is `current` after it (`None`: none) give what is done next. "Delivered"
/// alone is no proof (a window that died unanswered reads so too): the hand-over happened when `current` names `id`;
/// when it does not, the old window went away before it answered and that is all that is known. A busy window stays as
/// it is: `current` is switched here so the next start is the new build. A new build that has the window but could not
/// make itself the installed one is told as it is (`current` is the old build).
fn next(sent: Result<Sent, String>, current: Option<&str>, id: &str, label: &str) -> Next {
    match sent {
        Ok(Sent::NoWindow) => Next::Switch { note: None, no_window: true },
        Ok(Sent::Delivered) if current == Some(id) => Next::Restarted,
        Ok(Sent::Delivered) => Next::Failed(WENT_AWAY.to_owned()),
        Err(why) if why == OLDER_BUILD => Next::Switch { note: Some(format!("the running window cannot hand over (it is of an older build): restart it to use rustam {label}")), no_window: false },
        Err(why) if why.starts_with(BUSY) => Next::Switch { note: Some(format!("{}: the window was not restarted; it runs the new build after its next start", &why[BUSY.len()..])), no_window: false },
        Err(why) if why.starts_with(NOT_INSTALLED) => Next::Failed(why[NOT_INSTALLED.len()..].to_owned()),
        Err(why) => Next::Failed(why),
    }
}

/// The end of `activate` when the window restarted on the build: every line, and it is done.
fn restarted(label: &str, mut lines: Vec<String>, out: &mut impl Write) -> Result<Went, String> {
    lines.push(format!("the window restarted on rustam {label}"));
    for line in lines { writeln!(out, "{line}").map_err(|e| e.to_string())? }
    Ok(Went::HandedOver)
}

/// How `activate` made the build the running one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Went {
    /// The running window restarted on it.
    HandedOver,
    /// `current` was switched here. `note`: the line told after the others (the window was not restarted, and why);
    /// `no_window`: no window was running when it was asked.
    Switched { note: Option<String>, no_window: bool },
}

/// `install`: takes the lock, then opens the package, holds and adds it, and makes it the running build (`activate`). Every step but
/// the last is atomic in the library; a failure stops there and says so.
pub fn install(dirs: &Dirs, dir: &Path, asker: Option<Asker<'_>>, out: &mut impl Write, err: &mut impl Write) -> Result<(), String> {
    let say = |e: std::io::Error| e.to_string();
    let lock = Lock::take(dirs).map_err(say)?;
    // the hold is taken before the add and kept until the install has ended every way: another process's `collect`
    // leaves a build that is added and not yet current alone
    let placed = command::place(dirs, &lock, dir).map_err(say)?;
    let _hold = placed.hold;
    let lead = vec![word(placed.fresh, &placed.dir)];
    activate(dirs, lock, &placed.id, &placed.label, asker, lead, out, err).map(|_| ()).map_err(|why| format!("install: {why}"))
}

/// Makes the installed build `id` (named `label` for the user) the running one, and tells what was done: with an `asker`
/// (no `--prefix`) and an `id` that is not the current build yet, the running window is asked to hand over to it instead of
/// this switching `current` itself: the new window makes itself current when it has the window. The `lock` is let go for the
/// question (the new window takes it to switch). Without a window, or with one of an older build that does not know the
/// command, `current` is switched here, the rest made true and the builds nothing uses collected. A failed `collect` is a
/// warning: the switch itself is done.
///
/// The `lead` lines are told first, and every line only when the whole has worked (nothing is printed for an error).
#[allow(clippy::too_many_arguments)]
pub fn activate(
    dirs: &Dirs,
    lock: Lock,
    id: &str,
    label: &str,
    asker: Option<Asker<'_>>,
    lead: Vec<String>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<Went, String> {
    let say = |e: std::io::Error| e.to_string();
    let mut lines = lead;
    let (mut note, mut no_window) = (None, false);
    let mut lock = lock;
    if let Some(ask) = asker.filter(|_| layout::current(dirs).as_deref() != Some(id)) {
        // a build that does not take over is not asked: the lock is kept, nobody else needs it
        let decided = match asks(layout::takes_over(dirs, id), label) {
            Err(decided) => decided,
            Ok(()) => {
                drop(lock);
                let sent = ask(id);
                // "Delivered" with `current` not yet the build: the window may have gone away in the middle of the
                // hand-over, and the build it started comes up by itself; its commit is waited for, bounded.
                if sent == Ok(Sent::Delivered) { became_current(dirs, id, FOLLOW); }
                let decided = next(sent, layout::current(dirs).as_deref(), id, label);
                // the lock is taken again only to switch: the answers that end here leave it let go
                match decided {
                    Next::Restarted => return restarted(label, lines, out),
                    Next::Failed(why) => return Err(why),
                    switch @ Next::Switch { .. } => { lock = Lock::take(dirs).map_err(say)?; switch }
                }
            }
        };
        match decided {
            Next::Switch { note: told, no_window: none } => { note = told; no_window = none; }
            Next::Restarted => return restarted(label, lines, out),
            Next::Failed(why) => return Err(why),
        }
    }
    let current = command::make_current(dirs, &lock, id).map_err(say)?;
    for step in current.steps { lines.push(word(step.changed, &step.path)) }
    // the plugin folders of the removed builds go with them
    if let Err(e) = rustam_client::plugin::forget(&current.removed) { writeln!(err, "rustam-ctl: install: {e}").map_err(|e| e.to_string())?; }
    lines.extend(current.removed.into_iter().map(|id| format!("removed {id}")));
    if let Some(e) = current.not_collected { writeln!(err, "rustam-ctl: install: the install is done, but the builds nothing uses were not removed: {e}").map_err(|e| e.to_string())?; }
    lines.push(format!("rustam {label} is installed ({id})"));
    if let Some(from) = current.from.filter(|_| current.changed) { lines.push(format!("the previous build is {from}")) }
    lines.extend(note.clone());
    for line in lines { writeln!(out, "{line}").map_err(|e| e.to_string())? }
    Ok(Went::Switched { note, no_window })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustam_testdir::TestDir;
    use std::fs;

    /// A package folder with the four programs, a desktop entry and an icon; the bytes carry `seed`.
    fn files(parent: &Path, name: &str, seed: &str) -> PathBuf {
        let dir = parent.join(name);
        fs::create_dir_all(dir.join("share/applications")).unwrap();
        for &binary in rustam_update::app::RUSTAM.binaries { fs::write(dir.join(binary), format!("{seed}-{binary}")).unwrap() }
        fs::write(dir.join("share/applications/rustam.desktop"), format!("Exec=@BIN@/rustam # {seed}\n")).unwrap();
        dir
    }

    fn run(dirs: &Dirs, dir: &Path) -> (Result<(), String>, Vec<String>) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let result = install(dirs, dir, None, &mut out, &mut err);
        assert!(err.is_empty(), "{}", String::from_utf8_lossy(&err));
        (result, String::from_utf8(out).unwrap().lines().map(str::to_string).collect())
    }

    #[test]
    fn a_developer_build_without_its_commit_is_sealed_with_a_warning_that_says_why_it_is_unordered() {
        let build = |release: bool, commit_time: Option<u64>| Build { version: "0.3.1".into(), release, commit: commit_time.map(|_| "abc".into()), commit_time, dirty: false };
        let warning = unordered(&build(false, None)).expect("a plain cargo build is told");
        assert!(warning.contains("RUSTAM_BUILD_COMMIT") && warning.contains("xtask") && warning.contains("0.3.1"), "{warning}");
        assert_eq!(unordered(&build(false, Some(1_795_953_600))), None, "a build that knows its commit");
        assert_eq!(unordered(&build(true, None)), None, "a release is ordered by its version");
    }

    #[test]
    fn package_prints_the_id_and_install_tells_each_step() {
        let td = TestDir::new("ctl-install", "steps");
        let dirs = Dirs::under(&rustam_update::app::RUSTAM, &td.join("prefix"));
        let one = files(&td, "one", "a");
        let mut out = Vec::new();
        package(&one, &mut out).unwrap();
        let id = String::from_utf8(out).unwrap().trim().to_string();
        assert!(id.starts_with(&Build::own().version), "{id}");

        let (result, lines) = run(&dirs, &one);
        result.unwrap();
        assert_eq!(lines.first().unwrap(), &format!("installed {}", dirs.version(&id).display()));
        assert!(lines.iter().any(|l| l == &format!("installed {}", dirs.bin.join("rustam-ctl").display())));
        assert!(lines.iter().any(|l| l == &format!("installed {}", dirs.data.join("applications/rustam.desktop").display())));
        assert_eq!(lines[lines.len() - 1], format!("rustam {} is installed ({id})", Build::own().label()), "no previous build to name");
        assert_eq!(layout::current(&dirs).as_deref(), Some(id.as_str()));
        assert_eq!(fs::read_to_string(dirs.data.join("applications/rustam.desktop")).unwrap(), format!("Exec={}/rustam # a\n", dirs.bin.display()));

        // the same package again: every line says unchanged and there is no previous
        let (result, lines) = run(&dirs, &one);
        result.unwrap();
        assert!(lines[..lines.len() - 1].iter().all(|l| l.starts_with("unchanged ")), "{lines:?}");
        assert!(!lines.iter().any(|l| l.starts_with("the previous build")));
    }

    #[test]
    fn a_second_build_names_the_first_as_previous_and_the_two_swap() {
        let td = TestDir::new("ctl-install", "swap");
        let dirs = Dirs::under(&rustam_update::app::RUSTAM, &td.join("prefix"));
        let (one, two) = (files(&td, "one", "a"), files(&td, "two", "b"));
        let id_of = |dir: &Path| { let mut out = Vec::new(); package(dir, &mut out).unwrap(); String::from_utf8(out).unwrap().trim().to_string() };
        let (first, second) = (id_of(&one), id_of(&two));
        assert_ne!(first, second);
        run(&dirs, &one).0.unwrap();
        let (result, lines) = run(&dirs, &two);
        result.unwrap();
        assert_eq!(lines.last().unwrap(), &format!("the previous build is {first}"));
        let (result, lines) = run(&dirs, &one);
        result.unwrap();
        assert_eq!(lines.last().unwrap(), &format!("the previous build is {second}"));
        assert_eq!(layout::current(&dirs).as_deref(), Some(first.as_str()));
        assert_eq!(layout::previous(&dirs).as_deref(), Some(second.as_str()));
    }

    #[test]
    fn a_package_that_is_not_intact_installs_nothing() {
        let td = TestDir::new("ctl-install", "broken");
        let dirs = Dirs::under(&rustam_update::app::RUSTAM, &td.join("prefix"));
        let one = files(&td, "one", "a");
        package(&one, &mut Vec::new()).unwrap();
        fs::write(one.join("rustam"), "changed after sealing").unwrap();
        let (result, lines) = run(&dirs, &one);
        assert!(result.unwrap_err().contains("rustam"));
        assert!(lines.is_empty());
        assert!(layout::current(&dirs).is_none());
        assert!(!dirs.bin.exists());
    }

    #[test]
    fn the_folders_are_under_the_prefix_or_the_users_own() {
        let env = |name: &str| (name == "HOME").then(|| "/home/u".into());
        assert_eq!(dirs_for(Some(Path::new("/p")), &env).unwrap(), Dirs::under(&rustam_update::app::RUSTAM, Path::new("/p")));
        assert_eq!(dirs_for(None, &env).unwrap().bin, Path::new("/home/u/.local/bin"));
        assert!(dirs_for(None, &|_| None).is_err());
    }

    fn id_of(dir: &Path) -> String { let mut out = Vec::new(); package(dir, &mut out).unwrap(); String::from_utf8(out).unwrap().trim().to_string() }

    #[test]
    fn what_is_done_after_the_window_was_asked() {
        let (id, label) = ("b-2", "0.1");
        assert_eq!(next(Ok(Sent::NoWindow), None, id, label), Next::Switch { note: None, no_window: true });
        assert_eq!(next(Ok(Sent::Delivered), Some("b-2"), id, label), Next::Restarted);
        let Next::Failed(why) = next(Ok(Sent::Delivered), Some("b-1"), id, label) else { panic!("delivered alone is no proof") };
        assert_eq!(why, "the window went away before it answered, and the new build did not make itself the installed build — rustam --version tells which build is installed");
        assert_eq!(next(Ok(Sent::Delivered), None, id, label), Next::Failed(why));
        // a busy window stays as it is: switched here, with the reason said first
        let busy = format!("{BUSY}a session is being made");
        assert_eq!(
            next(Err(busy), Some("b-1"), id, label),
            Next::Switch { note: Some("a session is being made: the window was not restarted; it runs the new build after its next start".into()), no_window: false },
        );
        // the new build has the window and is not installed: said as it is, nothing switched here
        let refused = format!("{NOT_INSTALLED}build b-2 has the window, but it could not make itself the installed build");
        assert_eq!(next(Err(refused), Some("b-1"), id, label), Next::Failed("build b-2 has the window, but it could not make itself the installed build".into()));
        let Next::Switch { note: Some(note), no_window: false } = next(Err(OLDER_BUILD.to_owned()), Some("b-1"), id, label) else { panic!("an older window is not asked again") };
        assert_eq!(note, "the running window cannot hand over (it is of an older build): restart it to use rustam 0.1");
        assert_eq!(next(Err("the running window does not answer".into()), Some("b-1"), id, label), Next::Failed("the running window does not answer".into()));
    }

    /// `install` with a sender that answers `sent` and runs `during` (what the window does while it is asked) first.
    fn asked(dirs: &Dirs, dir: &Path, sent: Result<Sent, String>, during: &dyn Fn()) -> (Result<(), String>, Vec<String>, Vec<String>) {
        let calls = std::cell::RefCell::new(Vec::new());
        let ask = |id: &str| { calls.borrow_mut().push(id.to_owned()); during(); sent.clone() };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let result = install(dirs, dir, Some(&ask), &mut out, &mut err);
        assert!(err.is_empty(), "{}", String::from_utf8_lossy(&err));
        (result, String::from_utf8(out).unwrap().lines().map(str::to_string).collect(), calls.into_inner())
    }

    #[test]
    fn a_running_window_is_asked_to_hand_over_and_the_install_switches_only_when_nobody_can() {
        let td = TestDir::new("ctl-install", "asked");
        let dirs = Dirs::under(&rustam_update::app::RUSTAM, &td.join("prefix"));
        let (one, two) = (files(&td, "one", "a"), files(&td, "two", "b"));
        let (first, second) = (id_of(&one), id_of(&two));
        run(&dirs, &one).0.unwrap();
        let label = Build::own().label();

        // no window: switched here, as without a question
        let (result, lines, calls) = asked(&dirs, &two, Ok(Sent::NoWindow), &|| {});
        result.unwrap();
        assert_eq!(calls, std::slice::from_ref(&second));
        assert_eq!(layout::current(&dirs).as_deref(), Some(second.as_str()));
        assert_eq!(lines.last().unwrap(), &format!("the previous build is {first}"));

        // a window that restarted: it made itself current while it was asked, and it could take the lock (it was let go)
        let switch_to = |id: String| { let dirs = dirs.clone(); move || {
            let lock = Lock::try_take(&dirs).unwrap().expect("the lock is let go for the window");
            layout::switch(&dirs, &lock, &id).unwrap();
        } };
        let (result, lines, _) = asked(&dirs, &one, Ok(Sent::Delivered), &switch_to(first.clone()));
        result.unwrap();
        assert_eq!(lines.last().unwrap(), &format!("the window restarted on rustam {label}"));
        assert_eq!(layout::current(&dirs).as_deref(), Some(first.as_str()));

        // delivered, current unchanged: an error, nothing switched
        let (result, lines, _) = asked(&dirs, &two, Ok(Sent::Delivered), &|| {});
        assert!(result.unwrap_err().contains("the window went away before it answered"));
        assert!(lines.is_empty());
        assert_eq!(layout::current(&dirs).as_deref(), Some(first.as_str()));

        // delivered by a window killed in the middle of the hand-over: the build it started makes itself current a
        // moment after the answer (as the window of `--take-over` does once it has the free name) — that is a restart
        let late = || {
            let (dirs, id) = (dirs.clone(), second.clone());
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(200));
                layout::switch(&dirs, &Lock::take(&dirs).unwrap(), &id).unwrap();
            });
        };
        let (result, lines, _) = asked(&dirs, &two, Ok(Sent::Delivered), &late);
        result.unwrap();
        assert_eq!(lines.last().unwrap(), &format!("the window restarted on rustam {label}"));
        assert_eq!(layout::current(&dirs).as_deref(), Some(second.as_str()));
        let lock = Lock::take(&dirs).unwrap();
        layout::switch(&dirs, &lock, &first).unwrap();
        drop(lock);

        // a busy window: current is switched here, the line says the window was not restarted
        let (result, lines, _) = asked(&dirs, &two, Err(format!("{BUSY}a hand-over is under way")), &|| {});
        result.unwrap();
        assert_eq!(layout::current(&dirs).as_deref(), Some(second.as_str()));
        assert_eq!(lines.last().unwrap(), "a hand-over is under way: the window was not restarted; it runs the new build after its next start");
        let (result, _, _) = asked(&dirs, &one, Ok(Sent::NoWindow), &|| {});
        result.unwrap();
        assert_eq!(layout::current(&dirs).as_deref(), Some(first.as_str()));

        // the new build has the window and is not installed: an error with the rest, nothing switched
        let (result, lines, _) = asked(&dirs, &two, Err(format!("{NOT_INSTALLED}build {second} has the window")), &|| {});
        assert_eq!(result.unwrap_err(), format!("install: build {second} has the window"));
        assert!(lines.is_empty());
        assert_eq!(layout::current(&dirs).as_deref(), Some(first.as_str()));

        // a window of an older build: switched, and told
        let (result, lines, _) = asked(&dirs, &two, Err(OLDER_BUILD.to_owned()), &|| {});
        result.unwrap();
        assert_eq!(layout::current(&dirs).as_deref(), Some(second.as_str()));
        assert_eq!(lines.last().unwrap(), &format!("the running window cannot hand over (it is of an older build): restart it to use rustam {label}"));

        // any other failure: nothing is switched
        let (result, _, _) = asked(&dirs, &one, Err("the running window does not answer".into()), &|| {});
        assert_eq!(result.unwrap_err(), "install: the running window does not answer");
        assert_eq!(layout::current(&dirs).as_deref(), Some(second.as_str()));

        // the build that is current already is not handed over to
        let (result, _, calls) = asked(&dirs, &two, Err("must not be asked".into()), &|| {});
        result.unwrap();
        assert!(calls.is_empty());
    }

    #[test]
    fn a_build_that_does_not_take_over_is_never_handed_the_window() {
        assert!(asks(true, "0.2").is_ok());
        assert_eq!(
            asks(false, "0.1"),
            Err(Next::Switch { note: Some("rustam 0.1 is older than restart-in-place: it is the installed build now and runs after the window's next start".into()), no_window: false }),
        );

        let td = TestDir::new("ctl-install", "older");
        let dirs = Dirs::under(&rustam_update::app::RUSTAM, &td.join("prefix"));
        let (one, two) = (files(&td, "one", "a"), files(&td, "two", "b"));
        let (first, second) = (id_of(&one), id_of(&two));
        run(&dirs, &one).0.unwrap();
        // the second build, as a build sealed before the hand-over existed would be installed
        let (result, _, calls) = asked(&dirs, &two, Ok(Sent::NoWindow), &|| {});
        result.unwrap();
        assert_eq!(calls, std::slice::from_ref(&second));
        run(&dirs, &one).0.unwrap();
        let manifest = dirs.version(&second).join("BUILD.json");
        let text = fs::read_to_string(&manifest).unwrap();
        assert!(text.contains("\"hand_over\": 1"), "{text}");
        fs::write(&manifest, text.replace("\"hand_over\": 1", "\"hand_over\": 0")).unwrap();
        assert!(!layout::takes_over(&dirs, &second) && layout::takes_over(&dirs, &first));

        // the window is never asked, `current` is the target, the line says why
        let label = Build::own().label();
        let (result, lines, calls) = asked(&dirs, &two, Err("must not be asked".into()), &|| panic!("the window was asked"));
        result.unwrap();
        assert!(calls.is_empty());
        assert_eq!(layout::current(&dirs).as_deref(), Some(second.as_str()));
        assert_eq!(lines.last().unwrap(), &format!("rustam {label} is older than restart-in-place: it is the installed build now and runs after the window's next start"));
        // and a build that does take over is asked, as before
        let (result, _, calls) = asked(&dirs, &one, Ok(Sent::NoWindow), &|| {});
        result.unwrap();
        assert_eq!(calls, std::slice::from_ref(&first));
        assert_eq!(layout::current(&dirs).as_deref(), Some(first.as_str()));
    }

    #[test]
    fn with_a_prefix_no_window_is_asked() {
        let asker = |_: &str| -> Result<Sent, String> { panic!("a window was asked") };
        assert!(asker_for(Some(Path::new("/p")), &asker).is_none());
        assert!(asker_for(None, &asker).is_some());
    }
}
