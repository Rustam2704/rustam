use rustam_proto::{frame::{FrameParser, Message, write_frame}, names, Hello, Role, Welcome, PROTO};
use std::{collections::{BTreeMap, VecDeque}, env, io::Read, os::unix::net::UnixStream, path::Path, time::{Duration, Instant}};

pub fn connect(id: &str) -> Result<UnixStream, String> {
    let runtime = env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?;
    let path = names::socket_path(Path::new(&runtime), id).ok_or("invalid session id")?;
    UnixStream::connect(&path).map_err(|e| format!("{}: {e}", path.display()))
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
fn open_observer(id: &str, deadline: Instant) -> Result<(UnixStream, FrameParser, VecDeque<Message>, Welcome), String> {
    let mut stream = connect(id)?;
    send(&mut stream, &Message::Hello(Hello { proto: PROTO, role: Role::Observer, cols: None, rows: None,
        cell_w: None, cell_h: None, colors: BTreeMap::new(), focused: false, take: false }))?;
    let mut parser = FrameParser::default();
    let mut pending = VecDeque::new();
    let welcome = match read_message(&mut stream, &mut parser, &mut pending, deadline)? {
        Message::Welcome(welcome) => welcome,
        other => return Err(format!("expected Welcome, received {other:?}")),
    };
    Ok((stream, parser, pending, welcome))
}
pub fn observe_once(id: &str, timeout: Duration) -> Result<Welcome, String> {
    open_observer(id, Instant::now() + timeout).map(|(_, _, _, welcome)| welcome)
}
pub fn request(id: &str, message: Message, timeout: Duration) -> Result<Message, String> {
    request_until(id, message, timeout, |_| true)
}
pub fn request_until(id: &str, message: Message, timeout: Duration, mut accept: impl FnMut(&Message) -> bool) -> Result<Message, String> {
    let (mut stream, mut parser, mut pending, welcome) = open_observer(id, Instant::now() + timeout.min(Duration::from_secs(1)))?;
    if welcome.proto > PROTO { return Err("запущена более новой версией".into()); }
    send(&mut stream, &message)?;
    let deadline = Instant::now() + timeout;
    loop {
        let response = read_message(&mut stream, &mut parser, &mut pending, deadline)?;
        if accept(&response) { return Ok(response); }
    }
}
