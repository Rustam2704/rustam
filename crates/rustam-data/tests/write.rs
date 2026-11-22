use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

use rustam_data::{
    load::{load, Paths},
    write::{access, real_config_dir, Access, Registry, Why, TEST_WINDOW},
};

#[path = "../src/test_dir.rs"]
mod test_dir;
use test_dir::TestDir;

/// A folder of the test with copies of the settings, cache and Claude folders in it; removed when the test drops the
/// first part, whatever way the test ends.
fn sandbox(name: &str) -> (TestDir, Paths) {
    let root = TestDir::new("t31", name);
    let paths = Paths { config: root.join("cfg").join("rustam"), cache: root.join("cache").join("rustam"), claude: root.join("claude") };
    fs::create_dir_all(&paths.config).unwrap();
    fs::create_dir_all(&paths.cache).unwrap();
    fs::create_dir_all(paths.claude.join("projects")).unwrap();
    fs::create_dir_all(paths.claude.join("sessions")).unwrap();
    (root, paths)
}

fn snapshot(dir: &Path) -> BTreeMap<PathBuf, (u64, Option<SystemTime>)> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(snapshot(&path));
        } else {
            let meta = fs::metadata(&path).unwrap();
            files.insert(path, (meta.len(), meta.modified().ok()));
        }
    }
    files
}

fn project_dir(root: &Path, name: &str) -> PathBuf {
    let dir = root.join("work").join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::canonicalize(dir).unwrap()
}

fn find<'a>(loaded: &'a rustam_data::load::Loaded, path: &Path) -> &'a rustam_data::store::Project {
    loaded.projects.iter().find(|p| p.path == path).unwrap_or_else(|| panic!("project {} not listed", path.display()))
}

#[test]
fn access_rule() {
    let real = real_config_dir().expect("home from passwd");
    let (root, copy) = sandbox("access");
    let real_paths = Paths { config: real.clone(), cache: copy.cache.clone(), claude: copy.claude.clone() };
    // The real settings folder: the main window's; a test window (`--instance`) is refused with its phrase.
    assert_eq!(access(&real_paths, false), Access::Denied(TEST_WINDOW));
    assert!(TEST_WINDOW.contains("test window") && !TEST_WINDOW.contains("old hub"));
    assert_eq!(access(&real_paths, true), Access::Granted(Why::Owner));
    // A copy: any window's.
    assert_eq!(access(&copy, false), Access::Granted(Why::Copy));
    assert_eq!(access(&copy, true), Access::Granted(Why::Copy));
    // a copy spelled through `..` is still a copy
    let around = Paths { config: root.join("..").join(root.file_name().unwrap()).join("cfg").join("rustam"), ..copy.clone() };
    assert_eq!(access(&around, false), Access::Granted(Why::Copy));
    // the real folder spelled through `..` is still the real one (only a folder that is there is resolved)
    let real_around = Paths { config: real.join("..").join("rustam"), ..copy.clone() };
    if real.exists() {
        assert_eq!(access(&real_around, false), Access::Denied(TEST_WINDOW));
        assert_eq!(access(&real_around, true), Access::Granted(Why::Owner));
    }
}

/// Set (to the copy's root) only in the child process of `a_project_newer_than_the_open_copy_is_found`.
const NEWER: &str = "RUSTAM_TEST_NEWER_PROJECT_COPY";

/// A project that appears while a registry is open, with no settings file changed (here a new folder under a root of
/// the copy's `config.toml`; in the window, a new conversation in a new folder): the open registry pins it, instead of
/// "project not found" until a restart. Run in a child process whose folders are the copy's, so the environment of
/// this process is not changed.
#[test]
fn a_project_newer_than_the_open_copy_is_found() {
    let (root, paths) = sandbox("newer");
    let work = root.join("work");
    fs::create_dir_all(&work).unwrap();
    let work = fs::canonicalize(work).unwrap();
    fs::write(paths.config.join("config.toml"), format!("roots = [{:?}]\ndepth = 1\n", work.display().to_string())).unwrap();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["newer_project_in_the_copy", "--exact", "--ignored", "--nocapture", "--test-threads=1"])
        .env(NEWER, &*root).env("XDG_CONFIG_HOME", root.join("cfg")).env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_DATA_HOME", root.join("data")).env("RUSTAM_CLAUDE_DIR", &paths.claude)
        .output().unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && stdout.contains("1 passed"), "in the copy:\n{stdout}\n{stderr}");
}
#[test]
#[ignore = "run by a_project_newer_than_the_open_copy_is_found in a child process with copied folders"]
fn newer_project_in_the_copy() {
    let Some(root) = std::env::var_os(NEWER).map(PathBuf::from) else { return };
    let paths = Paths::from_env();
    assert!(paths.config.starts_with(&root) && paths.cache.starts_with(&root) && paths.claude.starts_with(&root), "only the copy is written");
    let alpha = project_dir(&root, "alpha");
    let mut registry = Registry::open(&paths, &access(&paths, false)).expect("open on a copy");
    registry.set_pinned(&alpha, true).unwrap();
    let settings = || fs::read(paths.config.join("projects.json")).unwrap();
    let before = settings();
    // A new folder under the root: a project of the folders, not of the open copy; the settings files stay as they are.
    let beta = project_dir(&root, "beta");
    assert_eq!(settings(), before);
    registry.set_pinned(&beta, true).expect("the new project is found");
    registry.set_title(&beta, Some("Бета".into())).unwrap();
    let loaded = load(&paths, false);
    assert!(find(&loaded, &alpha).pinned && find(&loaded, &beta).pinned);
    assert_eq!(find(&loaded, &beta).title.as_deref(), Some("Бета"));
    // A folder that is no project stays not found (after its one new reading).
    let nowhere = root.join("nowhere");
    assert_eq!(registry.set_pinned(&nowhere, true).unwrap_err().kind(), std::io::ErrorKind::NotFound);
}

/// Set (to the copy's root) only in the child process of `a_write_waits_for_another_writer_of_the_folder`.
const LOCKED: &str = "RUSTAM_TEST_LOCKED_COPY";

/// Another writer of the settings folder holds its lock (`flock` on the folder): a write of the registry waits for it,
/// so the comparison of stamps, the write and the new stamps cannot be split by that writer's write. In a child process
/// whose folders are the copy's, as above.
#[test]
fn a_write_waits_for_another_writer_of_the_folder() {
    let (root, paths) = sandbox("locked");
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["write_under_a_held_lock_in_the_copy", "--exact", "--ignored", "--nocapture", "--test-threads=1"])
        .env(LOCKED, &*root).env("XDG_CONFIG_HOME", root.join("cfg")).env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_DATA_HOME", root.join("data")).env("RUSTAM_CLAUDE_DIR", &paths.claude)
        .output().unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && stdout.contains("1 passed"), "in the copy:\n{stdout}\n{stderr}");
}
#[test]
#[ignore = "run by a_write_waits_for_another_writer_of_the_folder in a child process with copied folders"]
fn write_under_a_held_lock_in_the_copy() {
    use std::os::fd::AsRawFd;
    let Some(root) = std::env::var_os(LOCKED).map(PathBuf::from) else { return };
    let paths = Paths::from_env();
    assert!(paths.config.starts_with(&root) && paths.cache.starts_with(&root) && paths.claude.starts_with(&root), "only the copy is written");
    let mut registry = Registry::open(&paths, &access(&paths, false)).expect("open on a copy");
    let other = fs::File::open(&paths.config).unwrap();
    // SAFETY: `other` is an open descriptor of the settings folder.
    assert_eq!(unsafe { libc::flock(other.as_raw_fd(), libc::LOCK_EX) }, 0);
    let (sender, receiver) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        let released = std::time::Instant::now();
        drop(other);
        sender.send(released).unwrap();
    });
    registry.set_session_name("sess-1", "first".into()).unwrap();
    let written = std::time::Instant::now();
    let released = receiver.recv().unwrap();
    holder.join().unwrap();
    assert!(written >= released, "the write went on while another writer held the folder");
    let raw: serde_json::Value = serde_json::from_slice(&fs::read(paths.config.join("projects.json")).unwrap()).unwrap();
    assert_eq!(raw["session_names"]["sess-1"], "first");
}

#[test]
fn denied_open_changes_nothing() {
    let (root, paths) = sandbox("denied");
    fs::write(paths.config.join("projects.json"), b"{}").unwrap();
    fs::write(paths.config.join("config.toml"), b"").unwrap();
    let before = snapshot(&root);
    let denied = Access::Denied("нельзя");
    match Registry::open(&paths, &denied) {
        Err(phrase) => assert_eq!(phrase, "нельзя"),
        Ok(_) => panic!("open must fail when access is denied"),
    }
    assert_eq!(snapshot(&root), before);
}

/// Set (to the copy's root) only in the child process of `writes_on_a_copy_are_seen_by_the_readonly_chain`.
const CHAIN: &str = "RUSTAM_TEST_READONLY_CHAIN_COPY";

/// `Store::load` takes the folders from the environment, so the writes and readings run in a child process whose
/// folders are the copy's, as above; the environment of this process (whose tests run in threads beside) is not changed.
#[test]
fn writes_on_a_copy_are_seen_by_the_readonly_chain() {
    let (root, paths) = sandbox("copy");
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["readonly_chain_in_the_copy", "--exact", "--ignored", "--nocapture", "--test-threads=1"])
        .env(CHAIN, &*root).env("XDG_CONFIG_HOME", root.join("cfg")).env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_DATA_HOME", root.join("data")).env("RUSTAM_CLAUDE_DIR", &paths.claude)
        .output().unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && stdout.contains("1 passed"), "in the copy:\n{stdout}\n{stderr}");
}
#[test]
#[ignore = "run by writes_on_a_copy_are_seen_by_the_readonly_chain in a child process with copied folders"]
fn readonly_chain_in_the_copy() {
    let Some(root) = std::env::var_os(CHAIN).map(PathBuf::from) else { return };
    let paths = Paths::from_env();
    assert!(paths.config.starts_with(&root) && paths.cache.starts_with(&root) && paths.claude.starts_with(&root), "only the copy is written");
    let alpha = project_dir(&root, "alpha");
    let beta = project_dir(&root, "beta");

    // a process whose environment points elsewhere than `paths` is refused
    let other = Paths { config: root.join("elsewhere").join("rustam"), ..paths.clone() };
    let granted = access(&other, false);
    assert_eq!(granted, Access::Granted(Why::Copy));
    assert!(Registry::open(&other, &granted).is_err_and(|e| e.contains("is not the one")));

    let granted = access(&paths, false);
    assert_eq!(granted, Access::Granted(Why::Copy));
    let mut registry = Registry::open(&paths, &granted).expect("open on a copy");

    registry.register_project(&alpha).unwrap();
    registry.register_project(&beta).unwrap();
    let loaded = load(&paths, false);
    assert!(loaded.registry_unreadable.is_none());
    assert!(!find(&loaded, &alpha).pinned);

    registry.set_pinned(&alpha, true).unwrap();
    registry.set_pinned(&beta, true).unwrap();
    let loaded = load(&paths, false);
    assert!(find(&loaded, &alpha).pinned && find(&loaded, &beta).pinned);
    assert!(find(&loaded, &alpha).pin_order < find(&loaded, &beta).pin_order);

    registry.move_pinned(&beta, 0).unwrap();
    let loaded = load(&paths, false);
    assert!(find(&loaded, &beta).pin_order < find(&loaded, &alpha).pin_order);

    registry.set_pinned(&alpha, false).unwrap();
    let loaded = load(&paths, false);
    assert!(!find(&loaded, &alpha).pinned);
    assert!(find(&loaded, &beta).pinned);

    registry.set_archived(&alpha, true).unwrap();
    assert!(find(&load(&paths, false), &alpha).archived);
    registry.set_archived(&alpha, false).unwrap();
    assert!(!find(&load(&paths, false), &alpha).archived);

    registry.set_title(&alpha, Some("Альфа".into())).unwrap();
    assert_eq!(find(&load(&paths, false), &alpha).title.as_deref(), Some("Альфа"));
    registry.set_title(&alpha, None).unwrap();
    assert_eq!(find(&load(&paths, false), &alpha).title, None);

    registry.set_icon(&alpha, Some("star".into())).unwrap();
    assert_eq!(find(&load(&paths, false), &alpha).icon.as_deref(), Some("star"));
    registry.set_icon(&alpha, None).unwrap();
    assert_eq!(find(&load(&paths, false), &alpha).icon, None);

    registry.set_summary(&alpha, "Сводка про альфу".into()).unwrap();
    assert_eq!(find(&load(&paths, false), &alpha).summary, "Сводка про альфу");
    // A generated summary (`apply_generated_summary`): the owner's text is never replaced, the generated one goes in front.
    assert!(registry.apply_generated_summary(&alpha, "Сводка про альфу", "Сгенерировано").unwrap());
    assert_eq!(find(&load(&paths, false), &alpha).summary, "Сгенерировано\n\nСводка про альфу");
    // An empty field gives way, and then a generated text still shown as stored gives way to the next one ...
    assert!(!registry.apply_generated_summary(&alpha, "", "Второе").unwrap());
    assert!(!registry.apply_generated_summary(&alpha, "Второе", "Третье").unwrap());
    assert_eq!(find(&load(&paths, false), &alpha).summary, "Третье");
    // ... but not a field the owner typed in while Claude was writing.
    assert!(registry.apply_generated_summary(&alpha, "Третье и моё", "Четвёртое").unwrap());
    assert_eq!(find(&load(&paths, false), &alpha).summary, "Четвёртое\n\nТретье и моё");

    registry.touch_opened(&alpha).unwrap();
    assert!(find(&load(&paths, false), &alpha).last_opened.is_some());

    registry.set_session_name("sess-1", "первая".into()).unwrap();
    registry.record_started_name(&alpha, "alpha-7").unwrap();
    let raw: serde_json::Value = serde_json::from_slice(&fs::read(paths.config.join("projects.json")).unwrap()).unwrap();
    assert_eq!(raw["session_names"]["sess-1"], "первая");
    let counter = raw["projects"][alpha.to_str().unwrap()]["session_counter"].as_u64();
    assert_eq!(counter, Some(7));
    // The load gives the counters to the window, and the next name is counted from them (the one rule).
    let none = |_: &Path, _: &str| false;
    assert_eq!(load(&paths, false).session_counters.get(&alpha), Some(&7));
    assert_eq!(rustam_data::store::next_session_name(&alpha, &load(&paths, false).session_counters, none), "alpha-8");
    // A name of the owner's own of the rule's form lifts the counter to its number; another name moves it by one.
    registry.record_started_name(&alpha, "alpha-20").unwrap();
    assert_eq!(load(&paths, false).session_counters.get(&alpha), Some(&20));
    registry.record_started_name(&alpha, "mine").unwrap();
    assert_eq!(rustam_data::store::next_session_name(&alpha, &load(&paths, false).session_counters, none), "alpha-22");
}
