//! Single-instance transport for the rustam window.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::future::Future;
use std::pin::Pin;

use calloop::{LoopHandle, RegistrationToken, channel};
use zbus::{
    blocking::{Connection, Proxy, connection::Builder, fdo::DBusProxy},
    fdo::{RequestNameFlags, RequestNameReply},
};

const BASE_NAME: &str = "dev.rustam.Hub";
const OBJECT_PATH: &str = "/dev/rustam/Hub";
const INTERFACE: &str = "dev.rustam.Hub1";

type WireCommand = (String, String, String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Select(PathBuf),
    OpenNew(PathBuf),
    OpenResume(PathBuf, String),
    /// The window leaves, as by Ctrl+Q. A control command: it never opens a window (`send`).
    Quit,
    /// The tab with this id (a session id, or a Claude conversation id) is closed as its own close control closes it.
    /// A control command: it never opens a window (`send`).
    CloseTab(String),
}

impl Command {
    /// A control command acts on a window that runs already; a launch that carries one never opens a window (`send`).
    pub fn is_control(&self) -> bool { matches!(self, Self::Quit | Self::CloseTab(_)) }

    /// Only these commands can safely be sent again after a call goes unanswered.
    pub fn is_idempotent(&self) -> bool {
        match self {
            Self::Select(_) => true,
            Self::OpenNew(_) | Self::OpenResume(_, _) | Self::Quit | Self::CloseTab(_) => false,
        }
    }

    fn to_wire(&self) -> Result<WireCommand, String> {
        let text = |path: &PathBuf| path.to_str().map(str::to_owned).ok_or_else(|| "D-Bus cannot carry a non-UTF-8 path".to_owned());
        Ok(match self {
            Self::Select(path) => ("select".to_owned(), text(path)?, String::new()),
            Self::OpenNew(path) => ("open-new".to_owned(), text(path)?, String::new()),
            Self::OpenResume(path, id) => ("open-resume".to_owned(), text(path)?, id.clone()),
            Self::Quit => ("quit".to_owned(), String::new(), String::new()),
            Self::CloseTab(id) => ("close-tab".to_owned(), String::new(), id.clone()),
        })
    }

    fn from_wire((kind, path, id): WireCommand) -> Result<Self, String> {
        match kind.as_str() {
            "select" if id.is_empty() => Ok(Self::Select(path.into())),
            "open-new" if id.is_empty() => Ok(Self::OpenNew(path.into())),
            "open-resume" => Ok(Self::OpenResume(path.into(), id)),
            "quit" if path.is_empty() && id.is_empty() => Ok(Self::Quit),
            "close-tab" if path.is_empty() && !id.is_empty() => Ok(Self::CloseTab(id)),
            _ => Err(format!("invalid command kind or id: {kind}")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cli {
    pub commands: Vec<Command>,
    pub instance: Option<String>,
    pub rest: Vec<String>,
}

/// Parses only rustam's own options, preserving other arguments in `rest`.
pub fn parse_cli(args: impl IntoIterator<Item = String>, cwd: &Path) -> Result<Cli, String> {
    let mut args = args.into_iter();
    let mut cli = Cli { commands: Vec::new(), instance: None, rest: Vec::new() };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            // Every path is only made absolute here; the window makes it canonical when it serves the command
            // (`ui/commands.rs`), after `--open-new` has made a missing folder, which only then has a canonical path.
            "--select" | "--open-new" => {
                let path = resolve(cwd, &option_value(&mut args, &arg)?);
                cli.commands.push(if arg == "--select" { Command::Select(path) } else { Command::OpenNew(path) });
            }
            "--open-resume" => {
                let path = resolve(cwd, &option_value(&mut args, &arg)?);
                let id = option_value(&mut args, &arg)?;
                cli.commands.push(Command::OpenResume(path, id));
            }
            "--quit" => cli.commands.push(Command::Quit),
            "--close-tab" => cli.commands.push(Command::CloseTab(option_value(&mut args, &arg)?)),
            "--instance" => {
                let suffix = option_value(&mut args, &arg)?;
                bus_name(Some(&suffix))?;
                cli.instance = Some(suffix);
            }
            _ => cli.rest.push(arg),
        }
    }
    Ok(cli)
}

fn option_value(args: &mut impl Iterator<Item = String>, option: &str) -> Result<String, String> {
    match args.next() {
        Some(value) if !value.is_empty() && !value.starts_with("--") => Ok(value),
        Some(value) if value.starts_with("--") => Err(format!("{option} requires a value before {value}")),
        _ => Err(format!("{option} requires a value")),
    }
}

fn resolve(cwd: &Path, value: &str) -> PathBuf {
    let path = Path::new(value);
    if path.is_absolute() { path.to_owned() } else { cwd.join(path) }
}

pub fn bus_name(instance: Option<&str>) -> Result<String, String> {
    match instance {
        None => Ok(BASE_NAME.to_owned()),
        Some(suffix) if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') => {
            Ok(format!("{BASE_NAME}.{suffix}"))
        }
        Some(_) => Err("instance suffix must match [A-Za-z0-9_]+".to_owned()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub commands: Vec<Command>,
    pub activation_token: Option<String>,
}

pub enum Claim<'l, D> {
    First(Instance<'l, D>),
    Forwarded,
}

struct Hub { sender: channel::Sender<Request>, import: Option<ImportMailbox> }

#[derive(Default)]
struct ReplyState { answer: Option<bool>, waker: Option<Waker> }
#[derive(Clone)]
struct Reply(Arc<Mutex<ReplyState>>);
impl Future for Reply {
    type Output = bool;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<bool> {
        let mut state = self.0.lock().unwrap();
        if let Some(answer) = state.answer { Poll::Ready(answer) } else { state.waker = Some(cx.waker().clone()); Poll::Pending }
    }
}

#[derive(Default)]
struct ImportState { requests: Vec<Request>, replies: Vec<(Reply, bool)>, outcome: Option<bool> }
/// Requests accepted during import and the replies held until the phase has a result.
#[derive(Clone, Default)]
pub struct ImportMailbox(Arc<Mutex<ImportState>>);
impl ImportMailbox {
    pub fn new() -> Self { Self::default() }
    fn accept(&self, request: Request) -> Reply {
        let mut state = self.0.lock().unwrap();
        let reply = Reply(Arc::new(Mutex::new(ReplyState::default())));
        let quit = request.commands.contains(&Command::Quit);
        state.requests.push(request);
        if let Some(success) = state.outcome {
            reply.0.lock().unwrap().answer = Some(success || quit);
        } else { state.replies.push((reply.clone(), quit)); }
        reply
    }
    /// End the phase after the window has released the bus name; return every request in arrival order.
    pub fn finish(&self, success: bool) -> Vec<Request> {
        let mut state = self.0.lock().unwrap();
        state.outcome = Some(success);
        for (reply, quit) in state.replies.drain(..) {
            let mut answer = reply.0.lock().unwrap();
            answer.answer = Some(success || quit);
            if let Some(waker) = answer.waker.take() { waker.wake(); }
        }
        std::mem::take(&mut state.requests)
    }
}

/// The answer of a first instance whose window loop is gone: it is closing, its name is about to be free.
const CLOSING: &str = "window event loop is unavailable";

#[zbus::interface(name = "dev.rustam.Hub1")]
impl Hub {
    async fn run(&self, commands: Vec<WireCommand>, activation_token: String) -> zbus::fdo::Result<()> {
        let commands = commands.into_iter().map(Command::from_wire)
            .collect::<Result<Vec<_>, _>>()
            .map_err(zbus::fdo::Error::InvalidArgs)?;
        let activation_token = if activation_token.is_empty() { None } else { Some(activation_token) };
        let request = Request { commands, activation_token };
        let reply = self.import.as_ref().map(|mailbox| mailbox.accept(request.clone()));
        self.sender.send(request).map_err(|_| zbus::fdo::Error::Failed(CLOSING.to_owned()))?;
        if let Some(reply) = reply && !reply.await {
            return Err(zbus::fdo::Error::Failed("the import window quit before taking the command".to_owned()));
        }
        Ok(())
    }
}

/// Claims the bus name, or forwards `own` to its current owner.
///
/// A launch that comes while the first instance is closing (its loop is gone, its connection not yet) is not a
/// failure: the owner answers `CLOSING` (or leaves the bus before it answers), and this launch waits for the bus to
/// announce that the name changed hands (`NameOwnerChanged`, subscribed to before the name is asked for, so no change
/// is missed), then asks again: it becomes the first, or forwards to whoever took the name meanwhile.
pub fn claim<'l, D: 'l>(
    handle: &LoopHandle<'l, D>,
    instance: Option<&str>,
    own: Request,
    on_request: impl FnMut(Request) + 'l,
) -> Result<Claim<'l, D>, String> {
    claim_on(Builder::session(), handle, instance, own, on_request, None)
}

/// Claim the import window's name while holding replies until its outcome is known.
pub fn claim_import<'l, D: 'l>(handle: &LoopHandle<'l, D>, own: Request, mailbox: ImportMailbox, on_request: impl FnMut(Request) + 'l) -> Result<Claim<'l, D>, String> {
    claim_on(Builder::session(), handle, None, own, on_request, Some(mailbox))
}

/// `claim` on the bus that `bus` connects to (the session bus; a private bus in tests).
fn claim_on<'l, D: 'l>(
    bus: zbus::Result<Builder<'_>>,
    handle: &LoopHandle<'l, D>,
    instance: Option<&str>,
    own: Request,
    on_request: impl FnMut(Request) + 'l,
    import: Option<ImportMailbox>,
) -> Result<Claim<'l, D>, String> {
    let name = bus_name(instance)?;
    let (sender, receiver) = channel::channel();
    let connection = bus
        .map_err(|e| e.to_string())?
        .serve_at(OBJECT_PATH, Hub { sender: sender.clone(), import })
        .map_err(|e| e.to_string())?
        .build()
        .map_err(|e| e.to_string())?;
    let mut changes = DBusProxy::new(&connection)
        .and_then(|bus| bus.receive_name_owner_changed_with_args(&[(0, name.as_str())]))
        .map_err(|e| e.to_string())?;
    loop {
        match connection.request_name_with_flags(name.as_str(), RequestNameFlags::DoNotQueue.into()) {
            Ok(RequestNameReply::PrimaryOwner) => {
                let mut on_request = on_request;
                let token = handle.insert_source(receiver, move |event, _, _| {
                    if let channel::Event::Msg(request) = event { on_request(request); }
                }).map_err(|e| e.to_string())?;
                if sender.send(own).is_err() {
                    handle.remove(token);
                    return Err(CLOSING.to_owned());
                }
                return Ok(Claim::First(Instance { _connection: connection, handle: handle.clone(), token: Some(token) }));
            }
            // With `DoNotQueue`, zbus reports an already-owned name as `NameTaken`.
            Err(zbus::Error::NameTaken) | Ok(RequestNameReply::Exists) => {
                let commands = own.commands.iter().map(Command::to_wire).collect::<Result<Vec<_>, _>>()?;
                let proxy = Proxy::new(&connection, name.as_str(), OBJECT_PATH, INTERFACE)
                    .map_err(|e| e.to_string())?;
                let before = owner_of(&connection, name.as_str())?;
                match proxy.call::<_, _, ()>("Run", &(commands, own.activation_token.clone().unwrap_or_default())) {
                    Ok(()) => return Ok(Claim::Forwarded),
                    // No reply: the owner left without answering (the name is free or taken by another: ask again),
                    // or it holds the name and does not answer (frozen): that is the launch's error, not a wait.
                    Err(error) if no_reply(&error) => {
                        if is_frozen(before.as_deref(), owner_of(&connection, name.as_str())?.as_deref()) {
                            return Err(NOT_ANSWERING.to_owned());
                        }
                        if before.is_some() && own.commands.iter().any(|command| !command.is_idempotent()) {
                            return Err(UNANSWERED_COMMAND.to_owned());
                        }
                    }
                    // The name was owned when it was asked for, so its leaving is (or will be) in `changes`.
                    Err(error) if owner_leaving(&error) => {
                        changes.next().ok_or("the bus closed while the first instance was closing")?;
                    }
                    Err(error) => return Err(error.to_string()),
                }
            }
            Ok(reply) => return Err(format!("unexpected D-Bus name claim reply: {reply}")),
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// What a control launch found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sent {
    /// The window took the request (for a `Quit`: and has left the bus since).
    Delivered,
    /// Nobody owns the name: no window is running (or it is closing, for a request that is not a `Quit`).
    NoWindow,
}

/// A control launch (`--quit`, `--close-tab`): hands `request` to the window that owns the name and never becomes one.
/// It does not ask for the name. A request with `Quit` is answered only when the bus has announced that the name lost
/// its owner (subscribed to before the call, so the announcement cannot be missed): `rustam --quit && rustam` then
/// starts a fresh window. The owner that is already closing counts as having taken a `Quit`.
pub fn send(instance: Option<&str>, request: &Request) -> Result<Sent, String> {
    send_on(Builder::session(), instance, request)
}

/// `send` on the bus that `bus` connects to (the session bus; a private bus in tests).
fn send_on(bus: zbus::Result<Builder<'_>>, instance: Option<&str>, request: &Request) -> Result<Sent, String> {
    let name = bus_name(instance)?;
    let connection = bus.map_err(|e| e.to_string())?.build().map_err(|e| e.to_string())?;
    let quit = request.commands.iter().any(|c| matches!(c, Command::Quit));
    let mut changes = if quit {
        Some(DBusProxy::new(&connection)
            .and_then(|bus| bus.receive_name_owner_changed_with_args(&[(0, name.as_str())]))
            .map_err(|e| e.to_string())?)
    } else {
        None
    };
    let commands = request.commands.iter().map(Command::to_wire).collect::<Result<Vec<_>, _>>()?;
    let proxy = Proxy::new(&connection, name.as_str(), OBJECT_PATH, INTERFACE).map_err(|e| e.to_string())?;
    let before = owner_of(&connection, name.as_str())?;
    match proxy.call::<_, _, ()>("Run", &(commands, request.activation_token.clone().unwrap_or_default())) {
        Ok(()) => {}
        // No reply: the window that held the name is gone (for a `Quit`, it has taken it), or it still holds it and
        // does not answer.
        Err(error) if no_reply(&error) => {
            if is_frozen(before.as_deref(), owner_of(&connection, name.as_str())?.as_deref()) {
                return Err(NOT_ANSWERING.to_owned());
            }
            if before.is_some() && request.commands.iter().any(|command| !command.is_idempotent()) && !quit {
                return Err(UNANSWERED_COMMAND.to_owned());
            }
            return Ok(if quit { Sent::Delivered } else { Sent::NoWindow });
        }
        Err(zbus::Error::MethodError(error, ..)) if matches!(error.as_str(),
            "org.freedesktop.DBus.Error.ServiceUnknown" | "org.freedesktop.DBus.Error.NameHasNoOwner") => return Ok(Sent::NoWindow),
        Err(zbus::Error::MethodError(error, ..)) if error.as_str() == "org.freedesktop.DBus.Error.InvalidArgs" => {
            return Err("the running window does not know this command (older build)".to_owned());
        }
        Err(error) if owner_leaving(&error) && quit => {}
        Err(error) if owner_leaving(&error) => {
            if before.is_some() && request.commands.iter().any(|command| !command.is_idempotent()) && no_reply(&error) {
                return Err(UNANSWERED_COMMAND.to_owned());
            }
            return Ok(Sent::NoWindow);
        }
        Err(error) => return Err(error.to_string()),
    }
    if let Some(changes) = changes.as_mut() {
        for change in changes {
            if change.args().map_err(|e| e.to_string())?.new_owner().is_none() { break; }
        }
    }
    Ok(Sent::Delivered)
}

/// The owner of the name is closing or already gone: its loop answered `CLOSING`, it left the bus without answering,
/// or it was gone by the time the call came.
fn owner_leaving(error: &zbus::Error) -> bool {
    let zbus::Error::MethodError(name, text, _) = error else { return false };
    match name.as_str() {
        "org.freedesktop.DBus.Error.Failed" => text.as_deref() == Some(CLOSING),
        "org.freedesktop.DBus.Error.ServiceUnknown" | "org.freedesktop.DBus.Error.NameHasNoOwner" => true,
        _ => false,
    }
}

/// What a launch says when the name's owner is there and does not answer.
const NOT_ANSWERING: &str = "the running window does not answer";
const UNANSWERED_COMMAND: &str = "the window closed while taking the command; it may have been carried out";

/// The call got no reply: the bus says so (`NoReply`), or the caller's own method timeout ran out.
fn no_reply(error: &zbus::Error) -> bool {
    match error {
        zbus::Error::MethodError(name, ..) => name.as_str() == "org.freedesktop.DBus.Error.NoReply",
        zbus::Error::InputOutput(io) => io.kind() == std::io::ErrorKind::TimedOut,
        _ => false,
    }
}

/// The unique name that owns `name` now; `None`: nobody does.
fn owner_of(connection: &Connection, name: &str) -> Result<Option<String>, String> {
    let name = zbus::names::BusName::try_from(name).map_err(|e| e.to_string())?;
    let bus = DBusProxy::new(connection).map_err(|e| e.to_string())?;
    match bus.get_name_owner(name) {
        Ok(owner) => Ok(Some(owner.to_string())),
        Err(zbus::fdo::Error::NameHasNoOwner(_)) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

/// A fact of the bus, not a timer: the owner before the call still holds the name after it went unanswered.
fn is_frozen(before: Option<&str>, after: Option<&str>) -> bool { before.is_some() && before == after }

/// Keeps the bus connection and calloop source alive for the first instance.
pub struct Instance<'l, D> {
    /// Held, not used: the name is the instance's while the connection lives; dropping it gives the name back.
    _connection: Connection,
    handle: LoopHandle<'l, D>,
    /// The source that takes requests; `None` once `closing` has removed it.
    token: Option<RegistrationToken>,
}

impl<D> Instance<'_, D> {
    /// The window is leaving: no more requests are taken. The source (and with it the receiver) goes, so `Hub::run`
    /// answers `CLOSING` from now on and a launch that comes waits for the name; the connection — and the name —
    /// stay until the instance is dropped. Once only: a second call does nothing.
    pub fn closing(&mut self) {
        if let Some(token) = self.token.take() { self.handle.remove(token); }
    }
}

impl<D> Drop for Instance<'_, D> {
    fn drop(&mut self) {
        self.closing();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_declares_whether_replay_is_safe() {
        for (command, safe) in [
            (Command::Select("/a".into()), true),
            (Command::OpenNew("/a".into()), false),
            (Command::OpenResume("/a".into(), "id".into()), false),
            (Command::Quit, false),
            (Command::CloseTab("id".into()), false),
        ] { assert_eq!(command.is_idempotent(), safe, "{command:?}"); }
    }

    #[test]
    fn parses_all_commands_and_preserves_unknown_arguments() {
        let cwd = std::env::temp_dir();
        let args = ["--other", "one", "--open-new", "alpha", "--open-resume", "beta", "id1",
            "--select", "missing", "--open-resume", "gamma", "id2", "--instance", "preview_2", "-x"];
        let cli = parse_cli(args.into_iter().map(str::to_owned), &cwd).unwrap();
        assert_eq!(cli.commands, vec![
            Command::OpenNew(cwd.join("alpha")),
            Command::OpenResume(cwd.join("beta"), "id1".into()),
            Command::Select(cwd.join("missing")),
            Command::OpenResume(cwd.join("gamma"), "id2".into()),
        ]);
        assert_eq!(cli.instance.as_deref(), Some("preview_2"));
        assert_eq!(cli.rest, ["--other", "one", "-x"]);
    }

    #[test]
    fn select_and_open_new_take_their_path_alike_and_leave_canonical_to_the_window() {
        let args = ["--select", "..", "--open-new", ".."].map(str::to_owned);
        let cli = parse_cli(args, Path::new("/tmp")).unwrap();
        assert_eq!(cli.commands, vec![Command::Select(PathBuf::from("/tmp/..")), Command::OpenNew(PathBuf::from("/tmp/.."))]);
    }

    /// A bus of the test's own (`dbus-daemon` on a socket in a folder of its own); it ends with the value.
    struct PrivateBus { daemon: std::process::Child, address: String, dir: PathBuf }
    impl PrivateBus {
        fn start(tag: &str) -> Self {
            use std::io::BufRead;
            let dir = std::env::temp_dir().join(format!("rustam-instance-{tag}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let config = dir.join("bus.conf");
            std::fs::write(&config, format!(
                "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\" \
                 \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n<busconfig><type>session</type>\
                 <listen>unix:path={}</listen><auth>EXTERNAL</auth><policy context=\"default\">\
                 <allow send_destination=\"*\" eavesdrop=\"true\"/><allow eavesdrop=\"true\"/><allow own=\"*\"/></policy>\
                 </busconfig>\n", dir.join("bus").display())).unwrap();
            let mut daemon = std::process::Command::new("dbus-daemon")
                .args(["--nofork", "--print-address"]).arg(format!("--config-file={}", config.display()))
                .stdout(std::process::Stdio::piped()).spawn().expect("dbus-daemon");
            let mut address = String::new();
            std::io::BufReader::new(daemon.stdout.take().unwrap()).read_line(&mut address).unwrap();
            Self { daemon, address: address.trim().to_owned(), dir }
        }
    }
    impl Drop for PrivateBus {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
            let _ = std::fs::remove_file(self.dir.join("bus"));
            let _ = std::fs::remove_file(self.dir.join("bus.conf"));
            let _ = std::fs::remove_dir(&self.dir);
        }
    }

    /// The first instance at the moment it closes: its loop is gone (the receiver dropped, as `Instance::drop` leaves
    /// it), its connection still holds the name. It tells the test when a launch's request came.
    struct Closing { hub: Hub, told: std::sync::mpsc::Sender<()> }
    #[zbus::interface(name = "dev.rustam.Hub1")]
    impl Closing {
        async fn run(&self, commands: Vec<WireCommand>, activation_token: String) -> zbus::fdo::Result<()> {
            let _ = self.told.send(());
            self.hub.run(commands, activation_token).await
        }
    }

    #[test]
    fn a_launch_while_the_first_instance_closes_becomes_the_first() {
        let bus = PrivateBus::start("closing");
        let name = bus_name(Some("closing")).unwrap();
        let (sender, receiver) = channel::channel();
        drop(receiver);
        let (told, came) = std::sync::mpsc::channel();
        let first = Builder::address(bus.address.as_str()).unwrap()
            .serve_at(OBJECT_PATH, Closing { hub: Hub { sender, import: None }, told }).unwrap()
            .name(name.as_str()).unwrap().build().unwrap();
        let own = Request { commands: vec![Command::Select("/tmp".into())], activation_token: Some("t".into()) };
        let address = bus.address.clone();
        let sent = own.clone();
        let second = std::thread::spawn(move || {
            let mut event_loop = calloop::EventLoop::<()>::try_new().unwrap();
            let got = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let log = std::rc::Rc::clone(&got);
            let claim = claim_on(Builder::address(address.as_str()), &event_loop.handle(), Some("closing"), sent,
                move |request| log.borrow_mut().push(request), None);
            let instance = match claim {
                Ok(Claim::First(instance)) => instance,
                Ok(Claim::Forwarded) => panic!("forwarded to an instance that is closing"),
                Err(error) => panic!("the second launch failed: {error}"),
            };
            event_loop.dispatch(Some(std::time::Duration::ZERO), &mut ()).unwrap();
            drop(instance);
            got.take()
        });
        // The second launch reached the closing first; now the first leaves the bus.
        came.recv_timeout(std::time::Duration::from_secs(20)).expect("the second launch never called the first");
        drop(first);
        assert_eq!(second.join().expect("the second launch"), [own], "the second launch serves its own request");
    }

    #[test]
    fn after_closing_the_instance_takes_no_requests_but_keeps_the_name_until_dropped() {
        let bus = PrivateBus::start("leaving");
        let mut event_loop = calloop::EventLoop::<()>::try_new().unwrap();
        let taken = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = std::rc::Rc::clone(&taken);
        let own = Request { commands: vec![Command::Select("/first".into())], activation_token: None };
        let Ok(Claim::First(mut first)) = claim_on(Builder::address(bus.address.as_str()), &event_loop.handle(), Some("leaving"), own,
            move |request| log.borrow_mut().push(request), None) else { panic!("the first launch did not become the first") };
        first.closing();
        first.closing(); // once only: the drop below removes nothing twice
        let (outcome, seen) = std::sync::mpsc::channel();
        let address = bus.address.clone();
        let second = std::thread::spawn(move || {
            let mut event_loop = calloop::EventLoop::<()>::try_new().unwrap();
            let own = Request { commands: vec![Command::Select("/second".into())], activation_token: None };
            let claim = claim_on(Builder::address(address.as_str()), &event_loop.handle(), Some("leaving"), own, |_| {}, None);
            let first = matches!(claim, Ok(Claim::First(_)));
            outcome.send(if first { "first" } else { "not the first" }).unwrap();
            event_loop.dispatch(Some(std::time::Duration::ZERO), &mut ()).unwrap();
        });
        // the second launch is not answered `Forwarded` while the closing instance holds the name: it waits
        assert!(seen.recv_timeout(std::time::Duration::from_millis(700)).is_err(), "the second launch was served by an instance that is closing");
        drop(first);
        assert_eq!(seen.recv_timeout(std::time::Duration::from_secs(20)), Ok("first"));
        second.join().unwrap();
        event_loop.dispatch(Some(std::time::Duration::ZERO), &mut ()).unwrap();
        assert!(taken.borrow().iter().all(|r| r.commands != [Command::Select("/second".into())]), "the closing instance took a request");
    }

    /// A window that is alive and frozen: it holds the name and never answers `Run`.
    struct Frozen;
    #[zbus::interface(name = "dev.rustam.Hub1")]
    impl Frozen {
        async fn run(&self, _commands: Vec<WireCommand>, _activation_token: String) -> zbus::fdo::Result<()> {
            std::future::pending::<()>().await;
            Ok(())
        }
    }

    #[test]
    fn a_window_that_holds_the_name_and_does_not_answer_is_an_error_not_a_wait() {
        let bus = PrivateBus::start("frozen");
        let name = bus_name(Some("frozen")).unwrap();
        let _owner = Builder::address(bus.address.as_str()).unwrap()
            .serve_at(OBJECT_PATH, Frozen).unwrap().name(name.as_str()).unwrap().build().unwrap();
        // The caller's connection gives up on a call after 500 ms: the owner still holds the name afterwards.
        let short = || Builder::address(bus.address.as_str()).map(|b| b.method_timeout(std::time::Duration::from_millis(500)));
        let started = std::time::Instant::now();
        let event_loop = calloop::EventLoop::<()>::try_new().unwrap();
        let own = Request { commands: vec![Command::Select("/tmp".into())], activation_token: None };
        let claimed = claim_on(short(), &event_loop.handle(), Some("frozen"), own, |_| {}, None);
        assert_eq!(claimed.err().as_deref(), Some(NOT_ANSWERING), "claim_on");
        let quit = Request { commands: vec![Command::Quit], activation_token: None };
        assert_eq!(send_on(short(), Some("frozen"), &quit), Err(NOT_ANSWERING.to_owned()), "send_on with Quit");
        assert!(started.elapsed() < std::time::Duration::from_secs(8), "took {:?}", started.elapsed());
    }

    #[test]
    fn missing_values_are_errors() {
        for args in [vec!["--select"], vec!["--open-new"], vec!["--open-resume", "folder"],
            vec!["--instance"], vec!["--select", "--open-new", "folder"]] {
            assert!(parse_cli(args.into_iter().map(str::to_owned), Path::new("/tmp")).is_err());
        }
    }

    #[test]
    fn bus_names_and_invalid_suffix() {
        assert_eq!(bus_name(None).as_deref(), Ok("dev.rustam.Hub"));
        assert_eq!(bus_name(Some("test_42")).as_deref(), Ok("dev.rustam.Hub.test_42"));
        for bad in ["", "bad-name", "x.y", "é"] {
            assert!(bus_name(Some(bad)).is_err());
        }
    }

    #[test]
    fn command_wire_round_trip() {
        for command in [Command::Select("/a".into()), Command::OpenNew("/b".into()),
            Command::OpenResume("/c".into(), "session".into())] {
            assert_eq!(Command::from_wire(command.to_wire().unwrap()).unwrap(), command);
        }
        assert_eq!(Command::Select("/a".into()).to_wire().unwrap(), ("select".into(), "/a".into(), "".into()));
        assert_eq!(Command::OpenNew("/b".into()).to_wire().unwrap(), ("open-new".into(), "/b".into(), "".into()));
        assert_eq!(Command::OpenResume("/c".into(), "id".into()).to_wire().unwrap(),
            ("open-resume".into(), "/c".into(), "id".into()));
        assert!(Command::from_wire(("unknown".into(), "/a".into(), "".into())).is_err());
    }

    #[test]
    fn control_commands_travel_as_kind_and_id_and_a_malformed_one_is_refused() {
        for command in [Command::Quit, Command::CloseTab("s1".into())] {
            assert!(command.is_control());
            assert_eq!(Command::from_wire(command.to_wire().unwrap()).unwrap(), command);
        }
        assert!(!Command::Select("/a".into()).is_control());
        assert_eq!(Command::Quit.to_wire().unwrap(), ("quit".into(), "".into(), "".into()));
        assert_eq!(Command::CloseTab("tab7".into()).to_wire().unwrap(), ("close-tab".into(), "".into(), "tab7".into()));
        assert!(Command::from_wire(("close-tab".into(), "".into(), "".into())).is_err(), "a tab without an id");
        assert!(Command::from_wire(("quit".into(), "/a".into(), "".into())).is_err());
    }

    #[test]
    fn quit_and_close_tab_keys_parse_and_close_tab_needs_its_value() {
        let cwd = Path::new("/tmp");
        let cli = parse_cli(["--close-tab", "s1", "--instance", "x", "--quit", "-y"].map(str::to_owned), cwd).unwrap();
        assert_eq!(cli.commands, vec![Command::CloseTab("s1".into()), Command::Quit]);
        assert_eq!((cli.instance.as_deref(), cli.rest.as_slice()), (Some("x"), ["-y".to_owned()].as_slice()));
        for args in [vec!["--close-tab"], vec!["--close-tab", "--quit"]] {
            assert!(parse_cli(args.into_iter().map(str::to_owned), cwd).is_err());
        }
    }

    #[test]
    fn a_control_launch_without_a_window_finds_none() {
        let bus = PrivateBus::start("nowindow");
        let request = Request { commands: vec![Command::Quit], activation_token: None };
        assert_eq!(send_on(Builder::address(bus.address.as_str()), Some("nowindow"), &request), Ok(Sent::NoWindow));
        let request = Request { commands: vec![Command::CloseTab("s1".into())], activation_token: None };
        assert_eq!(send_on(Builder::address(bus.address.as_str()), Some("nowindow"), &request), Ok(Sent::NoWindow));
    }

    #[test]
    fn quit_reaches_the_window_and_the_launch_returns_when_the_window_is_gone() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let bus = PrivateBus::start("quit");
        let address = bus.address.clone();
        let gone = std::sync::Arc::new(AtomicBool::new(false));
        let (ready, up) = std::sync::mpsc::channel();
        let flag = gone.clone();
        let owner = std::thread::spawn(move || {
            let mut event_loop = calloop::EventLoop::<()>::try_new().unwrap();
            let got = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let log = std::rc::Rc::clone(&got);
            let own = Request { commands: vec![Command::Select("/tmp".into())], activation_token: None };
            let claim = claim_on(Builder::address(address.as_str()), &event_loop.handle(), Some("quit"), own, move |request| log.borrow_mut().push(request), None);
            let Ok(Claim::First(instance)) = claim else { panic!("the owner did not become the first") };
            ready.send(()).unwrap();
            while !got.borrow().iter().any(|r| r.commands.contains(&Command::Quit)) {
                event_loop.dispatch(None, &mut ()).unwrap();
            }
            flag.store(true, Ordering::SeqCst);
            drop(instance);
            got.take()
        });
        up.recv_timeout(std::time::Duration::from_secs(20)).expect("the owner never came up");
        let request = Request { commands: vec![Command::Quit], activation_token: None };
        let sent = send_on(Builder::address(bus.address.as_str()), Some("quit"), &request);
        assert_eq!(sent, Ok(Sent::Delivered));
        assert!(gone.load(Ordering::SeqCst), "the launch returned before the window left the bus");
        let got = owner.join().expect("the owner");
        assert!(got.iter().any(|r| r.commands == [Command::Quit]), "the request arrived in the owner's callback");
    }
}
