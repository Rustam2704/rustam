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
    crate::trash::sync_path(path)
}

/// Copies `from` to `to`, then makes the copy durable.
fn copy_synced(from: &Path, to: &Path) -> io::Result<()> {
    fs::copy(from, to)?;
    sync(to)
}

/// `rename(2)` that fails with `AlreadyExists` instead of replacing `to` (`renameat2` with `RENAME_NOREPLACE`): a
/// plain rename of a directory replaces an empty directory in its place.
pub(crate) fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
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
/// An `icon` of the form `file:~/REST` is first read as `file:<home>/REST`; one that lies elsewhere, and any tilde
/// badge when `home` is `None`, is kept byte for byte.
pub fn move_icons(json: &mut Value, old_icons: &Path, new_icons: &Path, home: Option<&Path>) -> usize {
    let old_prefix = format!("file:{}/", old_icons.display());
    let new_prefix = format!("file:{}/", new_icons.display());
    let Some(entries) = project_entries(json) else { return 0 };
    let mut projects = 0;
    for project in entries.values_mut().filter_map(Value::as_object_mut) {
        projects += 1;
        if let Some(Value::String(icon)) = project.get_mut("icon") {
            let expanded = match (icon.strip_prefix("file:~/"), home) {
                (Some(rest), Some(home)) => Some(format!("file:{}", home.join(rest).display())),
                _ => None,
            };
            let name = icon.strip_prefix(&old_prefix).or_else(|| expanded.as_deref().and_then(|e| e.strip_prefix(&old_prefix)));
            if let Some(name) = name {
                *icon = format!("{new_prefix}{name}");
            }
        }
    }
    projects
}

/// The number of projects in a `projects.json` (0 for a file that is not JSON): what [`fill`] reports.
fn count_projects(file: &Path) -> io::Result<usize> {
    let mut json = match serde_json::from_slice::<Value>(&fs::read(file)?) {
        Ok(json) => json,
        Err(_) => return Ok(0),
    };
    Ok(project_entries(&mut json).map_or(0, |entries| entries.values().filter(|v| v.is_object()).count()))
}

/// The error of a file system that has no `RENAME_NOREPLACE`.
fn no_replace_unsupported(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP))
}

/// Whether an import is to be finished rather than begun: `<new>.import-ready` (a complete copy of a dead import) is
/// there and `new` is missing or an empty directory. The caller holds [`lock`].
pub fn is_unfinished(new: &Path) -> bool {
    if with_suffix(new, ".import-ready").symlink_metadata().is_err() {
        return false;
    }
    match new.symlink_metadata() {
        Err(_) => true,
        Ok(m) => m.is_dir() && fs::read_dir(new).is_ok_and(|mut d| d.next().is_none()),
    }
}

/// Steps 2-4 of the fallback: `ready` (`<new>.import-ready`, a complete synced copy) becomes `new`. `mkdir` and a
/// rename over an empty directory never replace anything; a `new` that holds something is somebody else's: `ready` goes
/// and the result is `false`.
fn finish_ready(ready: &Path, new: &Path) -> io::Result<bool> {
    match fs::create_dir(new) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let empty = new.symlink_metadata().is_ok_and(|m| m.is_dir()) && fs::read_dir(new)?.next().is_none();
            if !empty {
                fs::remove_dir_all(ready)?;
                return Ok(false);
            }
        }
        Err(e) => return Err(e),
    }
    match fs::rename(ready, new) {
        Ok(()) => Ok(true),
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOTEMPTY | libc::EEXIST)) => {
            fs::remove_dir_all(ready)?;
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// Fills the temporary directory `tmp` (it exists and is empty) from the old configuration directory `old`; `new` is
/// the directory it will become. Returns the number of projects.
fn fill(old: &Path, new: &Path, tmp: &Path, home: Option<&Path>) -> io::Result<usize> {
    match copy_synced(&old.join("config.toml"), &tmp.join("config.toml")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        other => other?,
    }
    let raw = fs::read(old.join("projects.json"))?;
    let (bytes, projects) = match serde_json::from_slice::<Value>(&raw) {
        Ok(mut json) => {
            let projects = move_icons(&mut json, &old.join("icons"), &new.join("icons"), home);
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
/// error leaves no `new` and removes the temporary directory where it can. `home` is the owner's home folder, for
/// badges written as `file:~/…` (see [`move_icons`]).
pub fn import_settings(old: &Path, new: &Path, home: Option<&Path>) -> io::Result<Settings> {
    import_settings_with(old, new, home, &rename_no_replace)
}

/// [`import_settings`] with the no-replace rename as a parameter, so that the fallback for a file system without
/// `RENAME_NOREPLACE` can be tried on any file system. When `no_replace` answers "not supported", the copy is renamed
/// to `<new>.import-ready` (the name exists only for a complete, synced copy), then `mkdir new` and a rename over the
/// empty directory put it in place. A `<new>.import-ready` found at the start is a complete copy of a dead import: it
/// is put in place instead of filling again.
pub fn import_settings_with(
    old: &Path,
    new: &Path,
    home: Option<&Path>,
    no_replace: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<Settings> {
    let tmp = with_suffix(new, ".import");
    let ready = with_suffix(new, ".import-ready");
    // Under the lock nobody else is filling it: what is there is the leftover of an import that died.
    match fs::remove_dir_all(&tmp) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let placed = if ready.symlink_metadata().is_ok() {
        // Complete by its name; kept on an error, so that the next start finishes it.
        let projects = count_projects(&ready.join("projects.json"))?;
        finish_ready(&ready, new)?.then_some(projects)
    } else {
        fs::create_dir(&tmp)?;
        let done = fill(old, new, &tmp, home).and_then(|projects| match no_replace(&tmp, new) {
            Ok(()) => Ok(Some(projects)),
            Err(e) if no_replace_unsupported(&e) => {
                fs::rename(&tmp, &ready)?;
                sync(new.parent().unwrap_or(Path::new(".")))?;
                finish_ready(&ready, new).map(|placed| placed.then_some(projects))
            }
            Err(e) => Err(e),
        });
        match done {
            Ok(placed) => placed,
            Err(e) => {
                // The cleanup's own error is not passed off as the main one.
                let _ = fs::remove_dir_all(&tmp);
                if e.kind() == io::ErrorKind::AlreadyExists {
                    None
                } else {
                    return Err(e);
                }
            }
        }
    };
    let Some(projects) = placed else { return Ok(Settings::AlreadyThere) };
    if let Some(parent) = new.parent() {
        sync(parent)?;
    }
    Ok(Settings::Imported { projects })
}

/// The project roots the old hub and rustam's builds before 2026-11-25 used when `config.toml` named none: their
/// built-in default. `Config` has no default roots any more; [`carry_roots`] writes these into a config that came from
/// the old hub, so that no project of such an installation drops out of the list. They lie under the owner's home
/// folder (`<home>/ai/claude`, `<home>/ai`); the caller says which folder that is (the `HOME` of the process).
pub fn former_default_roots(home: &Path) -> [PathBuf; 2] {
    [home.join("ai/claude"), home.join("ai")]
}

/// The one-time carry of the former built-in roots ([`former_default_roots`] of `home`) into the settings the old hub's data was
/// imported into (`new`, `<config>/rustam`, from `old`, `<config>/claude-hub`): when `new/config.toml` has no `roots`
/// key (missing, or a file without it) these roots were the ones in force, and the file gets them, written in front of
/// its own bytes, which stay as they were. Nothing is done when the old hub's data is not there (no import was made
/// from it), when the key is there (whatever its value, an empty list too: that is the owner's word) or when the file
/// does not parse (the window says why; the next start looks again). Done once: the mark [`ROOTS_MARK`] in `new` says
/// so, written after the roots (or at once when the key is there already, as in a config carried before the mark
/// existed), and a marked folder is never written again — a `roots` key the owner deletes later stays deleted. The
/// caller holds [`lock`] of `new`. Returns whether the file was written. Without a home folder (`HOME` not set) the
/// roots cannot be told: nothing is written, no mark is made, and `Ok(false)` is returned, so a start that has `HOME`
/// carries them.
pub fn carry_roots(old: &Path, new: &Path, home: Option<&Path>) -> io::Result<bool> {
    let Some(home) = home else { return Ok(false) };
    let mark = new.join(ROOTS_MARK);
    if old.join("projects.json").symlink_metadata().is_err()
        || new.join("projects.json").symlink_metadata().is_err()
        || mark.symlink_metadata().is_ok()
    {
        return Ok(false);
    }
    let file = new.join("config.toml");
    let text = match fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let due = match text.parse::<toml::Table>() {
        Ok(table) => !table.contains_key("roots"),
        Err(_) => return Ok(false),
    };
    if due {
        let roots = toml::Value::Array(former_default_roots(home).iter().map(|root| toml::Value::String(root.to_string_lossy().into_owned())).collect());
        // In front: a top-level key after a `[table]` header would belong to that table.
        let carried = format!("# The project roots that applied before rustam had no built-in ones (carried over once).\nroots = {roots}\n{text}");
        crate::store::atomic_write(&file, carried.as_bytes())?;
    }
    crate::store::atomic_write(&mark, b"The project roots of Demon Watcher's settings were carried here once.\n")?;
    Ok(due)
}

/// The mark of [`carry_roots`] being done, in `<config>/rustam`, beside [`CARRIED_MARK`].
pub const ROOTS_MARK: &str = ".imported-roots";

/// The mark of [`carry_trash_and_usage`] being done, in `<config>/rustam`: the folder whose making marks the move.
pub const CARRIED_MARK: &str = ".imported-trash-and-usage";

/// What [`carry_trash_and_usage`] brought over.
#[derive(Debug, PartialEq, Eq)]
pub struct Carried {
    /// Entries of the old hub's trash now in rustam's trash.
    pub trash_entries: usize,
    /// The old hub's saved Claude usage answer became rustam's (rustam had none).
    pub usage: bool,
}

/// The step that follows a move made before rustam carried these (the move of 2026-11-23 did not): the entries of the
/// old hub's trash (`old_trash`, `~/.local/share/claude-hub/trash`) that rustam's trash (`new_trash`) does not hold
/// yet, and the old hub's last good Claude usage answer (`old_cache/claude-usage.json`) when rustam has none of its
/// own (`new_cache`), so that what was deleted in the old hub can be restored in rustam and the usage ring shows the
/// stored numbers before its first good read. Copies: the old hub's files are only read. Due only when the move was
/// made from the old hub (its `projects.json` and rustam's are there, the rule of [`carry_roots`]) and the mark
/// [`CARRIED_MARK`] is not in `new_config` yet; the mark is written when everything is in, so the step is done once
/// and an entry emptied from rustam's trash later is not brought back. A failure leaves no mark: the next start does
/// the step again and skips what is in already (entries by name, the usage file by being there). The caller holds
/// [`lock`] of `new_config`; the trash is filled under the settings folder's writers' lock, as every deletion is.
/// `None`: the step was not due.
pub fn carry_trash_and_usage(
    old_config: &Path,
    new_config: &Path,
    old_trash: &Path,
    new_trash: &Path,
    old_cache: &Path,
    new_cache: &Path,
) -> io::Result<Option<Carried>> {
    let mark = new_config.join(CARRIED_MARK);
    if old_config.join("projects.json").symlink_metadata().is_err()
        || new_config.join("projects.json").symlink_metadata().is_err()
        || mark.symlink_metadata().is_ok()
    {
        return Ok(None);
    }
    let trash_entries = {
        let _writers = crate::write::settings_lock(new_config)?;
        crate::store::sessions_fs::carry_old_trash(old_trash, new_trash)?
    };
    let usage = copy_when_missing(old_cache, new_cache, "claude-usage.json")?;
    crate::store::atomic_write(&mark, b"The trash and the saved Claude usage of Demon Watcher were copied here once.\n")?;
    Ok(Some(Carried { trash_entries, usage }))
}

/// Copies the old hub's file `old_dir/name` to `new_dir/name` when rustam has none yet: a temporary copy hard-linked to
/// the name, which never replaces a file. Returns whether it was copied. The temporary copy has one fixed name
/// (`<name>.import`) and the caller holds [`lock`], so a copy found at the start is the leftover of an import that died
/// (between the copy and its removal): it is removed first, so that a repeated run leaves the same files as one that
/// was not interrupted.
/// The old hub's cache index is not copied this way (RU-109): it is written in the old hub's cache version (2), which
/// rustam's first scan throws away (`store::index::CACHE_VERSION`), so the copy cost a read and a write for nothing.
fn copy_when_missing(old_dir: &Path, new_dir: &Path, name: &str) -> io::Result<bool> {
    let target = new_dir.join(name);
    let tmp = with_suffix(&target, ".import");
    match fs::remove_file(&tmp) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    if target.symlink_metadata().is_ok() {
        return Ok(false);
    }
    // The folder is made only for a file to put in it: without the old hub's file nothing is made.
    let source = old_dir.join(name);
    if !source.is_file() {
        return Ok(false);
    }
    let made = !new_dir.exists();
    fs::create_dir_all(new_dir)?;
    let linked = copy_synced(&source, &tmp).and_then(|()| fs::hard_link(&tmp, &target));
    let removed = fs::remove_file(&tmp);
    match linked {
        Ok(()) => removed.map(|()| true),
        Err(e) => {
            // A folder this call made and could not fill does not stay (`remove_dir` takes only an empty one).
            if made {
                let _ = fs::remove_dir(new_dir);
            }
            if e.kind() == io::ErrorKind::AlreadyExists { Ok(false) } else { Err(e) }
        }
    }
}

#[cfg(test)]
mod cache_folder_tests {
    use super::*;
    use crate::test_dir::TestDir;

    #[test]
    fn without_an_old_index_no_cache_folder_is_made() {
        let d = TestDir::new("import", "no-old-index");
        let (old, new) = (d.join("cache/claude-hub"), d.join("cache/rustam"));
        fs::create_dir_all(&old).unwrap();
        assert!(!copy_when_missing(&old, &new, "index.json").unwrap());
        assert!(!new.exists(), "nothing to put in it: no folder");
        // an index that cannot be copied (a folder in its place is no file) makes nothing either
        fs::create_dir(old.join("index.json")).unwrap();
        assert!(!copy_when_missing(&old, &new, "index.json").unwrap());
        assert!(!new.exists());
        fs::remove_dir(old.join("index.json")).unwrap();
        fs::write(old.join("index.json"), b"{}").unwrap();
        assert!(copy_when_missing(&old, &new, "index.json").unwrap());
        assert_eq!(fs::read_dir(&new).unwrap().count(), 1, "the index alone, no temporary copy");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    /// A config that came from the old hub and names no roots gets the former default once, in front of its own bytes;
    /// one that names roots (an empty list too), one that does not parse, and one with no old hub beside it are left.
    #[test]
    fn the_former_roots_are_carried_once_into_an_imported_config_without_them() {
        use crate::store::projects::load_config;
        let d = TestDir::new("import", "carry-roots");
        let home = PathBuf::from("/home/someone");
        let (old, new) = (d.join("claude-hub"), d.join("rustam"));
        fs::create_dir_all(&old).unwrap();
        fs::create_dir_all(&new).unwrap();
        let config = new.join("config.toml");
        let own = "claude_bin = \"/opt/claude\"\n# the owner's note\n[extra]\nkey = 1\n";
        fs::write(&config, own).unwrap();
        // No import was made from the old hub (its registry is not there): nothing.
        fs::write(new.join("projects.json"), "{}").unwrap();
        assert!(!carry_roots(&old, &new, Some(&home)).unwrap());
        assert_eq!(fs::read_to_string(&config).unwrap(), own);
        fs::write(old.join("projects.json"), "{}").unwrap();
        assert!(!carry_roots(&old, &new, None).unwrap(), "no home folder: nothing is carried");
        assert!(!new.join(ROOTS_MARK).exists(), "and nothing is marked");
        assert!(carry_roots(&old, &new, Some(&home)).unwrap());
        assert_eq!(former_default_roots(&home), [PathBuf::from("/home/someone/ai/claude"), PathBuf::from("/home/someone/ai")]);
        let text = fs::read_to_string(&config).unwrap();
        assert!(text.ends_with(own), "the owner's bytes stay as they were: {text}");
        let loaded = load_config(&config, None);
        assert_eq!(loaded.load_error, None);
        assert_eq!(loaded.roots, former_default_roots(&home));
        assert_eq!(loaded.claude_bin, "/opt/claude");
        assert!(new.join(ROOTS_MARK).is_file(), "the carry is marked done");
        // Once: the key is there now.
        assert!(!carry_roots(&old, &new, Some(&home)).unwrap());
        assert_eq!(fs::read_to_string(&config).unwrap(), text);
        // Once for good: the owner deletes the key afterwards (he wants no roots) and it does not come back.
        fs::write(&config, own).unwrap();
        assert!(!carry_roots(&old, &new, Some(&home)).unwrap());
        assert_eq!(fs::read_to_string(&config).unwrap(), own, "a deleted roots key stays deleted");
        fs::remove_file(new.join(ROOTS_MARK)).unwrap();
        // The owner's own roots, an empty list among them, are his word; a config carried before the mark existed has
        // the key: it gets the mark, and its file is not written.
        for named in ["roots = []\n", "roots = [\"/w\"]\n"] {
            fs::write(&config, named).unwrap();
            assert!(!carry_roots(&old, &new, Some(&home)).unwrap());
            assert_eq!(fs::read_to_string(&config).unwrap(), named);
            assert!(new.join(ROOTS_MARK).is_file(), "a config with its roots is marked done");
            fs::remove_file(new.join(ROOTS_MARK)).unwrap();
        }
        // A file that does not parse is not written over, and not marked: the next start looks again.
        fs::write(&config, "roots = [\n").unwrap();
        assert!(!carry_roots(&old, &new, Some(&home)).unwrap());
        assert_eq!(fs::read_to_string(&config).unwrap(), "roots = [\n");
        assert!(!new.join(ROOTS_MARK).exists());
        // No config at all: the roots are its only key.
        fs::remove_file(&config).unwrap();
        assert!(carry_roots(&old, &new, Some(&home)).unwrap());
        assert_eq!(load_config(&config, None).roots, former_default_roots(&home));
    }

    /// After a move made without them, the old hub's trash entries rustam's trash does not hold and its saved usage
    /// answer are copied once; the old hub's files stay as they were, an entry of the same name in rustam's trash and
    /// rustam's own usage file are kept, an unfinished old entry is no entry, and once marked nothing comes back.
    #[test]
    fn the_old_trash_and_usage_are_carried_once_into_a_moved_installation() {
        let d = TestDir::new("import", "carry-trash");
        let (old, new) = (d.join("config/claude-hub"), d.join("config/rustam"));
        let (old_trash, new_trash) = (d.join("data/claude-hub/trash"), d.join("data/rustam/trash"));
        let (old_cache, new_cache) = (d.join("cache/claude-hub"), d.join("cache/rustam"));
        let carry = || carry_trash_and_usage(&old, &new, &old_trash, &new_trash, &old_cache, &new_cache);
        let entry = |base: &Path, name: &str, text: &str| {
            fs::create_dir_all(base.join(name).join("s1/subagents")).unwrap();
            fs::write(base.join(name).join("s1.jsonl"), text).unwrap();
            fs::write(base.join(name).join("s1/subagents/a.jsonl"), "sub").unwrap();
            fs::write(base.join(name).join("manifest.json"), "{}").unwrap();
        };
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("projects.json"), "{}").unwrap();
        entry(&old_trash, "20261101-100000--p-a", "a");
        entry(&old_trash, "20261102-100000--p-b", "old b");
        fs::create_dir_all(old_trash.join("20261103-100000--p-half")).unwrap();
        fs::write(old_trash.join("20261103-100000--p-half/s1.jsonl"), "half").unwrap();
        fs::write(old_trash.join("stray-file"), "x").unwrap();
        fs::create_dir_all(&old_cache).unwrap();
        fs::write(old_cache.join("claude-usage.json"), "{\"old\":1}").unwrap();
        let old_before = (tree(&old_trash), tree(&old_cache));
        // No move from the old hub (rustam has no registry): not due, nothing made.
        assert_eq!(carry().unwrap(), None);
        assert!(!new_trash.exists() && !new_cache.exists());
        fs::create_dir_all(&new).unwrap();
        fs::write(new.join("projects.json"), "{}").unwrap();
        entry(&new_trash, "20261102-100000--p-b", "own b");
        // What a carry cut short by an exit leaves (another process's half copy).
        fs::create_dir_all(new_trash.join(".incoming-1-0")).unwrap();
        assert_eq!(carry().unwrap(), Some(Carried { trash_entries: 1, usage: true }));
        assert_eq!((tree(&old_trash), tree(&old_cache)), old_before, "the old hub's files are only read");
        assert_eq!(listing_of(&new_trash), ["20261101-100000--p-a", "20261102-100000--p-b"]);
        let a = new_trash.join("20261101-100000--p-a");
        assert_eq!(tree(&a), tree(&old_trash.join("20261101-100000--p-a")), "the entry as it was, its session folder too");
        assert_eq!(fs::read_to_string(new_trash.join("20261102-100000--p-b/s1.jsonl")).unwrap(), "own b", "rustam's entry kept");
        assert_eq!(fs::read_to_string(new_cache.join("claude-usage.json")).unwrap(), "{\"old\":1}");
        assert!(new.join(CARRIED_MARK).is_file());
        // Once: an entry emptied from rustam's trash afterwards is not brought back, a newer usage answer stays.
        fs::remove_dir_all(&a).unwrap();
        fs::write(new_cache.join("claude-usage.json"), "{\"own\":1}").unwrap();
        assert_eq!(carry().unwrap(), None);
        assert_eq!(listing_of(&new_trash), ["20261102-100000--p-b"]);
        assert_eq!(fs::read_to_string(new_cache.join("claude-usage.json")).unwrap(), "{\"own\":1}");
        // Without the mark (a carry that failed): what is in already is skipped, rustam's own usage file is kept.
        fs::remove_file(new.join(CARRIED_MARK)).unwrap();
        assert_eq!(carry().unwrap(), Some(Carried { trash_entries: 1, usage: false }));
        assert_eq!(fs::read_to_string(new_cache.join("claude-usage.json")).unwrap(), "{\"own\":1}");
        assert_eq!(listing_of(&new_trash), ["20261101-100000--p-a", "20261102-100000--p-b"]);
    }

    /// An entry that cannot be copied whole (a link inside it) is taken back and the step fails without its mark, so
    /// the next start tries again; the entries copied before it stay.
    #[test]
    fn a_trash_entry_that_cannot_be_copied_leaves_no_mark_and_no_half_entry() {
        let d = TestDir::new("import", "carry-bad");
        let (old, new) = (d.join("config/claude-hub"), d.join("config/rustam"));
        let (old_trash, new_trash) = (d.join("data/claude-hub/trash"), d.join("data/rustam/trash"));
        for dir in [&old, &new] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("projects.json"), "{}").unwrap();
        }
        let bad = old_trash.join("20261101-100000--p-bad");
        fs::create_dir_all(&bad).unwrap();
        fs::write(bad.join("manifest.json"), "{}").unwrap();
        std::os::unix::fs::symlink("/nowhere", bad.join("link")).unwrap();
        let error = carry_trash_and_usage(&old, &new, &old_trash, &new_trash, &d.join("c-old"), &d.join("c-new")).unwrap_err();
        assert!(error.to_string().contains("20261101-100000--p-bad"), "{error}");
        assert!(listing_of(&new_trash).is_empty(), "no half entry, no incoming folder");
        assert!(!new.join(CARRIED_MARK).exists());
    }

    /// The config has no built-in roots: a file without the key, or no file, walks no folder of anyone's.
    #[test]
    fn a_config_without_roots_has_none() {
        use crate::store::projects::{Config, load_config};
        let d = TestDir::new("import", "no-roots");
        fs::create_dir_all(&d).unwrap();
        assert!(Config::default().roots.is_empty());
        fs::write(d.join("config.toml"), "claude_bin = \"claude\"\n").unwrap();
        assert!(load_config(&d.join("config.toml"), None).roots.is_empty());
    }

    #[test]
    fn icons_are_moved_in_both_forms_and_nothing_else_changes() {
        let (old, new) = (Path::new("/c/claude-hub/icons"), Path::new("/c/rustam/icons"));
        let mut wrapped: Value = serde_json::from_str(r#"{"projects":{"/a":{"icon":"file:/c/claude-hub/icons/x.jpg","z":1},
            "/b":{"icon":"emoji:🦊"},"/c":{"icon":"folder"},"/d":{"icon":"file:/elsewhere/y.png"}},"session_names":{"s":"n"}}"#).unwrap();
        assert_eq!(move_icons(&mut wrapped, old, new, None), 4);
        assert_eq!(wrapped["projects"]["/a"], serde_json::json!({"icon":"file:/c/rustam/icons/x.jpg","z":1}));
        assert_eq!(wrapped["projects"]["/b"]["icon"], "emoji:🦊");
        assert_eq!(wrapped["projects"]["/c"]["icon"], "folder");
        assert_eq!(wrapped["projects"]["/d"]["icon"], "file:/elsewhere/y.png");
        assert_eq!(wrapped["session_names"], serde_json::json!({"s":"n"}));
        let mut bare: Value = serde_json::from_str(r#"{"/a":{"icon":"file:/c/claude-hub/icons/x.jpg"},"/b":{"title":"b"}}"#).unwrap();
        assert_eq!(move_icons(&mut bare, old, new, None), 2);
        assert_eq!(bare["/a"]["icon"], "file:/c/rustam/icons/x.jpg");
    }

    const TILDE: &str = r#"{"projects":{"/a":{"icon":"file:~/.config/claude-hub/icons/x.jpg"},"/b":{"icon":"file:~/pics/y.png"}}}"#;

    #[test]
    fn a_tilde_badge_in_the_old_icons_is_moved_and_one_elsewhere_is_kept() {
        let (old, new) = (Path::new("/h/.config/claude-hub/icons"), Path::new("/h/.config/rustam/icons"));
        let mut wrapped: Value = serde_json::from_str(TILDE).unwrap();
        assert_eq!(move_icons(&mut wrapped, old, new, Some(Path::new("/h"))), 2);
        assert_eq!(wrapped["projects"]["/a"]["icon"], "file:/h/.config/rustam/icons/x.jpg");
        assert_eq!(wrapped["projects"]["/b"]["icon"], "file:~/pics/y.png");
        // The old (bare) form of the file, and a home with a trailing slash.
        let mut bare: Value = serde_json::from_str(r#"{"/a":{"icon":"file:~/.config/claude-hub/icons/x.jpg"}}"#).unwrap();
        assert_eq!(move_icons(&mut bare, old, new, Some(Path::new("/h/"))), 1);
        assert_eq!(bare["/a"]["icon"], "file:/h/.config/rustam/icons/x.jpg");
    }

    #[test]
    fn without_a_home_folder_a_tilde_badge_is_kept() {
        let (old, new) = (Path::new("/h/.config/claude-hub/icons"), Path::new("/h/.config/rustam/icons"));
        let mut wrapped: Value = serde_json::from_str(TILDE).unwrap();
        move_icons(&mut wrapped, old, new, None);
        assert_eq!(wrapped, serde_json::from_str::<Value>(TILDE).unwrap());
        let mut bare: Value = serde_json::from_str(r#"{"/a":{"icon":"file:~/.config/claude-hub/icons/x.jpg"}}"#).unwrap();
        move_icons(&mut bare, old, new, None);
        assert_eq!(bare["/a"]["icon"], "file:~/.config/claude-hub/icons/x.jpg");
    }

    /// The old hub's settings in `d/claude-hub`; returns (old, new).
    fn old_settings(d: &TestDir) -> (PathBuf, PathBuf) {
        let (old, new) = (d.join("claude-hub"), d.join("rustam"));
        fs::create_dir_all(old.join("icons")).unwrap();
        fs::write(old.join("icons/x.jpg"), [1u8, 2, 3]).unwrap();
        fs::write(old.join("config.toml"), "a = 1\n").unwrap();
        fs::write(old.join("projects.json"), TILDE.replace(".config/claude-hub", "claude-hub")).unwrap();
        (old, new)
    }

    fn tree(dir: &Path) -> Vec<(String, Option<Vec<u8>>)> {
        let mut out = Vec::new();
        let mut todo = vec![dir.to_path_buf()];
        while let Some(d) = todo.pop() {
            for entry in fs::read_dir(&d).unwrap() {
                let path = entry.unwrap().path();
                let rel = path.strip_prefix(dir).unwrap().display().to_string();
                if path.is_dir() { todo.push(path); out.push((rel, None)); } else { out.push((rel, Some(fs::read(&path).unwrap()))); }
            }
        }
        out.sort();
        out
    }

    fn unsupported(_: &Path, _: &Path) -> io::Result<()> {
        Err(io::Error::from_raw_os_error(libc::EINVAL))
    }

    fn leftovers(d: &Path) -> Vec<String> {
        listing_of(d)
    }

    #[test]
    fn the_fallback_gives_the_same_tree_as_the_normal_way() {
        let (a, b) = (TestDir::new("import", "normal"), TestDir::new("import", "fallback"));
        let (old_a, new_a) = old_settings(&a);
        let (old_b, new_b) = old_settings(&b);
        // The home folder is the test folder: the tilde badge points into the old settings there.
        assert_eq!(import_settings(&old_a, &new_a, Some(&a)).unwrap(), Settings::Imported { projects: 2 });
        let _lock = lock(&new_b).unwrap();
        assert_eq!(import_settings_with(&old_b, &new_b, Some(&b), &unsupported).unwrap(), Settings::Imported { projects: 2 });
        // The badge paths differ by the test folder only.
        let text = |d: &TestDir, new: &Path| {
            let root = d.display().to_string();
            tree(new).into_iter().map(|(n, bytes)| (n, bytes.map(|b| String::from_utf8_lossy(&b).replace(&root, "<root>").into_bytes()))).collect::<Vec<_>>()
        };
        let moved = text(&a, &new_a);
        assert!(moved.iter().any(|(_, b)| b.as_deref().is_some_and(|b| String::from_utf8_lossy(b).contains("file:<root>/rustam/icons/x.jpg"))));
        assert_eq!(moved, text(&b, &new_b));
        assert_eq!(leftovers(&b), ["claude-hub", "rustam"]);
    }

    #[test]
    fn the_fallback_does_not_touch_a_target_that_holds_something() {
        let d = TestDir::new("import", "fb-there");
        let (old, new) = old_settings(&d);
        fs::create_dir(&new).unwrap();
        fs::write(new.join("own.json"), "own").unwrap();
        let _lock = lock(&new).unwrap();
        assert_eq!(import_settings_with(&old, &new, None, &unsupported).unwrap(), Settings::AlreadyThere);
        assert_eq!(tree(&new), [("own.json".to_string(), Some(b"own".to_vec()))]);
        assert_eq!(leftovers(&d), ["claude-hub", "rustam"]);
    }

    #[test]
    fn the_fallback_goes_over_an_empty_target() {
        let d = TestDir::new("import", "fb-empty");
        let (old, new) = old_settings(&d);
        fs::create_dir(&new).unwrap();
        let _lock = lock(&new).unwrap();
        assert_eq!(import_settings_with(&old, &new, None, &unsupported).unwrap(), Settings::Imported { projects: 2 });
        assert!(new.join("projects.json").is_file() && new.join("icons/x.jpg").is_file());
        assert_eq!(leftovers(&d), ["claude-hub", "rustam"]);
    }

    /// A break between step 1 and 2 (no target) and between 2 and 3 (an empty target) of the fallback: the next call
    /// puts the complete copy in place and leaves nothing over.
    #[test]
    fn a_ready_copy_of_a_dead_import_is_finished_by_the_next_call() {
        for empty_target in [false, true] {
            let d = TestDir::new("import", if empty_target { "ready-2" } else { "ready-1" });
            let (old, new) = old_settings(&d);
            let reference = TestDir::new("import", if empty_target { "ready-ref-2" } else { "ready-ref-1" });
            let (rold, rnew) = old_settings(&reference);
            import_settings(&rold, &rnew, None).unwrap();
            let ready = with_suffix(&new, ".import-ready");
            fs::create_dir_all(&ready).unwrap();
            fs::copy(rnew.join("projects.json"), ready.join("projects.json")).unwrap();
            fs::write(ready.join("config.toml"), "a = 1\n").unwrap();
            if empty_target {
                fs::create_dir(&new).unwrap();
            }
            assert!(is_unfinished(&new));
            let _lock = lock(&new).unwrap();
            // The ready copy is used as it is: no filling (the old settings may even be gone).
            fs::remove_dir_all(old.join("icons")).unwrap();
            assert_eq!(import_settings(&old, &new, None).unwrap(), Settings::Imported { projects: 2 });
            assert_eq!(listing_of(&new), ["config.toml", "projects.json"]);
            assert_eq!(leftovers(&d), ["claude-hub", "rustam"]);
            assert!(!is_unfinished(&new));
        }
    }

    fn listing_of(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn a_ready_copy_beside_a_filled_target_is_removed_and_the_target_kept() {
        let d = TestDir::new("import", "ready-there");
        let (old, new) = old_settings(&d);
        fs::create_dir_all(with_suffix(&new, ".import-ready")).unwrap();
        fs::write(with_suffix(&new, ".import-ready").join("projects.json"), "{}").unwrap();
        fs::create_dir(&new).unwrap();
        fs::write(new.join("own.json"), "own").unwrap();
        assert!(!is_unfinished(&new));
        let _lock = lock(&new).unwrap();
        assert_eq!(import_settings(&old, &new, None).unwrap(), Settings::AlreadyThere);
        assert_eq!(tree(&new), [("own.json".to_string(), Some(b"own".to_vec()))]);
        assert_eq!(leftovers(&d), ["claude-hub", "rustam"]);
    }

    #[test]
    fn a_leftover_temporary_cache_copy_is_removed_by_the_next_run() {
        let d = TestDir::new("import", "cache-left");
        let (old, new) = (d.join("old"), d.join("new"));
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("index.json"), "old").unwrap();
        fs::create_dir_all(&new).unwrap();
        fs::write(new.join("index.json.import"), "half").unwrap();
        assert!(copy_when_missing(&old, &new, "index.json").unwrap());
        assert_eq!(listing_of(&new), ["index.json"]);
        // A break after the link, before the removal: the name is there, the copy too.
        fs::write(new.join("index.json.import"), "old").unwrap();
        assert!(!copy_when_missing(&old, &new, "index.json").unwrap());
        assert_eq!(listing_of(&new), ["index.json"]);
    }

    #[test]
    fn a_target_that_appears_meanwhile_is_not_replaced_and_our_directory_goes() {
        let d = TestDir::new("import", "race");
        let (old, new) = (d.join("claude-hub"), d.join("rustam"));
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("projects.json"), "{}").unwrap();
        fs::create_dir(&new).unwrap();
        let _lock = lock(&new).unwrap();
        assert_eq!(import_settings(&old, &new, None).unwrap(), Settings::AlreadyThere);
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
        assert!(copy_when_missing(&old, &new, "index.json").unwrap());
        assert_eq!(fs::read_to_string(new.join("index.json")).unwrap(), "old");
        fs::write(new.join("index.json"), "own").unwrap();
        assert!(!copy_when_missing(&old, &new, "index.json").unwrap());
        assert_eq!(fs::read_to_string(new.join("index.json")).unwrap(), "own");
        assert_eq!(fs::read_dir(&new).unwrap().count(), 1, "no temporary copy is left");
        assert!(!copy_when_missing(&d.join("none"), &d.join("new2"), "index.json").unwrap(), "no old index: nothing to copy");
    }
}
