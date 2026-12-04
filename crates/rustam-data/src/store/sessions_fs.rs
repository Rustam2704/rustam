//! Explicit transcript maintenance. Every destructive operation first keeps a copy in the hub trash.
use super::{claude_dir, types::SessionMeta};
use chrono::Local;
use std::{fs, io, io::{BufRead, BufReader, Write}, path::{Path, PathBuf}};

pub fn encode(path: &Path) -> String {
    path.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).collect()
}
pub fn trash_root(places: &crate::load::Places) -> PathBuf { places.data.join("trash") }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TrashUsage { pub entries: usize, pub bytes: u64 }

pub fn trash_usage(places: &crate::load::Places) -> TrashUsage { trash_usage_in(&trash_root(places)) }

fn entry_bytes(path: &Path) -> u64 {
    let Ok(metadata) = fs::symlink_metadata(path) else { return 0 };
    if metadata.file_type().is_file() { return metadata.len(); }
    if !metadata.file_type().is_dir() { return 0; }
    let Ok(children) = fs::read_dir(path) else { return 0 };
    children.filter_map(Result::ok).map(|entry| entry_bytes(&entry.path())).sum()
}

fn trash_usage_in(root: &Path) -> TrashUsage {
    let Ok(entries) = fs::read_dir(root) else { return TrashUsage::default() };
    let mut usage = TrashUsage::default();
    for entry in entries.flatten() {
        usage.entries += 1;
        usage.bytes += entry_bytes(&entry.path());
    }
    usage
}

/// What "empty the trash" removes: the entries the trash holds NOW, listed whole (not a lazy walk of the folder, which
/// would also yield entries made while it runs). The caller holds the settings folder's writers' lock while this runs,
/// so no deletion is filling an `.incoming-*` folder: one of another process is a leftover, one of ours is skipped.
/// A missing trash folder is an empty list.
pub fn trash_snapshot(root: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut listed = Vec::new();
    for entry in entries {
        let entry = entry?;
        if is_live_incoming(&entry.file_name()) { continue; }
        listed.push(entry.path());
    }
    Ok(listed)
}

/// Remove one entry of the trash for good; what it held. An entry that is already gone (restored meanwhile) is nothing
/// to remove, not an error.
pub fn remove_entry(path: &Path) -> io::Result<TrashUsage> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(TrashUsage::default()),
        Err(error) => return Err(error),
    };
    let bytes = entry_bytes(path);
    let gone = if metadata.file_type().is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) };
    match gone {
        Ok(()) => Ok(TrashUsage { entries: 1, bytes }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(TrashUsage::default()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod trash_usage_tests {
    use super::*;

    /// What `write::empty_trash` does without the lock: list, then remove each listed entry.
    fn empty_trash_in(root: &Path) -> io::Result<TrashUsage> {
        let mut removed = TrashUsage::default();
        for path in trash_snapshot(root)? {
            let one = remove_entry(&path)?;
            removed.entries += one.entries;
            removed.bytes += one.bytes;
        }
        Ok(removed)
    }

    #[test]
    fn counts_and_empties_nested_entries() {
        let root = crate::test_dir::TestDir::new("sessions-fs", "counts-and-empties");
        fs::create_dir_all(root.join("first/nested")).unwrap();
        fs::create_dir(root.join("second")).unwrap();
        fs::write(root.join("first/nested/a"), b"abc").unwrap();
        fs::write(root.join("second/b"), b"12345").unwrap();
        let expected = TrashUsage { entries: 2, bytes: 8 };
        assert_eq!(trash_usage_in(&root), expected);
        assert_eq!(empty_trash_in(&root).unwrap(), expected);
        assert!(root.is_dir());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn missing_root_is_empty() {
        let dir = crate::test_dir::TestDir::new("sessions-fs", "missing-root");
        let root = dir.join("missing");
        assert_eq!(trash_usage_in(&root), TrashUsage::default());
        assert_eq!(empty_trash_in(&root).unwrap(), TrashUsage::default());
    }
}

/// How many times the hub has moved or deleted a transcript, or began to and stopped half-way. A scan of the
/// transcripts that began at another number is older than what the hub did (`Scanned::overtaken`).
static CHANGES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub fn changes() -> u64 { CHANGES.load(std::sync::atomic::Ordering::SeqCst) }
/// Counts one change when it goes out of scope: on every way out of a move or a delete, a failed one included.
struct Change;
impl Drop for Change {
    fn drop(&mut self) { CHANGES.fetch_add(1, std::sync::atomic::Ordering::SeqCst); }
}

/// What the transcript was when it was checked and copied: the file (device, inode), its length and its time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen { dev: u64, ino: u64, len: u64, mtime: i64, mtime_nsec: i64 }
impl Seen {
    fn of(meta: &fs::Metadata) -> Seen {
        use std::os::unix::fs::MetadataExt;
        Seen { dev: meta.dev(), ino: meta.ino(), len: meta.len(), mtime: meta.mtime(), mtime_nsec: meta.mtime_nsec() }
    }
}
/// A session that passed `validate`, with the state of its transcript at that moment. The destructive steps take it:
/// they remove nothing unless the transcript is still exactly what was checked (`unchanged`).
#[derive(Debug, Clone)]
pub struct Validated { pub source: PathBuf, pub sibling: PathBuf, pub seen: Seen }

/// Ok while `source` is still the file, with the length and the time, that `seen` took. Claude Code appends to a
/// transcript without a lock, so a copy made after the check is not a copy of what would be removed.
/// (A window of microseconds between this check and the removal remains; no lock exists to close it.)
fn unchanged(source: &Path, seen: &Seen) -> io::Result<()> {
    if Seen::of(&fs::metadata(source)?) == *seen { return Ok(()); }
    Err(io::Error::other("The session was written to meanwhile; nothing was removed. Close the session first"))
}

/// The folder a project's transcripts really are in. Claude Code writes through a link that stands for the project's
/// folder of transcripts (one made for a folder to share another one's history), so the session is wherever the link
/// leads: the steps after this work on the real folder, and the link itself stays as it is. A link that leads nowhere
/// is said as such.
fn real_transcript_dir(dir: &Path) -> io::Result<PathBuf> {
    if !fs::symlink_metadata(dir)?.file_type().is_symlink() { return Ok(dir.to_path_buf()); }
    let real = fs::canonicalize(dir)
        .map_err(|e| io::Error::other(format!("The transcript folder {} is a link that leads nowhere: {e}", dir.display())))?;
    if !real.is_dir() { return Err(io::Error::other(format!("The transcript folder {} is a link to something that is not a folder", dir.display()))); }
    Ok(real)
}

pub fn validate(places: &crate::load::Places, session: &SessionMeta, bg_ids: &[String]) -> io::Result<Validated> {
    validate_with(places, session, bg_ids, true)
}
/// `check_recent = false` skips the "active less than a minute ago" guard: only for a session whose terminal the hub
/// itself closed (child exited) a moment ago, where the recent write is our own process's last one.
fn validate_with(places: &crate::load::Places, session: &SessionMeta, bg_ids: &[String], check_recent: bool) -> io::Result<Validated> {
    let sessions_dir = claude_dir(places).join("sessions");
    // the store's one liveness rule (`sys::proc::alive`): the pid exists, is no zombie and — when the record says
    // when its process started — is that process, not a later one that got the same pid
    let alive = |pid: u32, started: Option<u64>| crate::sys::proc::alive(pid, started);
    match fs::read_dir(&sessions_dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(io::Error::other(format!("Cannot list live sessions ({}): {e}", sessions_dir.display()))),
        Ok(entries) => for entry in entries {
            let entry = entry.map_err(|e| io::Error::other(format!("Cannot list live sessions: {e}")))?;
            let path = entry.path();
            if !path.extension().is_some_and(|e| e == "json") { continue; }
            // Claude names the file after the pid: a record whose process is gone is stale, ignore it.
            let file_pid: Option<u32> = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse().ok());
            if file_pid.is_some_and(|p| !alive(p, None)) { continue; }
            let parsed = fs::read(&path).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
            let Some(val) = parsed else {
                return Err(io::Error::other(format!("Cannot determine live sessions: unreadable {}", path.display())));
            };
            let Some(sid) = val.get("sessionId").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
                return Err(io::Error::other(format!("Cannot determine live sessions: no sessionId in {}", path.display())));
            };
            let pid = val.get("pid").and_then(|v| v.as_u64()).map(|p| p as u32).or(file_pid);
            let started = val.get("procStart").and_then(|v| v.as_str()).and_then(|s| s.parse::<u64>().ok());
            if sid == session.id && pid.is_none_or(|p| alive(p, started)) {
                return Err(io::Error::other("Close the session first"));
            }
        },
    }
    if bg_ids.iter().any(|id| id == &session.id) {
        return Err(io::Error::other("Close the session first"));
    }
    if session.id.is_empty() || !session.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(io::Error::other("Invalid session ID"));
    }
    let source_dir = real_transcript_dir(&claude_dir(places).join("projects").join(encode(&session.cwd)))?;
    let jsonl = source_dir.join(format!("{}.jsonl", session.id));
    if fs::symlink_metadata(&jsonl)?.file_type().is_symlink() { return Err(io::Error::other("Transcript symlink is unsupported")); }
    if !jsonl.is_file() || fs::canonicalize(&jsonl)? != fs::canonicalize(&session.path)? {
        return Err(io::Error::other("Transcript path does not match the project"));
    }
    let meta = fs::metadata(&jsonl)?;
    let seen = Seen::of(&meta);
    let mtime = meta.modified().map_err(io::Error::other)?;
    if check_recent && mtime.elapsed().map_or(true, |d| d < std::time::Duration::from_secs(60)) {
        return Err(io::Error::other("Session was active less than a minute ago"));
    }
    let sibling = source_dir.join(&session.id);
    if sibling.exists() && fs::symlink_metadata(&sibling)?.file_type().is_symlink() {
        return Err(io::Error::other("Session data symlink is unsupported"));
    }
    Ok(Validated { source: jsonl, sibling, seen })
}
/// Copies a file or a folder with everything in it. Every copied file and folder is on disk when this returns: the
/// callers delete the original next, and a copy that a power cut can still take away is no copy. Only folders and
/// plain files are copied, judged by what the entry itself is (`symlink_metadata`, a link is not followed): a link, a
/// pipe, a socket or a device makes the whole copy refuse, with the entry's path, before it is opened (opening a pipe
/// waits for a writer for ever) — skipping it would let the caller delete the original and with it the entry. The
/// callers remove what they had copied so far; the original is untouched.
fn copy_tree(source: &Path, target: &Path) -> io::Result<()> {
    let kind = fs::symlink_metadata(source)?.file_type();
    if kind.is_dir() {
        fs::create_dir_all(target)?;
        for item in fs::read_dir(source)? {
            let item = item?;
            copy_tree(&item.path(), &target.join(item.file_name()))?;
        }
    } else if kind.is_file() {
        fs::copy(source, target)?;
    } else if kind.is_symlink() {
        return Err(io::Error::other(format!("Symlinks in session data are unsupported: {}", source.display())));
    } else {
        return Err(io::Error::other(format!("Pipes, sockets and devices in session data are unsupported: {}", source.display())));
    }
    crate::trash::sync_path(target)
}
#[derive(serde::Serialize, serde::Deserialize, Debug)]
pub struct TrashManifest {
    pub id: String,
    pub cwd: PathBuf,
    pub path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moved_to: Option<PathBuf>,
    pub time: chrono::DateTime<chrono::Utc>,
}

/// The folder an entry is filled in; its name is never one of an entry, so an entry of the trash is always complete.
const INCOMING: &str = ".incoming-";
static INCOMING_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// An `.incoming-<pid>-<n>` folder of this very process (a deletion of ours may be filling it).
fn is_live_incoming(name: &std::ffi::OsStr) -> bool {
    let Some(rest) = name.to_str().and_then(|n| n.strip_prefix(INCOMING)) else { return false };
    rest.split('-').next().and_then(|p| p.parse::<u32>().ok()) == Some(std::process::id())
}

/// An `.incoming-<pid>-<n>` folder of another process is what a deletion cut short by an exit left behind. Every
/// caller of `trash_copy` (a deletion or a move) runs inside `Registry::write`, that is under the settings folder's
/// writers' lock, and a deletion that fails removes its own folder; emptying the trash (`write::empty_trash`) takes
/// the same lock for each entry it removes and does not touch an `.incoming-*` folder of this process. So no live
/// deletion of another process fills one: it is a leftover. Best effort: a leftover that stays is only space, and does
/// not fail the deletion.
fn remove_dead_incoming(base: &Path) {
    let Ok(entries) = fs::read_dir(base) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_str().is_some_and(|n| n.starts_with(INCOMING)) || is_live_incoming(&name) { continue; }
        let _ = fs::remove_dir_all(entry.path());
    }
}

fn trash_copy(session: &SessionMeta, source: &Path, sibling: &Path, base: &Path, moved_to: Option<&Path>) -> io::Result<PathBuf> {
    fs::create_dir_all(base)?;
    remove_dead_incoming(base);
    let stamp = Local::now().format("%Y%m%d-%H%M%S");
    let prefix = format!("{stamp}-{}", encode(&session.cwd));
    let destination = (0..1000).map(|n| base.join(if n == 0 { prefix.clone() } else { format!("{prefix}-{n}") }))
        .find(|p| !p.exists()).ok_or_else(|| io::Error::other("Trash directory is full"))?;
    let incoming = base.join(format!("{INCOMING}{}-{}", std::process::id(), INCOMING_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
    fs::create_dir(&incoming)?;
    let filled = (|| -> io::Result<()> {
        let copied = incoming.join(source.file_name().unwrap());
        fs::copy(source, &copied)?;
        if fs::metadata(&copied)?.len() != fs::metadata(source)?.len() { return Err(io::Error::other("Trash copy is incomplete")); }
        fs::File::open(&copied)?.sync_all()?;
        if sibling.exists() { copy_tree(sibling, &incoming.join(&session.id))?; }
        let manifest = TrashManifest {
            id: session.id.clone(),
            cwd: session.cwd.clone(),
            // where the transcript really was (`validate` resolved a linked folder), not the name the scan happened to
            // list it under: a restore refuses a path through a link, and one file can be listed through either
            path: source.to_path_buf(),
            moved_to: moved_to.map(Path::to_path_buf),
            time: chrono::Utc::now(),
        };
        let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
        super::atomic_write(&incoming.join("manifest.json"), &manifest_bytes)?; // written, synced, then named
        crate::trash::sync_dir(&incoming)?;
        // the entry gets its name only now that it is complete: an exit before this leaves an `.incoming-*` folder
        // (removed by the next deletion), never an entry without a manifest
        fs::rename(&incoming, &destination)?;
        // the copy's own name in the trash: without it a power cut keeps the files and loses the way to them
        crate::trash::sync_dir(base)
    })();
    // A copy that could not be finished (a full disk is the usual reason — and the usual moment to delete) is not
    // left behind: it is no backup, and it would hold the very space the owner is trying to free.
    if let Err(error) = filled {
        // before the rename the unfinished folder is ours; after it the entry is ours — never an entry that was there
        let _ = fs::remove_dir_all(if incoming.exists() { &incoming } else { &destination });
        return Err(error);
    }
    Ok(destination)
}
pub fn delete_to_trash_with_bg(places: &crate::load::Places, session: &SessionMeta, bg_ids: &[String]) -> io::Result<PathBuf> {
    let checked = validate(places, session, bg_ids)?;
    delete_validated(session, &checked, &trash_root(places))
}
/// Like `delete_to_trash_with_bg` for a session the hub just closed itself (its claude process has exited).
pub fn delete_closed_to_trash(places: &crate::load::Places, session: &SessionMeta, bg_ids: &[String]) -> io::Result<PathBuf> {
    let checked = validate_with(places, session, bg_ids, false)?;
    delete_validated(session, &checked, &trash_root(places))
}
fn delete_validated(session: &SessionMeta, checked: &Validated, trash_root: &Path) -> io::Result<PathBuf> {
    let Validated { source, sibling, seen } = checked;
    let _change = Change;
    let trash = trash_copy(session, source, sibling, trash_root, None)?;
    // Lines appended since the check are in no copy: the copy is of a state the owner did not ask to delete.
    if let Err(error) = unchanged(source, seen) {
        let _ = fs::remove_dir_all(&trash);
        return Err(error);
    }
    // The session's folder goes first, the transcript last (the order of `move_validated`): the transcript is what
    // makes a session listed, so a removal that stops half-way leaves a session that is still there, still listed,
    // and can be deleted again — not a folder of data that nothing points to.
    if sibling.exists() { fs::remove_dir_all(sibling)?; }
    fs::remove_file(source)?;
    Ok(trash)
}
pub fn move_to_with_bg(places: &crate::load::Places, session: &SessionMeta, target_project_path: &Path, bg_ids: &[String]) -> io::Result<PathBuf> {
    let checked = validate(places, session, bg_ids)?;
    let target = fs::canonicalize(target_project_path)?;
    move_validated(session, &target, &checked, &claude_dir(places).join("projects"), &trash_root(places))
}
/// `line` (one transcript line, its line end included) with the value of its top-level `cwd` replaced by `new_cwd`, when
/// that value is the string `old_cwd`; `None` when the line is to be copied as it is (not JSON, not an object, no
/// top-level `cwd`, another value). The transcript is Claude Code's file and the owner resumes the conversation from
/// it: the parse only finds where the value lies (`RawValue` is the value's own text), and every other byte of the line
/// — key order, spaces, escapes, number spelling, the line end — stays as it was.
fn with_cwd(line: &[u8], old_cwd: &str, new_cwd: &str) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(line).ok()?;
    let top: std::collections::BTreeMap<String, &serde_json::value::RawValue> = serde_json::from_str(text).ok()?;
    let value = top.get("cwd")?.get();
    if serde_json::from_str::<String>(value).ok()? != old_cwd { return None; }
    let start = value.as_ptr() as usize - text.as_ptr() as usize;
    let mut out = Vec::with_capacity(line.len() + new_cwd.len());
    out.extend_from_slice(&line[..start]);
    out.extend_from_slice(serde_json::to_string(new_cwd).ok()?.as_bytes());
    out.extend_from_slice(&line[start + value.len()..]);
    Some(out)
}
fn move_validated(session: &SessionMeta, target: &Path, checked: &Validated,
    projects_root: &Path, trash_root: &Path) -> io::Result<PathBuf> {
    let Validated { source, sibling, .. } = checked;
    if !target.is_dir() || target == session.cwd { return Err(io::Error::other("Choose another project")); }
    let _change = Change;
    let named = projects_root.join(encode(target));
    let dir = if fs::symlink_metadata(&named).is_ok() { real_transcript_dir(&named)? } else { named };
    if source.parent().and_then(|p| fs::canonicalize(p).ok()).is_some_and(|from| fs::canonicalize(&dir).is_ok_and(|to| to == from)) {
        return Err(io::Error::other(format!("Both projects keep their conversations in one folder ({}); there is nothing to move", dir.display())));
    }
    let dest = dir.join(format!("{}.jsonl", session.id));
    let dest_sibling = dir.join(&session.id);
    if dest.exists() || dest_sibling.exists() { return Err(io::Error::new(io::ErrorKind::AlreadyExists, "Session already exists in target")); }
    let old_cwd = session.cwd.to_string_lossy();
    let new_cwd = target.to_string_lossy();
    let trash = trash_copy(session, source, sibling, trash_root, Some(target))?;
    let made_dir = !dir.exists();
    // Up to the removal of the source the move is one action with its copy in the trash: a step that fails takes back
    // what this call made — the new transcript, its folder and the trash copy — so the trash never keeps the copy of a
    // move that did not happen.
    if let Err(error) = write_moved(session, &dir, &dest, &dest_sibling, checked, projects_root, &old_cwd, &new_cwd) {
        let _ = fs::remove_file(&dest);
        let _ = fs::remove_dir_all(&dest_sibling);
        if made_dir { let _ = fs::remove_dir(&dir); }
        let _ = fs::remove_dir_all(&trash);
        return Err(error);
    }
    // Remove the source sibling first. remove_dir_all may delete part of it before failing, so from here the
    // complete destination is never rolled back: a duplicate is recoverable, a half-deleted session is not.
    if sibling.exists() {
        if let Err(error) = fs::remove_dir_all(sibling) {
            return Err(io::Error::other(format!("Moved to {}, but the old session folder could not be removed: {error}", dest.display())));
        }
    }
    // The destination is complete and the source sibling is gone: never roll back from here (no copy may be lost).
    if let Err(error) = fs::remove_file(source) {
        return Err(io::Error::other(format!("Moved to {}, but the old transcript could not be removed: {error}", dest.display())));
    }
    Ok(dest)
}
/// The writing half of `move_validated`: the new transcript (with its `cwd` rewritten) and a copy of the session's
/// folder at the destination, and the check that the source did not change meanwhile. The caller takes back what this
/// made when it fails.
#[allow(clippy::too_many_arguments)]
fn write_moved(session: &SessionMeta, dir: &Path, dest: &Path, dest_sibling: &Path, checked: &Validated,
    projects_root: &Path, old_cwd: &str, new_cwd: &str) -> io::Result<()> {
    let Validated { source, sibling, seen } = checked;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{}.{}.tmp", session.id, std::process::id()));
    let write_res = (|| -> io::Result<()> {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        // created, never opened through what may stand under that name; the moved transcript is as private as the
        // original (Claude Code writes them 0600)
        let _ = fs::remove_file(&tmp);
        let mode = fs::metadata(source)?.permissions().mode() & 0o777;
        let file = fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&tmp)?;
        file.set_permissions(fs::Permissions::from_mode(mode))?; // exactly the original's, whatever the umask
        // line by line, never the whole transcript in memory; the new file is complete on disk before it is named
        let mut out = io::BufWriter::new(file);
        let mut input = BufReader::new(fs::File::open(source)?);
        let mut line = Vec::new();
        loop {
            line.clear();
            if input.read_until(b'\n', &mut line)? == 0 { break; }
            match with_cwd(&line, old_cwd, new_cwd) { Some(text) => out.write_all(&text)?, None => out.write_all(&line)? }
        }
        out.flush()?;
        out.get_ref().sync_all()
    })();
    let linked = write_res.and_then(|()| fs::hard_link(&tmp, dest));
    let _ = fs::remove_file(&tmp);
    linked?;
    // the transcript's name in its folder, and the folder's own name if this move made it
    for named_in in [dir, projects_root] {
        if let Ok(dir_file) = fs::File::open(named_in) { let _ = dir_file.sync_all(); }
    }
    if sibling.exists() { copy_tree(sibling, dest_sibling)?; }
    // Lines appended to the source since the check are in neither copy: the caller undoes this call's work.
    unchanged(source, seen)
}

#[cfg(test)]
mod tests {
    use super::*;
    /// What `validate` returns for a transcript, for tests that call the destructive step on its own.
    fn checked(source: &Path, sibling: &Path) -> Validated {
        Validated { source: source.to_path_buf(), sibling: sibling.to_path_buf(), seen: Seen::of(&fs::metadata(source).unwrap()) }
    }
    #[test]
    fn encoding_matches_claude_directories() {
        assert_eq!(encode(Path::new("/home/user/.claude")), "-home-user--claude");
        assert_eq!(encode(Path::new("/home/user/ai/claude/setup")), "-home-user-ai-claude-setup");
    }
    #[test]
    fn trash_root_uses_data_dir() {
        let dir = crate::test_dir::TestDir::new("sessions-fs", "trash-root");
        let places = crate::load::Places::under(&dir);
        assert_eq!(trash_root(&places), dir.join("data/rustam/trash"));
    }
    #[test]
    fn move_and_delete_keep_copies_and_rewrite_only_exact_cwd() {
        let root = crate::test_dir::TestDir::new("sessions-fs", "move-and-delete-copies");
        let source_cwd = root.join("source"); let target_cwd = root.join("target");
        fs::create_dir_all(&source_cwd).unwrap(); fs::create_dir_all(&target_cwd).unwrap();
        let projects = root.join("claude/projects"); let trash = root.join("cache/trash");
        let source_dir = projects.join(encode(&source_cwd)); fs::create_dir_all(&source_dir).unwrap();
        let transcript = source_dir.join("test-id.jsonl");
        let old = source_cwd.display().to_string(); let sub = source_cwd.join("nested").display().to_string();
        fs::write(&transcript, format!("{{\"cwd\":\"{old}\",\"type\":\"user\",\"timestamp\":\"2026-10-30T00:00:00Z\",\"message\":{{\"content\":\"hello\"}}}}\n{{\"cwd\":\"{sub}\",\"type\":\"assistant\"}}\n")).unwrap();
        let sibling = source_dir.join("test-id"); fs::create_dir_all(&sibling).unwrap();
        fs::write(sibling.join("tool.txt"), "kept").unwrap();
        let mut meta = super::super::index::parse_session(&transcript).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&transcript, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let dest = move_validated(&meta, &target_cwd, &checked(&transcript, &sibling), &projects, &trash).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&dest).unwrap().permissions().mode() & 0o777, 0o600, "the moved transcript is as private as the original");
            assert_eq!(fs::read_dir(dest.parent().unwrap()).unwrap().count(), 2, "transcript and session folder, no temporary file");
        }
        let content = fs::read_to_string(&dest).unwrap();
        assert!(content.contains(&format!("\"cwd\":\"{}\"", target_cwd.display())));
        assert!(content.contains(&format!("\"cwd\":\"{sub}\"")));
        assert!(!transcript.exists()); assert!(!sibling.exists());
        assert_eq!(fs::read_to_string(dest.parent().unwrap().join("test-id/tool.txt")).unwrap(), "kept");
        let first_trash = fs::read_dir(&trash).unwrap().next().unwrap().unwrap().path();
        assert!(first_trash.join("test-id.jsonl").exists()); assert!(first_trash.join("test-id/tool.txt").exists());
        let m1: TrashManifest = serde_json::from_slice(&fs::read(first_trash.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(m1.id, "test-id"); assert_eq!(m1.moved_to, Some(target_cwd.clone()));
        meta.cwd = target_cwd; meta.path = dest.clone();
        let second_trash = delete_validated(&meta, &checked(&dest, &dest.parent().unwrap().join("test-id")), &trash).unwrap();
        assert!(!dest.exists()); assert!(second_trash.join("test-id.jsonl").exists());
        assert!(second_trash.join("test-id/tool.txt").exists());
        let m2: TrashManifest = serde_json::from_slice(&fs::read(second_trash.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(m2.id, "test-id"); assert_eq!(m2.moved_to, None);
    }
    #[test]
    fn json_cwd_rewrite_handles_spaced_keys_and_preserves_nested() {
        let root = crate::test_dir::TestDir::new("sessions-fs", "json-cwd-rewrite");
        let source_cwd = root.join("source"); let target_cwd = root.join("target");
        fs::create_dir_all(&source_cwd).unwrap(); fs::create_dir_all(&target_cwd).unwrap();
        let projects = root.join("claude/projects"); let trash = root.join("cache/trash");
        let source_dir = projects.join(encode(&source_cwd)); fs::create_dir_all(&source_dir).unwrap();
        let transcript = source_dir.join("spaced-id.jsonl");
        let old = source_cwd.display().to_string();
        let json_line = format!("{{\"cwd\" : \"{old}\", \"type\":\"user\", \"nested\": {{\"cwd\": \"{old}\"}}, \"message\": {{\"content\": \"my cwd is {old}\"}}}}\n");
        fs::write(&transcript, &json_line).unwrap();
        let sibling = source_dir.join("spaced-id");
        let meta = super::super::index::parse_session(&transcript).unwrap();
        let dest = move_validated(&meta, &target_cwd, &checked(&transcript, &sibling), &projects, &trash).unwrap();
        let content = fs::read_to_string(&dest).unwrap();
        let val: serde_json::Value = serde_json::from_str(content.trim()).unwrap();
        assert_eq!(val["cwd"], target_cwd.display().to_string());
        assert_eq!(val["nested"]["cwd"], old);
        assert_eq!(val["message"]["content"], format!("my cwd is {old}"));
    }
    /// The moved transcript is the original byte for byte except the value of the top-level `cwd` that named the old
    /// project: odd key order, spaces, escapes, number spelling, garbage, a line with no `cwd`, empty lines, a CRLF
    /// line end and a last line without a line end all stay as they were.
    #[test]
    fn a_move_changes_only_the_cwd_value_and_every_other_byte_stays() {
        let root = crate::test_dir::TestDir::new("sessions-fs", "move-byte-exact");
        let source_cwd = root.join("source"); let target_cwd = root.join("target");
        fs::create_dir_all(&source_cwd).unwrap(); fs::create_dir_all(&target_cwd).unwrap();
        let projects = root.join("claude/projects"); let trash = root.join("data/trash");
        let source_dir = projects.join(encode(&source_cwd)); fs::create_dir_all(&source_dir).unwrap();
        let transcript = source_dir.join("exact-id.jsonl");
        let (old, new) = (source_cwd.display().to_string(), target_cwd.display().to_string());
        let lines = |cwd: &str| [
            format!("{{\"type\" : \"user\",   \"cwd\" :  \"{cwd}\" , \"message\":{{\"content\":\"é \\\"q\\\" \\u00e9 \\\\ {old}\"}}, \"n\": 1.50, \"x\":[1, 2 ]}}\n"),
            format!("not json {{\"cwd\":\"{old}\"}}\n"),
            "{\"type\":\"assistant\", \"z\":1e3}\n".to_string(),
            "\n".to_string(),
            format!("{{\"cwd\":\"{old}/nested\",\"nested\":{{\"cwd\":\"{old}\"}}}}\n"),
            format!("{{\"b\":2,\"cwd\":\"{cwd}\",\"a\":1}}\r\n"),
            format!("{{\"a\":\"\\u0000\",\"cwd\":\"{cwd}\"}}"),
        ].concat();
        fs::write(&transcript, lines(&old)).unwrap();
        let meta = super::super::index::parse_session(&transcript).unwrap();
        let dest = move_validated(&meta, &target_cwd, &checked(&transcript, &source_dir.join("exact-id")), &projects, &trash).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), lines(&new).into_bytes());
    }
    #[test]
    fn with_cwd_replaces_only_a_top_level_cwd_string_equal_to_the_old_one() {
        let line = |cwd: &str| format!("{{ \"cwd\":{cwd} ,\"k\":\"v\"}}\n").into_bytes();
        // the old value is spelled with escapes in the line; the new one needs escaping too
        assert_eq!(with_cwd(&line(r#""/a \"q\" ü""#), "/a \"q\" ü", "/b \"x\"").unwrap(), line(r#""/b \"x\"""#));
        assert_eq!(with_cwd(&line(r#""/other""#), "/a", "/b"), None);
        assert_eq!(with_cwd(&line("7"), "7", "/b"), None);
        assert_eq!(with_cwd(b"[\"cwd\"]\n", "/a", "/b"), None);
        assert_eq!(with_cwd(b"\xff{\"cwd\":\"/a\"}", "/a", "/b"), None);
    }
    #[test]
    #[cfg(unix)]
    fn a_move_that_cannot_remove_the_source_keeps_both_copies() {
        use std::os::unix::fs::PermissionsExt;
        let root = crate::test_dir::TestDir::new("sessions-fs", "move-source-removal");
        let source_cwd = root.join("source"); let target_cwd = root.join("target");
        fs::create_dir_all(&source_cwd).unwrap(); fs::create_dir_all(&target_cwd).unwrap();
        let projects = root.join("claude/projects"); let trash = root.join("cache/trash");
        let source_dir = projects.join(encode(&source_cwd)); fs::create_dir_all(&source_dir).unwrap();
        let transcript = source_dir.join("roll-id.jsonl");
        let old = source_cwd.display().to_string();
        fs::write(&transcript, format!("{{\"cwd\":\"{old}\",\"type\":\"user\"}}\n")).unwrap();
        let sibling = source_dir.join("roll-id");
        let meta = super::super::index::parse_session(&transcript).unwrap();
        // Make source_dir read-only so removing transcript fails with EACCES
        fs::set_permissions(&source_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let res = move_validated(&meta, &target_cwd, &checked(&transcript, &sibling), &projects, &trash);
        assert!(res.is_err());
        // the destination is complete and the source could not be removed: both copies stay (never a loss)
        let dest = projects.join(encode(&target_cwd)).join("roll-id.jsonl");
        assert!(dest.exists()); assert!(transcript.exists());
        // Restore permissions to allow cleanup
        fs::set_permissions(&source_dir, fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[test]
    #[cfg(unix)]
    fn a_trash_copy_that_cannot_be_finished_is_not_left_and_every_attempt_is_counted() {
        let root = crate::test_dir::TestDir::new("sessions-fs", "half-copy");
        let cwd = root.join("project"); fs::create_dir_all(&cwd).unwrap();
        let projects = root.join("claude/projects"); let trash = root.join("data/trash");
        let source_dir = projects.join(encode(&cwd)); fs::create_dir_all(&source_dir).unwrap();
        let transcript = source_dir.join("half-id.jsonl");
        fs::write(&transcript, format!("{{\"cwd\":\"{}\",\"type\":\"user\"}}\n", cwd.display())).unwrap();
        // a link in the session folder is refused by the copy — after the transcript itself was already copied
        let sibling = source_dir.join("half-id"); fs::create_dir_all(&sibling).unwrap();
        std::os::unix::fs::symlink("/etc/hostname", sibling.join("link")).unwrap();
        let meta = super::super::index::parse_session(&transcript).unwrap();
        let (before, scan) = (changes(), super::super::Scanned::empty());
        assert!(delete_validated(&meta, &checked(&transcript, &sibling), &trash).is_err());
        assert!(changes() > before && scan.overtaken(), "a delete that stopped is a change a running scan must not miss");
        assert!(transcript.exists() && sibling.join("link").exists(), "nothing of the session was removed");
        assert_eq!(fs::read_dir(&trash).unwrap().count(), 0, "the unfinished copy is gone from the trash");
        fs::remove_file(sibling.join("link")).unwrap();
        let kept = delete_validated(&meta, &checked(&transcript, &sibling), &trash).unwrap();
        assert!(kept.join("half-id.jsonl").is_file() && kept.join("manifest.json").is_file() && !transcript.exists());
    }
    /// A move whose new transcript cannot be written after its copy went to the trash is one action that did not
    /// happen: the copy is taken back out of the trash, the source stays, nothing is left at the destination.
    #[test]
    fn a_move_that_fails_after_its_trash_copy_takes_the_copy_back() {
        let root = crate::test_dir::TestDir::new("sessions-fs", "move-fails-after-trash");
        let (meta, transcript, sibling, projects, trash, target) = one_session(&root, "undo-id");
        // where the target project's transcripts go stands a file: the folder cannot be made, after the trash copy
        let blocked = projects.join(encode(&fs::canonicalize(&target).unwrap()));
        fs::write(&blocked, "not a folder").unwrap();
        let target = fs::canonicalize(&target).unwrap();
        assert!(move_validated(&meta, &target, &checked(&transcript, &sibling), &projects, &trash).is_err());
        assert!(trash.is_dir(), "the trash copy was made before the failing step");
        assert_eq!(fs::read_dir(&trash).unwrap().count(), 0, "the copy of a move that did not happen stays in the trash");
        assert!(transcript.is_file() && sibling.join("tool.txt").is_file(), "the source is intact");
        assert_eq!(fs::read_to_string(&blocked).unwrap(), "not a folder");
        // once the way is free the same move goes through and keeps its copy
        fs::remove_file(&blocked).unwrap();
        let dest = move_validated(&meta, &target, &checked(&transcript, &sibling), &projects, &trash).unwrap();
        assert!(dest.is_file() && !transcript.exists());
        assert_eq!(fs::read_dir(&trash).unwrap().count(), 1);
    }
    /// A pipe or a socket in the session folder is refused at once: opening a pipe waits for a writer for ever, and
    /// the copy runs under the writers' lock of the settings folder. Nothing of the session is removed or kept half-copied.
    #[test]
    #[cfg(unix)]
    fn a_pipe_or_a_socket_in_the_session_folder_refuses_the_delete_and_the_move_without_opening_it() {
        use std::os::unix::{ffi::OsStrExt, fs::{FileTypeExt, OpenOptionsExt}};
        let root = crate::test_dir::TestDir::new("sessions-fs", "special-files");
        let (meta, transcript, sibling, projects, trash, target) = one_session(&root, "pipe-id");
        let fifo = sibling.join("pipe");
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c_path` is a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        // the test folder's path is longer than a socket address may be: bind through the open folder's short name
        let folder = fs::File::open(&sibling).unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(format!("/proc/self/fd/{}/sock", std::os::fd::AsRawFd::as_raw_fd(&folder))).unwrap();
        assert!(fs::symlink_metadata(sibling.join("sock")).unwrap().file_type().is_socket());
        let (sender, receiver) = std::sync::mpsc::channel();
        let work = {
            let (meta, seen_at_check, trash, projects, target) = (meta.clone(), checked(&transcript, &sibling), trash.clone(), projects.clone(), target.clone());
            std::thread::spawn(move || {
                let deleted = delete_validated(&meta, &seen_at_check, &trash).map(|_| ());
                let moved = move_validated(&meta, &target, &seen_at_check, &projects, &trash).map(|_| ());
                sender.send((deleted, moved)).unwrap();
            })
        };
        let answer = receiver.recv_timeout(std::time::Duration::from_secs(10));
        if answer.is_err() { let _ = fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&fifo); } // let the stuck copy go
        let (deleted, moved) = answer.expect("the copy opened a pipe and waits for a writer");
        work.join().unwrap();
        for error in [deleted.unwrap_err(), moved.unwrap_err()] {
            assert!(error.to_string().starts_with("Pipes, sockets and devices in session data are unsupported"), "{error}");
        }
        assert!(transcript.is_file() && sibling.join("tool.txt").is_file(), "nothing of the session was removed");
        assert!(!projects.join(encode(&target)).join("pipe-id.jsonl").exists() && !projects.join(encode(&target)).join("pipe-id").exists(), "nothing is left at the destination");
        assert_eq!(fs::read_dir(&trash).unwrap().count(), 0, "no half-made copy is left in the trash");
    }
    #[test]
    #[cfg(unix)]
    fn move_keeps_destination_when_source_sibling_cannot_be_removed() {
        use std::os::unix::fs::PermissionsExt;
        let root = crate::test_dir::TestDir::new("sessions-fs", "move-sibling-removal");
        let source_cwd = root.join("source"); let target_cwd = root.join("target");
        fs::create_dir_all(&source_cwd).unwrap(); fs::create_dir_all(&target_cwd).unwrap();
        let projects = root.join("claude/projects"); let trash = root.join("cache/trash");
        let source_dir = projects.join(encode(&source_cwd)); fs::create_dir_all(&source_dir).unwrap();
        let transcript = source_dir.join("sib-id.jsonl");
        let old = source_cwd.display().to_string();
        fs::write(&transcript, format!("{{\"cwd\":\"{old}\",\"type\":\"user\"}}\n")).unwrap();
        let sibling = source_dir.join("sib-id");
        let locked = sibling.join("locked"); fs::create_dir_all(&locked).unwrap();
        fs::write(locked.join("tool.json"), "{}").unwrap();
        fs::write(sibling.join("first.json"), "{}").unwrap();
        let meta = super::super::index::parse_session(&transcript).unwrap();
        // a read-only subdirectory makes remove_dir_all fail after it may already have removed siblings
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        let res = move_validated(&meta, &target_cwd, &checked(&transcript, &sibling), &projects, &trash);
        assert!(res.is_err());
        let dest_dir = projects.join(encode(&target_cwd));
        assert!(dest_dir.join("sib-id.jsonl").exists(), "complete destination transcript must stay");
        assert!(dest_dir.join("sib-id/locked/tool.json").exists(), "complete destination sibling must stay");
        assert!(transcript.exists(), "source transcript is untouched");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[test]
    #[cfg(unix)]
    fn delete_that_stops_in_the_session_folder_leaves_the_session_listed_and_deletable() {
        use std::os::unix::fs::PermissionsExt;
        let root = crate::test_dir::TestDir::new("sessions-fs", "delete-session-removal");
        let (projects, trash, cwd) = (root.join("projects"), root.join("trash"), root.join("project"));
        fs::create_dir_all(&cwd).unwrap();
        let source_dir = projects.join(encode(&cwd)); fs::create_dir_all(&source_dir).unwrap();
        let transcript = source_dir.join("del-id.jsonl");
        fs::write(&transcript, format!("{{\"cwd\":\"{}\",\"type\":\"user\"}}\n", cwd.display())).unwrap();
        let sibling = source_dir.join("del-id");
        let locked = sibling.join("locked"); fs::create_dir_all(&locked).unwrap();
        fs::write(locked.join("tool.json"), "{}").unwrap();
        let meta = super::super::index::parse_session(&transcript).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        assert!(delete_validated(&meta, &checked(&transcript, &sibling), &trash).is_err());
        assert!(transcript.exists(), "the transcript — what lists the session — is removed last");
        // the cause removed, the same delete finishes; both tries left a full copy in the trash
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        let second = delete_validated(&meta, &checked(&transcript, &sibling), &trash).unwrap();
        assert!(!transcript.exists() && !sibling.exists());
        assert!(second.join("del-id.jsonl").exists() && second.join("del-id/locked/tool.json").exists());
        for entry in fs::read_dir(&trash).unwrap().flatten() { let _ = fs::set_permissions(entry.path().join("del-id/locked"), fs::Permissions::from_mode(0o755)); }
    }
    /// A project with one transcript and a session folder; returns (meta, transcript, sibling, projects, trash, target).
    fn one_session(root: &Path, id: &str) -> (SessionMeta, PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
        let (source_cwd, target_cwd) = (root.join("source"), root.join("target"));
        fs::create_dir_all(&source_cwd).unwrap(); fs::create_dir_all(&target_cwd).unwrap();
        let (projects, trash) = (root.join("claude/projects"), root.join("data/trash"));
        let source_dir = projects.join(encode(&source_cwd)); fs::create_dir_all(&source_dir).unwrap();
        let transcript = source_dir.join(format!("{id}.jsonl"));
        fs::write(&transcript, format!("{{\"cwd\":\"{}\",\"type\":\"user\"}}\n", source_cwd.display())).unwrap();
        let sibling = source_dir.join(id); fs::create_dir_all(&sibling).unwrap();
        fs::write(sibling.join("tool.txt"), "kept").unwrap();
        let meta = super::super::index::parse_session(&transcript).unwrap();
        (meta, transcript, sibling, projects, trash, target_cwd)
    }
    fn append_line(path: &Path) {
        let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(b"{\"type\":\"assistant\",\"late\":true}\n").unwrap();
    }
    #[test]
    fn a_transcript_written_after_the_check_is_not_deleted() {
        let root = crate::test_dir::TestDir::new("sessions-fs", "written-after-check-delete");
        let (meta, transcript, sibling, _, trash, _) = one_session(&root, "late-id");
        let seen_at_check = checked(&transcript, &sibling);
        append_line(&transcript);
        let error = delete_validated(&meta, &seen_at_check, &trash).unwrap_err();
        assert!(error.to_string().contains("The session was written to meanwhile; nothing was removed. Close the session first"), "{error}");
        assert!(fs::read_to_string(&transcript).unwrap().contains("\"late\":true"), "the appended line is still there");
        assert!(sibling.join("tool.txt").is_file(), "the session folder is untouched");
        assert_eq!(fs::read_dir(&trash).unwrap().count(), 0, "the copy of the older state is not kept");
    }
    #[test]
    fn a_transcript_written_after_the_check_is_not_moved() {
        let root = crate::test_dir::TestDir::new("sessions-fs", "written-after-check-move");
        let (meta, transcript, sibling, projects, trash, target) = one_session(&root, "late-id");
        let seen_at_check = checked(&transcript, &sibling);
        append_line(&transcript);
        let error = move_validated(&meta, &target, &seen_at_check, &projects, &trash).unwrap_err();
        assert!(error.to_string().contains("The session was written to meanwhile; nothing was removed. Close the session first"), "{error}");
        let dest_dir = projects.join(encode(&target));
        assert!(!dest_dir.join("late-id.jsonl").exists() && !dest_dir.join("late-id").exists(), "nothing of the move is left at the destination");
        assert_eq!(fs::read_dir(&trash).unwrap().count(), 0, "the copy of the older state is not kept");
        assert!(fs::read_to_string(&transcript).unwrap().contains("\"late\":true"), "the source keeps the appended line");
        assert!(sibling.join("tool.txt").is_file(), "the source folder is untouched");
    }
    #[test]
    fn a_half_made_trash_entry_is_never_seen_as_an_entry() {
        let root = crate::test_dir::TestDir::new("sessions-fs", "half-made-entry");
        let (meta, transcript, sibling, _, trash, _) = one_session(&root, "half-id");
        // what an exit in the middle of a deletion left in an earlier run (another process)
        fs::create_dir_all(trash.join(".incoming-1-0")).unwrap();
        fs::write(trash.join(".incoming-1-0/half-id.jsonl"), "x").unwrap();
        let kept = delete_validated(&meta, &checked(&transcript, &sibling), &trash).unwrap();
        assert!(!trash.join(".incoming-1-0").exists(), "the leftover of a dead process is removed");
        let entries: Vec<_> = fs::read_dir(&trash).unwrap().flatten().map(|e| e.path()).collect();
        assert_eq!(entries, vec![kept.clone()], "the root holds exactly the one complete entry");
        assert!(kept.join("manifest.json").is_file() && kept.join("half-id.jsonl").is_file());
    }
    #[cfg(unix)]
    fn set_old_mtime(path: &Path) {
        use std::os::unix::ffi::OsStrExt;
        #[repr(C)]
        #[derive(Copy, Clone)]
        struct Timespec {
            tv_sec: i64,
            tv_nsec: i64,
        }
        unsafe extern "C" {
            fn utimensat(dirfd: i32, pathname: *const std::ffi::c_char, times: *const Timespec, flags: i32) -> i32;
        }
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        let past = Timespec { tv_sec: 1_000_000, tv_nsec: 0 };
        let times = [past, past];
        unsafe {
            utimensat(-100, c_path.as_ptr(), times.as_ptr(), 0);
        }
    }
    #[test]
    fn validate_fails_closed_rules() {
        let root = crate::test_dir::TestDir::new("sessions-fs", "validate-fails-closed");
        let claude_dir = root.join("claude");
        let places = crate::load::Places::under(&root);
        let sessions_dir = claude_dir.join("sessions");
        let projects_dir = claude_dir.join("projects");
        let cwd = root.join("proj");
        fs::create_dir_all(&cwd).unwrap();
        let proj_enc = encode(&cwd);
        let proj_sessions = projects_dir.join(&proj_enc);
        fs::create_dir_all(&proj_sessions).unwrap();
        fs::create_dir_all(&sessions_dir).unwrap();

        let id = "val-session-id";
        let transcript = proj_sessions.join(format!("{id}.jsonl"));
        fs::write(&transcript, format!("{{\"cwd\":\"{}\",\"type\":\"user\",\"timestamp\":\"2026-10-30T00:00:00Z\",\"message\":{{\"content\":\"test\"}}}}\n", cwd.display())).unwrap();

        let meta = SessionMeta {
            id: id.into(),
            path: transcript.clone(),
            cwd: cwd.clone(),
            title: "Test".into(),
            name: String::new(),
            renamed_at: None,
            first_prompt: "test".into(),
            last_text: "".into(),
            last_activity: chrono::Utc::now(),
            started: chrono::Utc::now(),
            git_branch: None,
            msg_count: 1,
            bytes: 100,
            is_delegate: false, headless: false,
        };

        // (c) Fresh mtime refuses
        let err = validate(&places, &meta, &[]).unwrap_err();
        assert_eq!(err.to_string(), "Session was active less than a minute ago");

        // Backdate mtime
        #[cfg(unix)]
        set_old_mtime(&transcript);

        // (b) Refuses if in bg_ids
        let err = validate(&places, &meta, &[id.to_string()]).unwrap_err();
        assert_eq!(err.to_string(), "Close the session first");

        // (a) Refuses if sessions/*.json is unparsable
        let bad_session_file = sessions_dir.join("bad.json");
        fs::write(&bad_session_file, "{not json").unwrap();
        let err = validate(&places, &meta, &[]).unwrap_err();
        assert!(err.to_string().starts_with("Cannot determine live sessions"), "{err}");

        // Refuses if sessionId is missing
        fs::write(&bad_session_file, "{\"pid\": 1234}").unwrap();
        let err = validate(&places, &meta, &[]).unwrap_err();
        assert!(err.to_string().starts_with("Cannot determine live sessions"), "{err}");

        // A record named after a dead pid is stale and ignored even when unreadable
        let stale = sessions_dir.join("999999999.json");
        fs::write(&stale, "garbage").unwrap();
        fs::remove_file(&bad_session_file).unwrap();
        assert!(validate(&places, &meta, &[]).is_ok());
        fs::write(&bad_session_file, "{\"sessionId\": \"other\", \"pid\": 1234}").unwrap();

        // Valid sessions file without conflicting session
        fs::write(&bad_session_file, "{\"sessionId\": \"other\", \"pid\": 1234}").unwrap();
        #[cfg(unix)]
        {
            let res = validate(&places, &meta, &[]);
            assert!(res.is_ok());
        }

    }

    /// A project's folder of transcripts that is a link to another folder (made outside the hub, so that a project
    /// shares another one's history): the session is deleted where the link leads, the link and the other folder's
    /// sessions stay; a move into such a project writes where the link leads.
    #[test]
    fn linked_transcript_folder_deletes_and_receives_through_the_link() {
        let root = crate::test_dir::TestDir::new("sessions-fs", "linked-transcript-folder");
        let places = crate::load::Places::under(&root);
        let projects = root.join("claude/projects");
        let cwd = root.join("linked"); fs::create_dir_all(&cwd).unwrap();
        let other = root.join("other"); fs::create_dir_all(&other).unwrap();
        let real = projects.join(encode(&other)); fs::create_dir_all(&real).unwrap();
        let link = projects.join(encode(&cwd));
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let line = |cwd: &Path| format!("{{\"cwd\":\"{}\",\"type\":\"user\",\"timestamp\":\"2026-10-30T00:00:00Z\",\"message\":{{\"content\":\"x\"}}}}\n", cwd.display());
        fs::write(real.join("other-id.jsonl"), line(&other)).unwrap();
        let transcript = real.join("linked-id.jsonl");
        fs::write(&transcript, line(&cwd)).unwrap();
        fs::create_dir_all(real.join("linked-id")).unwrap(); fs::write(real.join("linked-id/tool.txt"), "kept").unwrap();
        set_old_mtime(&transcript);
        // listed through the link, as the scan finds it
        let mut meta = super::super::index::parse_session(&link.join("linked-id.jsonl")).unwrap();
        meta.path = link.join("linked-id.jsonl");
        let trashed = delete_to_trash_with_bg(&places, &meta, &[]).unwrap();
        assert!(!transcript.exists() && !real.join("linked-id").exists(), "the session is gone where the link leads");
        assert!(trashed.join("linked-id.jsonl").exists() && trashed.join("linked-id/tool.txt").exists());
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "the link stays");
        assert!(real.join("other-id.jsonl").exists(), "the other project's session stays");
        // the trash keeps where the file really was, so the hub's restore (which refuses a path through a link) brings it back
        let manifest: TrashManifest = serde_json::from_slice(&fs::read(trashed.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest.path, fs::canonicalize(&real).unwrap().join("linked-id.jsonl"));
        let entry = crate::restore::list_in(&trash_root(&places)).entries.into_iter().next().unwrap();
        crate::restore::restore_in(&entry, &projects).unwrap();
        assert!(transcript.exists() && real.join("linked-id/tool.txt").exists(), "restored where it was");
        // two projects that keep their conversations in one folder: nothing to move, said as such
        let restored = super::super::index::parse_session(&transcript).unwrap();
        set_old_mtime(&transcript);
        let err = move_validated(&restored, &other, &checked(&transcript, &real.join("linked-id")), &projects, &trash_root(&places)).unwrap_err();
        assert!(err.to_string().contains("in one folder"), "{err}");
        // a move into the linked project lands in the real folder, through the link
        let third = root.join("third"); fs::create_dir_all(&third).unwrap();
        fs::create_dir_all(projects.join(encode(&third))).unwrap();
        let mover = projects.join(encode(&third)).join("mover-id.jsonl");
        fs::write(&mover, line(&third)).unwrap();
        let moving = super::super::index::parse_session(&mover).unwrap();
        let dest = move_validated(&moving, &cwd, &checked(&mover, &projects.join(encode(&third)).join("mover-id")), &projects, &trash_root(&places)).unwrap();
        assert_eq!(dest, real.join("mover-id.jsonl"));
        assert!(fs::read_to_string(&dest).unwrap().contains(&format!("\"cwd\":\"{}\"", cwd.display())));
        // a link that leads nowhere is said as such
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(root.join("gone"), &link).unwrap();
        assert!(validate(&places, &meta, &[]).unwrap_err().to_string().contains("leads nowhere"));
    }
}

