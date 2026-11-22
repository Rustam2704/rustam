//! Pre-approve Claude Code's "Quick safety check: do you trust this folder?" dialog.
//!
//! The CLI stores the answer per working directory in `~/.claude.json` under
//! `projects.<cwd>.hasTrustDialogAccepted`. The hub only ever starts `claude` in folders
//! the owner picked, so it writes the flag before spawning. Format is unofficial (verified
//! against Claude Code 2.1.312); unknown keys are preserved as-is.
use serde_json::{json, Value};
use std::{fs, io, path::{Path, PathBuf}};

fn claude_json_path() -> PathBuf {
    std::env::var_os("RUSTAM_CLAUDE_JSON")
        .map(PathBuf::from)
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")).join(".claude.json"))
}

/// Marks `cwd` as trusted. Returns `Ok(true)` when the file was changed, `Ok(false)` when the
/// folder was already trusted or `~/.claude.json` does not exist yet (claude never ran: let it
/// create the file itself).
pub fn ensure_trusted(cwd: &Path) -> io::Result<bool> {
    let raw_path = claude_json_path();
    let path = fs::canonicalize(&raw_path).unwrap_or(raw_path);
    for attempt in 0..2 {
        let meta = match fs::metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        let mtime_len = (meta.modified().ok(), meta.len());
        let bytes = fs::read(&path)?;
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
            return Ok(false);
        }
        let out = serde_json::to_vec_pretty(&root)?;
        let current_meta = fs::metadata(&path)?;
        let current_mtime_len = (current_meta.modified().ok(), current_meta.len());
        if current_mtime_len != mtime_len {
            if attempt == 0 {
                continue;
            } else {
                eprintln!("Concurrent modification detected on {}, skipping update", path.display());
                return Ok(false);
            }
        }
        super::atomic_write(&path, &out)?;
        return Ok(true);
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_new_and_existing_entries() {
        let _guard = super::super::tests::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("hub-trust-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("claude.json");
        fs::write(&file, br#"{"numStartups": 3, "projects": {"/a": {"allowedTools": [], "hasTrustDialogAccepted": false}}}"#).unwrap();
        std::env::set_var("RUSTAM_CLAUDE_JSON", &file);
        assert!(ensure_trusted(Path::new("/a")).unwrap());
        assert!(ensure_trusted(Path::new("/b/c")).unwrap());
        assert!(!ensure_trusted(Path::new("/a")).unwrap());
        let v: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(v["numStartups"], 3);
        assert_eq!(v["projects"]["/a"]["hasTrustDialogAccepted"], true);
        assert_eq!(v["projects"]["/b/c"]["hasTrustDialogAccepted"], true);
        assert_eq!(v["projects"]["/b/c"]["allowedTools"], json!([]));
        assert_eq!(v["hasSeenAutoDefaultNudge"], true);
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn preserves_symlinked_claude_json() {
        let _guard = super::super::tests::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("hub-trust-symlink-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("real.json");
        let link = dir.join("link.json");
        fs::write(&target, br#"{"projects": {}}"#).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();
        #[cfg(unix)]
        {
            std::env::set_var("RUSTAM_CLAUDE_JSON", &link);
            assert!(ensure_trusted(Path::new("/target/project")).unwrap());
            assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
            let v: Value = serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
            assert_eq!(v["projects"]["/target/project"]["hasTrustDialogAccepted"], true);
        }
        let _ = fs::remove_dir_all(dir);
    }
}
