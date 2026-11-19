//! What the live tests of the session process share: the freshly built `rustam-session` (cargo builds it before the
//! integration tests, `CARGO_BIN_EXE_*`), a guard that ends it when the test ends, also by a panic, a temporary
//! directory that removes itself, and the receiver of the session's journal records.

use std::fs;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};

/// The session binary of this package, built by cargo for this test run.
pub fn session_command() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rustam-session"))
}

/// A test's own directory in the system temporary directory, removed with everything in it when the guard is dropped.
/// Declare it before the [`Session`] guard: locals drop in reverse order, so the process ends before its files go.
pub struct TempDir(PathBuf);

impl TempDir {
    /// `rustam-<tag>-<pid>`; a leftover of an earlier run with the same pid is cleared first.
    pub fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("rustam-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A running `rustam-session`. Dropping the guard kills the process and reaps it, so a failed test leaves nothing alive.
pub struct Session(pub Child);

impl Session {
    pub fn spawn(command: &mut Command) -> Self {
        Session(command.spawn().expect("start rustam-session"))
    }
    /// Whether the process has exited by now.
    pub fn exited(&mut self) -> bool {
        self.0.try_wait().unwrap().is_some()
    }
    pub fn wait(&mut self) -> ExitStatus {
        self.0.wait().unwrap()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Both are no-ops for a process already reaped by `wait`.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The receiver of a test session's journal records (`--journal`): a test run writes nothing to the user's journal.
pub fn journal_receiver(path: &Path) -> UnixDatagram {
    let _ = fs::remove_file(path);
    let socket = UnixDatagram::bind(path).unwrap();
    socket.set_nonblocking(true).unwrap();
    socket
}

/// After the session has exited: whether its "start" record for `id` reached the receiver.
pub fn journal_started(socket: &UnixDatagram, id: &str) -> bool {
    let mut buffer = vec![0u8; 65536];
    let mut found = false;
    while let Ok(size) = socket.recv(&mut buffer) {
        let record = String::from_utf8_lossy(&buffer[..size]);
        found |= record.contains("RUSTAM_EVENT=start\n") && record.contains(&format!("RUSTAM_SESSION={id}\n"));
    }
    found
}
