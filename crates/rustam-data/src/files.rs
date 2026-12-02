//! The file handling shared by the stores that keep one folder per session under a root (question sets, reports):
//! the state root, plain path parts, atomic writes of new items with time ids, and removal.
use std::{ffi::OsString, fs, io::{self, Write}, path::{Path, PathBuf}, time::{SystemTime, UNIX_EPOCH}};

/// `rename(2)` that fails with `AlreadyExists` instead of replacing `to` (`renameat2` with `RENAME_NOREPLACE`): a
/// plain rename of a directory replaces an empty directory in its place.
fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e));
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

/// `$XDG_STATE_HOME/rustam/<leaf>`, without the variable `$HOME/.local/state/rustam/<leaf>`.
pub(crate) fn state_root(env: &impl Fn(&str) -> Option<OsString>, leaf: &str) -> Result<PathBuf, String> {
    let base = match env("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(env("HOME").filter(|v| !v.is_empty()).ok_or("neither XDG_STATE_HOME nor HOME is set")?)
            .join(".local/state"),
    };
    Ok(base.join("rustam").join(leaf))
}

/// A session id (and an item id) that is one plain path part: `[A-Za-z0-9_-]`, 1 to 64 characters.
pub fn valid_session(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub(crate) fn invalid(what: &str, name: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, format!("invalid {what} {name:?}"))
}

pub(crate) fn session_dir(root: &Path, session: &str) -> io::Result<PathBuf> {
    if valid_session(session) { Ok(root.join(session)) } else { Err(invalid("session id", session)) }
}

pub(crate) fn ignore_missing(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Writes `bytes` to `path` and puts them on the disk; `new` refuses a file that is already there.
pub(crate) fn write_synced(path: &Path, bytes: &[u8], new: bool) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true);
    if new { options.create_new(true); } else { options.create(true).truncate(true); }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

pub(crate) fn sync_dir(dir: &Path) {
    if let Ok(dir) = fs::File::open(dir) { let _ = dir.sync_all(); }
}

/// Writes `bytes` as a new item `<id>.json` of the session and returns its id, `<milliseconds of now, 13 digits>-<nnn>`:
/// ids sort by time as strings. An item of the same millisecond already there (or being written) takes the next `nnn`.
/// The file is written to a dotfile and renamed into place, so a reader sees a whole file or none.
pub(crate) fn write_new(root: &Path, session: &str, bytes: &[u8], now: SystemTime) -> io::Result<String> {
    let dir = session_dir(root, session)?;
    fs::create_dir_all(&dir)?;
    let millis = now.duration_since(UNIX_EPOCH).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?.as_millis();
    for n in 0..=999u32 {
        let id = format!("{millis:013}-{n:03}");
        let temp = dir.join(format!(".{id}.tmp"));
        match write_synced(&temp, bytes, true) {
            Ok(()) => {}
            // Another writer holds this id's temp file: its item takes this id.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => { let _ = fs::remove_file(&temp); return Err(e); }
        }
        match rename_no_replace(&temp, &dir.join(format!("{id}.json"))) {
            Ok(()) => { sync_dir(&dir); return Ok(id); }
            Err(e) => {
                let _ = fs::remove_file(&temp);
                if e.kind() != io::ErrorKind::AlreadyExists { return Err(e); }
            }
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("no free id in {millis:013}-000 to -999")))
}

/// The sessions that have a folder under the root, sorted.
pub fn sessions(root: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(root) else { return Vec::new() };
    let mut names: Vec<String> = entries.flatten()
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|entry| entry.file_name().to_str().filter(|name| valid_session(name)).map(str::to_owned))
        .collect();
    names.sort();
    names
}

/// Removes the session's folder with everything in it. A missing one is not an error.
pub fn remove_session(root: &Path, session: &str) -> io::Result<()> {
    ignore_missing(fs::remove_dir_all(session_dir(root, session)?))
}
