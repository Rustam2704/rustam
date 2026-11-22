//! The one-time copy of the old hub's (Demon Watcher's) settings into rustam's own configuration directory. The old
//! hub's files are only read: it stays a working program with its own data.
//!
//! The settings are put together in a temporary directory next to the target (`<config>/rustam.import`), and one
//! `rename` that never replaces anything makes it `<config>/rustam`: that rename is the point where the import is done.
//! A failure before it leaves no `<config>/rustam`, so the next start imports again from the beginning.
//!
//! One import runs at a time: [`lock`] is an exclusive `flock` on `<config>` itself, held for the whole import. The
//! kernel drops it when its holder ends, however it ends, so a dead import blocks nobody; and whoever holds it knows
//! that a `<config>/rustam.import` it finds is a dead import's leftover, which the import removes before it begins.
use std::ffi::{CString, OsString};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// The result of [`import_settings`].
#[derive(Debug, PartialEq, Eq)]
pub enum Settings {
    /// `<config>/rustam` was made from the old hub's settings; `projects` is the number of projects in them.
    Imported { projects: usize },
    /// `<config>/rustam` appeared meanwhile (another process imported first): nothing of ours is left.
    AlreadyThere,
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().map(OsString::from).unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

fn sync(path: &Path) -> io::Result<()> {
    fs::File::open(path)?.sync_all()
}

/// Copies `from` to `to`, then makes the copy durable.
fn copy_synced(from: &Path, to: &Path) -> io::Result<()> {
    fs::copy(from, to)?;
    sync(to)
}

/// `rename(2)` that fails with `AlreadyExists` instead of replacing `to` (`renameat2` with `RENAME_NOREPLACE`): a
/// plain rename of a directory replaces an empty directory in its place.
fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    let c = |p: &Path| CString::new(p.as_os_str().as_bytes()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e));
    let (from, to) = (c(from)?, c(to)?);
    // SAFETY: both are valid NUL-terminated strings that live through the call.
    let rc = unsafe { libc::renameat2(libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), libc::RENAME_NOREPLACE) };
    if rc == 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    Err(match e.raw_os_error() {
        Some(libc::EEXIST | libc::ENOTEMPTY) => io::Error::new(io::ErrorKind::AlreadyExists, e),
        _ => e,
    })
}

/// The right to import into `new` (`<config>/rustam`): an exclusive lock on its parent directory, which is made when
/// missing. The call waits while another process imports; the lock is released when the returned file is dropped.
pub fn lock(new: &Path) -> io::Result<fs::File> {
    use std::os::fd::AsRawFd;
    let parent = new.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let dir = fs::File::open(parent)?;
    // SAFETY: `dir` is an open descriptor for the whole call.
    if unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(dir)
}

/// The project entries of a `projects.json`: under `"projects"`, or (the old form) the top object itself.
fn project_entries(json: &mut Value) -> Option<&mut serde_json::Map<String, Value>> {
    let top = json.as_object_mut()?;
    if top.get("projects").is_some_and(Value::is_object) {
        return top.get_mut("projects").and_then(Value::as_object_mut);
    }
    Some(top)
}

/// Points the badge files of the projects at the copies: an `icon` of the form `file:<old_icons>/NAME` becomes
/// `file:<new_icons>/NAME`; every other value and field is kept as it is. Returns the number of projects.
pub fn move_icons(json: &mut Value, old_icons: &Path, new_icons: &Path) -> usize {
    let old_prefix = format!("file:{}/", old_icons.display());
    let new_prefix = format!("file:{}/", new_icons.display());
    let Some(entries) = project_entries(json) else { return 0 };
    let mut projects = 0;
    for project in entries.values_mut().filter_map(Value::as_object_mut) {
        projects += 1;
        if let Some(Value::String(icon)) = project.get_mut("icon") {
            if let Some(name) = icon.strip_prefix(&old_prefix) {
                *icon = format!("{new_prefix}{name}");
            }
        }
    }
    projects
}

/// Fills the temporary directory `tmp` (it exists and is empty) from the old configuration directory `old`; `new` is
/// the directory it will become. Returns the number of projects.
fn fill(old: &Path, new: &Path, tmp: &Path) -> io::Result<usize> {
    match copy_synced(&old.join("config.toml"), &tmp.join("config.toml")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        other => other?,
    }
    let raw = fs::read(old.join("projects.json"))?;
    let (bytes, projects) = match serde_json::from_slice::<Value>(&raw) {
        Ok(mut json) => {
            let projects = move_icons(&mut json, &old.join("icons"), &new.join("icons"));
            let mut bytes = serde_json::to_vec_pretty(&json).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            bytes.push(b'\n');
            (bytes, projects)
        }
        // Not JSON: copied as it is, so that rustam's store meets the owner's file and not a made-up one.
        Err(_) => (raw, 0),
    };
    fs::write(tmp.join("projects.json"), bytes)?;
    sync(&tmp.join("projects.json"))?;
    let icons = match fs::read_dir(old.join("icons")) {
        Ok(icons) => Some(icons),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    if let Some(icons) = icons {
        let to = tmp.join("icons");
        fs::create_dir(&to)?;
        for entry in icons {
            let from = entry?.path();
            // Files only (a link to a file is copied as the file it points to); the old hub keeps nothing else there.
            if fs::metadata(&from)?.is_file() {
                if let Some(name) = from.file_name() {
                    copy_synced(&from, &to.join(name))?;
                }
            }
        }
        sync(&to)?;
    }
    sync(tmp)?;
    Ok(projects)
}

/// Makes `new` (`<config>/rustam`) from the old hub's configuration directory `old` (`<config>/claude-hub`):
/// `config.toml` byte for byte, `projects.json` with its badge paths pointed at the copied `icons/`, and the files of
/// `icons/`. The caller holds [`lock`] of `new`. A `new` that is there already is not touched (`AlreadyThere`). An
/// error leaves no `new` and removes the temporary directory where it can.
pub fn import_settings(old: &Path, new: &Path) -> io::Result<Settings> {
    let tmp = with_suffix(new, ".import");
    // Under the lock nobody else is filling it: what is there is the leftover of an import that died.
    match fs::remove_dir_all(&tmp) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    fs::create_dir(&tmp)?;
    let done = fill(old, new, &tmp).and_then(|projects| rename_no_replace(&tmp, new).map(|()| projects));
    match done {
        Ok(projects) => {
            if let Some(parent) = new.parent() {
                sync(parent)?;
            }
            Ok(Settings::Imported { projects })
        }
        Err(e) => {
            // The cleanup's own error is not passed off as the main one.
            let _ = fs::remove_dir_all(&tmp);
            if e.kind() == io::ErrorKind::AlreadyExists { Ok(Settings::AlreadyThere) } else { Err(e) }
        }
    }
}

/// Copies the old hub's cache index `old_cache/index.json` to `new_cache/index.json` when rustam has none yet: a
/// temporary copy hard-linked to the name, which never replaces a file. Returns whether it was copied.
pub fn import_cache_index(old_cache: &Path, new_cache: &Path) -> io::Result<bool> {
    let target = new_cache.join("index.json");
    if target.symlink_metadata().is_ok() {
        return Ok(false);
    }
    fs::create_dir_all(new_cache)?;
    let tmp = with_suffix(&target, &format!(".import-{}", std::process::id()));
    let linked = copy_synced(&old_cache.join("index.json"), &tmp).and_then(|()| fs::hard_link(&tmp, &target));
    let removed = fs::remove_file(&tmp);
    match linked {
        Ok(()) => removed.map(|()| true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    #[test]
    fn icons_are_moved_in_both_forms_and_nothing_else_changes() {
        let (old, new) = (Path::new("/c/claude-hub/icons"), Path::new("/c/rustam/icons"));
        let mut wrapped: Value = serde_json::from_str(r#"{"projects":{"/a":{"icon":"file:/c/claude-hub/icons/x.jpg","z":1},
            "/b":{"icon":"emoji:🦊"},"/c":{"icon":"folder"},"/d":{"icon":"file:/elsewhere/y.png"}},"session_names":{"s":"n"}}"#).unwrap();
        assert_eq!(move_icons(&mut wrapped, old, new), 4);
        assert_eq!(wrapped["projects"]["/a"], serde_json::json!({"icon":"file:/c/rustam/icons/x.jpg","z":1}));
        assert_eq!(wrapped["projects"]["/b"]["icon"], "emoji:🦊");
        assert_eq!(wrapped["projects"]["/c"]["icon"], "folder");
        assert_eq!(wrapped["projects"]["/d"]["icon"], "file:/elsewhere/y.png");
        assert_eq!(wrapped["session_names"], serde_json::json!({"s":"n"}));
        let mut bare: Value = serde_json::from_str(r#"{"/a":{"icon":"file:/c/claude-hub/icons/x.jpg"},"/b":{"title":"b"}}"#).unwrap();
        assert_eq!(move_icons(&mut bare, old, new), 2);
        assert_eq!(bare["/a"]["icon"], "file:/c/rustam/icons/x.jpg");
    }

    #[test]
    fn a_target_that_appears_meanwhile_is_not_replaced_and_our_directory_goes() {
        let d = TestDir::new("import", "race");
        let (old, new) = (d.join("claude-hub"), d.join("rustam"));
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("projects.json"), "{}").unwrap();
        fs::create_dir(&new).unwrap();
        let _lock = lock(&new).unwrap();
        assert_eq!(import_settings(&old, &new).unwrap(), Settings::AlreadyThere);
        assert_eq!(fs::read_dir(&new).unwrap().count(), 0, "the empty directory in place is not replaced");
        assert!(!with_suffix(&new, ".import").exists());
    }

    /// The lock is the kernel's: a second holder waits until the first one's file is gone (here: dropped; a process
    /// that dies drops it the same way), and the lock leaves nothing on disk.
    #[test]
    fn the_import_lock_is_held_by_one_at_a_time_and_ends_with_its_holder() {
        use std::os::fd::AsRawFd;
        let d = TestDir::new("import", "lock");
        let new = d.join("config").join("rustam");
        let held = lock(&new).unwrap();
        let other = fs::File::open(d.join("config")).unwrap();
        // SAFETY: `other` is an open descriptor for the calls.
        let try_lock = || unsafe { libc::flock(other.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        assert_ne!(try_lock(), 0, "held by the first");
        drop(held);
        assert_eq!(try_lock(), 0, "free once the holder is gone");
        assert_eq!(fs::read_dir(d.join("config")).unwrap().count(), 0, "the lock is not a file");
    }

    #[test]
    fn the_cache_index_is_copied_only_when_there_is_none() {
        let d = TestDir::new("import", "cache");
        let (old, new) = (d.join("old"), d.join("new"));
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("index.json"), "old").unwrap();
        assert!(import_cache_index(&old, &new).unwrap());
        assert_eq!(fs::read_to_string(new.join("index.json")).unwrap(), "old");
        fs::write(new.join("index.json"), "own").unwrap();
        assert!(!import_cache_index(&old, &new).unwrap());
        assert_eq!(fs::read_to_string(new.join("index.json")).unwrap(), "own");
        assert_eq!(fs::read_dir(&new).unwrap().count(), 1, "no temporary copy is left");
        assert!(import_cache_index(&d.join("none"), &d.join("new2")).is_err());
    }
}
