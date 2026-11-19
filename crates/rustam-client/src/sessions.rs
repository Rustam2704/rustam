use crate::{conn::{Conn, ConnEvent}, units::{UnitEvent, UnitSource}};
use calloop::LoopHandle;
use rustam_proto::{frame::Message, osc7501::StreamStatus, Agents, Alive, Pasted, ProgramState, Welcome};
use std::{cell::RefCell, collections::HashMap, rc::Rc};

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
    Pasted(String, Pasted) }
struct State<'l, D> {
    handle: LoopHandle<'l, D>, conns: HashMap<String, Conn<'l, D>>, info: HashMap<String, SessionInfo>,
}
/// The handler lives apart from the state: it is called with the state released, so it may call `Sessions::get`.
type Emit<'l> = Rc<RefCell<Box<dyn FnMut(SessionEvent) + 'l>>>;
fn attach<'l, D: 'l>(state: &Rc<RefCell<State<'l, D>>>, emit: &Emit<'l>, id: String) {
    if state.borrow().conns.contains_key(&id) { return; }
    let handle = state.borrow().handle.clone();
    let state_event = state.clone();
    let emit = emit.clone();
    let event_id = id.clone();
    match Conn::observer(&handle, &id, move |event| {
        let outs: Vec<SessionEvent> = match event {
            ConnEvent::Message(Message::Welcome(w)) => {
                state_event.borrow_mut().info.insert(event_id.clone(), SessionInfo::from(&w));
                vec![SessionEvent::Added(event_id.clone(), w)]
            }
            ConnEvent::Message(Message::Bell) => vec![SessionEvent::Bell(event_id.clone())],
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
            ConnEvent::Closed(_) => { state_event.borrow_mut().conns.remove(&event_id); Vec::new() }
        };
        for out in outs { (emit.borrow_mut())(out); }
    }) {
        Ok(conn) => { state.borrow_mut().conns.insert(id, conn); },
        Err(_) => { /* The unit can still be starting; its UnitNew signal will retry. */ }
    }
}
pub struct Sessions<'l, D> { state: Rc<RefCell<State<'l, D>>>, _units: UnitSource<'l, D> }
impl<'l, D: 'l> Sessions<'l, D> {
    pub fn new(handle: &LoopHandle<'l, D>, on_event: impl FnMut(SessionEvent) + 'l) -> Result<Self, String> {
        let state = Rc::new(RefCell::new(State { handle: handle.clone(), conns: HashMap::new(), info: HashMap::new() }));
        let emit: Emit<'l> = Rc::new(RefCell::new(Box::new(on_event)));
        let (state_units, emit_units) = (state.clone(), emit.clone());
        let (units, initial) = UnitSource::new(handle, move |event| match event {
            UnitEvent::Appeared(id) | UnitEvent::JobDone { id, ok: true, .. } => attach(&state_units, &emit_units, id),
            UnitEvent::Gone(id) => {
                let last = { let mut state = state_units.borrow_mut(); state.conns.remove(&id); state.info.remove(&id) };
                (emit_units.borrow_mut())(SessionEvent::Removed(id, last));
            }
            UnitEvent::JobDone { job, ok: false, .. } => (emit_units.borrow_mut())(SessionEvent::StartFailed(job)),
        })?;
        for unit in initial { attach(&state, &emit, unit.id); }
        Ok(Self { state, _units: units })
    }
    /// Send one message to a session through this window's observer connection (`WhoIsAlive`, `End`, `Remove`).
    pub fn send(&self, id: &str, message: Message) -> Result<(), String> {
        self.state.borrow_mut().conns.get_mut(id).ok_or_else(|| format!("no connection to session {id}"))?.send(message)
    }
    pub fn get(&self, id: &str) -> Option<SessionInfo> { self.state.borrow().info.get(id).cloned() }
    /// The sessions the window is connected to as an observer right now (units that are still starting are not there yet).
    pub fn live_ids(&self) -> Vec<String> { self.state.borrow().conns.keys().cloned().collect() }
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
}
