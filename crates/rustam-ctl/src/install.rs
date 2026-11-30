//! `rustam-ctl package` and `rustam-ctl install`: the command line of `rustam_update::layout`, which owns what is
//! installed. These two only read the arguments and tell what the library did, one line each.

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

/// `install`: takes the lock, then opens the package, adds it, makes it current, makes the rest true and collects the
/// builds nothing uses. Every step but the last is atomic in the library; a failure stops there and says so. A failed
/// `collect` is a warning: the install itself is done.
pub fn install(dirs: &Dirs, dir: &Path, out: &mut impl Write, err: &mut impl Write) -> Result<(), String> {
    let say = |e: std::io::Error| e.to_string();
    let lock = Lock::take(dirs).map_err(say)?;
    let package = Package::open(dir).map_err(say)?;
    let added = layout::add(dirs, &lock, &package).map_err(say)?;
    let mut lines = vec![word(added.fresh, &added.dir)];
    let switched = layout::switch(dirs, &lock, &package.id).map_err(say)?;
    for step in layout::make_true(dirs, &lock).map_err(say)? { lines.push(word(step.changed, &step.path)) }
    match layout::collect(dirs, &lock) {
        Ok(removed) => lines.extend(removed.into_iter().map(|id| format!("removed {id}"))),
        Err(e) => { writeln!(err, "rustam-ctl: install: the install is done, but the builds nothing uses were not removed: {e}").map_err(|e| e.to_string())?; }
    }
    lines.push(format!("rustam {} is installed ({})", package.build.label(), package.id));
    if let Some(from) = switched.from.filter(|_| switched.changed) { lines.push(format!("the previous build is {from}")) }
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
        let result = install(dirs, dir, &mut out, &mut err);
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
}
