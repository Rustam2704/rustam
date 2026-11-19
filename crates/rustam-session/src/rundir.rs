//! The session's runtime directory (`RUNTIME_DIRECTORY`) and who removes it.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The runtime directory. Under systemd the unit's `RuntimeDirectory=` makes it and removes it, so the session only
/// uses it (`given`). Under `--no-cgroup` the session makes it itself (`make`) and so removes what it made when the
/// guard drops: on every way out of `run` (end, error, signal, panic).
pub struct RuntimeDir {
    path: PathBuf,
    /// The folders `make` created, outermost first. Only these are removed, innermost first.
    made: Vec<PathBuf>,
}

impl RuntimeDir {
    /// A directory someone else made and removes.
    pub fn given(path: &Path) -> Self {
        Self { path: path.to_owned(), made: Vec::new() }
    }

    /// Makes the directory and every missing folder above it. A folder that already exists (or that another
    /// process makes first) is not ours and stays.
    pub fn make(path: &Path) -> io::Result<Self> {
        let mut missing = Vec::new();
        let mut at = path;
        while !at.as_os_str().is_empty() && !at.exists() {
            missing.push(at.to_owned());
            match at.parent() {
                Some(parent) => at = parent,
                None => break,
            }
        }
        let mut this = Self::given(path);
        for dir in missing.into_iter().rev() {
            match fs::create_dir(&dir) {
                Ok(()) => this.made.push(dir),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                // `this` drops here and removes what it has made so far.
                Err(e) => return Err(e),
            }
        }
        Ok(this)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for RuntimeDir {
    fn drop(&mut self) {
        // `remove_dir`, not `remove_dir_all`: what the session put inside is removed by its own owner first
        // (`Connections` removes `sock`). A folder with something else in it stays, and its parents with it.
        for dir in self.made.iter().rev() {
            if let Err(e) = fs::remove_dir(dir) && e.kind() != io::ErrorKind::NotFound {
                eprintln!("rustam-session: {}: {e}", dir.display());
                return;
            }
        }
    }
}
