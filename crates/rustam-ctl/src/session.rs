use crate::{exit, filter::{Input, OutputFilter, StdinEvent, StdinFilter}, state_words, systemd};
use rustam_client::blocking::{self, RequestError, connect};
pub(crate) use rustam_client::blocking::{read_message, send};
use rustam_proto::{End, EndMode, Focus, Hello, PROTO, Resize, Role, frame::{FrameParser, Message}};
use rustix::{event::{PollFd, PollFlags, poll}, termios::{self, OptionalActions, Termios}};
use std::{collections::{BTreeMap, VecDeque}, env, fs::File, io::{Read, Write}, os::fd::FromRawFd, os::unix::net::UnixStream, time::{Duration, Instant}};

pub fn terminal_size() -> Resize {
    let size = termios::tcgetwinsize(std::io::stdin()).ok();
    let cols = size.as_ref().map(|s| s.ws_col).filter(|n| *n > 0).unwrap_or(138);
    let rows = size.as_ref().map(|s| s.ws_row).filter(|n| *n > 0).unwrap_or(53);
    let cell_w = size.as_ref().filter(|s| s.ws_xpixel > 0).map(|s| s.ws_xpixel / cols).filter(|n| *n > 0).unwrap_or(10);
    let cell_h = size.as_ref().filter(|s| s.ws_ypixel > 0).map(|s| s.ws_ypixel / rows).filter(|n| *n > 0).unwrap_or(20);
    Resize { cols, rows, cell_w, cell_h }
}

fn hello(role: Role, take: bool) -> Message {
    let size = terminal_size();
    Message::Hello(Hello {
        proto: PROTO, role,
        cols: (role == Role::View).then_some(size.cols), rows: (role == Role::View).then_some(size.rows),
        cell_w: (role == Role::View).then_some(size.cell_w), cell_h: (role == Role::View).then_some(size.cell_h),
        colors: BTreeMap::new(), focused: role == Role::View, take,
    })
}

/// `None`: there is no such session (no socket, or nobody listens on it).
fn open(id: &str) -> Result<Option<UnixStream>, String> {
    open_in(&runtime()?, id)
}
fn runtime() -> Result<std::path::PathBuf, String> {
    Ok(env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?.into())
}
fn open_in(runtime: &std::path::Path, id: &str) -> Result<Option<UnixStream>, String> {
    match blocking::connect_in(runtime, id) {
        Ok(stream) => Ok(Some(stream)),
        Err(RequestError::NoSession) => Ok(None),
        Err(RequestError::Failed(e)) => Err(e),
    }
}
/// A request's answer, or `exit::NO_SESSION` when there is no such session.
fn answered(id: &str, response: Result<Message, RequestError>) -> Result<Result<Message, i32>, String> {
    match response {
        Ok(message) => Ok(Ok(message)),
        Err(RequestError::NoSession) => say(exit::NO_SESSION, &format!("no session {id}")).map(Err),
        Err(RequestError::Failed(e)) => Err(e),
    }
}
pub fn end(id: &str, all: bool) -> Result<i32, String> {
    end_in(&runtime()?, id, all)
}
fn end_in(runtime: &std::path::Path, id: &str, all: bool) -> Result<i32, String> {
    let response = blocking::request_until_in(runtime, id, Message::End(End { mode: if all { EndMode::All } else { EndMode::Close } }),
        Duration::from_secs(5), |message| matches!(message, Message::ProgramState(_) | Message::Closing));
    let response = match answered(id, response)? { Ok(message) => message, Err(code) => return Ok(code) };
    println!("{}", end_words(response)?);
    Ok(0)
}
/// The line `end` prints for the session's answer; any other answer is an error, not a panic.
fn end_words(response: Message) -> Result<String, String> {
    match response {
        Message::ProgramState(state) => Ok(state_words(&state)),
        Message::Closing => Ok("closing".into()),
        other => Err(format!("unexpected answer {other:?}")),
    }
}

/// `paste ID TEXT`: the text into Claude Code's input box of the session, now or never — the same request the window
/// sends (`Message::Paste`), asked as an observer, so a view keeps its screen. `exit::NOT_TAKEN` when the session refused.
pub fn paste(id: &str, text: &str) -> Result<i32, String> {
    paste_in(&runtime()?, id, text)
}
fn paste_in(runtime: &std::path::Path, id: &str, text: &str) -> Result<i32, String> {
    let ask = Message::Paste(rustam_proto::Paste { id: 1, text: text.to_owned(), wait: false });
    let response = blocking::request_until_in(runtime, id, ask, Duration::from_secs(5), |message| matches!(message, Message::Pasted(_) | Message::Closing));
    let response = match answered(id, response)? { Ok(message) => message, Err(code) => return Ok(code) };
    match response {
        Message::Pasted(rustam_proto::Pasted { refused: None, .. }) => { println!("pasted"); Ok(0) }
        Message::Pasted(rustam_proto::Pasted { refused: Some(why), .. }) => say(exit::NOT_TAKEN, &format!("not pasted: {why}")),
        _ => say(exit::NOT_TAKEN, "not pasted: the session is closing"),
    }
}

/// What a terminal gets before `attach` lets go of it: out of the alternate screen, mouse reporting, bracketed
/// paste, focus reports and synchronized output off, application cursor keys and keypad off, every level of the
/// kitty keyboard stack popped, modifyOtherKeys reset, cursor shown, attributes reset.
pub const RESTORE: &str = "\x1b[?1049l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[?1015l\x1b[?1016l\
\x1b[?2004l\x1b[?1004l\x1b[?2026l\x1b[?1l\x1b>\x1b[<99u\x1b[>4;0m\x1b[?25h\x1b[0m";

pub fn restore_terminal() {
    let mut out = std::io::stdout();
    let _ = out.write_all(RESTORE.as_bytes());
    let _ = out.flush();
}

/// The terminal in raw mode; on drop the original mode comes back and, if the program's output reached the
/// terminal, `restore_terminal` runs.
struct RawTerminal { original: Termios, wrote: bool }
impl RawTerminal {
    fn new(wrote: bool) -> Result<Self, String> {
        let stdin = std::io::stdin();
        let original = termios::tcgetattr(&stdin).map_err(|e| e.to_string())?;
        let mut raw = original.clone();
        raw.make_raw();
        termios::tcsetattr(&stdin, OptionalActions::Now, &raw).map_err(|e| e.to_string())?;
        Ok(Self { original, wrote })
    }
}
impl Drop for RawTerminal {
    fn drop(&mut self) {
        let _ = termios::tcsetattr(std::io::stdin(), OptionalActions::Now, &self.original);
        if self.wrote { restore_terminal() }
    }
}

struct Signals { file: File, old_mask: libc::sigset_t }
impl Signals {
    fn new() -> Result<Self, String> {
        // SAFETY: sigset_t is initialized by sigemptyset; pointers remain valid for each syscall.
        unsafe {
            let mut mask = std::mem::zeroed();
            if libc::sigemptyset(&mut mask) != 0 { return Err(std::io::Error::last_os_error().to_string()) }
            for signal in [libc::SIGWINCH, libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
                if libc::sigaddset(&mut mask, signal) != 0 { return Err(std::io::Error::last_os_error().to_string()) }
            }
            let mut old_mask = std::mem::zeroed();
            if libc::pthread_sigmask(libc::SIG_BLOCK, &mask, &mut old_mask) != 0 { return Err(std::io::Error::last_os_error().to_string()) }
            let fd = libc::signalfd(-1, &mask, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK);
            if fd < 0 {
                let _ = libc::pthread_sigmask(libc::SIG_SETMASK, &old_mask, std::ptr::null_mut());
                return Err(std::io::Error::last_os_error().to_string());
            }
            Ok(Self { file: File::from_raw_fd(fd), old_mask })
        }
    }
    fn read_signal(&mut self) -> Result<i32, String> {
        let mut bytes = [0u8; 128];
        self.file.read_exact(&mut bytes).map_err(|e| e.to_string())?;
        Ok(u32::from_ne_bytes(bytes[..4].try_into().unwrap()) as i32)
    }
}
impl Drop for Signals {
    fn drop(&mut self) {
        // SAFETY: old_mask was filled by pthread_sigmask in new().
        unsafe { let _ = libc::pthread_sigmask(libc::SIG_SETMASK, &self.old_mask, std::ptr::null_mut()); }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AttachOptions {
    /// Connect as the view even from a terminal of another size (the session takes that size).
    pub resize: bool,
    /// Do not take the view from another terminal.
    pub no_take: bool,
    /// Allow the command inside a rustam session.
    pub nested: bool,
}

/// Printed to stderr with the program's name, one line; the result is the exit code.
pub(crate) fn say(code: i32, text: &str) -> Result<i32, String> {
    eprintln!("rustam-ctl: {text}");
    Ok(code)
}

/// The code and the words of `attach` to a session that is not there (the live sessions are listed after them).
fn missing(id: &str) -> (i32, String) {
    (exit::NO_SESSION, format!("no session {id}; live sessions:"))
}

pub(crate) fn have_terminal() -> bool {
    termios::isatty(std::io::stdin()) && termios::isatty(std::io::stdout())
}
pub(crate) const NEED_TERMINAL: &str = "attach needs a terminal (stdin or stdout is not a terminal)";

/// A command started inside a rustam session (it has `RUSTAM_SESSION`) must say so with `--nested`: two sessions
/// attached to each other print each other's output without end. `run --detach` connects nothing and is free.
pub(crate) fn nested_refusal(command: &str, session_var: Option<&str>, nested: bool, detach: bool) -> Option<String> {
    let id = session_var.filter(|id| !id.is_empty())?;
    if nested || detach { return None }
    Some(format!("{command} inside rustam session {id} does not attach without --nested: the output would go round in a loop{}",
        if command == "run" { " (or --detach: start without attaching)" } else { "" }))
}

#[derive(Debug, PartialEq, Eq)]
enum Plan {
    View,
    Observer,
}
/// A terminal of another size as the view would make the session re-lay its history for a glance: without
/// the owner's `--resize` it only watches.
fn choose_plan(own: (u16, u16), session: Option<(u16, u16)>, resize: bool) -> Plan {
    match session {
        Some(theirs) if theirs != own && !resize => Plan::Observer,
        _ => Plan::View,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Ending {
    Detached,
    Evicted,
    TooSlow,
    Closing,
    Busy,
    Refused(String),
    SocketClosed,
    Signal(i32),
}
fn report(ending: &Ending) -> (i32, Option<String>) {
    match ending {
        Ending::Detached => (0, None),
        Ending::Evicted => (0, Some("the view was taken by another terminal or the window".into())),
        Ending::TooSlow => (exit::NOT_TAKEN, Some("disconnected: the terminal did not keep up with the output".into())),
        Ending::Closing => (0, Some("the session ended".into())),
        Ending::Busy => (exit::BUSY, Some("busy: the session is open in another view".into())),
        Ending::Refused(reason) => (exit::REFUSED, Some(format!("refused: {reason}"))),
        Ending::SocketClosed => (exit::ERROR, Some("the connection to the session broke".into())),
        // The window of the terminal was closed or the command was told to stop: the session lives on.
        Ending::Signal(libc::SIGHUP | libc::SIGTERM) => (0, None),
        Ending::Signal(signal) => (128 + signal, None),
    }
}

fn handle(message: Message, view: bool, filter: &mut OutputFilter, stdout: &mut std::io::Stdout) -> Result<Option<Ending>, String> {
    Ok(match message {
        Message::Output(bytes) | Message::Snapshot(bytes) if view => {
            let bytes = filter.push(&bytes);
            if !bytes.is_empty() { stdout.write_all(&bytes).map_err(|e| e.to_string())? }
            None
        }
        Message::ProgramState(state) if !view => {
            let _ = write!(std::io::stderr(), "\r\nstate: {}\r\n", state_words(&state));
            None
        }
        Message::Evicted => Some(Ending::Evicted),
        Message::TooSlow => Some(Ending::TooSlow),
        Message::Closing => Some(Ending::Closing),
        Message::Busy => Some(Ending::Busy),
        Message::Refused(refused) => Some(Ending::Refused(refused.reason)),
        _ => None,
    })
}

/// The view (or the observer that only waits for Ctrl-\) until something ends it. Nothing here but the raw
/// terminal, the socket and signals: the screen state lives in the session.
fn drive(stream: &mut UnixStream, parser: &mut FrameParser, mut pending: VecDeque<Message>, view: bool, signals: &mut Signals) -> Result<Ending, String> {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    let (mut output, mut keys) = (OutputFilter::default(), StdinFilter::default());
    let mut buf = [0u8; 8192];
    loop {
        while let Some(message) = pending.pop_front() {
            if let Some(ending) = handle(message, view, &mut output, &mut stdout)? { return Ok(ending) }
        }
        stdout.flush().map_err(|e| e.to_string())?;
        let mut fds = [
            PollFd::new(&stdin, PollFlags::IN),
            PollFd::new(&*stream, PollFlags::IN),
            PollFd::new(&signals.file, PollFlags::IN),
        ];
        poll(&mut fds, None).map_err(|e| e.to_string())?;
        let stdin_ready = fds[0].revents().intersects(PollFlags::IN | PollFlags::HUP);
        let socket_ready = fds[1].revents().intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR);
        let signal_ready = fds[2].revents().contains(PollFlags::IN);
        if signal_ready {
            match signals.read_signal()? {
                libc::SIGWINCH => if view { send(stream, &Message::Resize(terminal_size()))? },
                signal => { let _ = send(stream, &Message::Bye); return Ok(Ending::Signal(signal)) }
            }
        }
        if socket_ready {
            let count = stream.read(&mut buf).map_err(|e| e.to_string())?;
            if count == 0 { return Ok(Ending::SocketClosed) }
            pending.extend(parser.push(&buf[..count]).map_err(|e| format!("frame parse: {e:?}"))?);
        }
        if stdin_ready {
            let count = std::io::stdin().read(&mut buf).map_err(|e| e.to_string())?;
            if count == 0 { send(stream, &Message::Bye)?; return Ok(Ending::Detached) }
            for input in keys.push(&buf[..count]) {
                match input {
                    Input::Keys(bytes) if view => send(stream, &Message::Input(bytes))?,
                    Input::Keys(_) => {}
                    Input::Event(StdinEvent::Focus(focused)) if view => send(stream, &Message::Focus(Focus { focused }))?,
                    Input::Event(StdinEvent::Focus(_)) => {}
                    Input::Event(StdinEvent::Detach) => { send(stream, &Message::Bye)?; return Ok(Ending::Detached) }
                }
            }
        }
    }
}

pub fn attach(id: &str, options: &AttachOptions) -> Result<i32, String> {
    if let Some(text) = nested_refusal("attach", env::var("RUSTAM_SESSION").ok().as_deref(), options.nested, false) { return say(exit::USAGE, &text) }
    if !have_terminal() { return say(exit::USAGE, NEED_TERMINAL) }
    let Some(mut stream) = open(id)? else {
        let (code, text) = missing(id);
        say(code, &text)?;
        let _ = systemd::list_sessions(false);
        return Ok(code);
    };
    // Every attach first looks as an observer: the welcome tells the size of the session.
    send(&mut stream, &hello(Role::Observer, false))?;
    let mut parser = FrameParser::default();
    let mut pending = VecDeque::new();
    let welcome = match read_message(&mut stream, &mut parser, &mut pending, Instant::now() + Duration::from_secs(1))? {
        Message::Welcome(welcome) => welcome,
        other => return Err(format!("expected Welcome, received {other:?}")),
    };
    if welcome.proto > PROTO { return say(exit::ERROR, "the session was started by a newer version of rustam") }
    let own = terminal_size();
    let theirs = welcome.cols.zip(welcome.rows);
    let plan = choose_plan((own.cols, own.rows), theirs, options.resize);
    let mut signals = Signals::new()?;
    let ending = match plan {
        Plan::Observer => {
            let (cols, rows) = theirs.unwrap_or_default();
            eprintln!("rustam-ctl: terminal size {}x{}, session size {cols}x{rows}: attaching as an observer (Ctrl-\\ to leave); \
                --resize attaches as the view, and the session takes the size of this terminal", own.cols, own.rows);
            let _terminal = RawTerminal::new(false)?;
            drive(&mut stream, &mut parser, pending, false, &mut signals)?
        }
        Plan::View => {
            drop(stream);
            let mut stream = connect(id)?;
            let _terminal = RawTerminal::new(true)?;
            send(&mut stream, &hello(Role::View, !options.no_take))?;
            drive(&mut stream, &mut FrameParser::default(), VecDeque::new(), true, &mut signals)?
        }
    };
    // The terminal is back in its ordinary mode (the guards above are gone): now the words.
    let (code, text) = report(&ending);
    if let Some(text) = text {
        let state = if ending == Ending::Closing { blocking::observe_once(id, Duration::from_secs(1)).ok().and_then(|w| w.state) } else { None };
        match state {
            Some(state) => eprintln!("rustam-ctl: {text}: {}", state_words(&state)),
            None => eprintln!("rustam-ctl: {text}"),
        }
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustam_proto::names;
    #[test]
    fn a_terminal_of_another_size_only_watches_unless_told() {
        assert_eq!(choose_plan((138, 53), Some((138, 53)), false), Plan::View);
        assert_eq!(choose_plan((100, 40), Some((138, 53)), false), Plan::Observer);
        assert_eq!(choose_plan((100, 40), Some((138, 53)), true), Plan::View);
        assert_eq!(choose_plan((100, 40), None, false), Plan::View);
    }
    #[test]
    fn nested_commands_need_the_key() {
        assert!(nested_refusal("attach", Some("abc123def456"), false, false).unwrap().contains("--nested"));
        assert!(nested_refusal("run", Some("abc123def456"), false, false).unwrap().contains("--detach"));
        assert_eq!(nested_refusal("attach", Some("abc123def456"), true, false), None);
        assert_eq!(nested_refusal("run", Some("abc123def456"), false, true), None);
        assert_eq!(nested_refusal("attach", None, false, false), None);
        assert_eq!(nested_refusal("attach", Some(""), false, false), None);
    }
    #[test]
    fn every_ending_has_its_words_and_code() {
        assert_eq!(report(&Ending::Detached), (0, None));
        assert_eq!(report(&Ending::Evicted), (0, Some("the view was taken by another terminal or the window".into())));
        assert_eq!(report(&Ending::TooSlow), (3, Some("disconnected: the terminal did not keep up with the output".into())));
        assert_eq!(report(&Ending::Closing), (0, Some("the session ended".into())));
        assert_eq!(report(&Ending::Busy), (4, Some("busy: the session is open in another view".into())));
        assert_eq!(report(&Ending::Refused("reason".into())), (5, Some("refused: reason".into())));
        assert_eq!(report(&Ending::SocketClosed), (1, Some("the connection to the session broke".into())));
        assert_eq!(report(&Ending::Signal(libc::SIGHUP)), (0, None));
        assert_eq!(report(&Ending::Signal(libc::SIGTERM)), (0, None));
        assert_eq!(report(&Ending::Signal(libc::SIGQUIT)), (128 + libc::SIGQUIT, None));
    }
    #[test]
    fn restore_covers_every_mode_the_program_may_leave_on() {
        for part in ["\x1b[?1049l", "\x1b[?1000l", "\x1b[?1002l", "\x1b[?1003l", "\x1b[?1006l", "\x1b[?2004l", "\x1b[?1004l",
            "\x1b[<99u", "\x1b[?25h", "\x1b[0m"] {
            assert!(RESTORE.contains(part), "{part:?}");
        }
    }
    #[test]
    fn end_answers_any_message_without_a_panic() {
        assert_eq!(end_words(Message::ProgramState(rustam_proto::ProgramState::Running)), Ok("running".into()));
        assert_eq!(end_words(Message::Closing), Ok("closing".into()));
        assert!(end_words(Message::Bell).unwrap_err().contains("unexpected answer Bell"));
    }
    #[test]
    fn attach_to_a_session_that_is_not_there_exits_with_its_own_code() {
        let runtime = env::temp_dir().join(format!("rustam-w65c-missing-{}", std::process::id()));
        std::fs::create_dir_all(&runtime).unwrap();
        // No socket at all, then a socket file nobody listens on: both are "no such session", not an error.
        assert!(open_in(&runtime, "abc123def456").unwrap().is_none());
        let path = names::socket_path(&runtime, "abc123def456").unwrap();
        let dir = path.parent().unwrap().to_owned();
        std::fs::create_dir_all(&dir).unwrap();
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert!(open_in(&runtime, "abc123def456").unwrap().is_none());
        std::fs::remove_dir_all(&runtime).unwrap();
        let (code, text) = missing("abc123def456");
        assert_eq!(code, exit::NO_SESSION);
        assert_ne!(code, exit::ERROR);
        assert_eq!(text, "no session abc123def456; live sessions:");
    }
    /// `end` and `paste` to a session that is not there exit with the same code as `attach`, not the general error.
    #[test]
    fn end_and_paste_to_a_session_that_is_not_there_exit_with_no_session() {
        let runtime = env::temp_dir().join(format!("rustam-w80-missing-{}", std::process::id()));
        std::fs::create_dir_all(&runtime).unwrap();
        assert_eq!(end_in(&runtime, "abc123def456", false), Ok(exit::NO_SESSION));
        assert_eq!(paste_in(&runtime, "abc123def456", "hi"), Ok(exit::NO_SESSION));
        // A socket file left behind with nobody on it is no session too.
        let path = names::socket_path(&runtime, "abc123def456").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert_eq!(end_in(&runtime, "abc123def456", true), Ok(exit::NO_SESSION));
        assert_eq!(paste_in(&runtime, "abc123def456", "hi"), Ok(exit::NO_SESSION));
        // Any other failure stays the general error.
        assert!(end_in(&runtime, "not-an-id", false).is_err());
        std::fs::remove_dir_all(&runtime).unwrap();
    }
}
