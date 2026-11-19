use crate::{conn::{Conn, ConnEvent}, journal::SessionRecord, launch::{PendingSession, SessionRequest, StartError}, units::{BusNews, UnitEvent, UnitInfo, UnitSource}};
use calloop::{channel, LoopHandle, RegistrationToken};
use rustam_proto::{frame::Message, osc7501::StreamStatus, Agents, Alive, Pasted, ProgramState, Welcome};
use std::{cell::RefCell, collections::{HashMap, HashSet}, rc::Rc};
use zbus::blocking::Connection;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub program_state: Option<ProgramState>, pub stream_status: Option<StreamStatus>, pub agents: Agents,
    pub title: Option<String>, pub program: Option<String>, pub cwd: Option<String>, pub pid: Option<u32>,
    pub claude_session_id: Option<String>,
}
impl From<&Welcome> for SessionInfo {
    fn from(w: &Welcome) -> Self { Self { program_state: w.state.clone(), stream_status: w.stream_status.clone(), agents: w.agents.clone(),
        title: w.title.clone(), program: w.program_name.clone(), cwd: w.cwd.clone(), pid: w.program_pid,
        claude_session_id: w.claude_session_id.clone() } }
}
impl SessionInfo {
    pub fn apply(&mut self, message: &Message) -> bool {
        match message {
            Message::ProgramState(s) => self.program_state = Some(s.clone()),
            Message::StreamStatus(s) => self.stream_status = Some(s.clone()),
            Message::Agents(a) => self.agents = a.clone(),
            Message::Title(t) => self.title = Some(t.title.clone()),
            Message::Alive(a) => self.agents = a.agents.clone(),
            Message::ClaudeSession(c) => self.claude_session_id = Some(c.id.clone()),
            // The core owns the title and the stream status; agents come from hooks and survive a core reset.
            Message::CoreReset => { self.title = None; self.stream_status = None; },
            _ => return false,
        }
        true
    }
}
#[derive(Debug, Clone)]
pub enum SessionEvent { Added(String, Welcome), Changed(String, SessionInfo), Bell(String),
    Removed(String, Option<SessionInfo>), NewerPeer(String), StartFailed(u32),
    /// The session's answer to `WhoIsAlive` (its agents also arrive as `Changed`, as before).
    Alive(String, Alive),
    /// The session's answer to a `Paste` this window asked through its observer connection.
    Pasted(String, Pasted),
    /// The unit is up (its start job is done, or it was listed active) but its socket did not take this window's
    /// observer: the reason. Nothing retries by itself; `Sessions::reconnect` tries once more.
    ConnectFailed(String, String),
    /// The observer connection of a session closed and its record is gone, so it can be attached again
    /// (`Sessions::reconnect`). `ending`: the session said `Closing` first, so it is ending and its unit goes next;
    /// otherwise it dropped this observer (`TooSlow`, a broken socket) and may still run.
    Disconnected { id: String, reason: String, ending: bool },
    /// The window's bus connection opened (off the window's loop) and the first list of units was compared: the
    /// sessions this window is attached to now (the ones still starting come later as `Added`); or the session bus could
    /// not be reached — the window works without rustam sessions. Told once, first of the unit news.
    UnitsReady(Result<Vec<String>, String>),
    /// Sessions can no longer be heard start and end: the bus connection closed or the systemd manager left the bus.
    UnitsLost(String),
    /// The manager is back on the bus: subscribed again and its list compared once (units gone meanwhile come next as
    /// `Removed`, new ones are attached).
    UnitsBack,
    /// systemd's answer to a start asked with `Sessions::start` (its ticket). What its unit did before the answer came
    /// (`StartFailed` of its job, `Removed`, `ConnectFailed`, the attach) is told after it, never before.
    Started(Ticket, Result<PendingSession, StartError>),
    /// The answer to `Sessions::stop` of this session.
    Stopped(String, Result<(), String>),
    /// What the journal holds of this session (`Sessions::journal`).
    Journal(String, Result<Option<SessionRecord>, String>),
    /// The answer to `Sessions::focus`.
    Focused(Result<(), String>) }
/// The number of a start asked with `Sessions::start`, given back with its answer (`SessionEvent::Started`).
pub type Ticket = u64;
/// A blocking call of the window, made on a worker thread (`Sessions` runs each on a thread of its own).
#[derive(Debug, Clone)]
pub enum Call { Start(Ticket, [String; 3], Box<SessionRequest>), Stop(String), Journal(String), Focus(Vec<u32>) }
impl Call {
    /// The call itself, on the window's bus connection; its answer is the event the window gets.
    fn run(self, connection: &Connection) -> SessionEvent {
        match self {
            Call::Start(ticket, ids, request) => SessionEvent::Started(ticket, crate::launch::start_on(connection, &request, &ids)),
            Call::Stop(id) => { let result = crate::units::stop_on(connection, &id); SessionEvent::Stopped(id, result) }
            Call::Journal(id) => { let result = crate::journal::read_session(&id); SessionEvent::Journal(id, result) }
            Call::Focus(pids) => SessionEvent::Focused(crate::focus::activate_window_on(&pids, Some(connection))),
        }
    }
    /// The answer a call gets when it cannot be made (its worker panicked, the bus could not be reached): an error, so
    /// nothing waits for it forever.
    fn failed(self, why: &str) -> SessionEvent {
        match self {
            Call::Start(ticket, ..) => SessionEvent::Started(ticket, Err(why.into())),
            Call::Stop(id) => SessionEvent::Stopped(id, Err(why.into())),
            Call::Journal(id) => SessionEvent::Journal(id, Err(why.into())),
            Call::Focus(_) => SessionEvent::Focused(Err(why.into())),
        }
    }
}
/// How a call is sent off (a worker thread; a test keeps the calls and answers them when it likes).
type Run<'l> = Rc<dyn Fn(Call) + 'l>;
/// What the unit of a start on its way said before systemd's answer: kept until the answer is told.
enum Held { Unit(UnitEvent), Listed(UnitInfo) }
/// A start sent and not answered yet: its ticket, the ids of its tries, what its units said meanwhile.
struct Starting { ticket: Ticket, ids: [String; 3], held: Vec<Held> }
fn unit_id(event: &UnitEvent) -> Option<&str> {
    match event { UnitEvent::Appeared(id) | UnitEvent::Gone(id) | UnitEvent::JobDone { id, .. } => Some(id), UnitEvent::Lost(_) | UnitEvent::Listed(_) => None }
}
/// How the window opens an observer connection to a session (a test hands out its own streams).
type Connect<'l, D> = Rc<dyn Fn(&LoopHandle<'l, D>, &str, Box<dyn FnMut(ConnEvent) + 'l>) -> Result<Conn<'l, D>, String> + 'l>;
struct State<'l, D> {
    handle: LoopHandle<'l, D>, connect: Connect<'l, D>, conns: HashMap<String, Conn<'l, D>>, info: HashMap<String, SessionInfo>,
    /// The sessions that said `Closing` on their open connection.
    closing: HashSet<String>,
    /// The starts sent and not answered (`Sessions::start`); the news of their units waits in them for the answer.
    starting: Vec<Starting>,
    /// The sessions this window started (systemd answered) that are not attached yet: a list of units without one of
    /// them says it is gone (`reconcile`), as for the attached ones. Cleared by its `Added`, `Removed`, `ConnectFailed`.
    launched: HashSet<String>,
    next_ticket: Ticket,
    /// How the blocking calls are sent off; `None` while the window's bus connection is not open (`Hub::opened`).
    run: Option<Run<'l>>,
    /// The calls asked while the window's bus connection is being opened the first time (`Sessions::new` to the first
    /// `Hub::opened`): sent off once it is open, answered with its error when it cannot be. `None` outside that time.
    queued: Option<Vec<Call>>,
}
/// The handler lives apart from the state: it is called with the state released, so it may call `Sessions::get`.
type Emit<'l> = Rc<RefCell<Box<dyn FnMut(SessionEvent) + 'l>>>;
/// What a failed connection means: a unit still starting has no socket yet (its start job attaches it later); a unit
/// that is up should have taken the observer, and its failure is news.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Expect { Starting, Up }
fn attach<'l, D: 'l>(state: &Rc<RefCell<State<'l, D>>>, emit: &Emit<'l>, id: String, expect: Expect) {
    if let Err(reason) = connect(state, emit, &id) && expect == Expect::Up {
        state.borrow_mut().launched.remove(&id);
        (emit.borrow_mut())(SessionEvent::ConnectFailed(id, reason));
    }
}
/// Open the observer connection of `id` unless there is one; the error is the caller's to report.
fn connect<'l, D: 'l>(state: &Rc<RefCell<State<'l, D>>>, emit: &Emit<'l>, id: &str) -> Result<(), String> {
    let (handle, open) = {
        let state = state.borrow();
        if state.conns.contains_key(id) { return Ok(()); }
        (state.handle.clone(), state.connect.clone())
    };
    let state_event = state.clone();
    let emit = emit.clone();
    let event_id = id.to_owned();
    let conn = open(&handle, id, Box::new(move |event| {
        let outs: Vec<SessionEvent> = match event {
            ConnEvent::Message(Message::Welcome(w)) => {
                { let mut state = state_event.borrow_mut(); state.launched.remove(&event_id); state.info.insert(event_id.clone(), SessionInfo::from(&w)); }
                vec![SessionEvent::Added(event_id.clone(), w)]
            }
            ConnEvent::Message(Message::Bell) => vec![SessionEvent::Bell(event_id.clone())],
            ConnEvent::Message(Message::Closing) => { state_event.borrow_mut().closing.insert(event_id.clone()); Vec::new() }
            ConnEvent::Message(message) => {
                let mut state = state_event.borrow_mut();
                let changed = state.info.get_mut(&event_id).is_some_and(|info| info.apply(&message));
                let mut outs = Vec::new();
                if changed { outs.push(SessionEvent::Changed(event_id.clone(), state.info[&event_id].clone())); }
                match message {
                    Message::Alive(alive) => outs.push(SessionEvent::Alive(event_id.clone(), alive)),
                    Message::Pasted(answer) => outs.push(SessionEvent::Pasted(event_id.clone(), answer)),
                    _ => {}
                }
                outs
            }
            ConnEvent::PeerNewer(_) => vec![SessionEvent::NewerPeer(event_id.clone())],
            // The record goes with the connection, so the session can be attached again.
            ConnEvent::Closed(reason) => {
                let ending = { let mut state = state_event.borrow_mut(); state.conns.remove(&event_id); state.closing.remove(&event_id) };
                vec![SessionEvent::Disconnected { id: event_id.clone(), reason, ending }]
            }
        };
        for out in outs { (emit.borrow_mut())(out); }
    }))?;
    let mut state = state.borrow_mut();
    state.closing.remove(id);
    state.conns.insert(id.to_owned(), conn);
    Ok(())
}
/// The owner of the observer connections and of what they told: it follows the unit events.
struct Hub<'l, D> { state: Rc<RefCell<State<'l, D>>>, emit: Emit<'l> }
impl<D> Clone for Hub<'_, D> { fn clone(&self) -> Self { Self { state: self.state.clone(), emit: self.emit.clone() } } }
impl<'l, D: 'l> Hub<'l, D> {
    fn new(handle: &LoopHandle<'l, D>, connect: Connect<'l, D>, on_event: impl FnMut(SessionEvent) + 'l) -> Self {
        let state = State { handle: handle.clone(), connect, conns: HashMap::new(), info: HashMap::new(), closing: HashSet::new(),
            starting: Vec::new(), launched: HashSet::new(), next_ticket: 0, run: None, queued: None };
        Self { state: Rc::new(RefCell::new(state)), emit: Rc::new(RefCell::new(Box::new(on_event))) }
    }
    fn emit(&self, event: SessionEvent) { (self.emit.borrow_mut())(event); }
    /// Send a blocking call off (or keep it while the bus connection is being opened); false when there is nothing to
    /// send it with.
    fn run(&self, call: Call) -> bool {
        let run = {
            let mut state = self.state.borrow_mut();
            match (state.run.clone(), state.queued.as_mut()) {
                (Some(run), _) => run,
                (None, Some(queued)) => { queued.push(call); return true; }
                (None, None) => return false,
            }
        };
        run(call);
        true
    }
    /// The bus reader opened the window's bus connection (`run` sends the calls over it), with its first list of units,
    /// or could not. The first opening: the calls kept meanwhile go (or get its error), the list is compared, and
    /// `UnitsReady` tells what the window is attached to. A later one (the connection had closed, `Lost`): the manager is
    /// back as after the return of its name (`UnitsBack` and the comparison), or it is lost (`UnitsLost`).
    fn opened(&self, result: Result<(Run<'l>, Vec<UnitInfo>), String>) {
        let queued = self.state.borrow_mut().queued.take();
        match (result, queued) {
            (Ok((run, units)), queued) => {
                self.state.borrow_mut().run = Some(run.clone());
                let first = queued.is_some();
                for call in queued.into_iter().flatten() { run(call); }
                if first {
                    self.reconcile(units);
                    let live = self.live_ids();
                    self.emit(SessionEvent::UnitsReady(Ok(live)));
                } else {
                    self.emit(SessionEvent::UnitsBack);
                    self.reconcile(units);
                }
            }
            (Err(reason), Some(queued)) => {
                for call in queued { self.answer(call.failed(&reason)); }
                self.emit(SessionEvent::UnitsReady(Err(reason)));
            }
            (Err(reason), None) => {
                // The closed connection takes no more calls: a start says the bus is not connected.
                self.state.borrow_mut().run = None;
                self.emit(SessionEvent::UnitsLost(reason));
            }
        }
    }
    /// Ask systemd for a session: the ids of its tries are made here, so the news of its unit that comes before the
    /// answer is kept and told after it (`answer`). The answer is `SessionEvent::Started` with this ticket.
    fn start(&self, request: SessionRequest) -> Result<Ticket, StartError> {
        let ids = crate::launch::start_ids()?;
        let ticket = { let mut state = self.state.borrow_mut(); state.next_ticket += 1; state.next_ticket };
        self.state.borrow_mut().starting.push(Starting { ticket, ids: ids.clone(), held: Vec::new() });
        if self.run(Call::Start(ticket, ids, Box::new(request))) { return Ok(ticket); }
        self.state.borrow_mut().starting.retain(|s| s.ticket != ticket);
        Err(StartError::from("the session bus is not connected"))
    }
    /// The answer of a call. A start's: the ticket's news first, then what its unit said meanwhile, in its order.
    fn answer(&self, event: SessionEvent) {
        let held = match &event {
            SessionEvent::Started(ticket, result) => {
                let mut state = self.state.borrow_mut();
                let held = state.starting.iter().position(|s| s.ticket == *ticket).map(|at| state.starting.remove(at).held).unwrap_or_default();
                if let Ok(pending) = result { state.launched.insert(pending.id.clone()); }
                held
            }
            _ => Vec::new(),
        };
        self.emit(event);
        for news in held {
            match news {
                Held::Unit(event) => self.unit_event(event),
                Held::Listed(unit) => self.attach_listed(unit),
            }
        }
    }
    /// The news of a unit whose id is one of a start on its way waits for that start's answer: true when it was kept.
    fn hold(&self, id: &str, news: impl FnOnce() -> Held) -> bool {
        let mut state = self.state.borrow_mut();
        let Some(start) = state.starting.iter_mut().find(|s| s.ids.iter().any(|i| i == id)) else { return false };
        start.held.push(news());
        true
    }
    fn attach_listed(&self, unit: UnitInfo) {
        if self.hold(&unit.id, || Held::Listed(unit.clone())) { return; }
        let expect = if unit.active_state == "active" { Expect::Up } else { Expect::Starting };
        attach(&self.state, &self.emit, unit.id, expect);
    }
    fn unit_event(&self, event: UnitEvent) {
        if let Some(id) = unit_id(&event) && self.hold(id, || Held::Unit(event.clone())) { return; }
        if let UnitEvent::JobDone { id, ok: false, .. } = &event { self.state.borrow_mut().launched.remove(id); }
        match event {
            UnitEvent::Appeared(id) => attach(&self.state, &self.emit, id, Expect::Starting),
            UnitEvent::JobDone { id, ok: true, .. } => attach(&self.state, &self.emit, id, Expect::Up),
            UnitEvent::Gone(id) => self.remove(id),
            UnitEvent::JobDone { job, ok: false, .. } => self.emit(SessionEvent::StartFailed(job)),
            UnitEvent::Lost(reason) | UnitEvent::Listed(Err(reason)) => self.emit(SessionEvent::UnitsLost(reason)),
            UnitEvent::Listed(Ok(units)) => { self.emit(SessionEvent::UnitsBack); self.reconcile(units); }
        }
    }
    fn remove(&self, id: String) {
        let last = { let mut state = self.state.borrow_mut(); state.conns.remove(&id); state.closing.remove(&id); state.launched.remove(&id); state.info.remove(&id) };
        self.emit(SessionEvent::Removed(id, last));
    }
    /// The list of units is the truth: a session known here (attached, or started by this window and not attached yet)
    /// and not listed is gone; a listed one is attached (an active one must take the observer; one not active yet is
    /// attached by its start job).
    fn reconcile(&self, units: Vec<UnitInfo>) {
        let gone: Vec<String> = {
            let state = self.state.borrow();
            let listed: HashSet<&str> = units.iter().map(|unit| unit.id.as_str()).collect();
            let known: HashSet<&String> = state.conns.keys().chain(state.info.keys()).chain(state.launched.iter()).collect();
            let mut gone: Vec<String> = known.into_iter().filter(|id| !listed.contains(id.as_str())).cloned().collect();
            gone.sort();
            gone
        };
        for id in gone { self.remove(id); }
        for unit in units { self.attach_listed(unit); }
    }
    fn reconnect(&self, id: &str) -> Result<(), String> { connect(&self.state, &self.emit, id) }
    fn send(&self, id: &str, message: Message) -> Result<(), String> {
        let mut state = self.state.borrow_mut();
        let sent = state.conns.get_mut(id).ok_or_else(|| format!("no connection to session {id}"))?.send(message);
        // A failed send has closed the connection: its record goes, so the session can be attached again, and that is
        // news as a closed connection is. The caller may be the event handler itself, so it is told once the loop is
        // back from it (an idle callback of the loop), not from here.
        if let Err(reason) = &sent {
            state.conns.remove(id);
            let ending = state.closing.remove(id);
            let (emit, id, reason) = (self.emit.clone(), id.to_owned(), reason.clone());
            state.handle.insert_idle(move |_| (emit.borrow_mut())(SessionEvent::Disconnected { id, reason, ending }));
        }
        sent
    }
    fn get(&self, id: &str) -> Option<SessionInfo> { self.state.borrow().info.get(id).cloned() }
    fn live_ids(&self) -> Vec<String> { self.state.borrow().conns.keys().cloned().collect() }
}
/// Each call on a thread of its own, on the window's bus connection; its answer comes back through the loop's channel.
fn worker_run<'l>(connection: Connection, answers: channel::Sender<SessionEvent>) -> Run<'l> {
    Rc::new(move |call: Call| {
        let (connection, answers) = (connection.clone(), answers.clone());
        std::thread::spawn(move || {
            let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| call.clone().run(&connection))).unwrap_or_else(|_| call.failed("the worker thread panicked"));
            let _ = answers.send(answer);
        });
    })
}
pub struct Sessions<'l, D> { hub: Hub<'l, D>, handle: LoopHandle<'l, D>, answers: RegistrationToken, _units: UnitSource<'l, D> }
impl<'l, D: 'l> Sessions<'l, D> {
    pub fn new(handle: &LoopHandle<'l, D>, on_event: impl FnMut(SessionEvent) + 'l) -> Result<Self, String> {
        let connect: Connect<'l, D> = Rc::new(|handle: &LoopHandle<'l, D>, id: &str, on_event: Box<dyn FnMut(ConnEvent) + 'l>|
            Conn::observer(handle, id, on_event));
        let hub = Hub::new(handle, connect, on_event);
        // Nothing waits for the bus here: the bus reader opens it on its thread and its news comes as `BusNews::Opened`
        // (`SessionEvent::UnitsReady`); the calls asked before that are kept until then.
        hub.state.borrow_mut().queued = Some(Vec::new());
        let (sender, receiver) = channel::channel();
        let units_hub = hub.clone();
        let units = UnitSource::new(handle, move |news| match news {
            BusNews::Opened(result) => units_hub.opened(result.map(|(connection, units)| (worker_run(connection, sender.clone()), units))),
            BusNews::Unit(event) => units_hub.unit_event(event),
        })?;
        let answers_hub = hub.clone();
        let answers = handle.insert_source(receiver, move |event, _, _| { if let channel::Event::Msg(answer) = event { answers_hub.answer(answer); } })
            .map_err(|e| e.to_string())?;
        Ok(Self { hub, handle: handle.clone(), answers, _units: units })
    }
    /// Start a session over the window's bus connection, without waiting: systemd's answer is `SessionEvent::Started`
    /// with the ticket returned here (an error here: nothing was sent).
    pub fn start(&self, request: SessionRequest) -> Result<Ticket, StartError> { self.hub.start(request) }
    /// Stop the unit of a session, without waiting: the answer is `SessionEvent::Stopped`.
    pub fn stop(&self, id: &str) { self.hub.run(Call::Stop(id.to_owned())); }
    /// Read what the journal holds of a session, without waiting: the answer is `SessionEvent::Journal`.
    pub fn journal(&self, id: &str) { self.hub.run(Call::Journal(id.to_owned())); }
    /// Bring the window of a foreign terminal forward (`focus::activate_window_for`), without waiting: `SessionEvent::Focused`.
    pub fn focus(&self, pids: Vec<u32>) { self.hub.run(Call::Focus(pids)); }
    /// Send one message to a session through this window's observer connection (`WhoIsAlive`, `End`, `Remove`).
    /// A failure is reported by the result only (the caller may be the event handler); the dead record is gone with it.
    pub fn send(&self, id: &str, message: Message) -> Result<(), String> { self.hub.send(id, message) }
    /// Attach to a session once more (after `Disconnected` or `ConnectFailed`): one try per call, the error is returned
    /// and not sent as an event. Not to be called from inside the event handler.
    pub fn reconnect(&self, id: &str) -> Result<(), String> { self.hub.reconnect(id) }
    pub fn get(&self, id: &str) -> Option<SessionInfo> { self.hub.get(id) }
    /// The sessions the window is connected to as an observer right now (units that are still starting are not there yet).
    pub fn live_ids(&self) -> Vec<String> { self.hub.live_ids() }
}
impl<D> Drop for Sessions<'_, D> { fn drop(&mut self) { self.handle.remove(self.answers); } }

#[cfg(test)]
mod tests {
    use super::*;
    use rustam_proto::{Title, Alive};
    #[test]
    fn info_follows_observer_messages() {
        let welcome = Welcome { proto: 1, id: None, program_pid: Some(12), program_name: Some("sh".into()), cwd: Some("/tmp".into()),
            title: None, state: Some(ProgramState::Running), claude_session_id: None, agents: Agents::default(), stream_status: None, cols: None, rows: None };
        let mut info = SessionInfo::from(&welcome);
        assert_eq!(info.pid, Some(12));
        assert!(info.apply(&Message::Title(Title { title: "Ready".into() })));
        assert!(info.apply(&Message::ProgramState(ProgramState::Exited { code: Some(0), signal: None })));
        assert!(info.apply(&Message::Alive(Alive { time: "now".into(), processes: vec![], agents: Agents::default() })));
        assert_eq!(info.title.as_deref(), Some("Ready"));
        assert_eq!(info.program_state, Some(ProgramState::Exited { code: Some(0), signal: None }));
        assert!(info.apply(&Message::CoreReset));
        assert!(!info.apply(&Message::Bell));
    }

    use calloop::EventLoop;
    use rustam_proto::frame::encode_frame;
    use std::{cell::Cell, collections::VecDeque, io::Write, os::unix::net::UnixStream, time::Duration};
    type Events = Rc<RefCell<Vec<SessionEvent>>>;
    /// A hub whose connections are the given streams in turn; past them it connects to a socket that does not exist.
    fn rig<'l>(handle: &LoopHandle<'l, ()>, streams: Vec<UnixStream>) -> (Hub<'l, ()>, Events, Rc<Cell<usize>>) {
        let (streams, calls) = (RefCell::new(VecDeque::from(streams)), Rc::new(Cell::new(0)));
        let counted = calls.clone();
        let connect: Connect<'l, ()> = Rc::new(move |handle: &LoopHandle<'l, ()>, id: &str, on_event: Box<dyn FnMut(ConnEvent) + 'l>| {
            counted.set(counted.get() + 1);
            let stream = match streams.borrow_mut().pop_front() {
                Some(stream) => stream,
                None => UnixStream::connect(std::env::temp_dir().join("rustam-no-such-dir").join(format!("{id}.sock"))).map_err(|e| e.to_string())?,
            };
            Conn::from_stream(handle, stream, on_event)
        });
        let events: Events = Rc::default();
        let sink = events.clone();
        (Hub::new(handle, connect, move |event| sink.borrow_mut().push(event)), events, calls)
    }
    fn up(id: &str) -> UnitEvent { UnitEvent::JobDone { job: 1, id: id.into(), ok: true } }
    fn unit(id: &str, active_state: &str) -> UnitInfo {
        UnitInfo { id: id.into(), unit: format!("rustam-session-{id}.service"), description: String::new(), active_state: active_state.into() }
    }
    fn sorted(mut ids: Vec<String>) -> Vec<String> { ids.sort(); ids }
    #[test]
    fn a_unit_that_is_up_and_cannot_be_connected_to_is_news() {
        let loop_ = EventLoop::<()>::try_new().unwrap();
        let (hub, events, _) = rig(&loop_.handle(), Vec::new());
        hub.unit_event(UnitEvent::Appeared("a".into()));
        assert!(events.borrow().is_empty(), "a unit still starting has no socket yet; its start job attaches it");
        hub.unit_event(up("a"));
        assert!(matches!(&events.borrow()[..], [SessionEvent::ConnectFailed(id, why)] if id == "a" && !why.is_empty()), "{:?}", events.borrow());
        assert!(hub.live_ids().is_empty());
    }
    #[test]
    fn a_closed_observer_is_news_and_the_session_can_be_attached_again() {
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let ((first, mut peer), (second, mut peer2)) = (UnixStream::pair().unwrap(), UnixStream::pair().unwrap());
        let (hub, events, calls) = rig(&loop_.handle(), vec![first, second]);
        hub.unit_event(up("a"));
        assert_eq!(hub.live_ids(), vec!["a"]);
        // The session drops a slow observer and lives on.
        peer.write_all(&encode_frame(&Message::TooSlow).unwrap()).unwrap();
        drop(peer);
        loop_.dispatch(Some(Duration::from_millis(20)), &mut ()).unwrap();
        assert!(matches!(&events.borrow()[..], [SessionEvent::Disconnected { id, ending: false, .. }] if id == "a"), "{:?}", events.borrow());
        assert!(hub.live_ids().is_empty(), "the dead record is gone");
        hub.reconnect("a").unwrap();
        assert_eq!((calls.get(), hub.live_ids()), (2, vec!["a".to_string()]));
        // The session ends: it says so before it closes.
        events.borrow_mut().clear();
        peer2.write_all(&encode_frame(&Message::Closing).unwrap()).unwrap();
        drop(peer2);
        loop_.dispatch(Some(Duration::from_millis(20)), &mut ()).unwrap();
        assert!(matches!(&events.borrow()[..], [SessionEvent::Disconnected { id, ending: true, .. }] if id == "a"), "{:?}", events.borrow());
    }
    #[test]
    fn a_failed_send_takes_the_dead_record_away_and_is_news_once_the_loop_is_back() {
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let (client, peer) = UnixStream::pair().unwrap();
        let (hub, events, _) = rig(&loop_.handle(), vec![client]);
        hub.unit_event(up("a"));
        drop(peer);
        assert!(hub.send("a", Message::WhoIsAlive).is_err());
        assert!(hub.live_ids().is_empty(), "a session whose connection broke can be attached again");
        assert!(events.borrow().is_empty(), "not told from inside the call (the caller may be the event handler)");
        loop_.dispatch(Some(Duration::from_millis(20)), &mut ()).unwrap();
        assert!(matches!(&events.borrow()[..], [SessionEvent::Disconnected { id, ending: false, reason }] if id == "a" && !reason.is_empty()), "{:?}", events.borrow());
    }
    type Calls = Rc<RefCell<Vec<Call>>>;
    /// The calls of the hub are kept, not run: the test answers them when it likes (`Hub::answer`).
    fn keep_calls(hub: &Hub<'_, ()>) -> Calls {
        let calls: Calls = Rc::default();
        let kept = calls.clone();
        hub.state.borrow_mut().run = Some(Rc::new(move |call| kept.borrow_mut().push(call)));
        calls
    }
    fn request() -> SessionRequest {
        SessionRequest { program: vec!["bash".into()], project_dir: "/tmp".into(), launch_name: "t".into(), cols: 80, rows: 24, cell_w: 8, cell_h: 16,
            colors: Default::default(), plugin_dirs: Vec::new(), resume: None, fork: false, prompt: None, fullscreen: false, claude: false }
    }
    fn first_id(calls: &Calls) -> String {
        match calls.borrow().first() { Some(Call::Start(_, ids, _)) => ids[0].clone(), other => panic!("{other:?}") }
    }
    #[test]
    fn a_start_does_not_wait_its_answer_is_an_event_and_its_units_news_comes_after_it() {
        let loop_ = EventLoop::<()>::try_new().unwrap();
        let (hub, events, _) = rig(&loop_.handle(), Vec::new());
        let calls = keep_calls(&hub);
        let ticket = hub.start(request()).unwrap();
        assert_eq!(calls.borrow().len(), 1, "the start went to the worker");
        assert!(events.borrow().is_empty(), "nothing is answered from inside the call");
        let id = first_id(&calls);
        // Its unit is faster than systemd's answer: it comes up and its job fails before the answer is back.
        hub.unit_event(UnitEvent::Appeared(id.clone()));
        hub.unit_event(UnitEvent::JobDone { job: 7, id: id.clone(), ok: false });
        // The next news goes on meanwhile.
        hub.unit_event(up("x"));
        assert!(matches!(&events.borrow()[..], [SessionEvent::ConnectFailed(x, _)] if x == "x"), "{:?}", events.borrow());
        hub.answer(SessionEvent::Started(ticket, Ok(PendingSession { id: id.clone(), job: 7 })));
        let seen = events.borrow().clone();
        assert!(matches!(&seen[1..], [SessionEvent::Started(t, Ok(p)), SessionEvent::StartFailed(7)] if *t == ticket && p.id == id), "{seen:?}");
        // Nothing is kept any more: the next news of that id is told at once.
        hub.unit_event(UnitEvent::Gone(id.clone()));
        assert!(matches!(events.borrow().last(), Some(SessionEvent::Removed(gone, None)) if *gone == id));
    }
    /// A runner that keeps the calls it is given (the bus connection the bus reader opened, in a test).
    fn kept_run<'l>() -> (Run<'l>, Calls) {
        let calls: Calls = Rc::default();
        let kept = calls.clone();
        (Rc::new(move |call| kept.borrow_mut().push(call)), calls)
    }
    #[test]
    fn the_bus_opens_off_the_loop_calls_wait_for_it_and_the_first_list_is_ready_news() {
        let loop_ = EventLoop::<()>::try_new().unwrap();
        let (client, _peer) = UnixStream::pair().unwrap();
        let (hub, events, _) = rig(&loop_.handle(), vec![client]);
        hub.state.borrow_mut().queued = Some(Vec::new());
        // Asked before the bus is open: kept, nothing fails, nothing is told.
        let ticket = hub.start(request()).unwrap();
        hub.run(Call::Journal("j".into()));
        assert!(events.borrow().is_empty());
        let (run, calls) = kept_run();
        hub.opened(Ok((run, vec![unit("a", "active"), unit("b", "activating")])));
        assert!(matches!(&calls.borrow()[..], [Call::Start(t, ..), Call::Journal(j)] if *t == ticket && j == "j"), "the kept calls go, in order");
        assert!(matches!(&events.borrow()[..], [SessionEvent::UnitsReady(Ok(live))] if *live == vec!["a".to_string()]),
            "the first list is compared and the window learns what it is attached to: {:?}", events.borrow());
        hub.run(Call::Journal("k".into()));
        assert_eq!(calls.borrow().len(), 3, "after the opening a call goes at once");
        // The connection closed and was opened again: the manager is back, its list compared.
        hub.unit_event(UnitEvent::Lost("the session bus connection closed".into()));
        let (run, again) = kept_run();
        hub.opened(Ok((run, Vec::new())));
        let seen = events.borrow().clone();
        assert!(matches!(&seen[1..], [SessionEvent::UnitsLost(_), SessionEvent::UnitsBack, SessionEvent::Removed(gone, _)] if gone == "a"), "{seen:?}");
        hub.run(Call::Journal("l".into()));
        assert_eq!((calls.borrow().len(), again.borrow().len()), (3, 1), "the calls go over the new connection");
        // It closed once more and the bus is not there: lost, and a start says so.
        hub.opened(Err("no bus".into()));
        assert!(matches!(events.borrow().last(), Some(SessionEvent::UnitsLost(why)) if why == "no bus"));
        assert!(hub.start(request()).is_err());
    }
    #[test]
    fn a_bus_that_cannot_be_reached_at_the_start_answers_the_kept_calls_and_is_ready_news() {
        let loop_ = EventLoop::<()>::try_new().unwrap();
        let (hub, events, _) = rig(&loop_.handle(), Vec::new());
        hub.state.borrow_mut().queued = Some(Vec::new());
        let ticket = hub.start(request()).unwrap();
        hub.opened(Err("no bus".into()));
        let seen = events.borrow().clone();
        assert!(matches!(&seen[..], [SessionEvent::Started(t, Err(why)), SessionEvent::UnitsReady(Err(ready))] if *t == ticket && why.to_string().contains("no bus") && ready == "no bus"), "{seen:?}");
        assert!(hub.state.borrow().starting.is_empty(), "the start is not waited for any more");
        assert!(hub.start(request()).is_err(), "nothing to send a start with");
    }
    #[test]
    fn a_started_unit_that_went_while_the_manager_was_away_is_removed_by_the_comparison() {
        let loop_ = EventLoop::<()>::try_new().unwrap();
        let (hub, events, _) = rig(&loop_.handle(), Vec::new());
        let calls = keep_calls(&hub);
        let ticket = hub.start(request()).unwrap();
        let id = first_id(&calls);
        hub.answer(SessionEvent::Started(ticket, Ok(PendingSession { id: id.clone(), job: 3 })));
        // The manager left before the unit was attached, and came back without it.
        hub.unit_event(UnitEvent::Lost("bus".into()));
        hub.unit_event(UnitEvent::Listed(Ok(Vec::new())));
        let seen = events.borrow().clone();
        assert!(matches!(&seen[..], [SessionEvent::Started(..), SessionEvent::UnitsLost(_), SessionEvent::UnitsBack, SessionEvent::Removed(gone, None)] if *gone == id), "{seen:?}");
        // Told once: the next comparison has nothing to say of it.
        hub.unit_event(UnitEvent::Listed(Ok(Vec::new())));
        assert_eq!(events.borrow().len(), seen.len() + 1, "only UnitsBack");
    }
    #[test]
    fn the_manager_leaving_is_news_and_its_return_compares_the_list_once() {
        let loop_ = EventLoop::<()>::try_new().unwrap();
        let pairs: Vec<_> = (0..3).map(|_| UnixStream::pair().unwrap()).collect();
        let (clients, _peers): (Vec<_>, Vec<_>) = pairs.into_iter().unzip();
        let (hub, events, calls) = rig(&loop_.handle(), clients);
        hub.unit_event(up("a"));
        hub.unit_event(up("b"));
        hub.unit_event(UnitEvent::Lost("bus".into()));
        hub.unit_event(UnitEvent::Listed(Ok(vec![unit("a", "active"), unit("c", "active"), unit("d", "activating")])));
        let seen = events.borrow().clone();
        assert!(matches!(&seen[..], [SessionEvent::UnitsLost(why), SessionEvent::UnitsBack, SessionEvent::Removed(gone, None)]
            if why == "bus" && gone == "b"), "{seen:?}");
        assert_eq!(sorted(hub.live_ids()), vec!["a", "c"], "a kept, b gone, c attached, d is still starting");
        assert_eq!(calls.get(), 4, "a and b once, then c and d; a is not connected twice");
        hub.unit_event(UnitEvent::Listed(Err("no manager".into())));
        assert!(matches!(events.borrow().last(), Some(SessionEvent::UnitsLost(why)) if why == "no manager"));
    }
}
