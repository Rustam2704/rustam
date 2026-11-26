//! Renames a live Claude Code session through its own messaging socket — the channel Claude Code opens for other
//! programs (`messagingSocketPath` in `~/.claude/sessions/<pid>.json`), never the program's input box.
//!
//! Claude Code 2.1.322 reads newline-delimited JSON on that socket. A line `{"type":"auth","token":"<peerToken>"}`
//! authenticates the connection (required only on Windows; on Linux it is accepted and only marks the sender as a
//! peer). A line `{"type":"control","action":"rename","name":"<new name>"}` reaches the session's `onRename`
//! handler, which renames it with the source `peer`: the session file gets `name`/`nameSource:"peer"`, the transcript
//! gets a `custom-title` record, `/status` and the `--resume` list show the new name. The token lies in the file
//! `<pid>.<sha256 of the socket path>.key` next to the session file, as JSON `{"peerToken":"<32 hex>",…}`.

use std::io::{Error, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

/// How long a write to the socket may block before the rename is given up.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// Sends the rename of the live session listening on `socket`: the auth line first when `key` (the session's
/// `peerToken`) is known, then the rename line, then closes the connection. Blocking: the caller runs it off the
/// window thread. An empty name (after trimming) is refused here, as Claude Code would drop it.
pub fn rename_live(socket: &Path, key: Option<&[u8]>, name: &str) -> std::io::Result<()> {
    let bytes = frames(key, name)?;
    let mut stream = UnixStream::connect(socket)?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    stream.write_all(&bytes)?;
    stream.flush()?;
    stream.shutdown(std::net::Shutdown::Write)
}

/// The exact bytes `rename_live` writes.
fn frames(key: Option<&[u8]>, name: &str) -> std::io::Result<Vec<u8>> {
    if name.trim().is_empty() {
        return Err(Error::new(ErrorKind::InvalidInput, "the new name is empty"));
    }
    let mut out = Vec::new();
    if let Some(key) = key {
        let token = std::str::from_utf8(key).map_err(|_| Error::new(ErrorKind::InvalidInput, "the key is not text"))?;
        line(&mut out, &serde_json::json!({"type": "auth", "token": token}))?;
    }
    line(&mut out, &serde_json::json!({"type": "control", "action": "rename", "name": name}))?;
    Ok(out)
}

fn line(out: &mut Vec<u8>, value: &serde_json::Value) -> std::io::Result<()> {
    serde_json::to_writer(&mut *out, value).map_err(Error::other)?;
    out.push(b'\n');
    Ok(())
}

/// The `peerToken` of the session of `pid` from its key file `<pid>.<64 hex>.key` in `sessions_dir`. `None` when
/// there is no such file, when there are several (the name of each holds the hash of a different socket path, and
/// the pid alone cannot tell which is live), or when the file holds no token of 32 hex digits.
pub fn key_for(sessions_dir: &Path, pid: u32) -> Option<Vec<u8>> {
    let prefix = format!("{pid}.");
    let mut found = None;
    for entry in std::fs::read_dir(sessions_dir).ok()?.flatten() {
        let file = entry.file_name();
        let Some(file) = file.to_str() else { continue };
        let Some(hash) = file.strip_prefix(&prefix).and_then(|rest| rest.strip_suffix(".key")) else { continue };
        if hash.len() != 64 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            continue;
        }
        if found.is_some() {
            return None;
        }
        found = Some(entry.path());
    }
    let text = std::fs::read_to_string(found?).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let token = value.get("peerToken")?.as_str()?;
    (token.len() == 32 && token.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then(|| token.as_bytes().to_vec())
}

#[cfg(test)]
mod tests {
    use super::{key_for, rename_live};
    use rustam_testdir::TestDir;
    use std::io::Read;
    use std::os::unix::net::UnixListener;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";
    const HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    /// What a fake session socket receives from one `rename_live`.
    fn received(dir: &TestDir, key: Option<&[u8]>, name: &str) -> Vec<u8> {
        let socket = dir.root().join("s.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let reader = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut got = Vec::new();
            conn.read_to_end(&mut got).unwrap();
            got
        });
        rename_live(&socket, key, name).unwrap();
        reader.join().unwrap()
    }

    #[test]
    fn peer_rename_with_a_key_sends_the_auth_line_then_the_rename_line() {
        let dir = TestDir::new("peer", "with-key");
        let got = received(&dir, Some(TOKEN.as_bytes()), "rustam-14");
        assert_eq!(
            String::from_utf8(got).unwrap(),
            format!(
                "{{\"type\":\"auth\",\"token\":\"{TOKEN}\"}}\n{{\"type\":\"control\",\"action\":\"rename\",\"name\":\"rustam-14\"}}\n"
            )
        );
    }

    #[test]
    fn peer_rename_without_a_key_sends_only_the_rename_line_with_the_name_escaped() {
        let dir = TestDir::new("peer", "no-key");
        let got = received(&dir, None, "имя \"в\"\nдве");
        assert_eq!(
            String::from_utf8(got).unwrap(),
            "{\"type\":\"control\",\"action\":\"rename\",\"name\":\"имя \\\"в\\\"\\nдве\"}\n"
        );
    }

    #[test]
    fn peer_rename_refuses_an_empty_name_and_a_dead_socket() {
        let dir = TestDir::new("peer", "refused");
        let socket = dir.root().join("none.sock");
        assert_eq!(rename_live(&socket, None, "  ").unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
        assert!(rename_live(&socket, None, "x").is_err(), "no listener on the path");
    }

    #[test]
    fn peer_key_for_reads_the_token_of_the_one_key_file_of_the_pid() {
        let dir = TestDir::new("peer", "key");
        let body = format!("{{\"peerToken\":\"{TOKEN}\",\"procStart\":\"1\",\"pidDomain\":\"x\"}}");
        std::fs::write(dir.root().join(format!("42.{HASH}.key")), &body).unwrap();
        std::fs::write(dir.root().join(format!("421.{HASH}.key")), "{\"peerToken\":\"ffffffffffffffffffffffffffffffff\"}").unwrap();
        std::fs::write(dir.root().join("42.json"), "{}").unwrap();
        std::fs::write(dir.root().join(format!("42.{HASH}.key.tmp.ab")), &body).unwrap();
        assert_eq!(key_for(dir.root(), 42), Some(TOKEN.as_bytes().to_vec()));
        assert_eq!(key_for(dir.root(), 7), None);
    }

    #[test]
    fn peer_key_for_gives_nothing_for_two_key_files_or_a_bad_token() {
        let dir = TestDir::new("peer", "ambiguous");
        let other = "b".repeat(64);
        std::fs::write(dir.root().join(format!("42.{HASH}.key")), format!("{{\"peerToken\":\"{TOKEN}\"}}")).unwrap();
        std::fs::write(dir.root().join(format!("42.{other}.key")), format!("{{\"peerToken\":\"{TOKEN}\"}}")).unwrap();
        assert_eq!(key_for(dir.root(), 42), None);
        std::fs::write(dir.root().join(format!("9.{HASH}.key")), "{\"peerToken\":\"short\"}").unwrap();
        assert_eq!(key_for(dir.root(), 9), None);
    }
}
