use rustam_proto::{frame::{FrameParser, Message, write_frame}, names, Hello, Role, Welcome, PROTO};
use std::{collections::{BTreeMap, VecDeque}, env, fmt, io::{ErrorKind, Read}, os::unix::net::UnixStream, path::Path, time::{Duration, Instant}};

/// Why a request to a session failed. `NoSession`: nothing listens at its socket — no socket file, or one left behind
/// that nobody accepts on. Every other failure (the runtime directory, a bad id, the frames, the timeout) is `Failed`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestError {
    NoSession,
    Failed(String),
}
impl fmt::Display for RequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSession => f.write_str("no such session"),
            Self::Failed(e) => f.write_str(e),
        }
    }
}
impl From<String> for RequestError {
    fn from(e: String) -> Self { Self::Failed(e) }
}
impl From<&str> for RequestError {
    fn from(e: &str) -> Self { Self::Failed(e.to_owned()) }
}
impl From<RequestError> for String {
    fn from(e: RequestError) -> Self { e.to_string() }
}

pub fn connect(id: &str) -> Result<UnixStream, RequestError> {
    let runtime = env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?;
    connect_in(Path::new(&runtime), id)
}
/// The session's socket under the runtime directory `runtime`.
pub fn connect_in(runtime: &Path, id: &str) -> Result<UnixStream, RequestError> {
    let path = names::socket_path(runtime, id).ok_or("invalid session id")?;
    rustam_proto::sock::connect_socket(&path).map_err(|e| match e.kind() {
        ErrorKind::NotFound | ErrorKind::ConnectionRefused => RequestError::NoSession,
        _ => RequestError::Failed(format!("{}: {e}", path.display())),
    })
}
pub fn send(stream: &mut UnixStream, message: &Message) -> Result<(), String> { write_frame(message, stream).map_err(|e| format!("frame write: {e:?}")) }
pub fn read_message(stream: &mut UnixStream, parser: &mut FrameParser, pending: &mut VecDeque<Message>, deadline: Instant) -> Result<Message, String> {
    if let Some(message) = pending.pop_front() { return Ok(message) }
    let mut buf = [0u8; 8192];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() { return Err("session did not respond in time".into()) }
        stream.set_read_timeout(Some(remaining)).map_err(|e| e.to_string())?;
        let count = stream.read(&mut buf).map_err(|e| e.to_string())?;
        if count == 0 { return Err("session socket closed".into()) }
        pending.extend(parser.push(&buf[..count]).map_err(|e| format!("frame parse: {e:?}"))?);
        if let Some(message) = pending.pop_front() { return Ok(message) }
    }
}
fn open_observer(stream: Result<UnixStream, RequestError>, deadline: Instant) -> Result<(UnixStream, FrameParser, VecDeque<Message>, Welcome), RequestError> {
    let mut stream = stream?;
    send(&mut stream, &Message::Hello(Hello { proto: PROTO, role: Role::Observer, cols: None, rows: None,
        cell_w: None, cell_h: None, colors: BTreeMap::new(), focused: false, take: false }))?;
    let mut parser = FrameParser::default();
    let mut pending = VecDeque::new();
    let welcome = match read_message(&mut stream, &mut parser, &mut pending, deadline)? {
        Message::Welcome(welcome) => welcome,
        other => return Err(format!("expected Welcome, received {other:?}").into()),
    };
    Ok((stream, parser, pending, welcome))
}
pub fn observe_once(id: &str, timeout: Duration) -> Result<Welcome, RequestError> {
    open_observer(connect(id), Instant::now() + timeout).map(|(_, _, _, welcome)| welcome)
}
pub fn request(id: &str, message: Message, timeout: Duration) -> Result<Message, RequestError> {
    request_until(id, message, timeout, |_| true)
}
pub fn request_until(id: &str, message: Message, timeout: Duration, accept: impl FnMut(&Message) -> bool) -> Result<Message, RequestError> {
    request_on(connect(id), message, timeout, accept)
}
/// `request_until` to the session under the runtime directory `runtime`.
pub fn request_until_in(runtime: &Path, id: &str, message: Message, timeout: Duration, accept: impl FnMut(&Message) -> bool) -> Result<Message, RequestError> {
    request_on(connect_in(runtime, id), message, timeout, accept)
}
fn request_on(stream: Result<UnixStream, RequestError>, message: Message, timeout: Duration, mut accept: impl FnMut(&Message) -> bool) -> Result<Message, RequestError> {
    let (mut stream, mut parser, mut pending, welcome) = open_observer(stream, Instant::now() + timeout.min(Duration::from_secs(1)))?;
    if welcome.proto > PROTO { return Err("started by a newer version".into()); }
    send(&mut stream, &message)?;
    let deadline = Instant::now() + timeout;
    loop {
        let response = read_message(&mut stream, &mut parser, &mut pending, deadline)?;
        if accept(&response) { return Ok(response); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No socket file, and a socket file nobody listens on, are both "no such session"; a bad id is a failure.
    #[test]
    fn a_session_that_is_not_there_is_its_own_error() {
        let runtime = env::temp_dir().join(format!("rustam-w80-blocking-{}", std::process::id()));
        std::fs::create_dir_all(&runtime).unwrap();
        let ask = || Message::End(rustam_proto::End { mode: rustam_proto::EndMode::Close });
        let short = Duration::from_millis(200);
        assert_eq!(request_until_in(&runtime, "abc123def456", ask(), short, |_| true).unwrap_err(), RequestError::NoSession);
        let path = names::socket_path(&runtime, "abc123def456").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert_eq!(request_until_in(&runtime, "abc123def456", ask(), short, |_| true).unwrap_err(), RequestError::NoSession);
        assert!(matches!(request_until_in(&runtime, "../x", ask(), short, |_| true).unwrap_err(), RequestError::Failed(_)));
        std::fs::remove_dir_all(&runtime).unwrap();
    }
}
