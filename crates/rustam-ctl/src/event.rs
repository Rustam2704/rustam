//! `rustam-ctl event NAME`: the plugin's hook handler. It passes one Claude Code hook event to the session
//! that owns this terminal and always exits 0 with an empty stdout, because Claude Code reads a handler's
//! stdout as instructions and treats a non-zero exit as a failed hook.

use crate::session::{read_message, send};
use rustam_proto::{Hello, HookEvent, Role, frame::{FrameParser, Message}, names};
use std::{collections::VecDeque, env, io::{ErrorKind, Read}, os::unix::net::UnixStream, time::{Duration, Instant}};

const MAX_PAYLOAD: u64 = 1024 * 1024;
const REPLY_WITHIN: Duration = Duration::from_secs(1);

pub fn run(name: &str) {
    if let Err(reason) = deliver(name) {
        eprintln!("rustam-ctl event {name}: {reason}");
    }
}

fn read_payload(input: impl Read) -> Result<serde_json::Value, String> {
    let mut bytes = Vec::new();
    input.take(MAX_PAYLOAD + 1).read_to_end(&mut bytes).map_err(|e| format!("stdin: {e}"))?;
    if bytes.len() as u64 > MAX_PAYLOAD {
        return Err("the event is larger than 1 MiB".into());
    }
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(serde_json::json!({}));
    }
    serde_json::from_slice(&bytes).map_err(|e| format!("the event is not JSON: {e}"))
}

fn deliver(name: &str) -> Result<(), String> {
    // Outside a rustam session there is nothing to tell and nobody to wait for: do not even read stdin.
    let (Some(id), Some(proto), Some(runtime)) = (env::var_os("RUSTAM_SESSION"), env::var_os("RUSTAM_PROTO"), env::var_os("XDG_RUNTIME_DIR")) else {
        return Ok(());
    };
    let (Some(id), Some(proto)) = (id.to_str(), proto.to_str().and_then(|p| p.parse::<u32>().ok())) else {
        return Err("RUSTAM_SESSION or RUSTAM_PROTO is not valid".into());
    };
    let Some(path) = names::socket_path(std::path::Path::new(&runtime), id) else {
        return Err("RUSTAM_SESSION is not a session id".into());
    };
    let payload = read_payload(std::io::stdin().lock())?;
    let mut stream = match UnixStream::connect(&path) {
        Ok(stream) => stream,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => return Ok(()),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    // One deadline for the whole exchange, set once from the moment of the action.
    let deadline = Instant::now() + REPLY_WITHIN;
    stream.set_write_timeout(Some(REPLY_WITHIN)).map_err(|e| e.to_string())?;
    send(&mut stream, &Message::Hello(Hello {
        proto, role: Role::Event, cols: None, rows: None, cell_w: None, cell_h: None,
        colors: Default::default(), focused: false, take: false,
    }))?;
    send(&mut stream, &Message::HookEvent(HookEvent { name: name.to_owned(), payload }))?;
    let mut parser = FrameParser::default();
    let mut pending = VecDeque::new();
    match read_message(&mut stream, &mut parser, &mut pending, deadline)? {
        Message::Accepted => Ok(()),
        Message::Rejected(rejected) => Err(format!("rejected: {}", rejected.reason.replace('\n', " "))),
        other => Err(format!("unexpected answer {other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_forms() {
        assert_eq!(read_payload(&b"  \n"[..]).unwrap(), serde_json::json!({}));
        assert_eq!(read_payload(&br#"{"session_id":"s","background_tasks":[]}"#[..]).unwrap()["session_id"], "s");
        assert!(read_payload(&b"not json"[..]).is_err());
        let big = vec![b' '; MAX_PAYLOAD as usize + 1];
        assert!(read_payload(&big[..]).unwrap_err().contains("1 MiB"));
        let exact = format!("{}{{}}", " ".repeat(MAX_PAYLOAD as usize - 2));
        assert!(read_payload(exact.as_bytes()).is_ok());
    }
}
