//! Single-instance transport for the rustam window.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

use calloop::{LoopHandle, RegistrationToken, channel};
use zbus::{
    export::futures_core::Stream,
    blocking::{Connection, Proxy, connection::Builder, fdo::DBusProxy},
    fdo::{RequestNameFlags, RequestNameReply},
};

/// How the window's answer to a `HandOver` begins when it does not leave now because the owner is in the middle of
/// something (a dialog with text, a dictation, a batch): the reason follows. The launch that asked tells this from a
/// hand-over that failed.
pub const BUSY: &str = "the window is busy: ";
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
    /// The window hands over to the installed build with this id: it leaves its loop, starts that build, and gives the
    /// bus name to it when the build says it is ready (`Instance::release`). The outcome (`Answer::give`) is given when the
    /// hand-over is over: `Ok`, the new build took over; `Err`, it did not and why. A control command (`send`).
    HandOver(String),
}

impl Command {
    /// A control command acts on a window that runs already; a launch that carries one never opens a window (`send`).
    pub fn is_control(&self) -> bool { matches!(self, Self::Quit | Self::CloseTab(_) | Self::HandOver(_)) }

    /// Whether the command can be sent again after a call that went unanswered: the window may have carried it out and
    /// gone before its reply came, so only a command that does the same the second time may be replayed.
    pub fn is_idempotent(&self) -> bool {
        match self {
            Self::Select(_) => true,
            Self::OpenNew(_) | Self::OpenResume(_, _) | Self::Quit | Self::CloseTab(_) | Self::HandOver(_) => false,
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
            Self::HandOver(id) => ("hand-over".to_owned(), String::new(), id.clone()),
        })
    }

    fn from_wire((kind, path, id): WireCommand) -> Result<Self, String> {
        match kind.as_str() {
            "select" if id.is_empty() => Ok(Self::Select(path.into())),
            "open-new" if id.is_empty() => Ok(Self::OpenNew(path.into())),
            "open-resume" => Ok(Self::OpenResume(path.into(), id)),
            "quit" if path.is_empty() && id.is_empty() => Ok(Self::Quit),
            "close-tab" if path.is_empty() && !id.is_empty() => Ok(Self::CloseTab(id)),
            "hand-over" if path.is_empty() && !id.is_empty() => Ok(Self::HandOver(id)),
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
            "--hand-over" => cli.commands.push(Command::HandOver(option_value(&mut args, &arg)?)),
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

struct Hub { sender: channel::Sender<(Request, Answer)>, handover: Option<Handover>, outcomes: Outcomes }

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> { mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner) }

/// What a launch is told of its commands: taken (and served, where the window holds the answer), or why not.
pub type Outcome = Result<(), String>;

/// The answer of one held call, given once by the window's thread and awaited by the call's task.
#[derive(Clone, Default)]
struct Reply(Arc<Mutex<(Option<Outcome>, Option<Waker>)>>);
impl Reply {
    /// The first answer stands; a later one is not heard.
    fn answer(&self, outcome: Outcome) {
        let mut state = locked(&self.0);
        if state.0.is_none() { state.0 = Some(outcome); }
        if let Some(waker) = state.1.take() { waker.wake(); }
    }
}
impl Future for Reply {
    type Output = Outcome;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Outcome> {
        let mut state = locked(&self.0);
        match &state.0 { Some(outcome) => Poll::Ready(outcome.clone()), None => { state.1 = Some(cx.waker().clone()); Poll::Pending } }
    }
}

/// The answers to the launch that sent a request, given by the window's loop, in two steps. "Taken" (`Run`, `Take`) is
/// given by the loop's source as it hands the request on, so a launch learns within its limit that the window has its
/// command; a request that never reached the loop (it lay in the channel when the window began to leave) is told that
/// the window is closing, and the launch waits for the name. The outcome (`Outcome`, asked only by a launch that called
/// `Take`) is what the window gives once it served the commands (`give`): a `--close-tab` it refused is answered with its
/// reason, and the launch exits with an error. It has no limit: a command may wait in the window's queue behind its first
/// load or a start that is not resolved, and the launch is not told of a failure of what the window will do. An outcome
/// let go without a word says done: the window had the request.
pub struct Answer { taken: Option<Reply>, outcome: Option<Reply> }
impl Answer {
    /// An answer nobody waits for: the window's own request, a click on the tray icon, a test.
    pub fn none() -> Self { Self { taken: None, outcome: None } }
    /// An answer as the loop hands it on (taken), with what reads its outcome: for the tests of the window that gives it.
    pub fn watched() -> (Self, Told) {
        let reply = Reply::default();
        (Self { taken: None, outcome: Some(reply.clone()) }, Told(reply))
    }
    /// Whether a launch waits for the outcome of this request.
    pub fn is_awaited(&self) -> bool { self.outcome.is_some() }
    pub fn give(mut self, outcome: Outcome) {
        if let Some(reply) = self.outcome.take() { reply.answer(outcome); }
    }
    /// The loop has the request: the launch is told it was taken.
    fn take(&mut self) {
        if let Some(reply) = self.taken.take() { reply.answer(Ok(())); }
    }
}
impl Default for Answer { fn default() -> Self { Self::none() } }
/// What an `Answer::watched` was told; `None`: nothing yet.
pub struct Told(Reply);
impl Told { pub fn get(&self) -> Option<Outcome> { locked(&(self.0).0).0.clone() } }
impl Drop for Answer {
    fn drop(&mut self) {
        if let Some(reply) = self.taken.take() { reply.answer(Err(CLOSING.to_owned())); }
        if let Some(reply) = self.outcome.take() { reply.answer(Ok(())); }
    }
}
impl std::fmt::Debug for Answer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(if self.is_awaited() { "Answer(awaited)" } else { "Answer(none)" }) }
}

/// The outcomes that launches which called `Take` have yet to ask for (`Outcome`), by ticket. An entry lives from the
/// `Take` that made it to the `Outcome` that takes it out; its reply holds the outcome if the window gave it first.
#[derive(Clone, Default)]
struct Outcomes(Arc<Mutex<(u64, std::collections::HashMap<u64, Reply>)>>);
impl Outcomes {
    fn open(&self) -> (u64, Reply) {
        let mut state = locked(&self.0);
        state.0 += 1;
        let (ticket, reply) = (state.0, Reply::default());
        state.1.insert(ticket, reply.clone());
        (ticket, reply)
    }
    fn close(&self, ticket: u64) -> Option<Reply> { locked(&self.0).1.remove(&ticket) }
}

#[derive(Default)]
struct HandoverState {
    /// Every request taken since the claim, in the order it arrived (the order of the lock, which `accept` holds while it
    /// passes the request on, so a request the window has seen is always in here too).
    kept: Vec<Request>,
    /// The calls that wait for an answer, each with whether it carries a `Quit`.
    held: Vec<(Reply, bool)>,
    imported: bool,
    closed: bool,
}

/// The promise of a window that is only a stop on the way to the main window (the import-error window; it holds the bus
/// name like the main one). A launch that reaches it carries commands the main window has to serve, and the stop cannot
/// serve them: so it keeps them, in arrival order, and does not answer the call until it is settled what becomes of them.
/// `imported` (the move worked: the main window follows and gets them from `requests`) answers every call with success.
/// When the window goes without it, every call is answered with an error (a `Quit` is served by that very going, so it
/// is answered with success): no launch is told "taken" for a command that is lost. A launch with no command (a bare
/// raise) has nothing to lose and is answered at once.
#[derive(Clone, Default)]
pub struct Handover(Arc<Mutex<HandoverState>>);
impl Handover {
    pub fn new() -> Self { Self::default() }
    /// The move worked and the main window follows: the calls held so far, and every later one, are taken.
    pub fn imported(&self) {
        let mut state = locked(&self.0);
        state.imported = true;
        for (reply, _) in state.held.drain(..) { reply.answer(Ok(())); }
    }
    /// The commands of every call taken, in arrival order. Called once the window is gone (`Instance` dropped).
    pub fn requests(&self) -> Vec<Request> { std::mem::take(&mut locked(&self.0).kept) }
    /// Whether a call that comes now is held: neither the move has worked nor the window has begun to leave.
    fn unsettled(&self) -> bool {
        let state = locked(&self.0);
        !state.imported && !state.closed
    }
    /// The window is closing: the calls still held get their answer; calls that come later are told it is closing.
    fn close(&self) {
        let mut state = locked(&self.0);
        state.closed = true;
        for (reply, quit) in state.held.drain(..) { reply.answer(if quit { Ok(()) } else { Err(NOT_TAKEN.to_owned()) }); }
    }
    /// Keeps `request` and passes it to the window's loop, under one lock. `Err`: the window is closing, nothing was kept.
    /// The handover answers the call itself, so what goes to the loop carries an answer nobody waits for.
    fn accept(&self, request: Request, sender: &channel::Sender<(Request, Answer)>) -> Result<Reply, ()> {
        let mut state = locked(&self.0);
        if state.closed { return Err(()); }
        sender.send((request.clone(), Answer::none())).map_err(|_| ())?;
        let reply = Reply::default();
        if state.imported || request.commands.is_empty() {
            reply.answer(Ok(()));
        } else {
            state.held.push((reply.clone(), request.commands.contains(&Command::Quit)));
        }
        state.kept.push(request);
        Ok(reply)
    }
}

/// The answer of a first instance whose window loop is gone: it is closing, its name is about to be free.
const CLOSING: &str = "window event loop is unavailable";
/// The answer of a `Handover` to a call whose command was not taken.
const NOT_TAKEN: &str = "the import window was left before it took the command";

impl Hub {
    /// Hands one launch's request to the window's loop and returns when the loop has taken it (a handover: when the
    /// handover answers). `outcome`: where the window gives what came of the commands (`Take`).
    async fn pass(&self, commands: Vec<WireCommand>, activation_token: String, outcome: Option<Reply>) -> zbus::fdo::Result<()> {
        let commands = commands.into_iter().map(Command::from_wire)
            .collect::<Result<Vec<_>, _>>()
            .map_err(zbus::fdo::Error::InvalidArgs)?;
        let activation_token = if activation_token.is_empty() { None } else { Some(activation_token) };
        let request = Request { commands, activation_token };
        let closing = || zbus::fdo::Error::Failed(CLOSING.to_owned());
        let reply = match &self.handover {
            None => {
                let reply = Reply::default();
                self.sender.send((request, Answer { taken: Some(reply.clone()), outcome })).map_err(|_| closing())?;
                reply
            }
            // The import window keeps the commands for the main window: their outcome is not its to tell (the dropped
            // outcome says done).
            Some(handover) => {
                if let Some(outcome) = outcome { outcome.answer(Ok(())); }
                handover.accept(request, &self.sender).map_err(|()| closing())?
            }
        };
        reply.await.map_err(zbus::fdo::Error::Failed)
    }
}

#[zbus::interface(name = "dev.rustam.Hub1")]
impl Hub {
    /// Answered by the window's loop, not by this bus thread: "taken" means the loop has the request (a window whose loop
    /// stands answers nothing, and the launch's own limit, `CALL_TIMEOUT`, tells it so). A window of an older build
    /// answered as soon as the request lay in the channel.
    async fn run(&self, commands: Vec<WireCommand>, activation_token: String) -> zbus::fdo::Result<()> {
        self.pass(commands, activation_token, None).await
    }

    /// `Run` for a launch that also wants to know what came of its commands (`--close-tab`): answered, as `Run`, when the
    /// loop has taken the request, with the ticket to ask `Outcome` with. Added beside `Run`; a window of an older build
    /// has no such method, and its launch calls `Run`.
    async fn take(&self, commands: Vec<WireCommand>, activation_token: String) -> zbus::fdo::Result<u64> {
        let (ticket, outcome) = self.outcomes.open();
        let taken = self.pass(commands, activation_token, Some(outcome)).await;
        if taken.is_err() { self.outcomes.close(ticket); }
        taken.map(|()| ticket)
    }

    /// The outcome of the commands a `Take` handed over, when the window has served them: done, or the reason the window
    /// refused one (`Failed`). It may be long (the commands wait in the window's queue), so the launch asks with no limit.
    async fn outcome(&self, ticket: u64) -> zbus::fdo::Result<()> {
        let reply = self.outcomes.close(ticket).ok_or_else(|| zbus::fdo::Error::InvalidArgs(format!("no command with ticket {ticket}")))?;
        reply.await.map_err(zbus::fdo::Error::Failed)
    }

    /// Whether a call to `Run` may be held for long on purpose (a `Handover` that is not settled yet); see `run_on_owner`.
    async fn holds_calls(&self) -> bool { self.handover.as_ref().is_some_and(Handover::unsettled) }
}

/// Claims the bus name, or forwards `own` to its current owner.
///
/// A launch that comes while the first instance is closing (its loop is gone, its connection not yet) is not a
/// failure: the owner answers `CLOSING` (or leaves the bus before it answers), and this launch waits for the bus to
/// announce that the name changed hands (`NameOwnerChanged`, subscribed to before the name is asked for, so no change
/// is missed), then asks again: it becomes the first, or forwards to whoever took the name meanwhile.
///
/// `on_request` gets each request in the loop with the answer its launch waits for (`Answer`). `on_lost` is called in the
/// loop once, when the connection that holds the name is gone (the bus closed it or went away): the name is no longer
/// this window's, and a launch that comes now would start a window of its own.
pub fn claim<'l, D: 'l>(
    handle: &LoopHandle<'l, D>,
    instance: Option<&str>,
    own: Request,
    on_request: impl FnMut(Request, Answer) + 'l,
    on_lost: impl FnMut(&mut D) + 'l,
) -> Result<Claim<'l, D>, String> {
    claim_on(&Builder::session, handle, instance, own, on_request, on_lost, None)
}

/// `claim` for the main window's name, for a window that only stands in for it for a while (see `Handover`): the calls it
/// takes are kept in `handover` and answered by it. The window's `Instance` closes the handover (`closing`), and its drop
/// lets the answers out before the connection goes.
pub fn claim_import<'l, D: 'l>(handle: &LoopHandle<'l, D>, own: Request, handover: Handover, on_request: impl FnMut(Request, Answer) + 'l, on_lost: impl FnMut(&mut D) + 'l) -> Result<Claim<'l, D>, String> {
    claim_on(&Builder::session, handle, None, own, on_request, on_lost, Some(handover))
}

/// Runs `future` on this thread to its end; the thread sleeps until a waker of the future wakes it.
fn block_on<F: Future>(future: F) -> F::Output {
    struct Unpark(std::thread::Thread);
    impl std::task::Wake for Unpark { fn wake(self: Arc<Self>) { self.0.unpark(); } }
    let mut future = std::pin::pin!(future);
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut cx) { return value; }
        std::thread::park();
    }
}

/// The watch of the connection that holds the name: a thread of its own sleeps until the connection is closed (the bus
/// went away or cut it off) or the instance stops it (`stop`, from its drop). Only a closing it did not ask for is told to
/// the loop, as an event (`lost`). The thread holds a handle of the connection while it waits, so the instance stops it
/// and waits for it before the connection goes: otherwise the name would outlive the instance.
struct Watch { stop: Reply, thread: Option<std::thread::JoinHandle<()>> }
impl Watch {
    fn start(connection: &Connection, lost: channel::Sender<()>) -> Result<Self, String> {
        let stop = Reply::default();
        let (stopped, connection) = (stop.clone(), connection.inner().clone());
        let thread = std::thread::Builder::new().name("rustam-bus-watch".into()).spawn(move || {
            let mut closed = std::pin::pin!(connection.closed());
            let mut stopped = stopped;
            let gone = block_on(std::future::poll_fn(|cx| {
                if closed.as_mut().poll(cx).is_ready() { return Poll::Ready(true); }
                Pin::new(&mut stopped).poll(cx).map(|_| false)
            }));
            if gone { let _ = lost.send(()); }
        }).map_err(|e| e.to_string())?;
        Ok(Self { stop, thread: Some(thread) })
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.answer(Ok(()));
        if let Some(thread) = self.thread.take() { let _ = thread.join(); }
    }
}

/// How long a call of a launch waits for its answer. A window answers in milliseconds, and the cold start of a busy
/// one in up to some seconds, so five seconds is far past any answer a live window gives; a call unanswered after it
/// is a window that holds the name and does not answer. Set where the launch's connection is built (`quick`), so the
/// launch of the product and the launch of a test go the same way.
const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// A way to the bus: the session bus, or a private bus in tests. It is called once for the launch's own connection (which
/// gives up after `CALL_TIMEOUT`) and once more for a call that has to wait (`run_on_owner`).
type Bus<'a> = &'a dyn Fn() -> zbus::Result<Builder<'static>>;

/// The launch's own connection: every call over it gives up after `CALL_TIMEOUT`.
fn quick(bus: Bus<'_>) -> zbus::Result<Builder<'static>> { bus().map(|builder| builder.method_timeout(CALL_TIMEOUT)) }

/// What `claim_on` and `claim_queued_on` have built before they ask for the name: the connection that serves the window's
/// interface, and the channel its requests come through.
struct Wire {
    connection: Connection,
    name: String,
    sender: channel::Sender<(Request, Answer)>,
    receiver: channel::Channel<(Request, Answer)>,
}

fn connect(bus: Bus<'_>, instance: Option<&str>, handover: Option<Handover>) -> Result<Wire, String> {
    let name = bus_name(instance)?;
    let (sender, receiver) = channel::channel();
    let connection = quick(bus)
        .map_err(|e| e.to_string())?
        .serve_at(OBJECT_PATH, Hub { sender: sender.clone(), handover, outcomes: Outcomes::default() })
        .map_err(|e| e.to_string())?
        .build()
        .map_err(|e| e.to_string())?;
    Ok(Wire { connection, name, sender, receiver })
}

/// The name is this connection's: the sources of the loop (requests, `own`, the loss of the connection) and the watch.
fn start<'l, D: 'l>(
    wire: Wire,
    handle: &LoopHandle<'l, D>,
    own: Request,
    on_request: impl FnMut(Request, Answer) + 'l,
    on_lost: impl FnMut(&mut D) + 'l,
    handover: Option<Handover>,
) -> Result<Instance<'l, D>, String> {
    let Wire { connection, name, sender, receiver } = wire;
    let mut on_request = on_request;
    let token = handle.insert_source(receiver, move |event, _, _| {
        // The loop has the request: an answer let go from here on says "taken".
        if let channel::Event::Msg((request, mut answer)) = event { answer.take(); on_request(request, answer); }
    }).map_err(|e| e.to_string())?;
    if sender.send((own, Answer::none())).is_err() {
        handle.remove(token);
        return Err(CLOSING.to_owned());
    }
    let (lost, gone) = channel::channel::<()>();
    let mut on_lost = on_lost;
    let lost_token = handle.insert_source(gone, move |event, _, data| {
        if let channel::Event::Msg(()) = event { on_lost(data); }
    }).map_err(|e| e.to_string())?;
    let watch = Watch::start(&connection, lost)?;
    Ok(Instance {
        connection: Some(connection), name, handle: handle.clone(), token: Some(token), lost: Some(lost_token),
        watch: Some(watch), acquired: None, acquire: None, released: false, handover,
    })
}

/// `claim` on the bus that `bus` connects to (the session bus; a private bus in tests).
fn claim_on<'l, D: 'l>(
    bus: Bus<'_>,
    handle: &LoopHandle<'l, D>,
    instance: Option<&str>,
    own: Request,
    on_request: impl FnMut(Request, Answer) + 'l,
    on_lost: impl FnMut(&mut D) + 'l,
    handover: Option<Handover>,
) -> Result<Claim<'l, D>, String> {
    let Wire { connection, name, sender, receiver } = connect(bus, instance, handover.clone())?;
    let mut changes = DBusProxy::new(&connection)
        .and_then(|bus| bus.receive_name_owner_changed_with_args(&[(0, name.as_str())]))
        .map_err(|e| e.to_string())?;
    loop {
        match connection.request_name_with_flags(name.as_str(), RequestNameFlags::DoNotQueue.into()) {
            Ok(RequestNameReply::PrimaryOwner) => {
                let wire = Wire { connection, name, sender, receiver };
                return start(wire, handle, own, on_request, on_lost, handover).map(Claim::First);
            }
            // With `DoNotQueue`, zbus reports an already-owned name as `NameTaken`.
            Err(zbus::Error::NameTaken) | Ok(RequestNameReply::Exists) => {
                let commands = own.commands.iter().map(Command::to_wire).collect::<Result<Vec<_>, _>>()?;
                let before = owner_of(&connection, name.as_str())?;
                match run_on_owner(&connection, bus, name.as_str(), before.as_deref(), &commands, own.activation_token.clone().unwrap_or_default(), false) {
                    Ok(()) => return Ok(Claim::Forwarded),
                    // No reply: the owner left without answering (the name is free or taken by another: ask again),
                    // or it holds the name and does not answer (frozen): that is the launch's error, not a wait.
                    Err(error) if no_reply(&error) => {
                        if is_frozen(before.as_deref(), owner_of(&connection, name.as_str())?.as_deref()) {
                            return Err(NOT_ANSWERING.to_owned());
                        }
                        // The owner had the call and left without an answer: it may have carried the command out.
                        if before.is_some() && own.commands.iter().any(|command| !command.is_idempotent()) {
                            return Err(UNANSWERED_COMMAND.to_owned());
                        }
                    }
                    // The name was owned when it was asked for, so its leaving is (or will be) in `changes`. Whether it
                    // went free or to another (a window that hands over to a new build: the name goes from the one to the
                    // other and is never free), the next round asks again: for the name, or for the new owner.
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

/// The result of `claim_queued`: the instance, and whether the name is already its own.
pub struct Queued<'l, D> {
    pub instance: Instance<'l, D>,
    /// `true`: the bus gave the name at once (the owner before was gone); `false`: it is in the queue for it, and
    /// `on_acquired` is called when it gets it.
    pub owned: bool,
}

/// `claim` for the new build of a window that is handed over to (`Command::HandOver`): it asks for the name WITH queueing,
/// and never forwards and never fails because the name is owned. The window that hands over keeps the name while the new
/// build starts, and lets it go (`Instance::release`) when the new build says it is ready: the bus gives it to the first
/// in the queue at that instant, so it is never without an owner. The owner gone first gives it at once.
///
/// Everything else is as for a first instance (`claim`): `own` goes to the loop, `on_request` gets the requests once the
/// name is this window's, `on_lost` tells the loss of the connection. `on_acquired` is called in the loop once, when the bus
/// tells this connection that it got the name (`NameAcquired`, subscribed to before the name is asked for, so it cannot be
/// missed); when the name was owned at once it is called once from the loop as well.
pub fn claim_queued<'l, D: 'l>(
    handle: &LoopHandle<'l, D>,
    instance: Option<&str>,
    own: Request,
    on_request: impl FnMut(Request, Answer) + 'l,
    on_lost: impl FnMut(&mut D) + 'l,
    on_acquired: impl FnMut(&mut D) + 'l,
) -> Result<Queued<'l, D>, String> {
    claim_queued_on(&Builder::session, handle, instance, own, on_request, on_lost, on_acquired)
}

/// `claim_queued` on the bus that `bus` connects to (the session bus; a private bus in tests).
fn claim_queued_on<'l, D: 'l>(
    bus: Bus<'_>,
    handle: &LoopHandle<'l, D>,
    instance: Option<&str>,
    own: Request,
    on_request: impl FnMut(Request, Answer) + 'l,
    on_lost: impl FnMut(&mut D) + 'l,
    on_acquired: impl FnMut(&mut D) + 'l,
) -> Result<Queued<'l, D>, String> {
    let wire = connect(bus, instance, None)?;
    let signal = Acquire::subscribe(&wire.connection, &wire.name)?;
    // No flags: not `DoNotQueue`, which zbus makes the default of the set.
    let queueing = std::iter::empty::<RequestNameFlags>().collect();
    let owned = match wire.connection.request_name_with_flags(wire.name.as_str(), queueing) {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => true,
        Ok(RequestNameReply::InQueue) => false,
        Ok(reply) => return Err(format!("unexpected D-Bus name claim reply: {reply}")),
        Err(e) => return Err(e.to_string()),
    };
    let (told, acquired) = channel::channel::<()>();
    let mut instance = start(wire, handle, own, on_request, on_lost, None)?;
    let mut on_acquired = on_acquired;
    instance.acquired = Some(handle.insert_source(acquired, move |event, _, data| {
        if let channel::Event::Msg(()) = event { on_acquired(data); }
    }).map_err(|e| e.to_string())?);
    if owned {
        told.send(()).map_err(|e| e.to_string())?;
    } else {
        instance.acquire = Some(Acquire::start(signal, told)?);
    }
    Ok(Queued { instance, owned })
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
/// starts a fresh window. The owner that is already closing counts as having taken a `Quit`; to any other request it
/// answers that no window is there, but only once it has let the name go.
pub fn send(instance: Option<&str>, request: &Request) -> Result<Sent, String> {
    send_on(&Builder::session, instance, request)
}

/// Whether a window holds the name (`instance`: a test window's). Only the bus is asked; the window is not called.
pub fn running(instance: Option<&str>) -> Result<bool, String> { running_on(&Builder::session, instance) }

/// `running` on the bus that `bus` connects to (the session bus; a private bus in tests).
fn running_on(bus: Bus<'_>, instance: Option<&str>) -> Result<bool, String> {
    let name = bus_name(instance)?;
    let connection = quick(bus).map_err(|e| e.to_string())?.build().map_err(|e| e.to_string())?;
    Ok(owner_of(&connection, name.as_str())?.is_some())
}

/// `send` on the bus that `bus` connects to (the session bus; a private bus in tests).
///
/// The bus is asked to tell when the name changes hands before the call is made, so the leaving of the owner cannot be
/// missed: a `Quit` waits for it (it is the answer), and so does any launch whose owner answers that it is closing (see
/// below), because the window that goes writes its state before it lets the name go.
fn send_on(bus: Bus<'_>, instance: Option<&str>, request: &Request) -> Result<Sent, String> {
    let name = bus_name(instance)?;
    let connection = quick(bus).map_err(|e| e.to_string())?.build().map_err(|e| e.to_string())?;
    let quit = request.commands.iter().any(|c| matches!(c, Command::Quit));
    let mut changes = DBusProxy::new(&connection)
        .and_then(|bus| bus.receive_name_owner_changed_with_args(&[(0, name.as_str())]))
        .map_err(|e| e.to_string())?;
    let commands = request.commands.iter().map(Command::to_wire).collect::<Result<Vec<_>, _>>()?;
    // The outcome of a `--close-tab` is the launch's: a refusal is its error (exit 1). So is that of a `--hand-over`: the
    // window that hands over gives it when the new build has taken the name, or when it has not and why.
    let outcome = !quit && request.commands.iter().any(|c| matches!(c, Command::CloseTab(_) | Command::HandOver(_)));
    // One round per owner: an owner that answers that it is closing may hand the name to a new build (it goes from the one
    // to the other and is never free), and the request is then for the new owner.
    let before = loop {
        let before = owner_of(&connection, name.as_str())?;
        match run_on_owner(&connection, bus, name.as_str(), before.as_deref(), &commands, request.activation_token.clone().unwrap_or_default(), outcome) {
            Ok(()) => break before,
            // No reply: the window that held the name is gone (for a `Quit`, it has taken it), or it still holds it and
            // does not answer.
            Err(error) if no_reply(&error) => {
                if is_frozen(before.as_deref(), owner_of(&connection, name.as_str())?.as_deref()) {
                    return Err(NOT_ANSWERING.to_owned());
                }
                // For a `Quit` the owner's leaving is the answer. Any other command it may have carried out before it left,
                // and the launch must not start it a second time.
                if before.is_some() && !quit && request.commands.iter().any(|command| !command.is_idempotent()) {
                    return Err(UNANSWERED_COMMAND.to_owned());
                }
                return Ok(if quit { Sent::Delivered } else { Sent::NoWindow });
            }
            // The owner seen before the call was gone when the call came. Another window may have the name by now (the
            // name went to it between the look and the call): the request is for that one. Nobody has it: no window.
            Err(zbus::Error::MethodError(error, ..)) if matches!(error.as_str(),
                "org.freedesktop.DBus.Error.ServiceUnknown" | "org.freedesktop.DBus.Error.NameHasNoOwner") => {
                match owner_of(&connection, name.as_str())? {
                    Some(next) if before.as_deref() != Some(next.as_str()) => {}
                    _ => return Ok(Sent::NoWindow),
                }
            }
            Err(zbus::Error::MethodError(error, ..)) if error.as_str() == "org.freedesktop.DBus.Error.InvalidArgs" => {
                return Err(OLDER_BUILD.to_owned());
            }
            Err(error) if owner_leaving(&error) && quit => break before,
            // The owner said it is closing: it did not take the command, sending it again is safe. But the launch goes on to
            // read the state the window leaves, and the window writes it before it lets the name go: the launch waits for the
            // owner to let the name go, so it reads what the window wrote and not what was there before. Then the name is
            // free (no window), or another build has it already (a hand-over): the request goes to that one.
            Err(error) if owner_closing(&error) => match wait_until_left(&mut changes, before.as_deref())? {
                Left::Free => return Ok(Sent::NoWindow),
                Left::Taken => {}
            },
            // The owner was gone when the call came: nothing to wait for.
            Err(error) if owner_leaving(&error) => return Ok(Sent::NoWindow),
            // The window served the command and refused it (`--close-tab` of a tab it has not, or cannot close now): its
            // reason is the launch's error.
            Err(zbus::Error::MethodError(name, Some(why), _)) if name.as_str() == "org.freedesktop.DBus.Error.Failed" => return Err(why),
            Err(error) => return Err(error.to_string()),
        }
    };
    // A `Quit` is done when the window that was asked has let the name go. If the name went to another window (a hand-over was
    // under way: the owner was closing for it), the user's "the window goes" is about that one now, and it is sent the `Quit`
    // too; the launch is done when the name is free.
    let mut owner = before;
    if quit {
        while wait_until_left(&mut changes, owner.as_deref())? == Left::Taken {
            let Some(next) = owner_of(&connection, name.as_str())? else { break };
            match run_on_owner(&connection, bus, name.as_str(), Some(&next), &commands, request.activation_token.clone().unwrap_or_default(), false) {
                Ok(()) => {}
                // It left, or is leaving, already: the next wait sees where the name goes.
                Err(error) if owner_leaving(&error) || no_reply(&error) => {}
                Err(error) => return Err(error.to_string()),
            }
            owner = Some(next);
        }
    }
    Ok(Sent::Delivered)
}

/// Where the name went when its owner let it go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Left {
    /// Nobody has it.
    Free,
    /// Another owner has it already (a window that hands over to a new build): it was never free.
    Taken,
}

/// Blocks until the bus announces that `owner` (the unique name of the owner seen before the call) has let the name go, to
/// nobody or to another; says which. With no `owner` seen, until the name is free.
fn wait_until_left(changes: &mut zbus::blocking::fdo::NameOwnerChangedIterator, owner: Option<&str>) -> Result<Left, String> {
    for change in changes {
        let args = change.args().map_err(|e| e.to_string())?;
        let left = match owner {
            Some(owner) => args.old_owner().as_ref().is_some_and(|old| old.as_str() == owner),
            None => args.new_owner().is_none(),
        };
        if left { return Ok(if args.new_owner().is_none() { Left::Free } else { Left::Taken }); }
    }
    Ok(Left::Free)
}

/// The owner of the name answered that it is closing: alive, and about to let the name go.
fn owner_closing(error: &zbus::Error) -> bool {
    matches!(error, zbus::Error::MethodError(name, text, _)
        if name.as_str() == "org.freedesktop.DBus.Error.Failed" && text.as_deref() == Some(CLOSING))
}

/// The one `Run` call of a launch, on the launch's own connection (`quick`, which gives up after `CALL_TIMEOUT`).
///
/// A window that is only a stop on the way to the main window (`Handover`) answers late on purpose: it holds the call
/// until the owner has decided, which may take minutes. So the launch first asks the owner (`HoldsCalls`, answered at
/// once by every window) whether it does, and then waits for the answer on a connection with no limit. A window of an
/// older build has no such method; it is called with the limit, as any other.
///
/// `outcome`: the launch waits for what came of its commands (`--close-tab`), not only for their being taken. It calls
/// `Take` instead of `Run` — answered, with the same limit, when the window's loop has the request — and then asks for the
/// outcome (`Outcome`) on a connection with no limit: the command may wait its turn in the window's queue, and a launch
/// does not tell of a failure of what the window will do. A window of an older build has no `Take`: `Run`, as before.
/// `owner`: the unique name of the owner seen before the call. EVERY call of the launch goes to that one connection, not
/// to the well-known name: during a hand-over the name moves between two calls, and a `Take` answered by the new window
/// followed by an `Outcome` asked of the old one found no such ticket there (seen on the stand 30.11 with two installs at
/// once: the launch read it as a window of an older build). An owner that is gone answers that it is, and the caller
/// looks who has the name now.
fn run_on_owner(connection: &Connection, bus: Bus<'_>, name: &str, owner: Option<&str>, commands: &[WireCommand], token: String, outcome: bool) -> zbus::Result<()> {
    let name = owner.unwrap_or(name);
    let proxy = Proxy::new(connection, name, OBJECT_PATH, INTERFACE)?;
    let holds = match proxy.call::<_, _, bool>("HoldsCalls", &()) {
        Ok(holds) => holds,
        // The owner holds the name and answers nothing, not even this: no need to wait for a second limit.
        Err(error) if no_reply(&error) => return Err(error),
        Err(_) => false,
    };
    let patient = if holds { Some(bus()?.build()?) } else { None };
    let caller = match &patient { Some(patient) => Proxy::new(patient, name, OBJECT_PATH, INTERFACE)?, None => proxy };
    if !outcome { return caller.call::<_, _, ()>("Run", &(commands, token)); }
    match caller.call::<_, _, u64>("Take", &(commands, &token)) {
        Ok(ticket) => {
            let patient = match patient { Some(patient) => patient, None => bus()?.build()? };
            // The outcome is asked of the owner that took the command: the ticket is only known to the one that gave it.
            match Proxy::new(&patient, name, OBJECT_PATH, INTERFACE)?.call::<_, _, ()>("Outcome", &(ticket,)) {
                // The window took the command and left before it was asked what came of it (it served it, or it dropped
                // its queue as it went): taken is all there is to tell.
                Err(error) if owner_leaving(&error) || no_reply(&error) => Ok(()),
                outcome => outcome,
            }
        }
        Err(zbus::Error::MethodError(error, ..)) if error.as_str() == "org.freedesktop.DBus.Error.UnknownMethod" => {
            caller.call::<_, _, ()>("Run", &(commands, token))
        }
        Err(error) => Err(error),
    }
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
/// What a launch is told by a window of an older build that does not know the command (callers match on it).
pub const OLDER_BUILD: &str = "the running window does not know this command (older build)";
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

/// The wait for the bus to tell this connection that it got the name it is queued for (`NameAcquired`): a thread of its
/// own sleeps until the signal comes (told to the loop once, as an event) or the instance stops it (`stop`, from its drop).
/// Like `Watch`, it holds the connection while it waits, so the instance stops it and waits for it before the connection goes.
struct Acquire { stop: Reply, thread: Option<std::thread::JoinHandle<()>> }
impl Acquire {
    /// The signal for `name`, asked for before the name is: a signal that comes before the thread is up waits in it.
    fn subscribe(connection: &Connection, name: &str) -> Result<impl Stream + Send + use<>, String> {
        let bus = block_on(zbus::fdo::DBusProxy::new(connection.inner())).map_err(|e| e.to_string())?;
        block_on(bus.receive_name_acquired_with_args(&[(0, name)])).map_err(|e| e.to_string())
    }

    fn start<S: Stream + Send + 'static>(signal: S, acquired: channel::Sender<()>) -> Result<Self, String> {
        let stop = Reply::default();
        let mut stopped = stop.clone();
        let thread = std::thread::Builder::new().name("rustam-bus-acquired".into()).spawn(move || {
            let mut signal = std::pin::pin!(signal);
            let got = block_on(std::future::poll_fn(|cx| {
                if let Poll::Ready(item) = signal.as_mut().poll_next(cx) { return Poll::Ready(item.is_some()); }
                Pin::new(&mut stopped).poll(cx).map(|_| false)
            }));
            if got { let _ = acquired.send(()); }
        }).map_err(|e| e.to_string())?;
        Ok(Self { stop, thread: Some(thread) })
    }
}
impl Drop for Acquire {
    fn drop(&mut self) {
        self.stop.answer(Ok(()));
        if let Some(thread) = self.thread.take() { let _ = thread.join(); }
    }
}

/// Keeps the bus connection and calloop source alive for the first instance.
pub struct Instance<'l, D> {
    /// Held, not used: the name is the instance's while the connection lives; dropping it gives the name back.
    /// `None` only inside `drop`.
    connection: Option<Connection>,
    /// The name it holds (or is queued for).
    name: String,
    handle: LoopHandle<'l, D>,
    /// The source that takes requests; `None` once `closing` has removed it.
    token: Option<RegistrationToken>,
    /// The source that tells the loop the connection is gone (`on_lost`); `None` once `closing` has removed it.
    lost: Option<RegistrationToken>,
    /// The watch of the connection; stopped (and waited for) before the connection goes.
    watch: Option<Watch>,
    /// The source that tells the loop the name was got (`on_acquired`, `claim_queued`); `None` once `closing` has removed it.
    acquired: Option<RegistrationToken>,
    /// The wait for the name of an instance that is queued for it; stopped (and waited for) before the connection goes.
    acquire: Option<Acquire>,
    /// The name was let go (`release`) while the connection stays: answers may be on their way out through it.
    released: bool,
    /// The calls this instance holds for a window that stands in for the main one (`claim_import`).
    handover: Option<Handover>,
}

impl<D> Instance<'_, D> {
    /// The window is leaving: no more requests are taken. The source (and with it the receiver) goes, so `Hub::run`
    /// answers `CLOSING` from now on and a launch that comes waits for the name; the connection — and the name —
    /// stay until the instance is dropped (or released). The calls a `Handover` still holds are answered now. Once only: a
    /// second call does nothing.
    pub fn closing(&mut self) {
        if let Some(token) = self.token.take() { self.handle.remove(token); }
        if let Some(token) = self.lost.take() { self.handle.remove(token); }
        if let Some(token) = self.acquired.take() { self.handle.remove(token); }
        if let Some(handover) = &self.handover { handover.close(); }
    }

    /// The window that hands over to a new build (`Command::HandOver`) lets the name go while its connection stays open: the
    /// outcome of the hand-over call is still to be answered through it (`Answer::give`), and `drop` lets it out before the
    /// connection goes. The bus gives the name to the first build queued for it (`claim_queued`) at that instant.
    ///
    /// Then this instance stands in the queue behind it, until it is dropped: when the build that got the name ends before
    /// it has taken over, the bus gives the name back here at that instant, and the window of the way back gets it from
    /// here as the first build did (another `release`). The name is never free while a hand-over is under way, so a
    /// launch that comes meanwhile is told this owner is closing and goes to the window that has the name in the end; it
    /// never takes the name for a window of its own beside that one.
    pub fn release(&mut self) -> Result<(), String> {
        let connection = self.connection.as_ref().ok_or("the connection is gone")?;
        if !connection.release_name(self.name.as_str()).map_err(|e| e.to_string())? {
            return Err(format!("the name {} was not this instance's to let go", self.name));
        }
        self.released = true;
        // No flags: not `DoNotQueue`, which zbus makes the default of the set.
        let queueing = std::iter::empty::<RequestNameFlags>().collect();
        match connection.request_name_with_flags(self.name.as_str(), queueing) {
            Ok(RequestNameReply::InQueue | RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => Ok(()),
            Ok(reply) => Err(format!("standing behind the next owner of {}: unexpected reply {reply}", self.name)),
            Err(e) => Err(format!("standing behind the next owner of {}: {e}", self.name)),
        }
    }
}

impl<D> Drop for Instance<'_, D> {
    fn drop(&mut self) {
        self.closing();
        drop(self.watch.take());
        drop(self.acquire.take());
        // The answers of the held calls leave through this connection from tasks of its own; closing it at once could cut
        // them off. `graceful_shutdown` returns when the last of those tasks has let go of it. It is run where answers are
        // expected to be on their way: for a `Handover`, and after a `release` (the outcome of the hand-over call is given
        // right before the drop). Not always: a window that holds a `Take` outcome it has not given would make the drop wait
        // for it, and a plain window's drop does not wait for anyone.
        if (self.handover.is_some() || self.released) && let Some(connection) = self.connection.take() { connection.graceful_shutdown(); }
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
            (Command::HandOver("build".into()), false),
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
    struct PrivateBus { daemon: std::process::Child, address: String, _dir: rustam_testdir::TestDir }
    impl PrivateBus {
        fn start(tag: &str) -> Self {
            use std::io::BufRead;
            let dir = rustam_testdir::TestDir::new("instance", tag);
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
            Self { daemon, address: address.trim().to_owned(), _dir: dir }
        }
    }
    /// The way to a private bus, as `claim_on` and `send_on` take it. No timeout is set here: the launch sets its own.
    fn at(address: &str) -> impl Fn() -> zbus::Result<Builder<'static>> + use<> {
        let address = address.to_owned();
        move || Builder::address(address.as_str())
    }

    impl Drop for PrivateBus {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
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
            .serve_at(OBJECT_PATH, Closing { hub: Hub { sender, handover: None, outcomes: Outcomes::default() }, told }).unwrap()
            .name(name.as_str()).unwrap().build().unwrap();
        let own = Request { commands: vec![Command::Select("/tmp".into())], activation_token: Some("t".into()) };
        let address = bus.address.clone();
        let sent = own.clone();
        let second = std::thread::spawn(move || {
            let mut event_loop = calloop::EventLoop::<()>::try_new().unwrap();
            let got = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let log = std::rc::Rc::clone(&got);
            let claim = claim_on(&at(&address), &event_loop.handle(), Some("closing"), sent,
                move |request, _| log.borrow_mut().push(request), |_| {}, None);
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
        let Ok(Claim::First(mut first)) = claim_on(&at(&bus.address), &event_loop.handle(), Some("leaving"), own,
            move |request, _| log.borrow_mut().push(request), |_| {}, None) else { panic!("the first launch did not become the first") };
        first.closing();
        first.closing(); // once only: the drop below removes nothing twice
        let (outcome, seen) = std::sync::mpsc::channel();
        let address = bus.address.clone();
        let second = std::thread::spawn(move || {
            let mut event_loop = calloop::EventLoop::<()>::try_new().unwrap();
            let own = Request { commands: vec![Command::Select("/second".into())], activation_token: None };
            let claim = claim_on(&at(&address), &event_loop.handle(), Some("leaving"), own, |_, _| {}, |_| {}, None);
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
        // The launches go the way the product's go: nothing here sets a timeout, the launch has its own (`quick`).
        let started = std::time::Instant::now();
        let (done, seen) = std::sync::mpsc::channel();
        let claim = {
            let (address, done) = (bus.address.clone(), done.clone());
            std::thread::spawn(move || {
                let event_loop = calloop::EventLoop::<()>::try_new().unwrap();
                let own = Request { commands: vec![Command::Select("/tmp".into())], activation_token: None };
                let claimed = claim_on(&at(&address), &event_loop.handle(), Some("frozen"), own, |_, _| {}, |_| {}, None);
                let _ = done.send(claimed.err());
            })
        };
        for commands in [vec![Command::Quit], vec![Command::Select("/tmp".into())]] {
            let (address, done) = (bus.address.clone(), done.clone());
            std::thread::spawn(move || {
                let sent = send_on(&at(&address), Some("frozen"), &Request { commands, activation_token: None });
                let _ = done.send(sent.err());
            });
        }
        for _ in 0..3 {
            let answer = seen.recv_timeout(CALL_TIMEOUT * 3).expect("a launch to a frozen window is still waiting: a frozen window is a wait, not an error");
            assert_eq!(answer.as_deref(), Some(NOT_ANSWERING));
        }
        claim.join().unwrap();
        assert!(started.elapsed() < CALL_TIMEOUT * 3, "took {:?}", started.elapsed());
    }

    /// A window that takes the call and leaves the bus without answering it.
    struct Vanishing { told: std::sync::mpsc::Sender<()> }
    #[zbus::interface(name = "dev.rustam.Hub1")]
    impl Vanishing {
        async fn run(&self, _commands: Vec<WireCommand>, _activation_token: String) -> zbus::fdo::Result<()> {
            let _ = self.told.send(());
            std::future::pending::<()>().await;
            Ok(())
        }
    }

    /// Starts `call` (a launch, on a thread of its own) against a `Vanishing` owner of the name of `tag`; when the owner
    /// has the call it leaves the bus. What `call` came back with.
    fn against_vanishing<T: Send + 'static>(bus: &PrivateBus, tag: &str, call: impl FnOnce(String) -> T + Send + 'static) -> T {
        let name = bus_name(Some(tag)).unwrap();
        let (told, came) = std::sync::mpsc::channel();
        let owner = Builder::address(bus.address.as_str()).unwrap()
            .serve_at(OBJECT_PATH, Vanishing { told }).unwrap().name(name.as_str()).unwrap().build().unwrap();
        let address = bus.address.clone();
        let launch = std::thread::spawn(move || call(address));
        came.recv_timeout(std::time::Duration::from_secs(20)).expect("the launch never called the owner");
        owner.close().unwrap();
        launch.join().expect("the launch")
    }

    #[test]
    fn a_command_that_got_no_answer_is_not_sent_again_unless_it_can_be() {
        let bus = PrivateBus::start("unanswered");
        let launch = |commands: Vec<Command>, tag: &'static str| {
            against_vanishing(&bus, tag, move |address| send_on(&at(&address), Some(tag), &Request { commands, activation_token: None }))
        };
        let new = Command::OpenNew("/a".into());
        assert_eq!(launch(vec![new.clone()], "unans1"), Err(UNANSWERED_COMMAND.to_owned()), "--open-new");
        assert_eq!(launch(vec![Command::OpenResume("/a".into(), "id".into())], "unans2"), Err(UNANSWERED_COMMAND.to_owned()), "--open-resume");
        assert_eq!(launch(vec![Command::Select("/a".into()), new.clone()], "unans3"), Err(UNANSWERED_COMMAND.to_owned()), "one command that cannot be sent again is enough");
        assert_eq!(launch(vec![Command::Select("/a".into())], "unans4"), Ok(Sent::NoWindow), "--select may be sent again");
        assert_eq!(launch(vec![Command::Quit], "unans5"), Ok(Sent::Delivered), "the leaving of the owner is the answer to --quit");
        // A launch that starts as the first window does the same: a command of its own that may have been carried out is not replayed.
        let start = |commands: Vec<Command>, tag: &'static str| against_vanishing(&bus, tag, move |address| {
            let event_loop = calloop::EventLoop::<()>::try_new().unwrap();
            let own = Request { commands, activation_token: None };
            claim_on(&at(&address), &event_loop.handle(), Some(tag), own, |_, _| {}, |_| {}, None).map(|claim| matches!(claim, Claim::First(_)))
        });
        assert_eq!(start(vec![new], "unans6"), Err(UNANSWERED_COMMAND.to_owned()), "claim --open-new");
        assert_eq!(start(vec![Command::Select("/a".into())], "unans7"), Ok(true), "claim --select takes the name the owner left");
    }

    /// A window with a `Handover` on the private bus, under the name of `tag`. `arrived` is told of each request the window
    /// loop took (its own first) once the handover keeps it too. After `expect` of them the window settles (`imported`, or
    /// not) and is dropped; what the handover kept comes back.
    /// `pause`: how long the window leaves the calls it holds unanswered before it settles.
    fn handover_window(address: String, tag: &'static str, imported: bool, expect: usize, pause: std::time::Duration, ready: std::sync::mpsc::Sender<()>, arrived: std::sync::mpsc::Sender<()>) -> std::thread::JoinHandle<Vec<Request>> {
        std::thread::spawn(move || {
            let mut event_loop = calloop::EventLoop::<()>::try_new().unwrap();
            let handover = Handover::new();
            let (kept, count) = (handover.clone(), std::rc::Rc::new(std::cell::Cell::new(0)));
            let counted = count.clone();
            let own = Request { commands: Vec::new(), activation_token: None };
            let claim = claim_on(&at(&address), &event_loop.handle(), Some(tag), own, move |_, _| {
                let _kept = locked(&kept.0); // the call that sent this request holds the lock until the handover keeps it
                counted.set(counted.get() + 1);
                arrived.send(()).unwrap();
            }, |_| {}, Some(handover.clone()));
            let Ok(Claim::First(instance)) = claim else { panic!("the window did not become the first") };
            ready.send(()).unwrap();
            while count.get() < expect { event_loop.dispatch(None, &mut ()).unwrap(); }
            std::thread::sleep(pause);
            if imported { handover.imported(); }
            drop(instance);
            handover.requests()
        })
    }

    #[test]
    fn a_handover_keeps_the_commands_in_order_and_answers_when_the_move_is_settled() {
        let wait = std::time::Duration::from_secs(20);
        for imported in [true, false] {
            let tag: &'static str = if imported { "handover_ok" } else { "handover_quit" };
            let bus = PrivateBus::start(tag);
            let (ready, up) = std::sync::mpsc::channel();
            let (arrived, came) = std::sync::mpsc::channel();
            let window = handover_window(bus.address.clone(), tag, imported, if imported { 3 } else { 4 }, std::time::Duration::ZERO, ready, arrived);
            up.recv_timeout(wait).expect("the window never came up");
            came.recv_timeout(wait).expect("the window's own request");
            let launch = |commands: Vec<Command>| {
                let address = bus.address.clone();
                let handle = std::thread::spawn(move || send_on(&at(&address), Some(tag), &Request { commands, activation_token: None }));
                came.recv_timeout(wait).expect("a launch never reached the window");
                handle
            };
            let first = launch(vec![Command::Select("/a".into())]);
            let second = launch(vec![Command::OpenNew("/b".into())]);
            let quit = (!imported).then(|| launch(vec![Command::Quit]));
            let kept = window.join().expect("the window");
            let (first, second) = (first.join().unwrap(), second.join().unwrap());
            if imported {
                assert_eq!((first, second), (Ok(Sent::Delivered), Ok(Sent::Delivered)));
                let commands: Vec<_> = kept.into_iter().flat_map(|request| request.commands).collect();
                assert_eq!(commands, [Command::Select("/a".into()), Command::OpenNew("/b".into())], "in the order they came");
            } else {
                for answer in [first, second] {
                    assert!(answer.as_ref().is_err_and(|error| error.contains(NOT_TAKEN)), "a command that is lost is not answered as taken: {answer:?}");
                }
                assert_eq!(quit.unwrap().join().unwrap(), Ok(Sent::Delivered), "a --quit is served by the window's leaving");
            }
        }
    }

    #[test]
    fn a_call_a_handover_holds_for_longer_than_the_limit_is_waited_for_not_given_up() {
        let wait = std::time::Duration::from_secs(20);
        let bus = PrivateBus::start("handover_long");
        let (ready, up) = std::sync::mpsc::channel();
        let (arrived, came) = std::sync::mpsc::channel();
        let window = handover_window(bus.address.clone(), "handover_long", true, 2, CALL_TIMEOUT + std::time::Duration::from_secs(1), ready, arrived);
        up.recv_timeout(wait).expect("the window never came up");
        came.recv_timeout(wait).expect("the window's own request");
        let address = bus.address.clone();
        let started = std::time::Instant::now();
        let launch = std::thread::spawn(move || send_on(&at(&address), Some("handover_long"), &Request { commands: vec![Command::Select("/a".into())], activation_token: None }));
        came.recv_timeout(wait).expect("the launch never reached the window");
        assert_eq!(launch.join().unwrap(), Ok(Sent::Delivered));
        assert!(started.elapsed() >= CALL_TIMEOUT, "the call was answered after {:?}: the test did not hold it past the limit", started.elapsed());
        window.join().expect("the window");
    }

    #[test]
    fn a_launch_to_a_window_that_is_closing_returns_when_the_name_is_free() {
        let bus = PrivateBus::start("closing_wait");
        let name = bus_name(Some("closing_wait")).unwrap();
        let (sender, receiver) = channel::channel();
        drop(receiver);
        let (told, came) = std::sync::mpsc::channel();
        let owner = Builder::address(bus.address.as_str()).unwrap()
            .serve_at(OBJECT_PATH, Closing { hub: Hub { sender, handover: None, outcomes: Outcomes::default() }, told }).unwrap()
            .name(name.as_str()).unwrap().build().unwrap();
        let (done, seen) = std::sync::mpsc::channel();
        let address = bus.address.clone();
        std::thread::spawn(move || {
            let request = Request { commands: vec![Command::Select("/a".into())], activation_token: None };
            let _ = done.send(send_on(&at(&address), Some("closing_wait"), &request));
        });
        came.recv_timeout(std::time::Duration::from_secs(20)).expect("the launch never called the owner");
        // The owner has answered that it is closing, and still holds the name: the launch has not come back.
        assert!(seen.recv_timeout(std::time::Duration::from_millis(700)).is_err(), "the launch came back while the closing window held the name");
        drop(owner);
        assert_eq!(seen.recv_timeout(std::time::Duration::from_secs(20)), Ok(Ok(Sent::NoWindow)));
    }

    /// A start that hands the window to a waiting build holds the name, closed to requests, until that build is ready
    /// (`claim`, `closing`, `release`): a second launch meanwhile is neither a window of its own nor lost, it reaches the
    /// build that got the name.
    #[test]
    fn a_launch_during_a_start_that_hands_over_reaches_the_build_that_gets_the_name() {
        let wait = std::time::Duration::from_secs(20);
        let tag = "start_handover";
        let bus = PrivateBus::start(tag);
        assert_eq!(running_on(&at(&bus.address), Some(tag)), Ok(false));
        let (held, holding) = std::sync::mpsc::channel();
        let (go, release) = std::sync::mpsc::channel::<()>();
        let address = bus.address.clone();
        let start = std::thread::spawn(move || {
            let event_loop = calloop::EventLoop::<()>::try_new().unwrap();
            let own = Request { commands: vec![Command::Select("/start".into())], activation_token: None };
            let Ok(Claim::First(mut instance)) = claim_on(&at(&address), &event_loop.handle(), Some(tag), own, |_, _| {}, |_| {}, None) else { panic!("the start did not get the name") };
            instance.closing();
            held.send(()).unwrap();
            release.recv().unwrap();
            instance.release().unwrap();
            // the start passes its own commands on and ends a moment later
            std::thread::sleep(std::time::Duration::from_millis(300));
            drop(instance);
        });
        holding.recv_timeout(wait).expect("the start never held the name");
        assert_eq!(running_on(&at(&bus.address), Some(tag)), Ok(true));
        // the waiting build queues for the name and takes what comes once it has it
        let (got, came) = std::sync::mpsc::channel();
        let address = bus.address.clone();
        let build = std::thread::spawn(move || {
            let mut event_loop = calloop::EventLoop::<()>::try_new().unwrap();
            let own = Request { commands: Vec::new(), activation_token: None };
            let served = std::rc::Rc::new(std::cell::Cell::new(false));
            let mark = served.clone();
            let queued = claim_queued_on(&at(&address), &event_loop.handle(), Some(tag), own,
                move |request, _| if !request.commands.is_empty() { mark.set(true); got.send(request.commands).unwrap() }, |_| {}, |_| {}).unwrap();
            assert!(!queued.owned, "the start holds the name");
            let mut instance = queued.instance;
            let until = std::time::Instant::now() + wait;
            while !served.get() && std::time::Instant::now() < until { event_loop.dispatch(Some(std::time::Duration::from_millis(50)), &mut ()).unwrap(); }
            instance.closing();
        });
        let (done, seen) = std::sync::mpsc::channel();
        let address = bus.address.clone();
        std::thread::spawn(move || {
            let _ = done.send(send_on(&at(&address), Some(tag), &Request { commands: vec![Command::Select("/second".into())], activation_token: None }));
        });
        assert!(seen.recv_timeout(std::time::Duration::from_millis(700)).is_err(), "the second launch came back while the start held the name");
        assert!(came.try_recv().is_err(), "nothing reached the build before it had the name");
        go.send(()).unwrap();
        assert_eq!(seen.recv_timeout(wait), Ok(Ok(Sent::Delivered)));
        assert_eq!(came.recv_timeout(wait), Ok(vec![Command::Select("/second".into())]), "the second launch's command reached the build that got the name");
        start.join().unwrap();
        build.join().unwrap();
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
        for command in [Command::Quit, Command::CloseTab("s1".into()), Command::HandOver("b1".into())] {
            assert!(command.is_control());
            assert_eq!(Command::from_wire(command.to_wire().unwrap()).unwrap(), command);
        }
        assert!(!Command::Select("/a".into()).is_control());
        assert_eq!(Command::Quit.to_wire().unwrap(), ("quit".into(), "".into(), "".into()));
        assert_eq!(Command::CloseTab("tab7".into()).to_wire().unwrap(), ("close-tab".into(), "".into(), "tab7".into()));
        assert!(Command::from_wire(("close-tab".into(), "".into(), "".into())).is_err(), "a tab without an id");
        assert!(Command::from_wire(("quit".into(), "/a".into(), "".into())).is_err());
        assert_eq!(Command::HandOver("b1".into()).to_wire().unwrap(), ("hand-over".into(), "".into(), "b1".into()));
        assert!(Command::from_wire(("hand-over".into(), "".into(), "".into())).is_err(), "a hand-over without an id");
        assert!(Command::from_wire(("hand-over".into(), "/a".into(), "b1".into())).is_err());
    }

    #[test]
    fn quit_and_close_tab_keys_parse_and_close_tab_needs_its_value() {
        let cwd = Path::new("/tmp");
        let cli = parse_cli(["--close-tab", "s1", "--instance", "x", "--quit", "-y"].map(str::to_owned), cwd).unwrap();
        assert_eq!(cli.commands, vec![Command::CloseTab("s1".into()), Command::Quit]);
        assert_eq!((cli.instance.as_deref(), cli.rest.as_slice()), (Some("x"), ["-y".to_owned()].as_slice()));
        let cli = parse_cli(["--hand-over", "b1"].map(str::to_owned), cwd).unwrap();
        assert_eq!(cli.commands, vec![Command::HandOver("b1".into())]);
        for args in [vec!["--close-tab"], vec!["--close-tab", "--quit"], vec!["--hand-over"], vec!["--hand-over", "--quit"]] {
            assert!(parse_cli(args.into_iter().map(str::to_owned), cwd).is_err());
        }
    }

    #[test]
    fn a_control_launch_without_a_window_finds_none() {
        let bus = PrivateBus::start("nowindow");
        let request = Request { commands: vec![Command::Quit], activation_token: None };
        assert_eq!(send_on(&at(&bus.address), Some("nowindow"), &request), Ok(Sent::NoWindow));
        let request = Request { commands: vec![Command::CloseTab("s1".into())], activation_token: None };
        assert_eq!(send_on(&at(&bus.address), Some("nowindow"), &request), Ok(Sent::NoWindow));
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
            let claim = claim_on(&at(&address), &event_loop.handle(), Some("quit"), own, move |request, _| log.borrow_mut().push(request), |_| {}, None);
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
        let sent = send_on(&at(&bus.address), Some("quit"), &request);
        assert_eq!(sent, Ok(Sent::Delivered));
        assert!(gone.load(Ordering::SeqCst), "the launch returned before the window left the bus");
        let got = owner.join().expect("the owner");
        assert!(got.iter().any(|r| r.commands == [Command::Quit]), "the request arrived in the owner's callback");
    }

    #[test]
    fn the_launch_gets_the_outcome_the_window_gives_and_a_refusal_is_its_error() {
        let bus = PrivateBus::start("outcome");
        let address = bus.address.clone();
        let (ready, up) = std::sync::mpsc::channel();
        let owner = std::thread::spawn(move || {
            let mut event_loop = calloop::EventLoop::<()>::try_new().unwrap();
            let served = std::rc::Rc::new(std::cell::Cell::new(0));
            let count = served.clone();
            let own = Request { commands: Vec::new(), activation_token: None };
            let claim = claim_on(&at(&address), &event_loop.handle(), Some("outcome"), own, move |request: Request, answer: Answer| {
                if let [Command::CloseTab(id)] = request.commands.as_slice() {
                    answer.give(if id == "nope" { Err(format!("No tab with id {id}")) } else { Ok(()) });
                    count.set(count.get() + 1);
                }
            }, |_| {}, None);
            let Ok(Claim::First(instance)) = claim else { panic!("the owner did not become the first") };
            ready.send(()).unwrap();
            while served.get() < 2 { event_loop.dispatch(None, &mut ()).unwrap(); }
            drop(instance);
        });
        up.recv_timeout(std::time::Duration::from_secs(20)).expect("the owner never came up");
        let close = |id: &str| send_on(&at(&bus.address), Some("outcome"), &Request { commands: vec![Command::CloseTab(id.into())], activation_token: None });
        assert_eq!(close("nope"), Err("No tab with id nope".to_owned()), "the refusal of the window is the launch's error");
        assert_eq!(close("s1"), Ok(Sent::Delivered));
        owner.join().unwrap();
    }

    #[test]
    fn a_close_the_window_serves_later_than_the_limit_is_waited_for_and_an_older_launch_is_told_taken() {
        let bus = PrivateBus::start("later");
        let address = bus.address.clone();
        let (ready, up) = std::sync::mpsc::channel();
        let owner = std::thread::spawn(move || {
            let mut event_loop = calloop::EventLoop::<()>::try_new().unwrap();
            let kept = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let keep = kept.clone();
            let own = Request { commands: Vec::new(), activation_token: None };
            // The window takes the close and serves it only later (its queue waits for the first load).
            let claim = claim_on(&at(&address), &event_loop.handle(), Some("later"), own, move |request: Request, answer: Answer| {
                if !request.commands.is_empty() { keep.borrow_mut().push((std::time::Instant::now(), answer)); }
            }, |_| {}, None);
            let Ok(Claim::First(instance)) = claim else { panic!("the owner did not become the first") };
            ready.send(()).unwrap();
            let mut served = 0;
            while served < 2 {
                event_loop.dispatch(Some(std::time::Duration::from_millis(100)), &mut ()).unwrap();
                let due = kept.borrow().first().is_some_and(|(at, _)| at.elapsed() > CALL_TIMEOUT + std::time::Duration::from_secs(1));
                if due {
                    let (_, answer) = kept.borrow_mut().remove(0);
                    answer.give(Err("No tab with id late".to_owned()));
                    served += 1;
                }
            }
            drop(instance);
        });
        up.recv_timeout(std::time::Duration::from_secs(20)).expect("the owner never came up");
        let started = std::time::Instant::now();
        let close = Request { commands: vec![Command::CloseTab("late".into())], activation_token: None };
        assert_eq!(send_on(&at(&bus.address), Some("later"), &close), Err("No tab with id late".to_owned()), "the outcome, not a launch's timeout");
        assert!(started.elapsed() > CALL_TIMEOUT, "the window gave the outcome after {:?}: the test did not hold it past the limit", started.elapsed());
        // A launch of an older build calls `Run`: it is answered when the loop took the request, and does not wait.
        let connection = quick(&at(&bus.address)).unwrap().build().unwrap();
        let name = bus_name(Some("later")).unwrap();
        let proxy = Proxy::new(&connection, name.as_str(), OBJECT_PATH, INTERFACE).unwrap();
        let wire = vec![Command::CloseTab("late".into()).to_wire().unwrap()];
        let started = std::time::Instant::now();
        assert!(proxy.call::<_, _, ()>("Run", &(wire, String::new())).is_ok(), "an older launch is told taken");
        assert!(started.elapsed() < CALL_TIMEOUT, "an older launch waited {:?}", started.elapsed());
        owner.join().unwrap();
    }

    #[test]
    fn a_window_whose_loop_stands_does_not_answer_taken() {
        let bus = PrivateBus::start("stands");
        let address = bus.address.clone();
        let (ready, up) = std::sync::mpsc::channel();
        let (done, finish) = std::sync::mpsc::channel::<()>();
        let owner = std::thread::spawn(move || {
            let event_loop = calloop::EventLoop::<()>::try_new().unwrap();
            let own = Request { commands: Vec::new(), activation_token: None };
            let claim = claim_on(&at(&address), &event_loop.handle(), Some("stands"), own, |_, _| {}, |_| {}, None);
            let Ok(Claim::First(instance)) = claim else { panic!("the owner did not become the first") };
            ready.send(()).unwrap();
            // The loop is never dispatched: the window's thread stands while its bus thread is alive.
            let _ = finish.recv();
            drop(instance);
        });
        up.recv_timeout(std::time::Duration::from_secs(20)).expect("the owner never came up");
        let sent = send_on(&at(&bus.address), Some("stands"), &Request { commands: vec![Command::Select("/a".into())], activation_token: None });
        assert_eq!(sent, Err(NOT_ANSWERING.to_owned()), "the command lies in the channel: it is not taken");
        let close = send_on(&at(&bus.address), Some("stands"), &Request { commands: vec![Command::CloseTab("s1".into())], activation_token: None });
        assert_eq!(close, Err(NOT_ANSWERING.to_owned()), "a close waits for its outcome only once it is taken");
        done.send(()).unwrap();
        owner.join().unwrap();
    }

    #[test]
    fn the_loop_is_told_when_the_connection_that_holds_the_name_is_gone() {
        let bus = PrivateBus::start("lost");
        let mut event_loop = calloop::EventLoop::<bool>::try_new().unwrap();
        let own = Request { commands: Vec::new(), activation_token: None };
        let claim = claim_on(&at(&bus.address), &event_loop.handle(), Some("lost"), own, |_, _| {}, |lost: &mut bool| *lost = true, None);
        let Ok(Claim::First(instance)) = claim else { panic!("the window did not become the first") };
        let mut lost = false;
        event_loop.dispatch(Some(std::time::Duration::ZERO), &mut lost).unwrap();
        assert!(!lost, "nothing is lost while the bus is there");
        drop(bus);
        let started = std::time::Instant::now();
        while !lost && started.elapsed() < std::time::Duration::from_secs(20) {
            event_loop.dispatch(Some(std::time::Duration::from_secs(20)), &mut lost).unwrap();
        }
        assert!(lost, "the window was not told that its bus connection is gone");
        drop(instance);
    }

    #[test]
    fn an_instance_that_goes_on_its_own_tells_no_loss_and_gives_the_name_back() {
        let bus = PrivateBus::start("own_end");
        let mut event_loop = calloop::EventLoop::<bool>::try_new().unwrap();
        let own = Request { commands: Vec::new(), activation_token: None };
        let claim = claim_on(&at(&bus.address), &event_loop.handle(), Some("own_end"), own, |_, _| {}, |lost: &mut bool| *lost = true, None);
        let Ok(Claim::First(instance)) = claim else { panic!("the window did not become the first") };
        drop(instance);
        let mut lost = false;
        event_loop.dispatch(Some(std::time::Duration::from_millis(200)), &mut lost).unwrap();
        assert!(!lost, "the instance's own end is no loss");
        let request = Request { commands: vec![Command::Select("/a".into())], activation_token: None };
        assert_eq!(send_on(&at(&bus.address), Some("own_end"), &request), Ok(Sent::NoWindow), "the name was given back with the instance");
    }

    /// A window that is queued for the name (`claim_queued`) on a thread of its own, until it is stopped. `ready` gets whether
    /// it owned the name at once and the way to stop it; `acquired` is told of each call of `on_acquired`, `requests` of each
    /// request the loop took (its own first).
    fn queued_window(address: String, tag: &'static str, ready: std::sync::mpsc::Sender<(bool, channel::Sender<()>)>, acquired: std::sync::mpsc::Sender<()>, requests: std::sync::mpsc::Sender<Request>) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let mut event_loop = calloop::EventLoop::<bool>::try_new().unwrap();
            let (stop, stopped) = channel::channel::<()>();
            event_loop.handle().insert_source(stopped, |_, _, done| *done = true).unwrap();
            let own = Request { commands: Vec::new(), activation_token: None };
            let queued = claim_queued_on(&at(&address), &event_loop.handle(), Some(tag), own,
                move |request, _| { let _ = requests.send(request); }, |_| {}, move |_| { let _ = acquired.send(()); }).expect("the queued claim");
            ready.send((queued.owned, stop)).unwrap();
            let mut done = false;
            while !done { event_loop.dispatch(None, &mut done).unwrap(); }
            drop(queued);
        })
    }

    fn select(path: &str) -> Request { Request { commands: vec![Command::Select(path.into())], activation_token: None } }

    #[test]
    fn a_queued_instance_gets_the_name_when_the_first_releases_it_and_the_name_is_never_free() {
        let wait = std::time::Duration::from_secs(20);
        let bus = PrivateBus::start("hand_over");
        let name = bus_name(Some("hand_over")).unwrap();
        let event_loop = calloop::EventLoop::<()>::try_new().unwrap();
        let Ok(Claim::First(mut first)) = claim_on(&at(&bus.address), &event_loop.handle(), Some("hand_over"), select("/first"), |_, _| {}, |_| {}, None)
            else { panic!("the first launch did not become the first") };
        let observer = quick(&at(&bus.address)).unwrap().build().unwrap();
        let mut changes = DBusProxy::new(&observer).and_then(|bus| bus.receive_name_owner_changed_with_args(&[(0, name.as_str())])).unwrap();
        let parent = owner_of(&observer, name.as_str()).unwrap().expect("the first owns the name");
        let (ready, up) = std::sync::mpsc::channel();
        let (acquired_tx, acquired) = std::sync::mpsc::channel();
        let (requests_tx, requests) = std::sync::mpsc::channel();
        let second = queued_window(bus.address.clone(), "hand_over", ready, acquired_tx, requests_tx);
        let (owned, stop) = up.recv_timeout(wait).expect("the second never came up");
        assert!(!owned, "the name is the first's: the second is in the queue");
        assert!(requests.recv_timeout(wait).expect("the second's own request").commands.is_empty());
        assert!(acquired.try_recv().is_err(), "the second was told it has the name while the first holds it");
        first.release().unwrap();
        acquired.recv_timeout(wait).expect("the second was never told it got the name");
        assert_eq!(send_on(&at(&bus.address), Some("hand_over"), &select("/a")), Ok(Sent::Delivered));
        assert_eq!(requests.recv_timeout(wait).expect("the launch's request").commands, [Command::Select("/a".into())], "served by the second");
        stop.send(()).unwrap();
        second.join().unwrap();
        assert!(acquired.try_recv().is_err(), "on_acquired is called once");
        // One change from the first to the second, and then the second's own end: the name was not free in between.
        let change = changes.next().unwrap();
        let args = change.args().unwrap();
        let (old, new) = (args.old_owner().as_ref().map(ToString::to_string), args.new_owner().as_ref().map(ToString::to_string));
        assert_eq!(old.as_deref(), Some(parent.as_str()));
        assert!(new.as_deref().is_some_and(|new| !new.is_empty() && new != parent), "the name went to the second: {new:?}");
        // The first stood behind the second: the second's end gives the name back to it, not to nobody (a launch in that
        // instant would have opened a window of its own beside the window of the way back).
        let change = changes.next().unwrap();
        let args = change.args().unwrap();
        assert_eq!((args.old_owner().as_ref().map(ToString::to_string), args.new_owner().as_ref().map(ToString::to_string)), (new, Some(parent.clone())));
        // The first's own end leaves it free.
        drop(first);
        let change = changes.next().unwrap();
        let args = change.args().unwrap();
        assert_eq!((args.old_owner().as_ref().map(ToString::to_string), args.new_owner().is_none()), (Some(parent), true));
    }

    #[test]
    fn a_launch_that_comes_while_the_first_is_closing_is_served_by_the_build_that_takes_the_name() {
        let wait = std::time::Duration::from_secs(20);
        let bus = PrivateBus::start("closing_next");
        let name = bus_name(Some("closing_next")).unwrap();
        let (sender, receiver) = channel::channel();
        drop(receiver);
        let (told, came) = std::sync::mpsc::channel();
        let owner = Builder::address(bus.address.as_str()).unwrap()
            .serve_at(OBJECT_PATH, Closing { hub: Hub { sender, handover: None, outcomes: Outcomes::default() }, told }).unwrap()
            .name(name.as_str()).unwrap().build().unwrap();
        let (ready, up) = std::sync::mpsc::channel();
        let (acquired_tx, acquired) = std::sync::mpsc::channel();
        let (requests_tx, requests) = std::sync::mpsc::channel();
        let second = queued_window(bus.address.clone(), "closing_next", ready, acquired_tx, requests_tx);
        let (owned, stop) = up.recv_timeout(wait).expect("the second never came up");
        assert!(!owned);
        requests.recv_timeout(wait).expect("the second's own request");
        let (done, seen) = std::sync::mpsc::channel();
        let address = bus.address.clone();
        std::thread::spawn(move || { let _ = done.send(send_on(&at(&address), Some("closing_next"), &select("/a"))); });
        came.recv_timeout(wait).expect("the launch never called the owner");
        assert!(seen.recv_timeout(std::time::Duration::from_millis(700)).is_err(), "the launch came back while the closing window held the name");
        owner.release_name(name.as_str()).unwrap();
        assert_eq!(seen.recv_timeout(wait), Ok(Ok(Sent::Delivered)));
        acquired.recv_timeout(wait).expect("the second was never told it got the name");
        assert_eq!(requests.recv_timeout(wait).expect("the launch's request").commands, [Command::Select("/a".into())], "the request arrived at the second");
        stop.send(()).unwrap();
        second.join().unwrap();
    }

    #[test]
    fn a_quit_that_finds_the_owner_closing_for_a_hand_over_is_sent_to_the_build_that_takes_the_name() {
        let wait = std::time::Duration::from_secs(20);
        let bus = PrivateBus::start("quit_next");
        let name = bus_name(Some("quit_next")).unwrap();
        let (sender, receiver) = channel::channel();
        drop(receiver);
        let (told, came) = std::sync::mpsc::channel();
        let owner = Builder::address(bus.address.as_str()).unwrap()
            .serve_at(OBJECT_PATH, Closing { hub: Hub { sender, handover: None, outcomes: Outcomes::default() }, told }).unwrap()
            .name(name.as_str()).unwrap().build().unwrap();
        let (ready, up) = std::sync::mpsc::channel();
        let (acquired_tx, acquired) = std::sync::mpsc::channel();
        let (requests_tx, requests) = std::sync::mpsc::channel();
        let second = queued_window(bus.address.clone(), "quit_next", ready, acquired_tx, requests_tx);
        let (owned, stop) = up.recv_timeout(wait).expect("the second never came up");
        assert!(!owned);
        requests.recv_timeout(wait).expect("the second's own request");
        let (done, seen) = std::sync::mpsc::channel();
        let address = bus.address.clone();
        let quit = Request { commands: vec![Command::Quit], activation_token: None };
        std::thread::spawn(move || { let _ = done.send(send_on(&at(&address), Some("quit_next"), &quit)); });
        came.recv_timeout(wait).expect("the launch never called the owner");
        owner.release_name(name.as_str()).unwrap();
        acquired.recv_timeout(wait).expect("the second was never told it got the name");
        assert_eq!(requests.recv_timeout(wait).expect("the quit").commands, [Command::Quit], "the quit arrived at the build that took the name");
        // The launch is done only when that window has let the name go too.
        assert!(seen.recv_timeout(std::time::Duration::from_millis(700)).is_err(), "the launch came back while the new window held the name");
        stop.send(()).unwrap();
        second.join().unwrap();
        assert_eq!(seen.recv_timeout(wait), Ok(Ok(Sent::Delivered)));
    }

    #[test]
    fn a_launch_that_comes_while_the_first_is_closing_finds_no_window_when_nobody_takes_the_name() {
        let wait = std::time::Duration::from_secs(20);
        let bus = PrivateBus::start("closing_alone");
        let event_loop = calloop::EventLoop::<()>::try_new().unwrap();
        let Ok(Claim::First(mut first)) = claim_on(&at(&bus.address), &event_loop.handle(), Some("closing_alone"), select("/first"), |_, _| {}, |_| {}, None)
            else { panic!("the first launch did not become the first") };
        first.closing();
        let (done, seen) = std::sync::mpsc::channel();
        let address = bus.address.clone();
        std::thread::spawn(move || { let _ = done.send(send_on(&at(&address), Some("closing_alone"), &select("/a"))); });
        assert!(seen.recv_timeout(std::time::Duration::from_millis(700)).is_err(), "the launch came back while the closing window held the name");
        drop(first);
        assert_eq!(seen.recv_timeout(wait), Ok(Ok(Sent::NoWindow)));
    }

    #[test]
    fn a_queued_claim_on_a_free_name_owns_it_and_tells_the_loop_once() {
        let wait = std::time::Duration::from_secs(20);
        let bus = PrivateBus::start("queued_free");
        let mut event_loop = calloop::EventLoop::<u32>::try_new().unwrap();
        let own = Request { commands: Vec::new(), activation_token: None };
        let queued = claim_queued_on(&at(&bus.address), &event_loop.handle(), Some("queued_free"), own, |_, _| {}, |_| {}, |count: &mut u32| *count += 1)
            .expect("the queued claim");
        assert!(queued.owned);
        let mut count = 0;
        while count == 0 { event_loop.dispatch(Some(wait), &mut count).unwrap(); }
        event_loop.dispatch(Some(std::time::Duration::ZERO), &mut count).unwrap();
        assert_eq!(count, 1);
        let owner = owner_of(&quick(&at(&bus.address)).unwrap().build().unwrap(), bus_name(Some("queued_free")).unwrap().as_str()).unwrap();
        assert!(owner.is_some(), "the name has an owner");
        drop(queued);
    }

    #[test]
    fn a_queued_instance_gets_the_name_at_once_when_the_first_is_gone_without_a_word() {
        let wait = std::time::Duration::from_secs(20);
        let bus = PrivateBus::start("queued_death");
        let event_loop = calloop::EventLoop::<()>::try_new().unwrap();
        let Ok(Claim::First(first)) = claim_on(&at(&bus.address), &event_loop.handle(), Some("queued_death"), select("/first"), |_, _| {}, |_| {}, None)
            else { panic!("the first launch did not become the first") };
        let (ready, up) = std::sync::mpsc::channel();
        let (acquired_tx, acquired) = std::sync::mpsc::channel();
        let (requests_tx, _requests) = std::sync::mpsc::channel();
        let second = queued_window(bus.address.clone(), "queued_death", ready, acquired_tx, requests_tx);
        let (owned, stop) = up.recv_timeout(wait).expect("the second never came up");
        assert!(!owned);
        drop(first);
        acquired.recv_timeout(wait).expect("the queued instance was not given the name of the first that is gone");
        stop.send(()).unwrap();
        second.join().unwrap();
    }

    /// What the test tells the window that hands over.
    enum Step { Release, Give(Outcome) }

    #[test]
    fn the_outcome_of_a_hand_over_is_the_windows_to_give_and_survives_the_release_and_the_drop() {
        let wait = std::time::Duration::from_secs(20);
        for (tag, outcome) in [("handout_err", Err("did not start".to_owned())), ("handout_ok", Ok(()))] {
            let bus = PrivateBus::start(tag);
            let (arrived, came) = std::sync::mpsc::channel::<()>();
            let (released, was_released) = std::sync::mpsc::channel::<()>();
            let (control, steps) = channel::channel::<Step>();
            let (up_tx, up) = std::sync::mpsc::channel::<()>();
            let address = bus.address.clone();
            let window = std::thread::spawn(move || {
                let mut event_loop = calloop::EventLoop::<bool>::try_new().unwrap();
                let held = std::rc::Rc::new(std::cell::RefCell::new(None::<Answer>));
                let instance = std::rc::Rc::new(std::cell::RefCell::new(None));
                let (keep, give_from, release_with) = (held.clone(), held.clone(), instance.clone());
                event_loop.handle().insert_source(steps, move |event, _, done| {
                    let channel::Event::Msg(step) = event else { return };
                    match step {
                        Step::Release => {
                            let mut instance = release_with.borrow_mut();
                            let instance: &mut Instance<'_, bool> = instance.as_mut().expect("the window's instance");
                            instance.release().unwrap();
                            released.send(()).unwrap();
                        }
                        Step::Give(outcome) => { give_from.take().expect("the held answer").give(outcome); *done = true; }
                    }
                }).unwrap();
                let own = Request { commands: Vec::new(), activation_token: None };
                let claim = claim_on(&at(&address), &event_loop.handle(), Some(tag), own, move |request, answer| {
                    if request.commands == [Command::HandOver("x".into())] { *keep.borrow_mut() = Some(answer); arrived.send(()).unwrap(); }
                }, |_| {}, None);
                let Ok(Claim::First(first)) = claim else { panic!("the window did not become the first") };
                *instance.borrow_mut() = Some(first);
                up_tx.send(()).unwrap();
                let mut done = false;
                while !done { event_loop.dispatch(None, &mut done).unwrap(); }
                // The outcome was given just now: the drop lets it out before the connection goes.
                drop(instance.take());
            });
            up.recv_timeout(wait).expect("the window never came up");
            let (done, seen) = std::sync::mpsc::channel();
            let address = bus.address.clone();
            std::thread::spawn(move || {
                let request = Request { commands: vec![Command::HandOver("x".into())], activation_token: None };
                let _ = done.send(send_on(&at(&address), Some(tag), &request));
            });
            came.recv_timeout(wait).expect("the hand-over never reached the window");
            control.send(Step::Release).unwrap();
            was_released.recv_timeout(wait).expect("the window did not release the name");
            assert!(seen.recv_timeout(std::time::Duration::from_millis(700)).is_err(), "the launch returned before the window gave the outcome");
            control.send(Step::Give(outcome.clone())).unwrap();
            assert_eq!(seen.recv_timeout(wait), Ok(outcome.map(|()| Sent::Delivered)));
            window.join().unwrap();
        }
    }
}
