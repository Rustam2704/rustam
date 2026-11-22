//! The session's socket for both ends. A socket path is limited to what fits in `sun_path` (108 bytes with the
//! terminating NUL), and a session directory under a long `XDG_RUNTIME_DIR` can be longer than that. A path that does
//! not fit is reached through an open descriptor of its directory, `/proc/self/fd/<fd>/<name>`, which is short whatever
//! the real path is. A path that fits is used as it is.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

/// The longest path `bind` and `connect` take directly: `sun_path` is 108 bytes and keeps room for the NUL.
const DIRECT_MAX: usize = 107;

/// Runs `op` on `path`, or on a short path to the same file when `path` does not fit in `sun_path`. The directory
/// stays open while `op` runs. A failure on the short route names the full path (the short one means nothing to the
/// reader); a failure on the direct route is returned untouched.
fn with_socket_path<T>(path: &Path, op: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
    use std::os::unix::ffi::OsStrExt;
    if path.as_os_str().as_bytes().len() <= DIRECT_MAX {
        return op(path);
    }
    let named = |e: io::Error, what: &str| io::Error::new(e.kind(), format!("{}: {what}: {e}", path.display()));
    let name = path.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("{}: no file name", path.display())))?;
    let dir = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let held: File = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(dir)
        .map_err(|e| named(e, "open the directory"))?;
    let short: PathBuf = Path::new("/proc/self/fd").join(held.as_raw_fd().to_string()).join(name);
    op(&short).map_err(|e| named(e, "socket"))
}

/// Binds the listening socket at `path`, however long `path` is.
pub fn bind_socket(path: &Path) -> io::Result<UnixListener> {
    with_socket_path(path, |p| UnixListener::bind(p))
}

/// Connects to the socket at `path`, however long `path` is.
pub fn connect_socket(path: &Path) -> io::Result<UnixStream> {
    with_socket_path(path, |p| UnixStream::connect(p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn temp(tag: &str, depth: usize) -> PathBuf {
        let mut dir = std::env::temp_dir().join(format!("rustam-{tag}-{}", std::process::id()));
        let top = dir.clone();
        let _ = std::fs::remove_dir_all(&top);
        for _ in 0..depth {
            dir.push("d".repeat(40));
        }
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_socket_in_a_long_directory_binds_and_connects() {
        let dir = temp("sock-long", 4);
        let path = dir.join("sock");
        assert!(path.as_os_str().len() > 150, "the path is not long enough for the test");
        // Without the helper the kernel refuses such a path.
        assert!(UnixListener::bind(&path).is_err());
        let listener = bind_socket(&path).unwrap();
        assert!(path.exists(), "the socket file is not at the full path");
        let mut client = connect_socket(&path).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        client.write_all(b"ping").unwrap();
        let mut buf = [0u8; 4];
        server.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ping");
        drop(listener);
        std::fs::remove_file(&path).unwrap();
        let top = dir.ancestors().find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("rustam-sock-long-"))).unwrap().to_owned();
        std::fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn a_short_path_is_used_as_it_is() {
        let dir = temp("sock-short", 0);
        let path = dir.join("sock");
        let listener = bind_socket(&path).unwrap();
        let _client = connect_socket(&path).unwrap();
        assert!(listener.accept().is_ok());
        drop(listener);
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_missing_long_directory_is_told_with_the_full_path() {
        let path = Path::new("/nonexistent-sock-test").join("d".repeat(120)).join("sock");
        let error = connect_socket(&path).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(error.to_string().contains(&path.display().to_string()), "{error}");
        let error = bind_socket(&path).unwrap_err();
        assert!(error.to_string().contains(&path.display().to_string()), "{error}");
    }
}
