//! `rustam-ctl event NAME`: the plugin's hook handler. It passes one Claude Code hook event to the session
//! that owns this terminal and always exits 0 with an empty stdout, because Claude Code reads a handler's
//! stdout as instructions and treats a non-zero exit as a failed hook.

use crate::session::{read_message, send};
use rustam_proto::{Hello, HookEvent, Role, frame::{FrameError, FrameParser, Message, encode_frame}, names};
use std::{collections::VecDeque, env, io::{ErrorKind, Read}, time::{Duration, Instant}};

const REPLY_WITHIN: Duration = Duration::from_secs(1);
/// Longer strings are what an event carries as text (a tool's output, an agent's answer, a prompt); the session
/// reads only names, ids and states from an event, which are far shorter.
const LONG_TEXT: usize = 4096;

pub fn run(name: &str) {
    if let Err(reason) = deliver(name) {
        eprintln!("rustam-ctl event {name}: {reason}");
    }
}

fn read_payload(mut input: impl Read) -> Result<serde_json::Value, String> {
    let mut bytes = Vec::new();
    input.read_to_end(&mut bytes).map_err(|e| format!("stdin: {e}"))?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(serde_json::json!({}));
    }
    serde_json::from_slice(&bytes).map_err(|e| format!("the event is not JSON: {e}"))
}

/// The event as one frame. An event bigger than a frame (`frame::MAX_BODY`) goes with its long texts emptied,
/// so the session still learns of it (a `PostToolUse` with a long agent answer still ends the agent).
fn hook_event(name: &str, payload: serde_json::Value) -> Result<Message, String> {
    let mut message = Message::HookEvent(HookEvent { name: name.to_owned(), payload });
    match encode_frame(&message) {
        Ok(_) => return Ok(message),
        Err(FrameError::TooLarge(_)) => {}
        Err(e) => return Err(format!("the event: {e:?}")),
    }
    if let Message::HookEvent(event) = &mut message { empty_long_texts(&mut event.payload) }
    match encode_frame(&message) {
        Ok(_) => Ok(message),
        Err(e) => Err(format!("the event does not fit a frame even without its long texts: {e:?}")),
    }
}
fn empty_long_texts(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(text) if text.len() > LONG_TEXT => text.clear(),
        serde_json::Value::Array(items) => items.iter_mut().for_each(empty_long_texts),
        serde_json::Value::Object(fields) => fields.values_mut().for_each(empty_long_texts),
        _ => {}
    }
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
    let event = hook_event(name, read_payload(std::io::stdin().lock())?)?;
    let mut stream = match rustam_proto::sock::connect_socket(&path) {
        Ok(stream) => stream,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => return Ok(()),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    // One deadline for the whole exchange, set once from the moment of the action.
    let deadline = Instant::now() + REPLY_WITHIN;
    stream.set_write_timeout(Some(REPLY_WITHIN)).map_err(|e| e.to_string())?;
    send(&mut stream, &Message::Hello(Hello {
        proto, role: Role::Event, cols: None, rows: None, cell_w: None, cell_h: None,
        colors: Default::default(), focused: false, take: false, build: Some(rustam_proto::build::Build::own()),
    }))?;
    send(&mut stream, &event)?;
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
        // Bigger than the old 1 MiB cap: read whole.
        let big = serde_json::json!({"tool_name": "Bash", "tool_response": {"stdout": "x".repeat(2 << 20)}});
        assert_eq!(read_payload(serde_json::to_vec(&big).unwrap().as_slice()).unwrap(), big);
    }

    fn payload_of(message: Message) -> serde_json::Value {
        let Message::HookEvent(event) = message else { panic!("not a hook event") };
        assert_eq!(event.name, "PostToolUse");
        event.payload
    }

    #[test]
    fn an_event_bigger_than_a_frame_goes_without_its_long_texts() {
        // Up to a frame: unchanged, long texts and all.
        let fits = serde_json::json!({"tool_name": "Agent", "tool_response": {"status": "completed", "agentId": "a1",
            "content": [{"type": "text", "text": "y".repeat(2 << 20)}]}});
        assert_eq!(payload_of(hook_event("PostToolUse", fits.clone()).unwrap()), fits);
        // Over a frame: the agent's long answer is emptied, what the session reads is still there.
        let answer = "z".repeat(rustam_proto::frame::MAX_BODY + 1);
        let big = serde_json::json!({"session_id": "s1", "tool_name": "Agent", "tool_input": {"prompt": "short"},
            "tool_response": {"status": "completed", "agentId": "a1", "content": [{"type": "text", "text": answer}]}});
        let sent = payload_of(hook_event("PostToolUse", big).unwrap());
        assert_eq!(sent, serde_json::json!({"session_id": "s1", "tool_name": "Agent", "tool_input": {"prompt": "short"},
            "tool_response": {"status": "completed", "agentId": "a1", "content": [{"type": "text", "text": ""}]}}));
    }
}
