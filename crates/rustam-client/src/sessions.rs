use crate::{conn::{Conn, ConnEvent}, units::{UnitEvent, UnitInfo, UnitSource}};
use calloop::LoopHandle;
use rustam_proto::{frame::Message, osc7501::StreamStatus, Agents, Alive, Pasted, ProgramState, Welcome};
use std::{cell::RefCell, collections::{HashMap, HashSet}, rc::Rc};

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
    /// Sessions can no longer be heard start and end: the bus connection closed or the systemd manager left the bus.
    UnitsLost(String),
    /// The manager is back on the bus: subscribed again and its list compared once (units gone meanwhile come next as
    /// `Removed`, new ones are attached).
    UnitsBack }
/// How the window opens an observer connection to a session (a test hands out its own streams).
type Connect<'l, D> = Rc<dyn Fn(&LoopHandle<'l, D>, &str, Box<dyn FnMut(ConnEvent) + 'l>) -> Result<Conn<'l, D>, String> + 'l>;
struct State<'l, D> {
    handle: LoopHandle<'l, D>, connect: Connect<'l, D>, conns: HashMap<String, Conn<'l, D>>, info: HashMap<String, SessionInfo>,
    /// The sessions that said `Closing` on their open connection.
    closing: HashSet<String>,
}
/// The handler lives apart from the state: it is called with the state released, so it may call `Sessions::get`.
type Emit<'l> = Rc<RefCell<Box<dyn FnMut(SessionEvent) + 'l>>>;
/// What a failed connection means: a unit still starting has no socket yet (its start job attaches it later); a unit
/// that is up should have taken the observer, and its failure is news.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Expect { Starting, Up }
fn attach<'l, D: 'l>(state: &Rc<RefCell<State<'l, D>>>, emit: &Emit<'l>, id: String, expect: Expect) {
    if let Err(reason) = connect(state, emit, &id) && expect == Expect::Up {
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
                state_event.borrow_mut().info.insert(event_id.clone(), SessionInfo::from(&w));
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
        let state = State { handle: handle.clone(), connect, conns: HashMap::new(), info: HashMap::new(), closing: HashSet::new() };
        Self { state: Rc::new(RefCell::new(state)), emit: Rc::new(RefCell::new(Box::new(on_event))) }
    }
    fn emit(&self, event: SessionEvent) { (self.emit.borrow_mut())(event); }
    fn unit_event(&self, event: UnitEvent) {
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
        let last = { let mut state = self.state.borrow_mut(); state.conns.remove(&id); state.closing.remove(&id); state.info.remove(&id) };
        self.emit(SessionEvent::Removed(id, last));
    }
    /// The list of units is the truth: a session known here and not listed is gone; a listed one is attached (an active
    /// one must take the observer; one not active yet is attached by its start job).
    fn reconcile(&self, units: Vec<UnitInfo>) {
        let gone: Vec<String> = {
            let state = self.state.borrow();
            let listed: HashSet<&str> = units.iter().map(|unit| unit.id.as_str()).collect();
            let known: HashSet<&String> = state.conns.keys().chain(state.info.keys()).collect();
            let mut gone: Vec<String> = known.into_iter().filter(|id| !listed.contains(id.as_str())).cloned().collect();
            gone.sort();
            gone
        };
        for id in gone { self.remove(id); }
        for unit in units {
            let expect = if unit.active_state == "active" { Expect::Up } else { Expect::Starting };
            attach(&self.state, &self.emit, unit.id, expect);
        }
    }
    fn reconnect(&self, id: &str) -> Result<(), String> { connect(&self.state, &self.emit, id) }
    fn send(&self, id: &str, message: Message) -> Result<(), String> {
        let mut state = self.state.borrow_mut();
        let sent = state.conns.get_mut(id).ok_or_else(|| format!("no connection to session {id}"))?.send(message);
        // A failed send has closed the connection: its record goes, so the session can be attached again.
        if sent.is_err() { state.conns.remove(id); state.closing.remove(id); }
        sent
    }
    fn get(&self, id: &str) -> Option<SessionInfo> { self.state.borrow().info.get(id).cloned() }
    fn live_ids(&self) -> Vec<String> { self.state.borrow().conns.keys().cloned().collect() }
}
pub struct Sessions<'l, D> { hub: Hub<'l, D>, _units: UnitSource<'l, D> }
impl<'l, D: 'l> Sessions<'l, D> {
    pub fn new(handle: &LoopHandle<'l, D>, on_event: impl FnMut(SessionEvent) + 'l) -> Result<Self, String> {
        let connect: Connect<'l, D> = Rc::new(|handle: &LoopHandle<'l, D>, id: &str, on_event: Box<dyn FnMut(ConnEvent) + 'l>|
            Conn::observer(handle, id, on_event));
        let hub = Hub::new(handle, connect, on_event);
        let units_hub = hub.clone();
        let (units, initial) = UnitSource::new(handle, move |event| units_hub.unit_event(event))?;
        hub.reconcile(initial);
        Ok(Self { hub, _units: units })
    }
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
    fn a_failed_send_takes_the_dead_record_away() {
        let loop_ = EventLoop::<()>::try_new().unwrap();
        let (client, peer) = UnixStream::pair().unwrap();
        let (hub, _, _) = rig(&loop_.handle(), vec![client]);
        hub.unit_event(up("a"));
        drop(peer);
        assert!(hub.send("a", Message::WhoIsAlive).is_err());
        assert!(hub.live_ids().is_empty(), "a session whose connection broke can be attached again");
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
