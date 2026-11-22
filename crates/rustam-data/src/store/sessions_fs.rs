//! Explicit transcript maintenance. Every destructive operation first keeps a copy in the hub trash.
use super::{claude_dir, types::SessionMeta};
use chrono::Local;
use std::{fs, io, io::{BufRead, BufReader, Write}, path::{Path, PathBuf}};

pub fn encode(path: &Path) -> String {
    path.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).collect()
}
pub fn trash_root() -> PathBuf { super::data_dir().join("trash") }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TrashUsage { pub entries: usize, pub bytes: u64 }

pub fn trash_usage() -> TrashUsage { trash_usage_in(&trash_root()) }
pub fn empty_trash() -> io::Result<TrashUsage> { empty_trash_in(&trash_root()) }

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

fn empty_trash_in(root: &Path) -> io::Result<TrashUsage> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(TrashUsage::default()),
        Err(error) => return Err(error),
    };
    let mut removed = TrashUsage::default();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)?;
        let bytes = entry_bytes(&path);
        if metadata.file_type().is_dir() { fs::remove_dir_all(&path)?; }
        else { fs::remove_file(&path)?; }
        removed.entries += 1;
        removed.bytes += bytes;
    }
    Ok(removed)
}

#[cfg(test)]
mod trash_usage_tests {
    use super::*;

    #[test]
    fn counts_and_empties_nested_entries() {
        let root = std::env::temp_dir().join(format!("hub-trash-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("first/nested")).unwrap();
        fs::create_dir(root.join("second")).unwrap();
        fs::write(root.join("first/nested/a"), b"abc").unwrap();
        fs::write(root.join("second/b"), b"12345").unwrap();
        let expected = TrashUsage { entries: 2, bytes: 8 };
        assert_eq!(trash_usage_in(&root), expected);
        assert_eq!(empty_trash_in(&root).unwrap(), expected);
        assert!(root.is_dir());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn missing_root_is_empty() {
        let root = std::env::temp_dir().join(format!("hub-trash-test-{}", std::process::id())).join("missing");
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

pub fn validate(session: &SessionMeta, bg_ids: &[String]) -> io::Result<(PathBuf, PathBuf)> {
    validate_with(session, bg_ids, true)
}
/// `check_recent = false` skips the "active less than a minute ago" guard: only for a session whose terminal the hub
/// itself closed (child exited) a moment ago, where the recent write is our own process's last one.
fn validate_with(session: &SessionMeta, bg_ids: &[String], check_recent: bool) -> io::Result<(PathBuf, PathBuf)> {
    let sessions_dir = claude_dir().join("sessions");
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
    let source_dir = claude_dir().join("projects").join(encode(&session.cwd));
    if fs::symlink_metadata(&source_dir)?.file_type().is_symlink() { return Err(io::Error::other("Project transcript directory symlink is unsupported")); }
    let jsonl = source_dir.join(format!("{}.jsonl", session.id));
    if fs::symlink_metadata(&jsonl)?.file_type().is_symlink() { return Err(io::Error::other("Transcript symlink is unsupported")); }
    if !jsonl.is_file() || fs::canonicalize(&jsonl)? != fs::canonicalize(&session.path)? {
        return Err(io::Error::other("Transcript path does not match the project"));
    }
    let mtime = fs::metadata(&jsonl)?.modified().map_err(io::Error::other)?;
    if check_recent && mtime.elapsed().map_or(true, |d| d < std::time::Duration::from_secs(60)) {
        return Err(io::Error::other("Session was active less than a minute ago"));
    }
    let sibling = source_dir.join(&session.id);
    if sibling.exists() && fs::symlink_metadata(&sibling)?.file_type().is_symlink() {
        return Err(io::Error::other("Session data symlink is unsupported"));
    }
    Ok((jsonl, sibling))
}
/// Copies a file or a folder with everything in it. Every copied file and folder is on disk when this returns: the
/// callers delete the original next, and a copy that a power cut can still take away is no copy.
fn copy_tree(source: &Path, target: &Path) -> io::Result<()> {
    if source.is_dir() {
        fs::create_dir_all(target)?;
        for item in fs::read_dir(source)? {
            let item = item?;
            if item.file_type()?.is_symlink() { return Err(io::Error::other("Symlinks in session data are unsupported")); }
            copy_tree(&item.path(), &target.join(item.file_name()))?;
        }
    } else { fs::copy(source, target)?; }
    fs::File::open(target)?.sync_all()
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

fn trash_copy(session: &SessionMeta, source: &Path, sibling: &Path, base: &Path, moved_to: Option<&Path>) -> io::Result<PathBuf> {
    fs::create_dir_all(base)?;
    let stamp = Local::now().format("%Y%m%d-%H%M%S");
    let prefix = format!("{stamp}-{}", encode(&session.cwd));
    let destination = (0..1000).map(|n| base.join(if n == 0 { prefix.clone() } else { format!("{prefix}-{n}") }))
        .find(|p| !p.exists()).ok_or_else(|| io::Error::other("Trash directory is full"))?;
    fs::create_dir(&destination)?;
    let filled = (|| -> io::Result<()> {
        let copied = destination.join(source.file_name().unwrap());
        fs::copy(source, &copied)?;
        if fs::metadata(&copied)?.len() != fs::metadata(source)?.len() { return Err(io::Error::other("Trash copy is incomplete")); }
        fs::File::open(&copied)?.sync_all()?;
        if sibling.exists() { copy_tree(sibling, &destination.join(&session.id))?; }
        let manifest = TrashManifest {
            id: session.id.clone(),
            cwd: session.cwd.clone(),
            path: session.path.clone(),
            moved_to: moved_to.map(Path::to_path_buf),
            time: chrono::Utc::now(),
        };
        let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
        super::atomic_write(&destination.join("manifest.json"), &manifest_bytes)?; // written, synced, then named
        fs::File::open(&destination)?.sync_all()?;
        // the copy's own name in the trash: without it a power cut keeps the files and loses the way to them
        fs::File::open(base)?.sync_all()
    })();
    // A copy that could not be finished (a full disk is the usual reason — and the usual moment to delete) is not
    // left behind: it is no backup, and it would hold the very space the owner is trying to free.
    if let Err(error) = filled {
        let _ = fs::remove_dir_all(&destination);
        return Err(error);
    }
    Ok(destination)
}
/// The trash moved from ~/.cache to ~/.local/share on 2026-10-31: carry an old trash over once.
fn migrate_old_trash() {
    let new = trash_root();
    let old = super::cache_dir().join("trash");
    if !old.is_dir() { return; }
    if let Some(parent) = new.parent() { let _ = fs::create_dir_all(parent); }
    if !new.exists() && fs::rename(&old, &new).is_ok() { return; }
    // The new trash already exists or the rename failed (e.g. EXDEV): move entry by entry, copying across filesystems.
    let _ = fs::create_dir_all(&new);
    let Ok(entries) = fs::read_dir(&old) else { return };
    for entry in entries.flatten() {
        let target = new.join(entry.file_name());
        if target.exists() { continue; }
        if fs::rename(entry.path(), &target).is_ok() { continue; }
        match copy_tree(&entry.path(), &target) {
            Ok(()) => { let _ = fs::remove_dir_all(entry.path()); },
            Err(e) => { eprintln!("trash migration {} -> {}: {e}", entry.path().display(), target.display()); let _ = fs::remove_dir_all(&target); }
        }
    }
    let _ = fs::remove_dir(&old); // only succeeds once everything moved
}
pub fn delete_to_trash(session: &SessionMeta) -> io::Result<PathBuf> {
    delete_to_trash_with_bg(session, &[])
}
pub fn delete_to_trash_with_bg(session: &SessionMeta, bg_ids: &[String]) -> io::Result<PathBuf> {
    migrate_old_trash();
    let (source, sibling) = validate(session, bg_ids)?;
    delete_validated(session, &source, &sibling, &trash_root())
}
/// Like `delete_to_trash_with_bg` for a session the hub just closed itself (its claude process has exited).
pub fn delete_closed_to_trash(session: &SessionMeta, bg_ids: &[String]) -> io::Result<PathBuf> {
    migrate_old_trash();
    let (source, sibling) = validate_with(session, bg_ids, false)?;
    delete_validated(session, &source, &sibling, &trash_root())
}
fn delete_validated(session: &SessionMeta, source: &Path, sibling: &Path, trash_root: &Path) -> io::Result<PathBuf> {
    let _change = Change;
    let trash = trash_copy(session, source, sibling, trash_root, None)?;
    // The session's folder goes first, the transcript last (the order of `move_validated`): the transcript is what
    // makes a session listed, so a removal that stops half-way leaves a session that is still there, still listed,
    // and can be deleted again — not a folder of data that nothing points to.
    if sibling.exists() { fs::remove_dir_all(sibling)?; }
    fs::remove_file(source)?;
    Ok(trash)
}
pub fn delete(session: &SessionMeta) -> io::Result<()> { delete_to_trash(session).map(|_| ()) }

pub fn move_to(session: &SessionMeta, target_project_path: &Path) -> io::Result<PathBuf> {
    move_to_with_bg(session, target_project_path, &[])
}
pub fn move_to_with_bg(session: &SessionMeta, target_project_path: &Path, bg_ids: &[String]) -> io::Result<PathBuf> {
    migrate_old_trash();
    let (source, sibling) = validate(session, bg_ids)?;
    let target = fs::canonicalize(target_project_path)?;
    move_validated(session, &target, &source, &sibling, &claude_dir().join("projects"), &trash_root())
}
fn move_validated(session: &SessionMeta, target: &Path, source: &Path, sibling: &Path,
    projects_root: &Path, trash_root: &Path) -> io::Result<PathBuf> {
    if !target.is_dir() || target == session.cwd { return Err(io::Error::other("Choose another project")); }
    let _change = Change;
    let dir = projects_root.join(encode(target));
    if dir.exists() && fs::symlink_metadata(&dir)?.file_type().is_symlink() { return Err(io::Error::other("Target transcript directory symlink is unsupported")); }
    let dest = dir.join(format!("{}.jsonl", session.id));
    let dest_sibling = dir.join(&session.id);
    if dest.exists() || dest_sibling.exists() { return Err(io::Error::new(io::ErrorKind::AlreadyExists, "Session already exists in target")); }
    let old_cwd = session.cwd.to_string_lossy();
    let new_cwd = target.to_string_lossy();
    let mut data = Vec::new();
    for line in BufReader::new(fs::File::open(source)?).split(b'\n') {
        let line = line?;
        if line.is_empty() { continue; }
        // Only a line whose top-level cwd is the old project is re-serialised; every other byte is copied as is.
        let rewritten = serde_json::from_slice::<serde_json::Value>(&line).ok().and_then(|mut val| {
            let obj = val.as_object_mut()?;
            if obj.get("cwd").and_then(|v| v.as_str()) != Some(old_cwd.as_ref()) { return None; }
            obj.insert("cwd".into(), serde_json::Value::String(new_cwd.to_string()));
            serde_json::to_string(&val).ok()
        });
        match rewritten { Some(text) => data.extend_from_slice(text.as_bytes()), None => data.extend_from_slice(&line) }
        data.push(b'\n');
    }
    trash_copy(session, source, sibling, trash_root, Some(target))?;
    fs::create_dir_all(&dir)?;
    let tmp = dir.join(format!(".{}.{}.tmp", session.id, std::process::id()));
    let write_res = (|| -> io::Result<()> {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        // created, never opened through what may stand under that name; the moved transcript is as private as the
        // original (Claude Code writes them 0600)
        let _ = fs::remove_file(&tmp);
        let mode = fs::metadata(source)?.permissions().mode() & 0o777;
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&tmp)?;
        file.set_permissions(fs::Permissions::from_mode(mode))?; // exactly the original's, whatever the umask
        file.write_all(&data)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::hard_link(&tmp, &dest) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    let _ = fs::remove_file(&tmp);
    // the transcript's name in its folder, and the folder's own name if this move made it
    for named_in in [dir.as_path(), projects_root] {
        if let Ok(dir_file) = fs::File::open(named_in) { let _ = dir_file.sync_all(); }
    }
    if sibling.exists() {
        if let Err(error) = copy_tree(sibling, &dest_sibling) {
            let _ = fs::remove_file(&dest);
            let _ = fs::remove_dir_all(&dest_sibling);
            return Err(error);
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encoding_matches_claude_directories() {
        assert_eq!(encode(Path::new("/home/user/.claude")), "-home-user--claude");
        assert_eq!(encode(Path::new("/home/user/ai/claude/setup")), "-home-user-ai-claude-setup");
    }
    #[test]
    fn trash_root_uses_data_dir() {
        let expected = dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("rustam/trash");
        assert_eq!(trash_root(), expected);
    }
    #[test]
    fn move_and_delete_keep_copies_and_rewrite_only_exact_cwd() {
        let root = std::env::temp_dir().join(format!("hub-fs-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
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
        let dest = move_validated(&meta, &target_cwd, &transcript, &sibling, &projects, &trash).unwrap();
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
        let second_trash = delete_validated(&meta, &dest, &dest.parent().unwrap().join("test-id"), &trash).unwrap();
        assert!(!dest.exists()); assert!(second_trash.join("test-id.jsonl").exists());
        assert!(second_trash.join("test-id/tool.txt").exists());
        let m2: TrashManifest = serde_json::from_slice(&fs::read(second_trash.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(m2.id, "test-id"); assert_eq!(m2.moved_to, None);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn json_cwd_rewrite_handles_spaced_keys_and_preserves_nested() {
        let root = std::env::temp_dir().join(format!("hub-cwd-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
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
        let dest = move_validated(&meta, &target_cwd, &transcript, &sibling, &projects, &trash).unwrap();
        let content = fs::read_to_string(&dest).unwrap();
        let val: serde_json::Value = serde_json::from_str(content.trim()).unwrap();
        assert_eq!(val["cwd"], target_cwd.display().to_string());
        assert_eq!(val["nested"]["cwd"], old);
        assert_eq!(val["message"]["content"], format!("my cwd is {old}"));
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    #[cfg(unix)]
    fn a_move_that_cannot_remove_the_source_keeps_both_copies() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("hub-rollback-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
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
        let res = move_validated(&meta, &target_cwd, &transcript, &sibling, &projects, &trash);
        assert!(res.is_err());
        // the destination is complete and the source could not be removed: both copies stay (never a loss)
        let dest = projects.join(encode(&target_cwd)).join("roll-id.jsonl");
        assert!(dest.exists()); assert!(transcript.exists());
        // Restore permissions to allow cleanup
        fs::set_permissions(&source_dir, fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    #[cfg(unix)]
    fn a_trash_copy_that_cannot_be_finished_is_not_left_and_every_attempt_is_counted() {
        let root = std::env::temp_dir().join(format!("hub-halfcopy-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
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
        assert!(delete_validated(&meta, &transcript, &sibling, &trash).is_err());
        assert!(changes() > before && scan.overtaken(), "a delete that stopped is a change a running scan must not miss");
        assert!(transcript.exists() && sibling.join("link").exists(), "nothing of the session was removed");
        assert_eq!(fs::read_dir(&trash).unwrap().count(), 0, "the unfinished copy is gone from the trash");
        fs::remove_file(sibling.join("link")).unwrap();
        let kept = delete_validated(&meta, &transcript, &sibling, &trash).unwrap();
        assert!(kept.join("half-id.jsonl").is_file() && kept.join("manifest.json").is_file() && !transcript.exists());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    #[cfg(unix)]
    fn move_keeps_destination_when_source_sibling_cannot_be_removed() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("hub-sibling-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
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
        let res = move_validated(&meta, &target_cwd, &transcript, &sibling, &projects, &trash);
        assert!(res.is_err());
        let dest_dir = projects.join(encode(&target_cwd));
        assert!(dest_dir.join("sib-id.jsonl").exists(), "complete destination transcript must stay");
        assert!(dest_dir.join("sib-id/locked/tool.json").exists(), "complete destination sibling must stay");
        assert!(transcript.exists(), "source transcript is untouched");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    #[cfg(unix)]
    fn delete_that_stops_in_the_session_folder_leaves_the_session_listed_and_deletable() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("hub-delete-stop-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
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
        assert!(delete_validated(&meta, &transcript, &sibling, &trash).is_err());
        assert!(transcript.exists(), "the transcript — what lists the session — is removed last");
        // the cause removed, the same delete finishes; both tries left a full copy in the trash
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        let second = delete_validated(&meta, &transcript, &sibling, &trash).unwrap();
        assert!(!transcript.exists() && !sibling.exists());
        assert!(second.join("del-id.jsonl").exists() && second.join("del-id/locked/tool.json").exists());
        for entry in fs::read_dir(&trash).unwrap().flatten() { let _ = fs::set_permissions(entry.path().join("del-id/locked"), fs::Permissions::from_mode(0o755)); }
        fs::remove_dir_all(root).unwrap();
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
        let _guard = super::super::tests::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::env::temp_dir().join(format!("hub-val-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let claude_dir = root.join("claude");
        std::env::set_var("RUSTAM_CLAUDE_DIR", &claude_dir);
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
        let err = validate(&meta, &[]).unwrap_err();
        assert_eq!(err.to_string(), "Session was active less than a minute ago");

        // Backdate mtime
        #[cfg(unix)]
        set_old_mtime(&transcript);

        // (b) Refuses if in bg_ids
        let err = validate(&meta, &[id.to_string()]).unwrap_err();
        assert_eq!(err.to_string(), "Close the session first");

        // (a) Refuses if sessions/*.json is unparsable
        let bad_session_file = sessions_dir.join("bad.json");
        fs::write(&bad_session_file, "{not json").unwrap();
        let err = validate(&meta, &[]).unwrap_err();
        assert!(err.to_string().starts_with("Cannot determine live sessions"), "{err}");

        // Refuses if sessionId is missing
        fs::write(&bad_session_file, "{\"pid\": 1234}").unwrap();
        let err = validate(&meta, &[]).unwrap_err();
        assert!(err.to_string().starts_with("Cannot determine live sessions"), "{err}");

        // A record named after a dead pid is stale and ignored even when unreadable
        let stale = sessions_dir.join("999999999.json");
        fs::write(&stale, "garbage").unwrap();
        fs::remove_file(&bad_session_file).unwrap();
        assert!(validate(&meta, &[]).is_ok());
        fs::write(&bad_session_file, "{\"sessionId\": \"other\", \"pid\": 1234}").unwrap();

        // Valid sessions file without conflicting session
        fs::write(&bad_session_file, "{\"sessionId\": \"other\", \"pid\": 1234}").unwrap();
        #[cfg(unix)]
        {
            let res = validate(&meta, &[]);
            assert!(res.is_ok());
        }

        let _ = fs::remove_dir_all(root);
    }
}

#[cfg(test)]
mod live {
    use super::*;
    /// Not a check: how long Move and Delete of a real transcript take (they run on the GTK thread).
    /// `BIG_TRANSCRIPT=/path/<id>.jsonl cargo test --lib live_move_timing -- --ignored --nocapture` — works on a copy.
    #[test]
    #[ignore]
    fn live_move_timing() {
        let Some(big) = std::env::var_os("BIG_TRANSCRIPT").map(PathBuf::from) else { panic!("set BIG_TRANSCRIPT") };
        let root = std::env::temp_dir().join(format!("hub-move-timing-{}", std::process::id()));
        let original = super::super::index::parse_session(&big).unwrap();
        let (projects, trash, target) = (root.join("projects"), root.join("trash"), root.join("target"));
        let source_dir = projects.join(encode(&original.cwd));
        fs::create_dir_all(&source_dir).unwrap(); fs::create_dir_all(&target).unwrap();
        let copy = source_dir.join(big.file_name().unwrap());
        fs::copy(&big, &copy).unwrap();
        let mut meta = super::super::index::parse_session(&copy).unwrap();
        let t = std::time::Instant::now();
        let dest = move_validated(&meta, &target, &copy, &source_dir.join(&meta.id), &projects, &trash).unwrap();
        println!("move of {} MB: {:?}", fs::metadata(&dest).unwrap().len() / 1_000_000, t.elapsed());
        meta.cwd = target.clone(); meta.path = dest.clone();
        let t = std::time::Instant::now();
        delete_validated(&meta, &dest, &dest.parent().unwrap().join(&meta.id), &trash).unwrap();
        println!("delete: {:?}", t.elapsed());
        fs::remove_dir_all(root).unwrap();
    }
}
