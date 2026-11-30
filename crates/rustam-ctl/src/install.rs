//! `rustam-ctl package` and `rustam-ctl install`: the command line of `rustam_update::layout`, which owns what is
//! installed. These two only read the arguments and tell what the library did, one line each.

use rustam_instance::{Command, OLDER_BUILD, Request, Sent};
use rustam_proto::build::Build;
use rustam_update::layout::{self, Dirs, Lock, Package};
use std::io::Write;
use std::path::{Path, PathBuf};

/// `package DIR`: writes `BUILD.json` for the files in `DIR` as the build of this very program; prints the id.
pub fn package(dir: &Path, out: &mut impl Write) -> Result<(), String> {
    let package = Package::seal(dir, &Build::own()).map_err(|e| e.to_string())?;
    writeln!(out, "{}", package.id).map_err(|e| e.to_string())
}

/// The folders of the install: under `prefix` when one is given, else the user's own.
pub fn dirs_for(prefix: Option<&Path>, env: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> Result<Dirs, String> {
    match prefix {
        Some(prefix) => {
            let prefix = if prefix.is_absolute() { prefix.to_path_buf() } else { std::env::current_dir().map_err(|e| e.to_string())?.join(prefix) };
            Ok(Dirs::under(&prefix))
        }
        None => Dirs::from_env(env).map_err(|e| e.to_string()),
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

/// What `install` does after it asked the window.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    /// Nobody to hand over (no window, or one that cannot): the installed build is switched here, with `note` told after.
    Switch { note: Option<String> },
    /// The window restarted on the new build.
    Restarted,
    /// Nothing was switched; this is the error.
    Failed(String),
}

/// Pure: the answer of `send` and the build that is `current` after it (`None`: none) give what is done next. "Delivered"
/// alone is no proof (a window that died unanswered reads so too): the hand-over happened when `current` names `id`.
fn next(sent: Result<Sent, String>, current: Option<&str>, id: &str, label: &str) -> Next {
    match sent {
        Ok(Sent::NoWindow) => Next::Switch { note: None },
        Ok(Sent::Delivered) if current == Some(id) => Next::Restarted,
        Ok(Sent::Delivered) => Next::Failed(format!("the window did not confirm the hand-over; the installed build is still {}", current.unwrap_or("none"))),
        Err(why) if why == OLDER_BUILD => Next::Switch { note: Some(format!("the running window cannot hand over (it is of an older build): restart it to use rustam {label}")) },
        Err(why) => Next::Failed(why),
    }
}

/// `install`: takes the lock, then opens the package, adds it, and makes it the running build (`activate`). Every step but
/// the last is atomic in the library; a failure stops there and says so.
pub fn install(dirs: &Dirs, dir: &Path, asker: Option<Asker<'_>>, out: &mut impl Write, err: &mut impl Write) -> Result<(), String> {
    let say = |e: std::io::Error| e.to_string();
    let lock = Lock::take(dirs).map_err(say)?;
    let package = Package::open(dir).map_err(say)?;
    let added = layout::add(dirs, &lock, &package).map_err(say)?;
    let lead = vec![word(added.fresh, &added.dir)];
    activate(dirs, lock, &package.id, &package.build.label(), asker, lead, out, err).map_err(|why| format!("install: {why}"))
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
) -> Result<(), String> {
    let say = |e: std::io::Error| e.to_string();
    let mut lines = lead;
    let mut note = None;
    let mut lock = lock;
    if let Some(ask) = asker.filter(|_| layout::current(dirs).as_deref() != Some(id)) {
        drop(lock);
        let sent = ask(id);
        match next(sent, layout::current(dirs).as_deref(), id, label) {
            Next::Restarted => {
                lines.push(format!("the window restarted on rustam {label}"));
                for line in lines { writeln!(out, "{line}").map_err(|e| e.to_string())? }
                return Ok(());
            }
            Next::Failed(why) => return Err(why),
            Next::Switch { note: told } => { note = told; lock = Lock::take(dirs).map_err(say)?; }
        }
    }
    let switched = layout::switch(dirs, &lock, id).map_err(say)?;
    for step in layout::make_true(dirs, &lock).map_err(say)? { lines.push(word(step.changed, &step.path)) }
    match layout::collect(dirs, &lock) {
        Ok(removed) => lines.extend(removed.into_iter().map(|id| format!("removed {id}"))),
        Err(e) => { writeln!(err, "rustam-ctl: install: the install is done, but the builds nothing uses were not removed: {e}").map_err(|e| e.to_string())?; }
    }
    lines.push(format!("rustam {label} is installed ({id})"));
    if let Some(from) = switched.from.filter(|_| switched.changed) { lines.push(format!("the previous build is {from}")) }
    lines.extend(note);
    for line in lines { writeln!(out, "{line}").map_err(|e| e.to_string())? }
    Ok(())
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
        for binary in layout::BINARIES { fs::write(dir.join(binary), format!("{seed}-{binary}")).unwrap() }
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
    fn package_prints_the_id_and_install_tells_each_step() {
        let td = TestDir::new("ctl-install", "steps");
        let dirs = Dirs::under(&td.join("prefix"));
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
        let dirs = Dirs::under(&td.join("prefix"));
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
        let dirs = Dirs::under(&td.join("prefix"));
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
        assert_eq!(dirs_for(Some(Path::new("/p")), &env).unwrap(), Dirs::under(Path::new("/p")));
        assert_eq!(dirs_for(None, &env).unwrap().bin, Path::new("/home/u/.local/bin"));
        assert!(dirs_for(None, &|_| None).is_err());
    }

    fn id_of(dir: &Path) -> String { let mut out = Vec::new(); package(dir, &mut out).unwrap(); String::from_utf8(out).unwrap().trim().to_string() }

    #[test]
    fn what_is_done_after_the_window_was_asked() {
        let (id, label) = ("b-2", "0.1");
        assert_eq!(next(Ok(Sent::NoWindow), None, id, label), Next::Switch { note: None });
        assert_eq!(next(Ok(Sent::Delivered), Some("b-2"), id, label), Next::Restarted);
        let Next::Failed(why) = next(Ok(Sent::Delivered), Some("b-1"), id, label) else { panic!("delivered alone is no proof") };
        assert!(why.contains("did not confirm") && why.ends_with("is still b-1"), "{why}");
        assert!(matches!(next(Ok(Sent::Delivered), None, id, label), Next::Failed(_)));
        let Next::Switch { note: Some(note) } = next(Err(OLDER_BUILD.to_owned()), Some("b-1"), id, label) else { panic!("an older window is not asked again") };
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
        let dirs = Dirs::under(&td.join("prefix"));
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
        assert!(result.unwrap_err().contains(&format!("the installed build is still {first}")));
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
    fn with_a_prefix_no_window_is_asked() {
        let asker = |_: &str| -> Result<Sent, String> { panic!("a window was asked") };
        assert!(asker_for(Some(Path::new("/p")), &asker).is_none());
        assert!(asker_for(None, &asker).is_some());
    }
}
