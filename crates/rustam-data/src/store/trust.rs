//! Pre-approve Claude Code's "Quick safety check: do you trust this folder?" dialog.
//!
//! The CLI stores the answer per working directory in `~/.claude.json` under
//! `projects.<cwd>.hasTrustDialogAccepted`. The hub only ever starts `claude` in folders
//! the owner picked, so it writes the flag before spawning. Format is unofficial (verified
//! against Claude Code 2.1.312); unknown keys are preserved as-is.
//!
//! The file is not the hub's: running Claude Code processes rewrite it all the time. A write takes the lock they take
//! (`~/.claude.json.lock`, a folder made by `mkdir`: the `proper-lockfile` protocol of Claude Code 2.1.322, which
//! keeps it fresh by touching its time and calls it abandoned when that time is over 10 s old), and refuses to
//! replace the file when it is not the one that was read.
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// When Claude Code takes a lock of this kind as abandoned: its time is older than this (`stale` of `proper-lockfile`,
/// 10 s by default, which Claude Code's config lock keeps).
const LOCK_STALE: Duration = Duration::from_secs(10);

/// What identifies the file as it was read: device, inode, size, time of change with nanoseconds.
type Seen = (u64, u64, u64, i64, i64);

fn seen(meta: &fs::Metadata) -> Seen { (meta.dev(), meta.ino(), meta.size(), meta.mtime(), meta.mtime_nsec()) }

/// The lock Claude Code takes on `~/.claude.json`: the file's path (not resolved) and `.lock`.
fn lock_path(claude_json: &Path) -> PathBuf {
    let mut name = claude_json.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

fn locked() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "~/.claude.json is locked by another Claude Code process")
}

/// How long a write waits for a lock Claude Code holds, and how often it asks. This is the one place the hub waits by
/// asking again, and it is lawful here: the lock is a folder of another program's protocol (`proper-lockfile`), which
/// gives no notice when it is let go, so `mkdir` again is the only way to learn it. Claude Code holds it for
/// milliseconds but writes `~/.claude.json` often, so a single refusal would show the owner Claude's own trust
/// question in the new tab. The wait is bounded: past it the refusal (`WouldBlock`) stands.
const LOCK_WAIT: Duration = Duration::from_secs(2);
/// The time between two attempts at the lock (`LOCK_WAIT`).
const LOCK_STEP: Duration = Duration::from_millis(50);

/// The lock folder while we hold it; removed (`rmdir`, as Claude Code does) when this drops.
struct Lock { path: PathBuf, since: Instant }
impl Lock {
    /// `try_take`, asked again after each `pause(LOCK_STEP)` while Claude Code holds the lock, for `LOCK_WAIT` in all
    /// (`pause` sleeps; a test gives its own so that it does not). Only a held lock is waited for: any other error
    /// is the answer at once.
    fn take(path: &Path, mut pause: impl FnMut(Duration)) -> io::Result<Self> {
        let mut waited = Duration::ZERO;
        loop {
            match Lock::try_take(path) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && waited < LOCK_WAIT => {
                    pause(LOCK_STEP);
                    waited += LOCK_STEP;
                }
                other => return other,
            }
        }
    }
    /// One attempt, as Claude Code's first: `mkdir`; when the folder exists and is not abandoned, a refusal; an
    /// abandoned one is removed and `mkdir` is tried once more.
    fn try_take(path: &Path) -> io::Result<Self> {
        let made = |path: &Path| Lock { path: path.to_path_buf(), since: Instant::now() };
        match fs::create_dir(path) {
            Ok(()) => return Ok(made(path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        match fs::metadata(path) {
            Ok(meta) => {
                let age = meta.modified()?.elapsed().unwrap_or(Duration::ZERO);
                if age <= LOCK_STALE {
                    return Err(locked());
                }
                match fs::remove_dir(path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        match fs::create_dir(path) {
            Ok(()) => Ok(made(path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(locked()),
            Err(e) => Err(e),
        }
    }
    /// A lock not touched for `LOCK_STALE` can be taken from us by another process; we do not touch it (the write is
    /// short), so past that time what we do is no longer exclusive.
    fn still_ours(&self) -> io::Result<()> {
        if self.since.elapsed() >= LOCK_STALE {
            return Err(io::Error::other("the lock on ~/.claude.json was held past its stale time"));
        }
        Ok(())
    }
}
impl Drop for Lock {
    fn drop(&mut self) { let _ = fs::remove_dir(&self.path); }
}

/// Reads `path` (one `fstat` and one read on the same handle) and sets the trust of `cwd`. `None`: the file does not
/// exist yet (claude never ran: let it create the file itself) or the folder is already trusted. `Some`: the new text
/// and what the file was when it was read.
fn plan(path: &Path, cwd: &Path) -> io::Result<Option<(Vec<u8>, Seen)>> {
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let was = seen(&file.metadata()?);
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let mut root: Value = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    let Some(object) = root.as_object_mut() else {
        return Err(io::Error::other("~/.claude.json is not a JSON object"));
    };
    let projects = object.entry("projects").or_insert_with(|| json!({}));
    let Some(projects) = projects.as_object_mut() else {
        return Err(io::Error::other("~/.claude.json: projects is not an object"));
    };
    let key = cwd.to_string_lossy().into_owned();
    let entry = projects.entry(key).or_insert_with(|| json!({ "allowedTools": [] }));
    let Some(entry) = entry.as_object_mut() else {
        return Err(io::Error::other("~/.claude.json: project entry is not an object"));
    };
    let mut changed = false;
    if entry.get("hasTrustDialogAccepted").and_then(Value::as_bool) != Some(true) {
        entry.insert("hasTrustDialogAccepted".into(), Value::Bool(true));
        changed = true;
    }
    if object.get("hasSeenAutoDefaultNudge").and_then(Value::as_bool) != Some(true) {
        object.insert("hasSeenAutoDefaultNudge".into(), Value::Bool(true));
        changed = true;
    }
    if !changed {
        return Ok(None);
    }
    Ok(Some((serde_json::to_vec_pretty(&root)?, was)))
}

/// Marks `cwd` as trusted. Returns `Ok(true)` when the file was changed, `Ok(false)` when the
/// folder was already trusted or `~/.claude.json` does not exist yet (claude never ran: let it
/// create the file itself). The lock Claude Code holds is waited for up to `LOCK_WAIT` (`Lock::take`); when it is
/// still held then (`WouldBlock`), or the file changed while it was being updated, the answer is an error and the
/// file is left as it is. It sleeps, so the caller is a worker thread (`ui/trust.rs`), never the window's.
pub fn ensure_trusted(claude_json: &Path, cwd: &Path) -> io::Result<bool> {
    ensure_trusted_with(claude_json, cwd, std::thread::sleep, || {})
}

/// `ensure_trusted`; `pause` is how the wait for the lock passes (a test counts it, and does not sleep); `after_read`
/// runs between the read under the lock and the write (a test changes the file there).
fn ensure_trusted_with(claude_json: &Path, cwd: &Path, pause: impl FnMut(Duration), after_read: impl FnOnce()) -> io::Result<bool> {
    let path = fs::canonicalize(claude_json).unwrap_or_else(|_| claude_json.to_path_buf());
    // a folder already trusted takes no lock: only a write needs it
    if plan(&path, cwd)?.is_none() {
        return Ok(false);
    }
    let lock = Lock::take(&lock_path(claude_json), pause)?;
    let Some((out, was)) = plan(&path, cwd)? else {
        return Ok(false);
    };
    after_read();
    super::atomic_write_checked(&path, &out, || {
        lock.still_ours()?;
        if seen(&fs::metadata(&path)?) != was {
            return Err(io::Error::other("~/.claude.json changed while it was being updated"));
        }
        Ok(())
    })?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    const SAMPLE: &[u8] = br#"{"zeta": [1, 2, 3], "numStartups": 3, "alpha": {"deep": [true, null, 1.5]}, "projects": {"/a": {"allowedTools": [], "hasTrustDialogAccepted": false}}}"#;

    fn lock_of(file: &Path) -> PathBuf { lock_path(file) }

    #[test]
    fn marks_new_and_existing_entries() {
        let dir = crate::test_dir::TestDir::new("trust", "marks-entries");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("claude.json");
        fs::write(&file, br#"{"numStartups": 3, "projects": {"/a": {"allowedTools": [], "hasTrustDialogAccepted": false}}}"#).unwrap();
        assert!(ensure_trusted(&file, Path::new("/a")).unwrap());
        assert!(ensure_trusted(&file, Path::new("/b/c")).unwrap());
        assert!(!ensure_trusted(&file, Path::new("/a")).unwrap());
        let v: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(v["numStartups"], 3);
        assert_eq!(v["projects"]["/a"]["hasTrustDialogAccepted"], true);
        assert_eq!(v["projects"]["/b/c"]["hasTrustDialogAccepted"], true);
        assert_eq!(v["projects"]["/b/c"]["allowedTools"], json!([]));
        assert_eq!(v["hasSeenAutoDefaultNudge"], true);
        assert!(!lock_of(&file).exists(), "the lock is taken off after the write");
    }
    #[test]
    fn keeps_other_keys_in_order_and_values_whole() {
        let dir = crate::test_dir::TestDir::new("trust", "keeps-order");
        let file = dir.join("claude.json");
        fs::write(&file, SAMPLE).unwrap();
        assert!(ensure_trusted(&file, Path::new("/a")).unwrap());
        let before: Value = serde_json::from_slice(SAMPLE).unwrap();
        let after: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let keys: Vec<&String> = after.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["zeta", "numStartups", "alpha", "projects", "hasSeenAutoDefaultNudge"]);
        for key in ["zeta", "numStartups", "alpha"] {
            assert_eq!(after[key], before[key]);
        }
        assert_eq!(after["projects"]["/a"]["hasTrustDialogAccepted"], true);
        assert!(!lock_of(&file).exists());
    }
    #[test]
    fn a_held_lock_refuses_and_leaves_the_file() {
        let dir = crate::test_dir::TestDir::new("trust", "held-lock");
        let file = dir.join("claude.json");
        fs::write(&file, SAMPLE).unwrap();
        fs::create_dir(lock_of(&file)).unwrap();
        let mut waited = Duration::ZERO;
        let error = ensure_trusted_with(&file, Path::new("/b"), |d| waited += d, || {}).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(waited, LOCK_WAIT, "it asked again for the whole wait and no longer");
        assert_eq!(fs::read(&file).unwrap(), SAMPLE);
        assert!(lock_of(&file).is_dir(), "a lock that is not ours stays");
    }
    #[test]
    fn a_lock_let_go_while_waiting_is_taken_and_the_trust_written() {
        let dir = crate::test_dir::TestDir::new("trust", "released-lock");
        let file = dir.join("claude.json");
        fs::write(&file, SAMPLE).unwrap();
        let lock = lock_of(&file);
        fs::create_dir(&lock).unwrap();
        let mut pauses = 0;
        // Claude Code lets go of its lock during the second pause: the third attempt takes it
        let written = ensure_trusted_with(&file, Path::new("/b"), |d| {
            assert_eq!(d, LOCK_STEP);
            pauses += 1;
            if pauses == 2 { fs::remove_dir(&lock).unwrap(); }
        }, || {})
        .unwrap();
        assert!(written);
        assert_eq!(pauses, 2);
        let v: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(v["projects"]["/b"]["hasTrustDialogAccepted"], true);
        assert!(!lock.exists(), "the lock is taken off after the write");
    }
    #[test]
    fn a_trusted_folder_needs_no_lock() {
        let dir = crate::test_dir::TestDir::new("trust", "no-lock-needed");
        let file = dir.join("claude.json");
        fs::write(&file, br#"{"hasSeenAutoDefaultNudge": true, "projects": {"/a": {"hasTrustDialogAccepted": true}}}"#).unwrap();
        fs::create_dir(lock_of(&file)).unwrap();
        assert!(!ensure_trusted(&file, Path::new("/a")).unwrap());
    }
    #[test]
    fn an_abandoned_lock_is_taken() {
        let dir = crate::test_dir::TestDir::new("trust", "stale-lock");
        let file = dir.join("claude.json");
        fs::write(&file, SAMPLE).unwrap();
        let lock = lock_of(&file);
        fs::create_dir(&lock).unwrap();
        let old = SystemTime::now() - LOCK_STALE - Duration::from_secs(5);
        fs::File::open(&lock).unwrap().set_modified(old).unwrap();
        assert!(ensure_trusted(&file, Path::new("/b")).unwrap());
        let v: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(v["projects"]["/b"]["hasTrustDialogAccepted"], true);
        assert!(!lock.exists(), "the lock is taken off after the write");
    }
    #[test]
    fn a_fresh_lock_just_under_the_stale_time_is_held() {
        let dir = crate::test_dir::TestDir::new("trust", "young-lock");
        let file = dir.join("claude.json");
        fs::write(&file, SAMPLE).unwrap();
        let lock = lock_of(&file);
        fs::create_dir(&lock).unwrap();
        let young = SystemTime::now() - LOCK_STALE + Duration::from_secs(5);
        fs::File::open(&lock).unwrap().set_modified(young).unwrap();
        assert_eq!(ensure_trusted_with(&file, Path::new("/b"), |_| {}, || {}).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert_eq!(fs::read(&file).unwrap(), SAMPLE);
    }
    #[test]
    fn a_file_changed_after_the_read_is_not_overwritten() {
        let dir = crate::test_dir::TestDir::new("trust", "changed-between");
        let file = dir.join("claude.json");
        // another process writes in place: the size and the time change
        fs::write(&file, SAMPLE).unwrap();
        let theirs: &[u8] = br#"{"numStartups": 4, "projects": {}, "theirs": "a fresh setting of a running claude"}"#;
        let error = ensure_trusted_with(&file, Path::new("/b"), |_| {}, || fs::write(&file, theirs).unwrap()).unwrap_err();
        assert!(error.to_string().contains("changed while it was being updated"), "{error}");
        assert_eq!(fs::read(&file).unwrap(), theirs);
        assert!(!lock_of(&file).exists());
        // another process replaces the file by a rename with the same size: the inode changes
        fs::write(&file, SAMPLE).unwrap();
        let same_size = SAMPLE.iter().map(|b| if *b == b'3' { b'4' } else { *b }).collect::<Vec<u8>>();
        let replacement = dir.join("claude.json.theirs");
        let error = ensure_trusted_with(&file, Path::new("/b"), |_| {}, || {
            fs::write(&replacement, &same_size).unwrap();
            fs::rename(&replacement, &file).unwrap();
        })
        .unwrap_err();
        assert!(error.to_string().contains("changed while it was being updated"), "{error}");
        assert_eq!(fs::read(&file).unwrap(), same_size);
        let leftovers: Vec<_> = fs::read_dir(dir.root()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(leftovers, [std::ffi::OsString::from("claude.json")], "no temporary file is left: {leftovers:?}");
    }
    #[test]
    fn a_missing_file_is_left_to_claude() {
        let dir = crate::test_dir::TestDir::new("trust", "missing");
        let file = dir.join("claude.json");
        assert!(!ensure_trusted(&file, Path::new("/a")).unwrap());
        assert!(!file.exists() && !lock_of(&file).exists());
    }
    #[test]
    fn preserves_symlinked_claude_json() {
        let dir = crate::test_dir::TestDir::new("trust", "preserves-symlink");
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("real.json");
        let link = dir.join("link.json");
        fs::write(&target, br#"{"projects": {}}"#).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();
        #[cfg(unix)]
        {
            assert!(ensure_trusted(&link, Path::new("/target/project")).unwrap());
            assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
            let v: Value = serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
            assert_eq!(v["projects"]["/target/project"]["hasTrustDialogAccepted"], true);
        }
    }
}
