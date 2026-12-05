use super::*;
use crate::app::{App, RUSTAM};
use rustam_testdir::TestDir;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

fn build(release: bool) -> Build {
    Build { version: "0.3.0".into(), release, commit: None, commit_time: None, dirty: false }
}

/// A package folder `name` in `parent`: four small "programs" whose bytes carry `seed`, a desktop entry and an icon.
fn files(parent: &Path, name: &str, seed: &str) -> PathBuf {
    let dir = parent.join(name);
    fs::create_dir_all(dir.join("share/applications")).unwrap();
    fs::create_dir_all(dir.join("share/icons/hicolor/48x48/apps")).unwrap();
    for &binary in RUSTAM.binaries { fs::write(dir.join(binary), format!("{seed}-{binary}")).unwrap() }
    fs::write(dir.join("share/applications/rustam.desktop"), format!("[Desktop Entry]\nExec=@BIN@/rustam # {seed}\n")).unwrap();
    fs::write(dir.join("share/icons/hicolor/48x48/apps/rustam.png"), format!("png-{seed}")).unwrap();
    dir
}

fn package(parent: &Path, name: &str, seed: &str, release: bool) -> Package {
    Package::seal(&RUSTAM, &files(parent, name, seed), &build(release)).unwrap()
}

/// Rewrites BUILD.json of a sealed package through `edit`.
fn edit_manifest(dir: &Path, edit: impl FnOnce(&mut serde_json::Value)) {
    let path = dir.join(MANIFEST);
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    edit(&mut value);
    fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
}

fn refused(dir: &Path, needle: &str) {
    let error = Package::open(&RUSTAM, dir).expect_err(needle).to_string();
    assert!(error.contains(needle), "{error:?} does not mention {needle:?}");
}

#[test]
fn a_sealed_package_opens() {
    let td = TestDir::new("update", "seal");
    let sealed = package(&td, "p", "a", false);
    let opened = Package::open(&RUSTAM, &td.join("p")).unwrap();
    assert_eq!(opened.files, sealed.files);
    assert_eq!(opened.build, build(false));
    assert_eq!(opened.id, sealed.id);
    let paths: Vec<&str> = opened.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["rustam", "rustam-ctl", "rustam-session", "rustam-work", "share/applications/rustam.desktop", "share/icons/hicolor/48x48/apps/rustam.png"]);
    assert_eq!(opened.files[0].size, "a-rustam".len() as u64);
}

#[test]
fn open_refuses_a_directory_that_differs_from_its_list() {
    let td = TestDir::new("update", "refuse");
    let case = |name: &str| {
        let dir = files(&td, name, "x");
        Package::seal(&RUSTAM, &dir, &build(false)).unwrap();
        dir
    };
    let dir = case("missing");
    fs::remove_file(dir.join("rustam-ctl")).unwrap();
    refused(&dir, "rustam-ctl");
    let dir = case("byte");
    fs::write(dir.join("rustam"), "x-rustan").unwrap();
    refused(&dir, "sha256");
    let dir = case("size");
    fs::write(dir.join("rustam"), "x-rustam!").unwrap();
    refused(&dir, "bytes");
    let dir = case("extra");
    fs::write(dir.join("share/extra.txt"), "x").unwrap();
    refused(&dir, "extra.txt");
    let dir = case("extra-binary-place");
    fs::write(dir.join("surprise"), "x").unwrap();
    refused(&dir, "surprise");
    let dir = case("empty-dir");
    fs::create_dir(dir.join("share/empty")).unwrap();
    refused(&dir, "empty");
    let dir = case("link");
    fs::remove_file(dir.join("rustam-work")).unwrap();
    symlink(dir.join("rustam"), dir.join("rustam-work")).unwrap();
    refused(&dir, "rustam-work");
    let dir = case("dotdot");
    edit_manifest(&dir, |v| v["files"][4]["path"] = "share/../rustam".into());
    refused(&dir, "share/../rustam");
    // only the desktop entry and the hicolor icons go out of a package: nothing reaches the install's own links, the
    // services of the bus or the units of systemd
    for elsewhere in ["share/rustam/current", "share/dbus-1/services/x.service", "share/systemd/user/x.service", "share/icons/hicolor/48x48/apps/other.png", "share/icons/hicolor/48x32/apps/rustam.png", "share/applications/other.desktop"] {
        let dir = case(&format!("elsewhere-{}", elsewhere.replace('/', "_")));
        edit_manifest(&dir, |v| v["files"][4]["path"] = elsewhere.into());
        refused(&dir, elsewhere);
    }
    let dir = case("absolute");
    edit_manifest(&dir, |v| v["files"][4]["path"] = "/etc/passwd".into());
    refused(&dir, "/etc/passwd");
    let dir = case("no-binary");
    edit_manifest(&dir, |v| { v["files"].as_array_mut().unwrap().remove(1); });
    refused(&dir, "rustam-ctl");
    let dir = case("schema");
    edit_manifest(&dir, |v| v["schema"] = 2.into());
    refused(&dir, "schema 1");
    let dir = case("hash");
    edit_manifest(&dir, |v| v["files"][0]["sha256"] = "ABC".into());
    refused(&dir, "64 lowercase hex");
}

#[test]
fn the_id_follows_the_bytes_and_the_release_flag() {
    let td = TestDir::new("update", "id");
    let release = package(&td, "r", "a", true);
    assert_eq!(release.id, "0.3.0");
    let dev = package(&td, "d", "a", false);
    assert!(dev.id.starts_with("0.3.0-dev."), "{}", dev.id);
    assert_eq!(dev.id.len(), "0.3.0-dev.".len() + 12);
    assert!(dev.id["0.3.0-dev.".len()..].bytes().all(|b| b.is_ascii_hexdigit()));
    // the same bytes in another folder
    let other = TestDir::new("update", "id-other");
    assert_eq!(package(&other, "elsewhere", "a", false).id, dev.id);
    // one changed byte anywhere
    for target in ["rustam-session", "share/icons/hicolor/48x48/apps/rustam.png"] {
        let dir = files(&td, "changed", "a");
        let mut bytes = fs::read(dir.join(target)).unwrap();
        bytes[0] ^= 1;
        fs::write(dir.join(target), bytes).unwrap();
        assert_ne!(Package::seal(&RUSTAM, &dir, &build(false)).unwrap().id, dev.id, "{target}");
        fs::remove_dir_all(&dir).unwrap();
    }
    assert!(valid_id("0.3.0-dev.0123456789ab") && valid_id("1+x_y") && !valid_id(".tmp-x") && !valid_id("") && !valid_id("a/b") && !valid_id(&"a".repeat(65)));
}

#[test]
fn add_copies_once_and_never_overwrites() {
    let td = TestDir::new("update", "add");
    let dirs = Dirs::under(&RUSTAM, &td.join("prefix"));
    let lock = Lock::take(&dirs).unwrap();
    let pkg = package(&td, "p", "a", false);
    let added = add(&dirs, &lock, &pkg).unwrap();
    assert_eq!((added.fresh, added.id.as_str(), &added.dir), (true, pkg.id.as_str(), &dirs.version(&pkg.id)));
    let mode = |p: &str| fs::metadata(added.dir.join(p)).unwrap().permissions().mode() & 0o7777;
    for &binary in RUSTAM.binaries { assert_eq!(mode(binary), 0o755, "{binary}") }
    assert_eq!(mode("share/applications/rustam.desktop"), 0o644);
    assert_eq!(mode(MANIFEST), 0o644);
    assert_eq!(Package::open(&RUSTAM, &added.dir).unwrap().files, pkg.files);
    let names: Vec<_> = fs::read_dir(dirs.versions()).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, [OsString::from(&pkg.id)], "no .tmp- left");
    // again: nothing written
    let before = fs::metadata(&added.dir).unwrap().modified().unwrap();
    assert!(!add(&dirs, &lock, &pkg).unwrap().fresh);
    assert_eq!(fs::metadata(&added.dir).unwrap().modified().unwrap(), before);
    // a different directory under that id, made by hand
    let other = package(&td, "q", "b", false);
    let squatted = dirs.version(&other.id);
    fs::create_dir_all(&squatted).unwrap();
    fs::write(squatted.join("rustam"), "not a build").unwrap();
    let error = add(&dirs, &lock, &other).unwrap_err().to_string();
    assert!(error.contains(&squatted.display().to_string()), "{error}");
    assert_eq!(fs::read_dir(&squatted).unwrap().count(), 1);
    assert_eq!(fs::read(squatted.join("rustam")).unwrap(), b"not a build");
    // the same id with other bytes (a release version used twice)
    let first = package(&td, "r1", "a", true);
    let second = package(&td, "r2", "b", true);
    add(&dirs, &lock, &first).unwrap();
    let error = add(&dirs, &lock, &second).unwrap_err().to_string();
    assert!(error.contains(&dirs.version("0.3.0").display().to_string()), "{error}");
    assert_eq!(Package::open(&RUSTAM, &dirs.version("0.3.0")).unwrap().files, first.files);
}

#[test]
fn switching_keeps_the_one_to_go_back_to() {
    let td = TestDir::new("update", "switch");
    let dirs = Dirs::under(&RUSTAM, &td.join("prefix"));
    let lock = Lock::take(&dirs).unwrap();
    let a = add(&dirs, &lock, &package(&td, "a", "a", false)).unwrap().id;
    let b = add(&dirs, &lock, &package(&td, "b", "b", false)).unwrap().id;
    let link = |name: &str| fs::read_link(dirs.root().join(name)).ok();
    assert_eq!(current(&dirs), None);
    assert_eq!(switch(&dirs, &lock, &a).unwrap(), Switched { from: None, changed: true });
    assert_eq!((current(&dirs), previous(&dirs), link("previous")), (Some(a.clone()), None, None));
    assert_eq!(link("current"), Some(PathBuf::from(format!("versions/{a}"))));
    assert_eq!(switch(&dirs, &lock, &a).unwrap(), Switched { from: None, changed: false });
    assert_eq!(switch(&dirs, &lock, &b).unwrap(), Switched { from: Some(a.clone()), changed: true });
    assert_eq!((current(&dirs), previous(&dirs)), (Some(b.clone()), Some(a.clone())));
    assert_eq!(link("previous"), Some(PathBuf::from(format!("versions/{a}"))));
    // back to the previous: the two swap
    assert_eq!(switch(&dirs, &lock, &a).unwrap().from, Some(b.clone()));
    assert_eq!((current(&dirs), previous(&dirs)), (Some(a.clone()), Some(b.clone())));
    // an unknown id changes nothing
    for bad_id in ["9.9.9", "../x", ""] {
        assert!(switch(&dirs, &lock, bad_id).is_err(), "{bad_id:?}");
    }
    assert_eq!((current(&dirs), previous(&dirs)), (Some(a), Some(b)));
    assert!(switch(&dirs, &lock, "9.9.9").unwrap_err().to_string().contains("9.9.9"));
}

#[test]
fn make_true_replaces_the_old_install_and_is_then_idempotent() {
    let td = TestDir::new("update", "true");
    let dirs = Dirs::under(&RUSTAM, &td.join("prefix"));
    let lock = Lock::take(&dirs).unwrap();
    let pkg = package(&td, "p", "new", false);
    // no current build
    assert!(make_true(&dirs, &lock).is_err());
    add(&dirs, &lock, &pkg).unwrap();
    switch(&dirs, &lock, &pkg.id).unwrap();
    // the old flat install: regular files, one held open
    fs::create_dir_all(&dirs.bin).unwrap();
    for &binary in RUSTAM.binaries { fs::write(dirs.bin.join(binary), format!("old-{binary}")).unwrap() }
    let mut held = File::open(dirs.bin.join("rustam")).unwrap();
    // and leftovers
    fs::create_dir_all(dirs.versions().join(".tmp-x")).unwrap();
    fs::write(dirs.versions().join(".tmp-x/file"), "half").unwrap();
    symlink("versions/gone", dirs.root().join("previous")).unwrap();
    let steps = make_true(&dirs, &lock).unwrap();
    assert!(steps.iter().all(|s| s.changed), "{steps:?}");
    for &binary in RUSTAM.binaries {
        let link = dirs.bin.join(binary);
        assert_eq!(fs::read_link(&link).unwrap(), dirs.root().join("current").join(binary));
        assert_eq!(fs::read(&link).unwrap(), format!("new-{binary}").into_bytes());
    }
    let mut old = String::new();
    held.read_to_string(&mut old).unwrap();
    assert_eq!(old, "old-rustam", "a handle opened on the old file still reads the old bytes");
    assert!(!dirs.versions().join(".tmp-x").exists());
    assert!(fs::symlink_metadata(dirs.root().join("previous")).is_err());
    let desktop = dirs.data.join("applications/rustam.desktop");
    assert_eq!(fs::read_to_string(&desktop).unwrap(), format!("[Desktop Entry]\nExec={}/rustam # new\n", dirs.bin.display()));
    assert_eq!(fs::metadata(&desktop).unwrap().permissions().mode() & 0o7777, 0o644);
    assert_eq!(fs::read(dirs.data.join("icons/hicolor/48x48/apps/rustam.png")).unwrap(), b"png-new");
    // second call: nothing to do
    let again = make_true(&dirs, &lock).unwrap();
    assert!(again.iter().all(|s| !s.changed), "{again:?}");
    assert_eq!(again.len(), 4 + 2, "four links, two copies; no previous link, so no line of it");
    // a changed copy and a wrong mode are put right
    fs::write(&desktop, "mine").unwrap();
    fs::set_permissions(dirs.data.join("icons/hicolor/48x48/apps/rustam.png"), fs::Permissions::from_mode(0o600)).unwrap();
    let steps = make_true(&dirs, &lock).unwrap();
    assert_eq!(steps.iter().filter(|s| s.changed).count(), 2, "{steps:?}");
    // the previous that names the current build goes
    symlink(format!("versions/{}", pkg.id), dirs.root().join("previous")).unwrap();
    assert!(make_true(&dirs, &lock).unwrap().last().unwrap().changed);
    assert!(fs::symlink_metadata(dirs.root().join("previous")).is_err());
}

#[test]
fn a_service_package_installs_its_program_and_unit() {
    static DAEMON: App = App {
        name: "daemon",
        binaries: &["daemon"],
        window: "daemon",
        answers: "daemon",
        feed: "https://example.test/update.json",
        feed_variable: "DAEMON_UPDATE_FEED",
        keys: "",
        developer_builds_update: false,
        desktop: false,
        icons: false,
        files: &["share/systemd/user/daemon.service"],
        may_hold: ("expected the program or its unit", "expected the program or its unit"),
    };
    let td = TestDir::new("update", "service");
    let prefix = td.join("prefix");
    let source = td.join("source");
    fs::create_dir_all(source.join("share/systemd/user")).unwrap();
    fs::write(source.join("daemon"), b"program").unwrap();
    let unit = b"[Service]\nExecStart=daemon\n";
    fs::write(source.join("share/systemd/user/daemon.service"), unit).unwrap();
    let package = Package::seal(&DAEMON, &source, &build(true)).unwrap();
    let dirs = Dirs::under(&DAEMON, &prefix);
    let lock = Lock::take(&dirs).unwrap();
    let added = add(&dirs, &lock, &package).unwrap();
    switch(&dirs, &lock, &added.id).unwrap();
    let steps = make_true(&dirs, &lock).unwrap();
    let current = prefix.join("share/daemon/current");
    let binary = prefix.join("bin/daemon");
    let installed_unit = prefix.join("share/systemd/user/daemon.service");
    assert_eq!(fs::read_link(&current).unwrap(), PathBuf::from(format!("versions/{}", added.id)));
    assert_eq!(fs::read_link(&binary).unwrap(), current.join("daemon"));
    assert_eq!(fs::read(&installed_unit).unwrap(), unit);
    assert!(steps.iter().any(|step| step.path == installed_unit && step.changed));
    let again = make_true(&dirs, &lock).unwrap();
    assert!(again.iter().any(|step| step.path == installed_unit && !step.changed));
    fn no_rustam_names(dir: &Path) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            assert!(!entry.file_name().to_string_lossy().contains("rustam"));
            if entry.file_type().unwrap().is_dir() { no_rustam_names(&entry.path()); }
        }
    }
    no_rustam_names(&prefix);
}

#[test]
fn make_true_stops_before_any_change_when_a_program_place_is_a_directory() {
    let td = TestDir::new("update", "true-dir");
    let dirs = Dirs::under(&RUSTAM, &td.join("prefix"));
    let lock = Lock::take(&dirs).unwrap();
    let pkg = package(&td, "p", "a", false);
    add(&dirs, &lock, &pkg).unwrap();
    switch(&dirs, &lock, &pkg.id).unwrap();
    fs::create_dir_all(dirs.bin.join("rustam-work")).unwrap();
    fs::write(dirs.bin.join("rustam"), "old").unwrap();
    fs::create_dir_all(dirs.versions().join(".tmp-x")).unwrap();
    let error = make_true(&dirs, &lock).unwrap_err().to_string();
    assert!(error.contains("rustam-work"), "{error}");
    assert_eq!(fs::read(dirs.bin.join("rustam")).unwrap(), b"old");
    assert!(dirs.versions().join(".tmp-x").exists());
    assert!(!dirs.data.join("applications").exists());
}

/// A package whose `rustam-session` is a real program (`sleep`), added and returned with its id.
fn with_sleep(td: &Path, dirs: &Dirs, lock: &Lock, name: &str) -> String {
    let dir = files(td, name, name);
    fs::write(dir.join("rustam-session"), fs::read("/bin/sleep").unwrap()).unwrap();
    let pkg = Package::seal(&RUSTAM, &dir, &build(false)).unwrap();
    add(dirs, lock, &pkg).unwrap().id
}

#[test]
fn a_build_that_runs_is_in_use_and_is_not_collected() {
    let td = TestDir::new("update", "collect");
    let dirs = Dirs::under(&RUSTAM, &td.join("prefix"));
    let lock = Lock::take(&dirs).unwrap();
    let running = with_sleep(&td, &dirs, &lock, "run");
    let idle = package(&td, "idle", "idle", false);
    let idle = add(&dirs, &lock, &idle).unwrap().id;
    let old = add(&dirs, &lock, &package(&td, "old", "old", false)).unwrap().id;
    let new = add(&dirs, &lock, &package(&td, "new", "new", false)).unwrap().id;
    switch(&dirs, &lock, &old).unwrap();
    switch(&dirs, &lock, &new).unwrap();
    assert_eq!((current(&dirs), previous(&dirs)), (Some(new.clone()), Some(old.clone())));

    let mut child = Command::new(dirs.version(&running).join("rustam-session")).arg("30").spawn().unwrap();
    assert!(in_use(&dirs).unwrap().contains(&running));
    assert!(!in_use(&dirs).unwrap().contains(&idle));
    assert_eq!(collect(&dirs, &lock).unwrap(), std::slice::from_ref(&idle));
    assert!(dirs.version(&running).is_dir(), "it runs, so it stays");
    assert!(!dirs.version(&idle).exists());

    child.kill().unwrap();
    child.wait().unwrap();
    assert!(!in_use(&dirs).unwrap().contains(&running));
    assert_eq!(collect(&dirs, &lock).unwrap(), std::slice::from_ref(&running));
    assert!(!dirs.version(&running).exists());
    assert!(dirs.version(&old).is_dir() && dirs.version(&new).is_dir(), "current and previous are never removed");
    assert!(collect(&dirs, &lock).unwrap().is_empty());
    let names: Vec<_> = fs::read_dir(dirs.versions()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    assert!(names.iter().all(|n| !n.starts_with(TEMP)), "{names:?}");
}

#[test]
fn origin_tells_managed_from_outside() {
    let td = TestDir::new("update", "origin");
    let dirs = Dirs::under(&RUSTAM, &td.join("prefix"));
    let lock = Lock::take(&dirs).unwrap();
    let release = package(&td, "r", "r", true);
    let dev = package(&td, "d", "d", false);
    add(&dirs, &lock, &release).unwrap();
    add(&dirs, &lock, &dev).unwrap();
    switch(&dirs, &lock, "0.3.0").unwrap();
    make_true(&dirs, &lock).unwrap();
    assert_eq!(origin(&dirs, &dirs.version("0.3.0").join("rustam")), Origin::Managed { id: "0.3.0".into(), release: true });
    assert_eq!(origin(&dirs, &dirs.version(&dev.id).join("rustam-work")), Origin::Managed { id: dev.id.clone(), release: false });
    assert_eq!(origin(&dirs, &dirs.bin.join("rustam-ctl")), Origin::Managed { id: "0.3.0".into(), release: true }, "through the bin link");
    assert_eq!(origin(&dirs, &td.join("r/rustam")), Origin::Outside);
    assert_eq!(origin(&dirs, &dirs.version("0.3.0").join("BUILD.json")), Origin::Outside, "not one of the programs");
    assert_eq!(origin(&dirs, &dirs.version("0.3.0").join("nothing")), Origin::Outside);
}

#[test]
fn only_one_lock_at_a_time() {
    let td = TestDir::new("update", "lock");
    let dirs = Dirs::under(&RUSTAM, &td.join("prefix"));
    let first = Lock::take(&dirs).unwrap();
    assert!(Lock::try_take(&dirs).unwrap().is_none());
    drop(first);
    let second = Lock::try_take(&dirs).unwrap();
    assert!(second.is_some());
    assert!(Lock::try_take(&dirs).unwrap().is_none());
}

#[test]
fn the_folders_come_from_the_environment() {
    let env = |pairs: &'static [(&'static str, &'static str)]| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| OsString::from(v));
    let plain = Dirs::from_env(&RUSTAM, &env(&[("HOME", "/h")])).unwrap();
    assert_eq!((plain.data.as_path(), plain.bin.as_path()), (Path::new("/h/.local/share"), Path::new("/h/.local/bin")));
    let set = Dirs::from_env(&RUSTAM, &env(&[("HOME", "/h"), ("XDG_DATA_HOME", "/x"), ("XDG_BIN_HOME", "/b")])).unwrap();
    assert_eq!((set.data.as_path(), set.bin.as_path()), (Path::new("/x"), Path::new("/b")));
    // a data folder of its own with no bin folder named: the user's own links are not this install's
    let stand = Dirs::from_env(&RUSTAM, &env(&[("HOME", "/h"), ("XDG_DATA_HOME", "/x")])).unwrap_err();
    assert_eq!(stand.kind(), std::io::ErrorKind::Unsupported, "{stand}");
    assert!(Dirs::from_env(&RUSTAM, &env(&[("HOME", "/h"), ("XDG_DATA_HOME", "/h/.local/share")])).is_ok(), "the default spelled out is the default");
    let relative = Dirs::from_env(&RUSTAM, &env(&[("HOME", "/h"), ("XDG_DATA_HOME", "x")])).unwrap();
    assert_eq!(relative.data, Path::new("/h/.local/share"));
    let own_bin = Dirs::from_env(&RUSTAM, &env(&[("HOME", "/h"), ("XDG_BIN_HOME", "/b")])).unwrap();
    assert_eq!((own_bin.data.as_path(), own_bin.bin.as_path()), (Path::new("/h/.local/share"), Path::new("/b")));
    assert_eq!(Dirs::from_env(&RUSTAM, &env(&[("HOME", "/h"), ("XDG_BIN_HOME", "b")])).unwrap().bin, Path::new("/h/.local/bin"));
    assert!(Dirs::from_env(&RUSTAM, &env(&[])).is_err());
    assert!(Dirs::from_env(&RUSTAM, &env(&[("HOME", "h")])).is_err());
    assert_eq!(plain.version("a"), Path::new("/h/.local/share/rustam/versions/a"));
}

fn hold_file(dirs: &Dirs, id: &str) -> PathBuf { dirs.versions().join(format!("{HOLD}{id}")) }

#[test]
fn a_held_build_survives_collect_and_goes_with_its_hold() {
    let td = TestDir::new("update", "hold");
    let dirs = Dirs::under(&RUSTAM, &td.join("prefix"));
    let lock = Lock::take(&dirs).unwrap();
    let old = add(&dirs, &lock, &package(&td, "old", "old", false)).unwrap().id;
    switch(&dirs, &lock, &old).unwrap();
    let held = package(&td, "held", "held", false);
    let hold_of = hold(&dirs, &lock, &held.id).unwrap();
    let held = add(&dirs, &lock, &held).unwrap().id;
    assert!(hold_file(&dirs, &held).is_file());
    // neither current, nor previous, nor running: only the hold keeps it
    assert!(collect(&dirs, &lock).unwrap().is_empty());
    assert!(dirs.version(&held).is_dir() && hold_file(&dirs, &held).is_file());

    drop(hold_of);
    assert_eq!(collect(&dirs, &lock).unwrap(), std::slice::from_ref(&held));
    assert!(!dirs.version(&held).exists());
    assert!(!hold_file(&dirs, &held).exists(), "a hold nobody holds is a leftover");
    assert!(dirs.version(&old).is_dir());
}

#[test]
fn a_build_cannot_be_held_twice_and_a_hold_that_is_forgotten_leaves_no_file() {
    let td = TestDir::new("update", "hold-twice");
    let dirs = Dirs::under(&RUSTAM, &td.join("prefix"));
    let lock = Lock::take(&dirs).unwrap();
    let first = hold(&dirs, &lock, "b-1").unwrap();
    let error = hold(&dirs, &lock, "b-1").unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    assert!(error.to_string().contains("another install of build b-1 is under way"), "{error}");
    hold(&dirs, &lock, "b-2").unwrap();
    first.forget(&lock).unwrap();
    assert!(!hold_file(&dirs, "b-1").exists());
    drop(hold(&dirs, &lock, "b-1").unwrap());
    assert!(hold_file(&dirs, "b-1").is_file(), "dropping leaves the file for collect");
    assert!(hold(&dirs, &lock, "../x").is_err());
}

#[test]
fn make_true_leaves_a_hold_file_alone() {
    let td = TestDir::new("update", "hold-make-true");
    let dirs = Dirs::under(&RUSTAM, &td.join("prefix"));
    let lock = Lock::take(&dirs).unwrap();
    let old = add(&dirs, &lock, &package(&td, "old", "old", false)).unwrap().id;
    switch(&dirs, &lock, &old).unwrap();
    let held = hold(&dirs, &lock, "next-1").unwrap();
    fs::write(dirs.versions().join(".tmp-x"), "half").unwrap();
    make_true(&dirs, &lock).unwrap();
    assert!(hold_file(&dirs, "next-1").is_file());
    assert!(!dirs.versions().join(".tmp-x").exists());
    drop(held);
}

#[test]
fn two_installs_at_once_the_second_one_does_not_collect_the_first() {
    let td = TestDir::new("update", "two-installs");
    let dirs = Dirs::under(&RUSTAM, &td.join("prefix"));
    let first_package = package(&td, "a", "a", false);
    let second_package = package(&td, "b", "b", false);
    // A: under the layout lock it takes the hold and adds, then lets the lock go (it asks the window)
    let a = {
        let lock = Lock::take(&dirs).unwrap();
        let hold_a = hold(&dirs, &lock, &first_package.id).unwrap();
        add(&dirs, &lock, &first_package).unwrap();
        hold_a
    };
    // B: adds, switches and collects, while A has not become current
    let lock = Lock::take(&dirs).unwrap();
    let _b = hold(&dirs, &lock, &second_package.id).unwrap();
    add(&dirs, &lock, &second_package).unwrap();
    switch(&dirs, &lock, &second_package.id).unwrap();
    make_true(&dirs, &lock).unwrap();
    assert!(collect(&dirs, &lock).unwrap().is_empty());
    assert!(dirs.version(&first_package.id).is_dir(), "A's build is still there");
    drop(lock);
    // A goes on: its build is still intact and becomes current
    let lock = Lock::take(&dirs).unwrap();
    switch(&dirs, &lock, &first_package.id).unwrap();
    assert_eq!(current(&dirs), Some(first_package.id.clone()));
    drop(a);
}

#[test]
fn build_of_reads_the_recorded_build_and_is_none_when_it_does_not_read() {
    let dir = TestDir::new("update", "build-of");
    let dirs = Dirs::under(&RUSTAM, &dir);
    let sealed = package(&dir, "src", "a", true);
    let id = add(&dirs, &Lock::take(&dirs).unwrap(), &sealed).unwrap().id;
    assert_eq!(build_of(&dirs, &id), Some(build(true)));
    assert_eq!(build_of(&dirs, "0000000000000000"), None, "a build that is not installed");
    assert_eq!(build_of(&dirs, "../x"), None, "not an id");
    fs::write(dirs.version(&id).join(MANIFEST), "{").unwrap();
    assert_eq!(build_of(&dirs, &id), None, "a BUILD.json that does not read");
}

#[test]
fn a_sealed_build_says_it_takes_the_window_over_and_an_older_one_does_not() {
    let td = TestDir::new("layout", "takes-over");
    let dirs = Dirs::under(&RUSTAM, &td.path().join("prefix"));
    let pkg = package(td.path(), "a", "x", true);
    let lock = Lock::take(&dirs).unwrap();
    add(&dirs, &lock, &pkg).unwrap();
    assert!(takes_over(&dirs, &pkg.id));
    // a build sealed before the hand-over existed: its BUILD.json has no such line
    edit_manifest(&dirs.version(&pkg.id), |value| { value.as_object_mut().unwrap().remove("hand_over"); });
    assert!(!takes_over(&dirs, &pkg.id));
    assert!(!takes_over(&dirs, "no-such-build") && !takes_over(&dirs, "../x"));
}

#[test]
fn only_a_build_whose_build_json_says_it_writes_w_and_n_is_told_its_old_window_reads_them() {
    let td = TestDir::new("layout", "says-shown");
    let dirs = Dirs::under(&RUSTAM, &td.path().join("prefix"));
    let pkg = package(td.path(), "a", "x", true);
    let lock = Lock::take(&dirs).unwrap();
    add(&dirs, &lock, &pkg).unwrap();
    assert!(says_shown(&dirs, &pkg.id), "a build sealed by this code writes them");
    // A build made before `W` and `N` (ebeb433, the release 0.3.0): it takes the window over, but told the variable it
    // would keep it and hand it on to the next window it starts (critic 6, A1).
    edit_manifest(&dirs.version(&pkg.id), |value| { value.as_object_mut().unwrap().remove("says_shown"); });
    assert!(takes_over(&dirs, &pkg.id) && !says_shown(&dirs, &pkg.id));
    assert!(!says_shown(&dirs, "no-such-build") && !says_shown(&dirs, "../x"));
}

#[test]
fn the_release_0_2_0_comes_back_on_a_guards_way_back_though_its_build_json_does_not_say_so() {
    let td = TestDir::new("layout", "comes-back");
    let dirs = Dirs::under(&RUSTAM, &td.path().join("prefix"));
    let pkg = package(td.path(), "a", "x", true);
    let lock = Lock::take(&dirs).unwrap();
    add(&dirs, &lock, &pkg).unwrap();
    assert!(comes_back(&dirs, &pkg.id), "a build that takes the window over comes back too");
    let as_of = |version: &str, release: bool| edit_manifest(&dirs.version(&pkg.id), |value| {
        let object = value.as_object_mut().unwrap();
        object.remove("hand_over");
        object["build"]["version"] = version.into();
        object["build"]["release"] = release.into();
    });
    as_of("0.2.0", true);
    assert!(!takes_over(&dirs, &pkg.id) && comes_back(&dirs, &pkg.id), "the release 0.2.0");
    as_of("0.2.0", false);
    assert!(!comes_back(&dirs, &pkg.id), "a developer build of 0.2.0 may be older than the hand-over");
    as_of("0.1.9", true);
    assert!(!comes_back(&dirs, &pkg.id));
    assert!(!comes_back(&dirs, "no-such-build"));
}

#[test]
fn the_failure_record_of_a_developer_build_goes_with_its_folder_and_a_releases_stays() {
    let td = TestDir::new("update", "failed-collect");
    let dirs = Dirs::under(&RUSTAM, &td.join("prefix"));
    let lock = Lock::take(&dirs).unwrap();
    let base = add(&dirs, &lock, &package(&td, "base", "base", false)).unwrap().id;
    switch(&dirs, &lock, &base).unwrap();
    // A release that failed: its folder is collected (the way back's commit does it), its record stays.
    let release = add(&dirs, &lock, &package(&td, "rel", "rel", true)).unwrap().id;
    mark_failed(&dirs, &lock, &release).unwrap();
    assert_eq!(collect(&dirs, &lock).unwrap(), std::slice::from_ref(&release));
    assert_eq!(failed(&dirs).map(|record| (record.id, record.release)), Some((release.clone(), true)));
    // A developer build of the same version that failed: the record names it by its own id, and goes with its folder.
    let dev = add(&dirs, &lock, &package(&td, "dev", "dev", false)).unwrap().id;
    mark_failed(&dirs, &lock, &dev).unwrap();
    assert_eq!(failed(&dirs).map(|record| (record.id, record.version, record.release)), Some((dev.clone(), "0.3.0".to_owned(), false)));
    assert!(collect(&dirs, &lock).unwrap().contains(&dev));
    assert!(failed(&dirs).is_none(), "nothing can come again under that id");
    // A record that names a build collect keeps stays.
    mark_failed(&dirs, &lock, &base).unwrap();
    assert!(collect(&dirs, &lock).unwrap().is_empty());
    assert!(failed(&dirs).is_some());
}

/// An install of `base` (current) with `waiting` added beside it and recorded as the build that waits.
fn with_waiting(td: &Path) -> (Dirs, Lock, String, String) {
    let dirs = Dirs::under(&RUSTAM, &td.join("prefix"));
    let lock = Lock::take(&dirs).unwrap();
    let base = add(&dirs, &lock, &package(td, "base", "base", false)).unwrap().id;
    switch(&dirs, &lock, &base).unwrap();
    let waiting = add(&dirs, &lock, &package(td, "new", "new", true)).unwrap().id;
    mark_pending(&dirs, &lock, &waiting).unwrap();
    (dirs, lock, base, waiting)
}

#[test]
fn the_waiting_record_names_the_build_and_a_start_of_the_current_build_takes_it() {
    let td = TestDir::new("update", "pending-take");
    let (dirs, lock, base, waiting) = with_waiting(&td);
    assert_eq!(pending(&dirs), Some(Pending { id: waiting.clone(), version: "0.3.0".into(), release: true }));
    // the record is the same form as the failure record
    assert_eq!(fs::read_to_string(dirs.root().join("pending")).unwrap(), format!(r#"{{"id":"{waiting}","version":"0.3.0","release":true}}"#));
    // only a start of the current build goes over; the record stays for it
    assert_eq!(take_pending(&dirs, &lock, &waiting).unwrap(), None);
    assert!(pending(&dirs).is_some());
    assert_eq!(take_pending(&dirs, &lock, &base).unwrap().as_deref(), Some(waiting.as_str()));
    // a build that is not installed cannot be recorded
    assert!(mark_pending(&dirs, &lock, "0.9.9").is_err());
}

#[test]
fn any_switch_removes_the_waiting_record() {
    let td = TestDir::new("update", "pending-switch");
    // to the waiting build itself
    let (dirs, lock, _base, waiting) = with_waiting(&td.join("a"));
    switch(&dirs, &lock, &waiting).unwrap();
    assert_eq!(pending(&dirs), None);
    // to another one (go back, a developer install of an older commit)
    let (dirs, lock, base, _waiting) = with_waiting(&td.join("b"));
    let older = add(&dirs, &lock, &package(&td.join("b"), "older", "older", false)).unwrap().id;
    switch(&dirs, &lock, &older).unwrap();
    assert_eq!(pending(&dirs), None);
    // and to the build that is current already
    mark_pending(&dirs, &lock, &base).unwrap();
    switch(&dirs, &lock, &older).unwrap();
    assert_eq!(pending(&dirs), None);
    assert!(!clear_pending(&dirs, &lock, None).unwrap(), "removing nothing is no error");
}

#[test]
fn the_waiting_record_goes_when_its_build_fails_and_stays_when_another_does() {
    let td = TestDir::new("update", "pending-failed");
    let (dirs, lock, base, waiting) = with_waiting(&td);
    mark_failed(&dirs, &lock, &base).unwrap();
    assert!(pending(&dirs).is_some(), "another build's failure leaves the wait as it was");
    mark_failed(&dirs, &lock, &waiting).unwrap();
    assert_eq!(pending(&dirs), None);
    // confirmed: the guard removes the record that names the confirmed build only
    mark_pending(&dirs, &lock, &waiting).unwrap();
    assert!(!clear_pending(&dirs, &lock, Some(&base)).unwrap());
    assert!(clear_pending(&dirs, &lock, Some(&waiting)).unwrap());
}

#[test]
fn a_start_removes_a_record_whose_build_is_missing_broken_failed_or_cannot_take_over() {
    let td = TestDir::new("update", "pending-stale");
    let (dirs, lock, base, waiting) = with_waiting(&td);
    // failed (as an older record says)
    write_over(&dirs.root().join("failed"), format!(r#"{{"id":"{waiting}","version":"0.3.0","release":true}}"#).as_bytes(), 0o644).unwrap();
    assert_eq!(take_pending(&dirs, &lock, &base).unwrap(), None);
    assert_eq!(pending(&dirs), None);
    clear_failed(&dirs, &lock).unwrap();
    // not whole
    mark_pending(&dirs, &lock, &waiting).unwrap();
    fs::write(dirs.version(&waiting).join("rustam-work"), "changed").unwrap();
    assert_eq!(take_pending(&dirs, &lock, &base).unwrap(), None);
    assert_eq!(pending(&dirs), None);
    // sealed before the hand-over existed
    let stale = add(&dirs, &lock, &package(&td, "stale", "stale", false)).unwrap().id;
    mark_pending(&dirs, &lock, &stale).unwrap();
    edit_manifest(&dirs.version(&stale), |value| { value.as_object_mut().unwrap().remove("hand_over"); });
    assert_eq!(take_pending(&dirs, &lock, &base).unwrap(), None);
    assert_eq!(pending(&dirs), None);
    // gone
    write_over(&dirs.root().join("pending"), br#"{"id":"0.9.9","version":"0.9.9","release":true}"#, 0o644).unwrap();
    assert_eq!(take_pending(&dirs, &lock, &base).unwrap(), None);
    assert_eq!(pending(&dirs), None);
    // the current build itself
    mark_pending(&dirs, &lock, &base).unwrap();
    assert_eq!(take_pending(&dirs, &lock, &base).unwrap(), None);
    assert_eq!(pending(&dirs), None);
    // a record that does not read
    fs::write(dirs.root().join("pending"), "{").unwrap();
    assert_eq!(take_pending(&dirs, &lock, &base).unwrap(), None);
    assert!(!dirs.root().join("pending").exists());
}

#[test]
fn a_start_never_goes_over_to_a_waiting_build_that_is_not_newer_than_itself() {
    let td = TestDir::new("update", "pending-older");
    let dirs = Dirs::under(&RUSTAM, &td.join("prefix"));
    let lock = Lock::take(&dirs).unwrap();
    let base = add(&dirs, &lock, &package(&td, "base", "base", true)).unwrap().id;
    switch(&dirs, &lock, &base).unwrap();
    let sealed = |name: &str, version: &str, release: bool| {
        let build = Build { version: version.into(), release, commit: None, commit_time: None, dirty: false };
        add(&dirs, &lock, &Package::seal(&RUSTAM, &files(&td, name, name), &build).unwrap()).unwrap().id
    };
    // an older release, and a developer build of the same version (the release is newer)
    for (name, version, release) in [("older", "0.2.1", true), ("dev", "0.3.0", false)] {
        let waiting = sealed(name, version, release);
        mark_pending(&dirs, &lock, &waiting).unwrap();
        assert_eq!(take_pending(&dirs, &lock, &base).unwrap(), None, "{name}");
        assert_eq!(pending(&dirs), None, "{name}: the record goes");
    }
    let newer = sealed("newer", "0.3.1", true);
    mark_pending(&dirs, &lock, &newer).unwrap();
    assert_eq!(take_pending(&dirs, &lock, &base).unwrap().as_deref(), Some(newer.as_str()));
    assert!(pending(&dirs).is_some(), "the record stays until a switch");
}

#[test]
fn collect_keeps_the_waiting_build_and_a_record_whose_folder_is_gone_goes() {
    let td = TestDir::new("update", "pending-collect");
    let (dirs, lock, _base, waiting) = with_waiting(&td);
    assert!(collect(&dirs, &lock).unwrap().is_empty(), "nobody holds it, the record keeps it");
    assert!(dirs.version(&waiting).is_dir());
    fs::remove_dir_all(dirs.version(&waiting)).unwrap();
    collect(&dirs, &lock).unwrap();
    assert_eq!(pending(&dirs), None);
}

#[test]
fn make_true_removes_what_a_replace_cut_short_left_and_nothing_of_anybody_else() {
    let td = TestDir::new("update", "beside-leftovers");
    let dirs = Dirs::under(&RUSTAM, &td.join("prefix"));
    let lock = Lock::take(&dirs).unwrap();
    let id = add(&dirs, &lock, &package(&td, "p", "p", false)).unwrap().id;
    switch(&dirs, &lock, &id).unwrap();
    make_true(&dirs, &lock).unwrap();
    // what a power cut between the making and the rename leaves (`beside`), with the pid of a process long gone
    let apps = dirs.data.join("applications");
    let left = [dirs.bin.join(".rustam.link-4242"), dirs.bin.join(".rustam-ctl.link-7"), apps.join(".rustam.desktop.tmp-4242"),
        dirs.data.join("icons/hicolor/48x48/apps/.rustam.png.tmp-99"), dirs.root().join(".current.link-5"), dirs.root().join(".pending.tmp-5")];
    for path in &left { symlink("nowhere", path).unwrap() }
    // names that only look alike are somebody else's
    let foreign = [dirs.bin.join(".rustam.link-12x"), dirs.bin.join(".other.link-12"), apps.join(".rustam.desktop.tmp-"), apps.join("rustam.desktop.tmp-1")];
    for path in &foreign { fs::write(path, "mine").unwrap() }
    let steps = make_true(&dirs, &lock).unwrap();
    for path in &left {
        assert!(fs::symlink_metadata(path).is_err(), "{} is left", path.display());
        assert!(steps.contains(&Step { path: path.clone(), changed: true }), "{}", path.display());
    }
    for path in &foreign { assert!(path.exists(), "{} was removed", path.display()) }
    assert!(make_true(&dirs, &lock).unwrap().iter().all(|step| !step.changed), "idempotent");
}

#[test]
fn make_true_removes_a_copy_of_share_that_the_new_build_does_not_have() {
    let td = TestDir::new("update", "stale-share");
    let dirs = Dirs::under(&RUSTAM, &td.join("prefix"));
    let lock = Lock::take(&dirs).unwrap();
    // the old build ships an icon of a size the new one does not
    let old_dir = files(&td, "old", "old");
    fs::create_dir_all(old_dir.join("share/icons/hicolor/64x64/apps")).unwrap();
    fs::write(old_dir.join("share/icons/hicolor/64x64/apps/rustam.png"), "png-64").unwrap();
    let old = add(&dirs, &lock, &Package::seal(&RUSTAM, &old_dir, &build(false)).unwrap()).unwrap().id;
    switch(&dirs, &lock, &old).unwrap();
    make_true(&dirs, &lock).unwrap();
    let big = dirs.data.join("icons/hicolor/64x64/apps/rustam.png");
    assert!(big.is_file());
    let new = add(&dirs, &lock, &package(&td, "new", "new", false)).unwrap().id;
    switch(&dirs, &lock, &new).unwrap();
    let steps = make_true(&dirs, &lock).unwrap();
    assert!(!big.exists(), "the old build's icon is gone");
    assert!(steps.contains(&Step { path: big.clone(), changed: true }));
    assert!(dirs.data.join("icons/hicolor/48x48/apps/rustam.png").is_file(), "the new build's icon is there");
    // the old build is still installed (previous): its copy is not placed again, and a second pass changes nothing
    assert!(make_true(&dirs, &lock).unwrap().iter().all(|step| !step.changed));
    // going back places it again
    switch(&dirs, &lock, &old).unwrap();
    make_true(&dirs, &lock).unwrap();
    assert!(big.is_file());
}
