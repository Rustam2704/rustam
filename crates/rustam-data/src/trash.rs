//! Moving to the trash by the FreeDesktop Trash 1.0 specification (without GTK and gio).
//!
//! The home trash is `$XDG_DATA_HOME/Trash`; for a file on another volume it is `$topdir/.Trash/$uid`
//! (if `.Trash` is a real directory with the sticky bit) or `$topdir/.Trash-$uid`.
//! The `directorysizes` directory is not kept.

use std::ffi::OsString;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use chrono::NaiveDateTime;

/// The result of a move.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trashed {
    /// The original (absolute) path.
    pub original: PathBuf,
    /// Where the file lies now: `<trash>/files/<name>`.
    pub in_trash: PathBuf,
    /// The info file: `<trash>/info/<name>.trashinfo`.
    pub info: PathBuf,
}

const STICKY: u32 = 0o1000;

/// Moves a file or a directory to the trash. A symbolic link is moved itself, not its target.
///
/// # Errors
/// The path does not exist, there is no suitable trash, or the move failed.
pub fn trash(path: &Path, user_data: Option<&Path>) -> io::Result<Trashed> {
    let home = user_data
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no user data folder"))?
        .join("Trash");
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    trash_in(path, &home, uid)
}

/// The same with explicit roots: the home trash and the user identifier.
///
/// # Errors
/// See [`trash`].
pub fn trash_in(path: &Path, home_trash: &Path, uid: u32) -> io::Result<Trashed> {
    // Existence is checked before any change to the trash.
    fs::symlink_metadata(path)?;
    let abs = absolute_path(path)?;

    let dev_of = |p: &Path| fs::symlink_metadata(p).map(|m| m.dev());
    // The device of the home trash is taken from the nearest existing ancestor.
    let home_dev = nearest_existing_dev(home_trash, &dev_of)?;
    let file_dev = dev_of(&abs)?;

    let (trash_root, recorded_path) = if file_dev == home_dev {
        (home_trash.to_path_buf(), abs.clone())
    } else {
        let top = find_topdir(&abs, &dev_of)?;
        let rel = abs
            .strip_prefix(&top)
            .map_err(io::Error::other)?
            .to_path_buf();
        (volume_trash_root(&top, uid)?, rel)
    };

    let (files, info) = ensure_trash_dirs(&trash_root)?;
    let text = info_text(&encode_path(&recorded_path), &chrono::Local::now().naive_local());
    let base = abs
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the path has no name"))?
        .to_os_string();

    let mut n = 1_u32;
    loop {
        let name = candidate_name(&base, n);
        n += 1;
        let info_path = info.join(with_suffix(&name, ".trashinfo"));
        match OpenOptions::new().write(true).create_new(true).mode(0o600).open(&info_path) {
            Ok(mut f) => {
                let target = files.join(&name);
                // The name in files is taken without an info file (a leftover): take the next one.
                if fs::symlink_metadata(&target).is_ok() {
                    drop(f);
                    fs::remove_file(&info_path)?;
                    continue;
                }
                let moved = f.write_all(text.as_bytes()).and_then(|()| fs::rename(&abs, &target));
                if let Err(e) = moved {
                    drop(f);
                    let _ = fs::remove_file(&info_path);
                    return Err(e);
                }
                return Ok(Trashed { original: abs, in_trash: target, info: info_path });
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
}

// ---------- pure parts ----------

/// Encodes a path as in a URI: `%XX` for everything except unreserved characters and `/`.
#[must_use]
pub fn encode_path(path: &Path) -> String {
    let mut out = String::new();
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The inverse of [`encode_path`]. An invalid `%` sequence stays as it is.
#[must_use]
pub fn decode_path(s: &str) -> PathBuf {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| char::from(b).to_digit(16);
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push(u8::try_from(h * 16 + l).unwrap_or(0));
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    PathBuf::from(OsString::from_vec(out))
}

/// A candidate name: the first is the original, then `name.2`, `name.3`… (the suffix goes at the end).
#[must_use]
pub fn candidate_name(base: &OsString, n: u32) -> OsString {
    if n <= 1 {
        base.clone()
    } else {
        with_suffix(base, &format!(".{n}"))
    }
}

fn with_suffix(name: &OsString, suffix: &str) -> OsString {
    let mut s = name.clone();
    s.push(suffix);
    s
}

/// The text of the info file. `encoded_path` is an already encoded path.
#[must_use]
pub fn info_text(encoded_path: &str, date: &NaiveDateTime) -> String {
    format!("[Trash Info]\nPath={encoded_path}\nDeletionDate={}\n", date.format("%Y-%m-%dT%H:%M:%S"))
}

/// The volume root: the topmost directory of the path with the same device as the path itself.
///
/// # Errors
/// An error of the "device of a path" function.
pub fn find_topdir(path: &Path, dev: &dyn Fn(&Path) -> io::Result<u64>) -> io::Result<PathBuf> {
    let want = dev(path)?;
    let mut cur = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the path has no parent"))?;
    while let Some(up) = cur.parent() {
        if dev(up)? == want {
            cur = up;
        } else {
            break;
        }
    }
    Ok(cur.to_path_buf())
}

/// The volume's trashes in order of preference: `.Trash/$uid` (only if `shared_ok(.Trash)`), then `.Trash-$uid`.
#[must_use]
pub fn volume_trash_candidates(topdir: &Path, uid: u32, shared_ok: &dyn Fn(&Path) -> bool) -> Vec<PathBuf> {
    let shared = topdir.join(".Trash");
    let mut v = Vec::new();
    if shared_ok(&shared) {
        v.push(shared.join(uid.to_string()));
    }
    v.push(topdir.join(format!(".Trash-{uid}")));
    v
}

/// `.Trash` is suitable: a real directory (not a link) with the sticky bit.
#[must_use]
pub fn is_sticky_real_dir(p: &Path) -> bool {
    fs::symlink_metadata(p)
        .map(|m| m.file_type().is_dir() && m.mode() & STICKY != 0)
        .unwrap_or(false)
}

// ---------- work with the file system ----------

fn absolute_path(path: &Path) -> io::Result<PathBuf> {
    let abs = std::path::absolute(path)?;
    let name = abs
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the path has no name"))?
        .to_os_string();
    let parent = abs
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the path has no parent"))?;
    // The parent is resolved to the real path; the file itself (possibly a link) is not dereferenced.
    Ok(fs::canonicalize(parent)?.join(name))
}

fn nearest_existing_dev(p: &Path, dev: &dyn Fn(&Path) -> io::Result<u64>) -> io::Result<u64> {
    let mut cur = std::path::absolute(p)?;
    loop {
        match dev(&cur) {
            Ok(d) => return Ok(d),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if !cur.pop() {
                    return Err(e);
                }
            }
            Err(e) => return Err(e),
        }
    }
}

fn mkdir_700(p: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(p)
}

fn ensure_trash_dirs(root: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let files = root.join("files");
    let info = root.join("info");
    mkdir_700(&files)?;
    mkdir_700(&info)?;
    Ok((files, info))
}

fn volume_trash_root(topdir: &Path, uid: u32) -> io::Result<PathBuf> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no suitable trash on the volume");
    for cand in volume_trash_candidates(topdir, uid, &is_sticky_real_dir) {
        match ensure_trash_dirs(&cand) {
            Ok(_) => return Ok(cand),
            Err(e) => last = e,
        }
    }
    Err(last)
}
