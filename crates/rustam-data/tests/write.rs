use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

use rustam_data::{
    load::{load, Paths, Places},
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
    fs::write(paths.config.join("config.toml"), "roots = []\nexclude = []\n").unwrap();
    fs::create_dir_all(&paths.cache).unwrap();
    fs::create_dir_all(paths.claude.join("projects")).unwrap();
    fs::create_dir_all(paths.claude.join("sessions")).unwrap();
    (root, paths)
}

fn places(root: &Path, paths: &Paths) -> Places { Places { paths: paths.clone(), ..Places::under(root) } }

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

/// A project that appears while a registry is open, with no settings file changed (here a new folder under a root of
/// the copy's `config.toml`; in the window, a new conversation in a new folder): the open registry pins it.
#[test]
fn a_project_newer_than_the_open_copy_is_found() {
    let (root, paths) = sandbox("newer");
    let work = root.join("work");
    fs::create_dir_all(&work).unwrap();
    let work = fs::canonicalize(work).unwrap();
    fs::write(paths.config.join("config.toml"), format!("roots = [{:?}]\ndepth = 1\n", work.display().to_string())).unwrap();
    let alpha = project_dir(&root, "alpha");
    let mut registry = Registry::open(&places(&root, &paths), &access(&paths, false)).expect("open on a copy");
    registry.set_pinned(&alpha, true).unwrap();
    let settings = || fs::read(paths.config.join("projects.json")).unwrap();
    let before = settings();
    // A new folder under the root: a project of the folders, not of the open copy; the settings files stay as they are.
    let beta = project_dir(&root, "beta");
    assert_eq!(settings(), before);
    registry.set_pinned(&beta, true).expect("the new project is found");
    registry.set_title(&beta, Some("Beta".into())).unwrap();
    let loaded = load(&paths, false);
    assert!(find(&loaded, &alpha).pinned && find(&loaded, &beta).pinned);
    assert_eq!(find(&loaded, &beta).title.as_deref(), Some("Beta"));
    // A folder that is no project stays not found (after its one new reading).
    let nowhere = root.join("nowhere");
    assert_eq!(registry.set_pinned(&nowhere, true).unwrap_err().kind(), std::io::ErrorKind::NotFound);
}

/// Another writer of the settings folder holds its lock (`flock` on the folder): a write of the registry waits for it,
/// so the comparison of stamps, the write and the new stamps cannot be split by that writer's write.
#[test]
fn a_write_waits_for_another_writer_of_the_folder() {
    let (root, paths) = sandbox("locked");
    use std::os::fd::AsRawFd;
    let mut registry = Registry::open(&places(&root, &paths), &access(&paths, false)).expect("open on a copy");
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

/// Moving a conversation is a write of the same kind as deleting one: it waits for another writer of the settings
/// folder, and nothing of it (lookup, copy, removal of the source) happens while that writer holds the lock.
#[test]
fn a_move_waits_for_another_writer_of_the_folder() {
    use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
    let (root, paths) = sandbox("move-locked");
    let (from, to) = (project_dir(&root, "from"), project_dir(&root, "to"));
    let source_dir = paths.claude.join("projects").join(from.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).collect::<String>());
    fs::create_dir_all(&source_dir).unwrap();
    let transcript = source_dir.join("move-id.jsonl");
    fs::write(&transcript, format!("{{\"cwd\":\"{}\",\"type\":\"user\",\"message\":{{\"content\":\"hi\"}}}}\n", from.display())).unwrap();
    // the move refuses a transcript written in the last minute
    let past = libc::timespec { tv_sec: 1_000_000, tv_nsec: 0 };
    let c_path = std::ffi::CString::new(transcript.as_os_str().as_bytes()).unwrap();
    // SAFETY: `c_path` is a NUL-terminated path and `[past, past]` two valid timespecs.
    assert_eq!(unsafe { libc::utimensat(libc::AT_FDCWD, c_path.as_ptr(), [past, past].as_ptr(), 0) }, 0);
    let mut registry = Registry::open(&places(&root, &paths), &access(&paths, false)).expect("open on a copy");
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
    let dest = registry.move_session("move-id", &to, &[]).expect("the move");
    let moved = std::time::Instant::now();
    let released = receiver.recv().unwrap();
    holder.join().unwrap();
    assert!(moved >= released, "the move went on while another writer held the folder");
    assert!(dest.is_file() && !transcript.exists());
}

#[test]
fn denied_open_changes_nothing() {
    let (root, paths) = sandbox("denied");
    fs::write(paths.config.join("projects.json"), b"{}").unwrap();
    fs::write(paths.config.join("config.toml"), b"").unwrap();
    let before = snapshot(&root);
    let denied = Access::Denied("denied");
    match Registry::open(&places(&root, &paths), &denied) {
        Err(phrase) => assert_eq!(phrase, "denied"),
        Ok(_) => panic!("open must fail when access is denied"),
    }
    assert_eq!(snapshot(&root), before);
}

#[test]
fn opening_a_missing_registry_writes_it_only_on_the_first_change() {
    let (root, paths) = sandbox("missing-registry");
    assert!(!paths.config.join("projects.json").exists());
    let mut registry = Registry::open(&places(&root, &paths), &access(&paths, false)).unwrap();
    assert!(!paths.config.join("projects.json").exists(), "opening is not a registry change");
    assert!(paths.config.join("PROJECTS.md").exists(), "the catalog is still exported");
    registry.set_session_name("id", "First".into()).unwrap();
    assert!(paths.config.join("projects.json").exists());
}

#[test]
fn a_corrupt_registry_blocks_writes_until_repaired() {
    let (root, paths) = sandbox("corrupt-registry");
    let file = paths.config.join("projects.json");
    let broken = b"{bad json";
    fs::write(&file, broken).unwrap();
    let mut registry = Registry::open(&places(&root, &paths), &access(&paths, false)).unwrap();
    let error = registry.set_session_name("id", "First".into()).unwrap_err().to_string();
    assert!(error.contains("projects.json cannot be read (") && error.contains("nothing is written until the file is fixed or removed"), "{error}");
    // deleting and moving a conversation change no registry record: see `a_corrupt_registry_does_not_stop_...`
    assert!(registry.delete_project(&root.join("home/project"), &[]).unwrap_err().to_string().contains("projects.json cannot be read"));
    assert_eq!(fs::read(&file).unwrap(), broken);
    assert!(!fs::read_dir(&paths.config).unwrap().flatten().any(|entry| entry.file_name().to_string_lossy().contains("corrupt")));
    fs::write(&file, br#"{"projects":{}}"#).unwrap();
    let mut repaired = Registry::open(&places(&root, &paths), &access(&paths, false)).unwrap();
    repaired.set_session_name("id", "First".into()).unwrap();
    assert_eq!(load(&paths, false).session_names.get("id").map(String::as_str), Some("First"));
}

/// A transcript of `project` that is an hour old (the store refuses to move or delete a newer one).
fn old_transcript(paths: &Paths, project: &Path, id: &str) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    let folder = paths.claude.join("projects").join(project.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).collect::<String>());
    fs::create_dir_all(&folder).unwrap();
    let transcript = folder.join(format!("{id}.jsonl"));
    fs::write(&transcript, format!("{{\"cwd\":\"{}\",\"type\":\"user\",\"message\":{{\"content\":\"hi\"}}}}\n", project.display())).unwrap();
    let past = libc::timespec { tv_sec: 1_000_000, tv_nsec: 0 };
    let c_path = std::ffi::CString::new(transcript.as_os_str().as_bytes()).unwrap();
    // SAFETY: `c_path` is a NUL-terminated path and `[past, past]` two valid timespecs.
    assert_eq!(unsafe { libc::utimensat(libc::AT_FDCWD, c_path.as_ptr(), [past, past].as_ptr(), 0) }, 0);
    transcript
}

/// Deleting and moving a conversation only move its transcript; the registry that cannot be read does not stop them,
/// and is not touched by them.
#[test]
fn a_corrupt_registry_does_not_stop_deleting_or_moving_a_conversation() {
    let (root, paths) = sandbox("corrupt-delete-move");
    let (from, to) = (project_dir(&root, "from"), project_dir(&root, "to"));
    let (moving, deleting) = (old_transcript(&paths, &from, "move-id"), old_transcript(&paths, &from, "delete-id"));
    let file = paths.config.join("projects.json");
    let broken = b"{bad json";
    fs::write(&file, broken).unwrap();
    let mut registry = Registry::open(&places(&root, &paths), &access(&paths, false)).unwrap();
    let dest = registry.move_session("move-id", &to, &[]).expect("the move goes with a registry that cannot be read");
    assert!(dest.is_file() && !moving.exists());
    let trashed = registry.delete_session("delete-id", false, &[]).expect("the deletion goes with a registry that cannot be read");
    assert!(trashed.exists() && !deleting.exists());
    assert_eq!(fs::read(&file).unwrap(), broken, "the registry file is not touched");
}

/// The owner's way out: the unreadable file is kept beside, the registry starts empty and is writable at once.
#[test]
fn an_unreadable_registry_is_set_aside_on_the_owners_word_and_only_then() {
    use rustam_data::write::Aside;
    let (root, paths) = sandbox("set-aside");
    let file = paths.config.join("projects.json");
    let broken = b"{ garbage";
    fs::write(&file, broken).unwrap();
    let mut registry = Registry::open(&places(&root, &paths), &access(&paths, false)).unwrap();
    assert!(registry.set_session_name("id", "First".into()).is_err(), "blocked before");
    assert_eq!(fs::read(&file).unwrap(), broken, "opening and a refused write leave the file");
    let Aside::Moved(kept) = registry.set_aside_unreadable().unwrap() else { panic!("the file was set aside") };
    assert_eq!(kept.parent(), Some(paths.config.as_path()));
    assert!(kept.file_name().unwrap().to_string_lossy().starts_with("projects.json.bad-"), "{kept:?}");
    assert_eq!(fs::read(&kept).unwrap(), broken, "the bytes are kept as they were");
    assert!(!file.exists(), "no registry file now: the registry starts empty");
    // Writable at once, on the same open registry, and the new file is a real registry.
    registry.set_session_name("id", "First".into()).unwrap();
    assert_eq!(load(&paths, false).session_names.get("id").map(String::as_str), Some("First"));
    // A readable registry is left alone, and so is a missing one.
    let before = fs::read(&file).unwrap();
    assert_eq!(registry.set_aside_unreadable().unwrap(), Aside::NothingToDo);
    assert_eq!(fs::read(&file).unwrap(), before);
    fs::remove_file(&file).unwrap();
    assert_eq!(registry.set_aside_unreadable().unwrap(), Aside::NothingToDo);
    assert_eq!(fs::read_dir(&paths.config).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().contains(".bad-")).count(), 1, "one kept file, no more");
}

/// Writes on explicit copy folders are visible to the reader.
#[test]
fn writes_on_a_copy_are_seen_by_the_readonly_chain() {
    let (root, paths) = sandbox("copy");
    let alpha = project_dir(&root, "alpha");
    let beta = project_dir(&root, "beta");
    let granted = access(&paths, false);
    assert_eq!(granted, Access::Granted(Why::Copy));
    let mut registry = Registry::open(&places(&root, &paths), &granted).expect("open on a copy");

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

    // This title checks the registry's UTF-8 round trip.
    registry.set_title(&alpha, Some("Альфа".into())).unwrap();
    assert_eq!(find(&load(&paths, false), &alpha).title.as_deref(), Some("Альфа"));
    registry.set_title(&alpha, None).unwrap();
    assert_eq!(find(&load(&paths, false), &alpha).title, None);

    registry.set_icon(&alpha, Some("star".into())).unwrap();
    assert_eq!(find(&load(&paths, false), &alpha).icon.as_deref(), Some("star"));
    registry.set_icon(&alpha, None).unwrap();
    assert_eq!(find(&load(&paths, false), &alpha).icon, None);

    registry.set_summary(&alpha, "Summary of alpha".into()).unwrap();
    assert_eq!(find(&load(&paths, false), &alpha).summary, "Summary of alpha");
    // A generated summary (`apply_generated_summary`): the owner's text is never replaced, the generated one goes in front.
    assert!(registry.apply_generated_summary(&alpha, "Summary of alpha", "Generated").unwrap());
    assert_eq!(find(&load(&paths, false), &alpha).summary, "Generated\n\nSummary of alpha");
    // An empty field gives way, and then a generated text still shown as stored gives way to the next one ...
    assert!(!registry.apply_generated_summary(&alpha, "", "Second").unwrap());
    assert!(!registry.apply_generated_summary(&alpha, "Second", "Third").unwrap());
    assert_eq!(find(&load(&paths, false), &alpha).summary, "Third");
    // ... but not a field the owner typed in while Claude was writing.
    assert!(registry.apply_generated_summary(&alpha, "Third and my note", "Fourth").unwrap());
    assert_eq!(find(&load(&paths, false), &alpha).summary, "Fourth\n\nThird and my note");

    registry.touch_opened(&alpha).unwrap();
    assert!(find(&load(&paths, false), &alpha).last_opened.is_some());

    registry.set_session_name("sess-1", "first".into()).unwrap();
    registry.record_started_name(&alpha, "alpha-7").unwrap();
    let raw: serde_json::Value = serde_json::from_slice(&fs::read(paths.config.join("projects.json")).unwrap()).unwrap();
    assert_eq!(raw["session_names"]["sess-1"], "first");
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
