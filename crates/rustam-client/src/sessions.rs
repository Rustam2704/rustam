use std::fs;
use crate::{budget::{Budget, BudgetWatch, Consumer, Hold, Rule}, conn::{Conn, ConnEvent}, journal::SessionRecord, launch::{DaemonFailure, PendingSession, SessionRequest, StartError}, units::{BusNews, UnitEvent, UnitInfo, UnitSource}};
use calloop::{channel, LoopHandle, RegistrationToken};
use rustam_proto::{unit::MemoryLimits, frame::Message, osc7501::StreamStatus, Agents, Alive, Pasted, ProgramState, Welcome};
use std::{cell::RefCell, collections::{HashMap, HashSet}, path::PathBuf, rc::Rc};
use zbus::blocking::Connection;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub program_state: Option<ProgramState>, pub stream_status: Option<StreamStatus>, pub agents: Agents,
    pub title: Option<String>, pub program: Option<String>, pub cwd: Option<String>, pub pid: Option<u32>,
    pub claude_session_id: Option<String>,
    /// Whether the program is at work, as the session sees it for a program that does not tell its own status, and the
    /// command a shell runs (`rustam_proto::Activity`); `None` from a session older than it, and for Claude Code.
    pub activity: Option<rustam_proto::Activity>,
    /// What the session's program is (version and commit), as its welcome told; `None` from a session older than it.
    pub build: Option<rustam_proto::build::Build>,
    /// Whether the program is Claude Code, as the session's launcher told the session (`Welcome::claude`); `None` from
    /// a session older than it.
    pub claude: Option<bool>,
}
/// The session's own status, the one of its main turn. Claude Code writes a status line per agent: the main turn's
/// without an `id`, each subagent's with `id=<agent id>`. A session started before 26.11 still hands every line on
/// (the last of them in its welcome too), so the window takes only the main turn's; the subagents are the agent set's.
fn main_turn(status: &StreamStatus) -> bool { status.id.is_none() }
/// A main turn's status that tells something: `clear` tells nothing.
fn told(status: &StreamStatus) -> bool { main_turn(status) && status.state != rustam_proto::osc7501::StreamState::Clear }
impl From<&Welcome> for SessionInfo {
    fn from(w: &Welcome) -> Self { Self { program_state: w.state.clone(), stream_status: w.stream_status.clone().filter(told), agents: w.agents.clone(),
        title: w.title.clone(), program: w.program_name.clone(), cwd: w.cwd.clone(), pid: w.program_pid,
        claude_session_id: w.claude_session_id.clone(), activity: w.activity.clone(), build: w.build.clone(), claude: w.claude } }
}
impl SessionInfo {
    pub fn apply(&mut self, message: &Message) -> bool {
        match message {
            Message::ProgramState(s) => self.program_state = Some(s.clone()),
            // `clear` takes the status back: nothing is told (also the session's own word once the program that told
            // is gone from its shell's terminal, hour-crit-05 B3).
            Message::StreamStatus(s) if main_turn(s) => self.stream_status = told(s).then(|| s.clone()),
            Message::Agents(a) => self.agents = a.clone(),
            Message::Title(t) => self.title = Some(t.title.clone()),
            Message::Alive(a) => self.agents = a.agents.clone(),
            Message::ClaudeSession(c) => self.claude_session_id = Some(c.id.clone()),
            Message::Activity(a) => self.activity = Some(a.clone()),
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
    /// The daemon a start needed (Codex's app server, Claude Code's daemon) could not be started; the session was started
    /// all the same (its program raises the daemon itself). Told just before that start's `Started`, once per failed start
    /// of the daemon: the launches that follow with the same program wait for no start of it.
    DaemonFailed(DaemonFailure),
    /// The answer to `Sessions::stop` of this session, or to `Sessions::stop_unit_named` (the unit's name).
    Stopped(String, Result<(), String>),
    /// What the journal holds of this session (`Sessions::journal`).
    Journal(String, Result<Option<SessionRecord>, String>),
    /// The answer to `Sessions::focus`.
    Focused(Result<(), String>),
    /// The work slice's reading changed (or was read for the first time): the budget of all heavy work of all sessions
    /// (`budget::BudgetWatch`, told by inotify on the slice's `memory.events` and after this window's own actions).
    Budget(Budget),
    /// The answer to `Sessions::set_budget`: whether the slice was given its budget and started. A fresh `Budget` follows.
    BudgetSet(Result<(), String>),
    /// The children the main window has paused before the fence now (`budget::to_pause`), told whenever the set changes: a
    /// pause, its lift (the pressure went, the owner's Resume or Stop), a child gone, and once after a start that found marks
    /// of an earlier window. The window's one desktop notification per pause follows it (`rustam-tray::notify`).
    FencePaused(Vec<PausedChild>) }
/// A child paused before the fence, as `SessionEvent::FencePaused` names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PausedChild { pub unit: String, pub session: Option<String>, pub command: String }

/// Whether the window can talk to the sessions it found at its start, from the news it takes (`SessionEvent`): the
/// first `UnitsReady(Ok(ids))` names the sessions it attaches to, and each of them is settled by its `Added` (attached),
/// or by `ConnectFailed`, `Removed` or `Disconnected` (not attached) — the first of these that comes counts. Sessions that
/// appear later are not part of it. News of a listed session may come before the list itself (a failed connection is told
/// while the list is compared), so what settled a session before the list is kept until the list comes.
#[derive(Debug, Default)]
pub struct Attaching {
    /// Settled before the list came: session → attached. Kept only until the list (or its failure) comes.
    early: HashMap<String, bool>,
    /// The listed sessions: `None` while one is not settled.
    listed: Option<HashMap<String, Option<bool>>>,
    /// The bus could not be reached: the window is never ready.
    failed: bool,
}

impl Attaching {
    /// Takes one piece of news.
    pub fn event(&mut self, event: &SessionEvent) {
        match event {
            SessionEvent::UnitsReady(Ok(ids)) if self.listed.is_none() && !self.failed => {
                let mut early = std::mem::take(&mut self.early);
                self.listed = Some(ids.iter().map(|id| (id.clone(), early.remove(id))).collect());
            }
            SessionEvent::UnitsReady(Err(_)) if self.listed.is_none() => { self.failed = true; self.early.clear(); }
            SessionEvent::Added(id, _) => self.settle(id, true),
            SessionEvent::ConnectFailed(id, _) | SessionEvent::Removed(id, _) | SessionEvent::Disconnected { id, .. } => self.settle(id, false),
            _ => {}
        }
    }
    fn settle(&mut self, id: &str, attached: bool) {
        match &mut self.listed {
            Some(listed) => { if let Some(state) = listed.get_mut(id) { state.get_or_insert(attached); } }
            None if self.failed => {}
            None => { self.early.entry(id.to_owned()).or_insert(attached); }
        }
    }
    /// The list came and it was empty, or one session of it is attached: the window has shown that it can talk to a
    /// session. It does not wait for the others: a session that hangs answers nothing for ever and is no fault of the
    /// window (waiting for every session, a new build was refused for one stopped session and the owner was left with no
    /// window, 30.11). "Sessions were listed and none is attached" stays not ready, whether they failed or are silent.
    pub fn ready(&self) -> bool {
        let Some(listed) = &self.listed else { return false };
        listed.is_empty() || listed.values().any(|state| *state == Some(true))
    }
    /// Every listed session is settled, attached or not (a failure is the session's, not the window's), or the bus could
    /// not be reached at all: everything the start found has been gone through.
    pub fn settled(&self) -> bool {
        self.failed || self.listed.as_ref().is_some_and(|listed| listed.values().all(Option::is_some))
    }
}

#[cfg(test)]
mod attaching_tests {
    use super::*;

    fn added(id: &str) -> SessionEvent {
        let welcome = Welcome { proto: 1, id: Some(id.to_owned()), program_pid: None, program_name: None, cwd: None, title: None, state: None, claude_session_id: None, agents: Agents::default(), stream_status: None, activity: None, cols: None, rows: None, build: None, claude: None };
        SessionEvent::Added(id.to_owned(), welcome)
    }
    fn failed(id: &str) -> SessionEvent { SessionEvent::ConnectFailed(id.to_owned(), "no".into()) }
    fn list(ids: &[&str]) -> SessionEvent { SessionEvent::UnitsReady(Ok(ids.iter().map(|id| (*id).to_owned()).collect())) }
    fn run(events: Vec<SessionEvent>) -> Vec<bool> {
        let mut attaching = Attaching::default();
        events.iter().map(|event| { attaching.event(event); attaching.ready() }).collect()
    }

    #[test]
    fn nothing_is_ready_before_the_list_and_an_empty_list_is_ready_at_once() {
        assert_eq!(run(vec![added("a"), failed("b"), list(&[])]), [false, false, true]);
        assert!(!Attaching::default().ready());
    }

    #[test]
    fn the_first_attached_session_is_enough_and_a_silent_one_is_not_waited_for() {
        assert_eq!(run(vec![list(&["a", "b"]), added("a"), added("b")]), [false, true, true]);
        // "b" hangs and never answers: the window is ready all the same
        assert_eq!(run(vec![list(&["a", "b"]), added("a")]), [false, true]);
        // a silent session alone is not a session the window has talked to
        assert_eq!(run(vec![list(&["a"])]), [false]);
    }

    #[test]
    fn settled_waits_for_every_listed_session_attached_or_failed() {
        let settled = |events: Vec<SessionEvent>| {
            let mut attaching = Attaching::default();
            events.iter().map(|event| { attaching.event(event); attaching.settled() }).collect::<Vec<_>>()
        };
        assert!(!Attaching::default().settled());
        assert_eq!(settled(vec![added("a"), list(&["a", "b"]), failed("b")]), [false, false, true], "settled before the list counts");
        assert_eq!(settled(vec![list(&["a", "b"]), added("a")]), [false, false], "a silent session keeps it unsettled, unlike ready");
        assert_eq!(settled(vec![list(&[])]), [true]);
        assert_eq!(settled(vec![SessionEvent::UnitsReady(Err("no bus".into()))]), [true], "nothing can be gone through");
    }

    #[test]
    fn one_attached_and_one_failed_is_ready_and_all_failed_never_is() {
        assert_eq!(run(vec![list(&["a", "b"]), failed("b"), added("a")]), [false, false, true]);
        assert_eq!(run(vec![list(&["a", "b"]), failed("a"), failed("b")]), [false, false, false]);
    }

    #[test]
    fn a_session_that_goes_or_drops_before_it_is_attached_is_settled_as_not_attached() {
        let removed = SessionEvent::Removed("b".into(), None);
        let dropped = SessionEvent::Disconnected { id: "a".into(), reason: "x".into(), ending: false };
        assert_eq!(run(vec![list(&["a", "b"]), removed.clone(), added("a")]), [false, false, true]);
        assert_eq!(run(vec![list(&["a", "b"]), dropped.clone(), removed]), [false, false, false]);
        // The first word counts: an attached session that drops later stays attached.
        assert_eq!(run(vec![list(&["a"]), added("a"), dropped]), [false, true, true]);
    }

    #[test]
    fn sessions_that_are_not_in_the_list_change_nothing() {
        assert_eq!(run(vec![list(&["a"]), added("later"), failed("other"), added("a")]), [false, false, false, true]);
        assert_eq!(run(vec![list(&["a"]), failed("a"), added("later")]), [false, false, false]);
    }

    #[test]
    fn news_that_came_before_the_list_counts_for_the_sessions_the_list_names() {
        assert_eq!(run(vec![failed("b"), added("a"), list(&["a", "b"])]), [false, false, true]);
        assert_eq!(run(vec![failed("a"), failed("x"), list(&["a"])]), [false, false, false]);
    }

    #[test]
    fn a_bus_that_could_not_be_reached_is_never_ready_and_a_second_list_changes_nothing() {
        assert_eq!(run(vec![SessionEvent::UnitsReady(Err("no bus".into())), list(&[]), added("a")]), [false, false, false]);
        assert_eq!(run(vec![list(&["a"]), list(&[]), added("a")]), [false, false, true]);
    }
}
/// The number of a start asked with `Sessions::start`, given back with its answer (`SessionEvent::Started`).
pub type Ticket = u64;
/// A blocking call of the window, made on a worker thread (`Sessions` runs each on a thread of its own).
#[derive(Debug, Clone)]
pub enum Call { Start(Ticket, [String; 3], Box<SessionRequest>), Stop(String), Journal(String), Focus(Vec<u32>),
    /// The work slice: `Some` gives it its budget and starts it, `None` only looks whether it is there; either way the
    /// answer says where its cgroup is.
    Budget(Option<MemoryLimits>),
    /// Stop a unit by its name (a heavy command's scope, a whole session's unit).
    StopUnit(String),
    /// Stop a child of the work slice at this cgroup: its brake let go, thawed, stopped (`memory::stop_child_on`).
    StopChild(PathBuf, String),
    /// Put the targeted brake in place on the work slice at this cgroup (`budget::hold`; `memory::hold_on`).
    Hold(PathBuf, Hold),
    /// The list of the manager's units as a reload left them (`UnitEvent::Reloaded`); the number is the asking's, given
    /// back with the answer.
    Units(u64) }
/// What a call answers on the worker: an event of the window, or where the work slice's cgroup is (the loop starts following
/// it; only the bus knows the path).
#[derive(Debug, Clone)]
enum Reply { Event(Box<SessionEvent>),
    /// A start's answer (`SessionEvent::Started`) and the daemon it needed that could not be started, told first.
    Start(Option<DaemonFailure>, Box<SessionEvent>),
    Slice { asked: bool, cgroup: Result<PathBuf, String> }, Held(Result<(), String>),
    /// The list of units asked with `Call::Units` under this number.
    Units(u64, Result<Vec<UnitInfo>, String>) }
impl Call {
    /// The call itself, on the window's bus connection; its answer is what the window gets.
    fn run(self, connection: &Connection) -> Reply {
        Reply::Event(Box::new(match self {
            Call::Start(ticket, ids, request) => {
                let (daemon, started) = crate::launch::start_on(connection, &request, &ids);
                return Reply::Start(daemon, Box::new(SessionEvent::Started(ticket, started)));
            }
            Call::Stop(id) => { let result = crate::units::stop_on(connection, &id); SessionEvent::Stopped(id, result) }
            Call::StopUnit(unit) => { let result = crate::units::stop_unit_on(connection, &unit); SessionEvent::Stopped(unit, result) }
            Call::StopChild(cgroup, unit) => { let result = crate::memory::stop_child_on(connection, &cgroup, &unit); SessionEvent::Stopped(unit, result) }
            Call::Journal(id) => { let result = crate::journal::read_session(&id); SessionEvent::Journal(id, result) }
            Call::Focus(pids) => SessionEvent::Focused(crate::focus::activate_window_on(&pids, Some(connection))),
            Call::Budget(limits) => return Reply::Slice { asked: limits.is_some(), cgroup: crate::memory::work_slice_on(connection, limits.as_ref()) },
            Call::Hold(cgroup, hold) => return Reply::Held(crate::memory::hold_on(connection, &cgroup, &hold)),
            Call::Units(asked) => return Reply::Units(asked, crate::units::relist(connection)),
        }))
    }
    /// The answer a call gets when it cannot be made (its worker panicked, the bus could not be reached): an error, so
    /// nothing waits for it forever. A look for the slice that fails says nothing (the slice is not there to follow).
    fn failed(self, why: &str) -> Reply {
        Reply::Event(Box::new(match self {
            Call::Start(ticket, ..) => SessionEvent::Started(ticket, Err(why.into())),
            Call::Stop(id) | Call::StopUnit(id) | Call::StopChild(_, id) => SessionEvent::Stopped(id, Err(why.into())),
            Call::Journal(id) => SessionEvent::Journal(id, Err(why.into())),
            Call::Focus(_) => SessionEvent::Focused(Err(why.into())),
            Call::Budget(limits) => return Reply::Slice { asked: limits.is_some(), cgroup: Err(why.into()) },
            Call::Hold(..) => return Reply::Held(Err(why.into())),
            Call::Units(asked) => return Reply::Units(asked, Err(why.into())),
        }))
    }
    /// Whether the call is made to the systemd manager (a start, a stop): it cannot be while the manager is off the bus.
    /// The journal is read from its files and a window is brought forward by its compositor: those go on meanwhile.
    fn needs_manager(&self) -> bool { matches!(self, Call::Start(..) | Call::Stop(_) | Call::StopUnit(_) | Call::StopChild(..) | Call::Budget(_) | Call::Hold(..) | Call::Units(_)) }
}
/// How a call is sent off (a worker thread; a test keeps the calls and answers them when it likes).
type Run<'l> = Rc<dyn Fn(Call) + 'l>;
/// The answer of a call to the manager while it is off the bus (its name has no owner) and the connection is open.
const AWAY: &str = "systemd bus reconnecting: the systemd manager left the session bus and is not back yet";
/// The answer of a call when there is no bus connection and none can be asked for (a hub without a bus reader).
const NOT_CONNECTED: &str = "the session bus is not connected";
/// Where the window's bus connection is, for the blocking calls (the bus reader's news moves it; `Hub::run` reads it).
enum Bus<'l> {
    /// Being opened: at the window's start (`first`), after the open connection closed (the reader opens it again), or
    /// on a call made while it was down. The calls asked meanwhile wait here and go once it is open, in their order;
    /// they get the error of the opening when it fails.
    Opening { first: bool, queued: Vec<Call> },
    /// Open, the manager on it: a call goes at once.
    Open(Run<'l>),
    /// Open, but the manager left the bus (`UnitEvent::Lost`); its return is listed (`UnitEvent::Listed`). A call to the
    /// manager is answered with `AWAY`; the others go.
    Away(Run<'l>),
    /// No connection and no bus reader (the opening failed, or the reader would not open a dropped connection again):
    /// the next call asks for a new reader (`State::restart`) and waits as in `Opening`.
    Down,
}
/// What the unit of a start on its way said before systemd's answer: kept until the answer is told.
enum Held { Unit(UnitEvent), Listed(UnitInfo) }
/// A start sent and not answered yet: its ticket, the ids of its tries, what its units said meanwhile.
struct Starting { ticket: Ticket, ids: [String; 3], held: Vec<Held> }
fn unit_id(event: &UnitEvent) -> Option<&str> {
    match event { UnitEvent::Appeared(id) | UnitEvent::Gone(id) | UnitEvent::JobDone { id, .. } => Some(id), UnitEvent::Lost(_) | UnitEvent::Listed(_) | UnitEvent::Reloading | UnitEvent::Reloaded => None }
}
/// Where a reload of the manager stands for this window. Its owner is `Hub::unit_event`; every way out of a reload ends
/// in `Idle`: the list asked at its end (`Hub::reply`), a list from elsewhere or the manager leaving the bus
/// (`UnitEvent::Listed`, `Lost`), the bus connection closing (`Hub::closed`).
enum Reload {
    Idle,
    /// The manager reloads (`UnitEvent::Reloading`): units seen to go or come are its reload, not sessions that ended
    /// or started, and are dropped; the list read after it tells what really went or came.
    Going,
    /// The reload ended (`UnitEvent::Reloaded`) and the list of units as it left them is asked for (`Call::Units` with
    /// this number). The units' news that comes before the answer (`held`) was said by the manager after the reload:
    /// it waits and is told after the list, in its order, so nothing the list does not know yet is undone by it. A
    /// reload that begins before the answer ends this wait: its own list will be newer than every coming and going
    /// kept here, so those are dropped as its own are, and the ends of start jobs are told at once (critic 27.11, B2).
    Listing { asked: u64, held: Vec<UnitEvent> },
}
/// How the window opens an observer connection to a session (a test hands out its own streams).
type Connect<'l, D> = Rc<dyn Fn(&LoopHandle<'l, D>, &str, Box<dyn FnMut(ConnEvent) + 'l>) -> Result<Conn<'l, D>, String> + 'l>;
struct State<'l, D> {
    handle: LoopHandle<'l, D>, connect: Connect<'l, D>, conns: HashMap<String, Conn<'l, D>>, info: HashMap<String, SessionInfo>,
    /// The sessions that said `Closing` on their open connection.
    closing: HashSet<String>,
    /// A reload of the manager and the list read after it (`Reload`).
    reload: Reload,
    /// The number of the last list asked with `Call::Units`.
    lists: u64,
    /// The starts sent and not answered (`Sessions::start`); the news of their units waits in them for the answer.
    starting: Vec<Starting>,
    /// The sessions this window started (systemd answered) that are not attached yet: a list of units without one of
    /// them says it is gone (`reconcile`), as for the attached ones. Cleared by its `Added`, `Removed`, `ConnectFailed`.
    launched: HashSet<String>,
    /// The sessions told gone (`SessionEvent::Removed`) and not seen again since: the list of units and the unit's own
    /// news may both say a session is gone, and it is told once. A start, an attach or a listed unit of the id (`connect`,
    /// `answer`) makes it new again. One short id per session that ended in this window's life.
    told_gone: HashSet<String>,
    next_ticket: Ticket,
    /// The window's bus connection, for the blocking calls.
    bus: Bus<'l>,
    /// Starts a new bus reader (`UnitSource::restarter`) when a call is made while the bus is `Down`; `None` in a hub
    /// without one (a call then gets `NOT_CONNECTED`).
    restart: Option<Rc<dyn Fn() + 'l>>,
    /// The watch of the work slice's budget (`Sessions` makes it; a hub of a test has none). Reads happen only on its
    /// inotify events and after this window's own actions on the slice.
    budget: Option<Rc<BudgetWatch<'l, D>>>,
    /// The budget this window owns (`set_budget`: only the main window): with it, each reading of the slice decides who is
    /// held (`budget::hold`). `None`: the window only looks.
    governor: Option<Rule>,
    /// A `Call::Hold` is on its way: no second one until it is answered (the answer reads the slice again).
    holding: bool,
    /// The last failure of a hold, told once in the journal (not again on each reading while it lasts).
    hold_failed: Option<String>,
    /// The children this window froze before the fence (`budget::to_pause`), and those the owner resumed after it (they run
    /// on to the fence and are not paused again). Kept for the children that are still there.
    fence_paused: HashSet<String>,
    spared: HashSet<String>,
    /// The children whose stop this window sent: never paused again (critic 4 B2).
    stopping: HashSet<String>,
    /// What each child used at the last decision: the pause goes to the one that grows (critic 4 B1).
    sizes: HashMap<String, u64>,
    /// Where the marks of the pauses before the fence are kept (`$XDG_RUNTIME_DIR/rustam/fence/<unit>`: `paused` or `spared`),
    /// so that a window that starts again sees and lifts them; `None` in a test hub.
    fence_dir: Option<PathBuf>,
    /// The children paused before the fence as last told (`SessionEvent::FencePaused`); `None` before the first telling.
    told_paused: Option<Vec<PausedChild>>,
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
        let mut state = state.borrow_mut();
        state.told_gone.remove(id);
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
            starting: Vec::new(), launched: HashSet::new(), told_gone: HashSet::new(), next_ticket: 0, bus: Bus::Down, restart: None, budget: None, governor: None, holding: false, hold_failed: None, fence_paused: HashSet::new(), spared: HashSet::new(), stopping: HashSet::new(), sizes: HashMap::new(), fence_dir: None, told_paused: None, reload: Reload::Idle, lists: 0 };
        Self { state: Rc::new(RefCell::new(state)), emit: Rc::new(RefCell::new(Box::new(on_event))) }
    }
    fn emit(&self, event: SessionEvent) { (self.emit.borrow_mut())(event); }
    /// The children as `consumers` reads them, with what the pause before the fence did to each; the marks of children that
    /// are gone are dropped.
    fn marked(&self, mut list: Vec<Consumer>) -> Vec<Consumer> {
        let mut state = self.state.borrow_mut();
        state.fence_paused.retain(|unit| list.iter().any(|c| &c.unit == unit));
        state.spared.retain(|unit| list.iter().any(|c| &c.unit == unit));
        state.stopping.retain(|unit| list.iter().any(|c| &c.unit == unit));
        if let Some(dir) = &state.fence_dir && let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                if !list.iter().any(|c| *c.unit == *entry.file_name()) { let _ = fs::remove_file(entry.path()); }
            }
        }
        for c in &mut list {
            c.fence = if state.stopping.contains(&c.unit) { crate::budget::Fence::Stopping } else if state.spared.contains(&c.unit) { crate::budget::Fence::Spared } else if state.fence_paused.contains(&c.unit) && c.frozen { crate::budget::Fence::Paused } else { crate::budget::Fence::None };
        }
        list
    }
    /// Mark `unit` (`Some("paused")`, `Some("spared")`) or take its mark away, in memory and in the marks' folder.
    fn set_mark(&self, unit: &str, mark: Option<&str>) {
        let mut state = self.state.borrow_mut();
        state.fence_paused.remove(unit);
        state.spared.remove(unit);
        match mark { Some("paused") => { state.fence_paused.insert(unit.to_owned()); } Some(_) => { state.spared.insert(unit.to_owned()); } None => {} }
        if let Some(dir) = &state.fence_dir {
            let file = dir.join(unit);
            let _ = match mark { Some(mark) => fs::create_dir_all(dir).and_then(|()| fs::write(&file, mark)), None => fs::remove_file(&file).or(Ok(())) };
        }
    }
    /// Freeze `unit` because rustam's memory is almost full and read the slice again (the freeze is
    /// no event of `memory.events`).
    fn pause_before_fence(&self, cgroup: &std::path::Path, unit: &str) {
        if let Err(why) = crate::budget::pause_unit(cgroup, unit, true) { eprintln!("rustam: {unit} could not be paused before the fence: {why}"); return; }
        self.set_mark(unit, Some("paused"));
        let (watch, handle) = { let state = self.state.borrow(); (state.budget.clone(), state.handle.clone()) };
        if let Some(watch) = watch { handle.insert_idle(move |_| watch.refresh()); }
    }
    /// The targeted brake (main window only): on a reading of the slice, decide who is held (`budget::hold` over the
    /// children as they are now) and put in place what is not so yet (`budget::changes`). One hold at a time; its answer
    /// reads the slice again. The decision is made from the cgroup files each time, so a window that starts again takes the
    /// holds where they are.
    fn govern(&self, budget: &Budget) {
        let (rule, cgroup) = {
            let state = self.state.borrow();
            let (Some(rule), false) = (state.governor, state.holding) else { return };
            let Some(cgroup) = state.budget.as_ref().and_then(|watch| watch.cgroup()) else { return };
            (rule, cgroup)
        };
        let list = self.marked(crate::budget::consumers(&cgroup));
        let before = std::mem::replace(&mut self.state.borrow_mut().sizes, list.iter().map(|c| (c.unit.clone(), c.current)).collect());
        if let Some(unit) = crate::budget::to_pause(rule, budget, &list, &before) { self.pause_before_fence(&cgroup, &unit); }
        // The pressure has gone: this window's own pauses are lifted and the spared ones may be paused again later.
        for unit in crate::budget::to_unpause(rule, budget, &list) {
            if let Err(why) = crate::budget::pause_unit(&cgroup, &unit, false) { eprintln!("rustam: {unit} could not be resumed: {why}"); continue; }
            self.set_mark(&unit, None);
        }
        if budget.current < rule.budget - rule.budget / 5 {
            for c in list.iter().filter(|c| c.fence == crate::budget::Fence::Spared) { self.set_mark(&c.unit, None); }
        }
        self.tell_paused(&list);
        let Some(change) = crate::budget::changes(&crate::budget::hold(rule, &list), &list, budget.high) else { return };
        self.state.borrow_mut().holding = true;
        self.call(Call::Hold(cgroup, change));
    }
    /// Tell the window which children are paused before the fence now, if that changed: the marks of this window (the main
    /// one, the only one that pauses) over the children `list` has. Only the main window tells (one notification per pause).
    fn tell_paused(&self, list: &[Consumer]) {
        let paused = {
            let mut state = self.state.borrow_mut();
            if state.governor.is_none() { return; }
            let mut paused: Vec<PausedChild> = list.iter().filter(|c| state.fence_paused.contains(&c.unit))
                .map(|c| PausedChild { unit: c.unit.clone(), session: c.session.clone(), command: c.command.clone() }).collect();
            paused.sort_by(|a, b| a.unit.cmp(&b.unit));
            if state.told_paused.as_ref() == Some(&paused) { return; }
            state.told_paused = Some(paused.clone());
            paused
        };
        self.emit(SessionEvent::FencePaused(paused));
    }
    /// `tell_paused` over the children as they are now, once the loop is back (the caller may be the event handler itself).
    fn tell_paused_soon(&self) {
        let hub = self.clone();
        self.state.borrow().handle.insert_idle(move |_| {
            let cgroup = hub.state.borrow().budget.as_ref().and_then(|watch| watch.cgroup());
            if let Some(cgroup) = cgroup { hub.tell_paused(&hub.marked(crate::budget::consumers(&cgroup))); }
        });
    }
    /// Send a blocking call off, or keep it while the bus connection is being opened (`Bus::Opening`; a call made while
    /// it is `Down` asks for a new bus reader and is kept so). The error: why it cannot be made now (the manager is
    /// off the bus, or there is no bus reader to ask); nothing was sent.
    fn run(&self, call: Call) -> Result<(), &'static str> {
        // What to do once the state is released: send the call, or start a new bus reader (its news comes through the
        // loop, never from here).
        let next: Result<Run<'l>, Rc<dyn Fn() + 'l>> = {
            let mut state = self.state.borrow_mut();
            let state = &mut *state;
            match &mut state.bus {
                Bus::Open(run) => Ok(run.clone()),
                Bus::Away(_) if call.needs_manager() => return Err(AWAY),
                Bus::Away(run) => Ok(run.clone()),
                Bus::Opening { queued, .. } => { queued.push(call); return Ok(()); }
                Bus::Down => {
                    let restart = state.restart.clone().ok_or(NOT_CONNECTED)?;
                    state.bus = Bus::Opening { first: false, queued: Vec::new() };
                    Err(restart)
                }
            }
        };
        match next {
            Ok(run) => run(call),
            Err(restart) => {
                if let Bus::Opening { queued, .. } = &mut self.state.borrow_mut().bus { queued.push(call); }
                restart();
            }
        }
        Ok(())
    }
    /// A call asked by the window that is not a start: when it cannot be made now its answer is that error, told once
    /// the loop is back (the caller may be the event handler), as every answer comes from the loop.
    fn call(&self, call: Call) {
        if let Err(why) = self.run(call.clone()) {
            let hub = self.clone();
            self.state.borrow().handle.insert_idle(move |_| hub.reply(call.failed(why)));
        }
    }
    /// The bus reader opened the window's bus connection (`run` sends the calls over it), with its first list of units,
    /// or could not. The first opening: the calls kept meanwhile go (or get its error), the list is compared, and
    /// `UnitsReady` tells what the window is attached to. A later one (the connection had closed, `Closed`, or it was
    /// down and a call asked for it): the manager is back as after the return of its name (`UnitsBack` and the
    /// comparison), then the calls kept meanwhile go; or it is lost (`UnitsLost`), the kept calls get that error, and
    /// the bus is down until the next call.
    fn opened(&self, result: Result<(Run<'l>, Vec<UnitInfo>), String>) {
        let bus = std::mem::replace(&mut self.state.borrow_mut().bus, Bus::Down);
        // An opening comes only after one was asked (`Opening`); anything else holds no calls.
        let (first, queued) = match bus { Bus::Opening { first, queued } => (first, queued), _ => (false, Vec::new()) };
        match result {
            Ok((run, units)) => {
                self.state.borrow_mut().bus = Bus::Open(run.clone());
                if first {
                    for call in queued { run(call); }
                    self.reconcile(units);
                    let live = self.live_ids();
                    self.emit(SessionEvent::UnitsReady(Ok(live)));
                } else {
                    self.emit(SessionEvent::UnitsBack);
                    self.reconcile(units);
                    for call in queued { run(call); }
                }
            }
            Err(reason) if first => {
                for call in queued { self.reply(call.failed(&reason)); }
                self.emit(SessionEvent::UnitsReady(Err(reason)));
            }
            Err(reason) => {
                let why = format!("the systemd bus could not be reconnected: {reason}");
                for call in queued { self.reply(call.failed(&why)); }
                self.emit(SessionEvent::UnitsLost(reason));
            }
        }
    }
    /// The open bus connection closed. `reopening`: the bus reader opens it again (its `Opened` comes next), and the
    /// calls asked meanwhile wait for it instead of going over the dead connection; otherwise the reader has ended and
    /// the bus is down until the next call.
    fn closed(&self, reason: String, reopening: bool) {
        self.state.borrow_mut().bus = if reopening { Bus::Opening { first: false, queued: Vec::new() } } else { Bus::Down };
        // The end of a reload would have come over this connection: the wait for it is over with it.
        let held = self.reload_over();
        self.emit(SessionEvent::UnitsLost(reason));
        for event in held { self.unit_event(event); }
    }
    /// The wait of a reload is over, whichever way: the units' news kept for it, to be told now.
    fn reload_over(&self) -> Vec<UnitEvent> {
        match std::mem::replace(&mut self.state.borrow_mut().reload, Reload::Idle) {
            Reload::Idle | Reload::Going => Vec::new(),
            Reload::Listing { held, .. } => held,
        }
    }
    /// Ask systemd for a session: the ids of its tries are made here, so the news of its unit that comes before the
    /// answer is kept and told after it (`answer`). The answer is `SessionEvent::Started` with this ticket.
    #[cfg(test)]
    fn start(&self, request: SessionRequest) -> Result<Ticket, StartError> { self.start_as(request, crate::launch::start_ids()?) }
    /// The same with the ids of its tries made by the caller (`launch::start_ids`): the window shows the new session's tab
    /// under the first of them before systemd answers.
    fn start_as(&self, request: SessionRequest, ids: [String; 3]) -> Result<Ticket, StartError> {
        let ticket = { let mut state = self.state.borrow_mut(); state.next_ticket += 1; state.next_ticket };
        self.state.borrow_mut().starting.push(Starting { ticket, ids: ids.clone(), held: Vec::new() });
        let Err(why) = self.run(Call::Start(ticket, ids, Box::new(request))) else { return Ok(ticket) };
        self.state.borrow_mut().starting.retain(|s| s.ticket != ticket);
        Err(StartError::from(why))
    }
    /// What a call answered. The work slice's cgroup (a budget set, or the slice looked for): the answer to the set first,
    /// then the slice is followed, which tells its first reading as `Budget`. A look for the slice that found none says
    /// nothing (there is nothing to follow yet).
    fn reply(&self, reply: Reply) {
        match reply {
            Reply::Event(event) => self.answer(*event),
            Reply::Start(daemon, event) => {
                if let Some(failure) = daemon { self.emit(SessionEvent::DaemonFailed(failure)); }
                self.answer(*event);
            }
            // The list a reload's end asked for. Only the answer to the last asking is taken: an earlier one may have
            // been read before a later reload ended. `unit_event` compares it and tells the news kept meanwhile.
            Reply::Units(asked, result) => {
                if matches!(self.state.borrow().reload, Reload::Listing { asked: awaited, .. } if awaited == asked) { self.unit_event(UnitEvent::Listed(result)); }
            }
            Reply::Held(result) => {
                let watch = {
                    let mut state = self.state.borrow_mut();
                    state.holding = false;
                    match result {
                        Ok(()) => state.hold_failed = None,
                        Err(why) => { if state.hold_failed.as_deref() != Some(why.as_str()) { eprintln!("rustam: the memory brake was not put in place: {why}"); } state.hold_failed = Some(why); }
                    }
                    state.budget.clone()
                };
                // The slice as the hold left it: a reading that differs is told (and decided on) again.
                if let Some(watch) = watch { watch.refresh(); }
            }
            Reply::Slice { asked, cgroup } => {
                match &cgroup { Ok(_) if asked => self.emit(SessionEvent::BudgetSet(Ok(()))), Err(why) if asked => self.emit(SessionEvent::BudgetSet(Err(why.clone()))), _ => {} }
                let Ok(cgroup) = cgroup else { return };
                let Some(watch) = self.state.borrow().budget.clone() else { return };
                if let Err(e) = watch.watch(&cgroup) { eprintln!("rustam: the memory budget at {} is not watched: {e}", cgroup.display()); }
            }
        }
    }
    /// The answer of a call. A start's: the ticket's news first, then what its unit said meanwhile, in its order.
    fn answer(&self, event: SessionEvent) {
        let held = match &event {
            SessionEvent::Started(ticket, result) => {
                let mut state = self.state.borrow_mut();
                let held = state.starting.iter().position(|s| s.ticket == *ticket).map(|at| state.starting.remove(at).held).unwrap_or_default();
                if let Ok(pending) = result { state.told_gone.remove(&pending.id); state.launched.insert(pending.id.clone()); }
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
        // A reload unloads and loads every unit again: its `UnitRemoved` and `UnitNew` are no news of a session (the
        // sessions run on). At its end the window asks for the list of units, which tells what the reload really
        // changed; a reload that begins before that answer takes the wait over (the earlier answer is not taken).
        match event {
            UnitEvent::Reloading => {
                let held = self.reload_over();
                self.state.borrow_mut().reload = Reload::Going;
                for event in held { if matches!(event, UnitEvent::JobDone { .. }) { self.unit_event(event); } }
                return;
            }
            UnitEvent::Reloaded => {
                let held = self.reload_over();
                let asked = { let mut state = self.state.borrow_mut(); state.lists += 1; state.reload = Reload::Listing { asked: state.lists, held }; state.lists };
                self.call(Call::Units(asked));
                return;
            }
            _ => {}
        }
        match &mut self.state.borrow_mut().reload {
            Reload::Going if matches!(event, UnitEvent::Appeared(_) | UnitEvent::Gone(_)) => return,
            Reload::Listing { held, .. } if unit_id(&event).is_some() => { held.push(event); return; }
            _ => {}
        }
        // A list of units, or the manager gone from the bus, ends the wait of a reload: the news kept for it follows.
        let held = if matches!(event, UnitEvent::Listed(_) | UnitEvent::Lost(_)) { self.reload_over() } else { Vec::new() };
        if let Some(id) = unit_id(&event) && self.hold(id, || Held::Unit(event.clone())) { return; }
        if let UnitEvent::JobDone { id, ok: false, .. } = &event { self.state.borrow_mut().launched.remove(id); }
        match event {
            UnitEvent::Appeared(id) => attach(&self.state, &self.emit, id, Expect::Starting),
            UnitEvent::JobDone { id, ok: true, .. } => attach(&self.state, &self.emit, id, Expect::Up),
            UnitEvent::Gone(id) => self.remove(id),
            UnitEvent::JobDone { job, ok: false, .. } => self.emit(SessionEvent::StartFailed(job)),
            // The manager left the bus: the calls to it wait for nothing (they are answered `AWAY`) until its name returns.
            // Taken above.
            UnitEvent::Reloading | UnitEvent::Reloaded => {}
            UnitEvent::Lost(reason) => {
                { let mut state = self.state.borrow_mut(); if let Bus::Open(run) = &state.bus { state.bus = Bus::Away(run.clone()); } }
                self.emit(SessionEvent::UnitsLost(reason));
            }
            UnitEvent::Listed(Err(reason)) => self.emit(SessionEvent::UnitsLost(reason)),
            UnitEvent::Listed(Ok(units)) => {
                { let mut state = self.state.borrow_mut(); if let Bus::Away(run) = &state.bus { state.bus = Bus::Open(run.clone()); } }
                self.emit(SessionEvent::UnitsBack);
                self.reconcile(units);
            }
        }
        for event in held { self.unit_event(event); }
    }
    fn remove(&self, id: String) {
        let last = {
            let mut state = self.state.borrow_mut();
            if !state.told_gone.insert(id.clone()) { return; }
            state.conns.remove(&id);
            state.closing.remove(&id);
            state.launched.remove(&id);
            state.info.remove(&id)
        };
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
fn worker_run<'l>(connection: Connection, answers: channel::Sender<Reply>) -> Run<'l> {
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
        let told = hub.clone();
        // Without the watch (no inotify descriptor to be had) the sessions run on; the budget is just not seen.
        match BudgetWatch::new(handle, move |budget| { told.emit(SessionEvent::Budget(budget)); told.govern(&budget); }) {
            Ok(watch) => hub.state.borrow_mut().budget = Some(Rc::new(watch)),
            Err(why) => eprintln!("rustam: the memory budget is not watched: {why}"),
        }
        // Nothing waits for the bus here: the bus reader opens it on its thread and its news comes as `BusNews::Opened`
        // (`SessionEvent::UnitsReady`); the calls asked before that are kept until then.
        hub.state.borrow_mut().bus = Bus::Opening { first: true, queued: Vec::new() };
        // The marks of the pauses before the fence, as an earlier window left them.
        if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").map(|run| PathBuf::from(run).join("rustam/fence")) {
            let mut state = hub.state.borrow_mut();
            for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
                let Ok(unit) = entry.file_name().into_string() else { continue };
                match fs::read_to_string(entry.path()).as_deref() { Ok("paused") => { state.fence_paused.insert(unit); } Ok("spared") => { state.spared.insert(unit); } _ => {} }
            }
            state.fence_dir = Some(dir);
        }
        let (sender, receiver) = channel::channel();
        let units_hub = hub.clone();
        let units = UnitSource::new(handle, move |news| match news {
            BusNews::Opened(result) => units_hub.opened(result.map(|(connection, units)| (worker_run(connection, sender.clone()), units))),
            BusNews::Closed { reason, reopening } => units_hub.closed(reason, reopening),
            BusNews::Unit(event) => units_hub.unit_event(event),
        })?;
        // A call made while the bus is down (its reader ended) starts a new reader: the only way it is opened again.
        let restart = units.restarter();
        hub.state.borrow_mut().restart = Some(Rc::new(restart));
        let answers_hub = hub.clone();
        let answers = handle.insert_source(receiver, move |event, _, _| { if let channel::Event::Msg(answer) = event { answers_hub.reply(answer); } })
            .map_err(|e| e.to_string())?;
        Ok(Self { hub, handle: handle.clone(), answers, _units: units })
    }
    /// Start a session over the window's bus connection, without waiting: systemd's answer is `SessionEvent::Started`
    /// with the ticket returned here (an error here: nothing was sent). `ids`: the ids of its three tries, made by the
    /// caller before (`launch::start_ids`), so it knows the session's id (the first, unless that name is taken) at once.
    pub fn start(&self, request: SessionRequest, ids: [String; 3]) -> Result<Ticket, StartError> { self.hub.start_as(request, ids) }
    /// Stop the unit of a session, without waiting: the answer is `SessionEvent::Stopped`.
    pub fn stop(&self, id: &str) { self.hub.call(Call::Stop(id.to_owned())); }
    /// Take `limits` as the budget of all heavy work of all sessions (only the main window does, at `UnitsReady` and when the
    /// owner changes it in Settings): the work slice gets `MemoryHigh` (`all_high`, the budget), `MemorySwapMax` and
    /// `MemoryMax` (the fence) over the bus and is started, so its cgroup exists; then it is followed. The answer is
    /// `SessionEvent::BudgetSet`, then a fresh `SessionEvent::Budget`. Nothing is held per session any more.
    pub fn set_budget(&self, limits: MemoryLimits) {
        self.hub.state.borrow_mut().governor = Some(Rule { budget: limits.all_high, fence: limits.all_max });
        self.hub.call(Call::Budget(Some(limits)));
    }
    /// Follow the work slice if it is there already (any other window): no limits are set. The first reading comes as
    /// `SessionEvent::Budget`; a slice that is not there says nothing.
    pub fn watch_budget(&self) { self.hub.call(Call::Budget(None)); }
    /// The last reading of the budget; `None` while the slice is not followed.
    pub fn budget(&self) -> Option<Budget> { self.hub.state.borrow().budget.as_ref()?.state() }
    /// What the heavy work is made of right now, largest first (read now: the window asks when the owner opens the list
    /// and on each `Budget` while it is open). Empty while the slice is not followed.
    pub fn consumers(&self) -> Vec<Consumer> {
        let cgroup = self.hub.state.borrow().budget.as_ref().and_then(|watch| watch.cgroup());
        cgroup.map(|cgroup| self.hub.marked(crate::budget::consumers(&cgroup))).unwrap_or_default()
    }
    /// Freeze (`on`) or thaw one child of the work slice, by the unit name `consumers()` gave (a whole session is frozen at
    /// its program, never at `rustam-session`). The budget is read once the loop is back, but `Budget` does not carry the
    /// freeze: the caller reads `consumers()` again.
    pub fn pause_unit(&self, unit: &str, on: bool) -> Result<(), String> {
        let watch = self.hub.state.borrow().budget.clone().ok_or("the memory budget is not watched")?;
        let cgroup = watch.cgroup().ok_or("the memory budget is not watched")?;
        crate::budget::pause_unit(&cgroup, unit, on)?;
        // The owner resumes a child paused before the fence: it runs on to the fence and is not paused again (no loop).
        if !on && self.hub.state.borrow().fence_paused.contains(unit) { self.hub.set_mark(unit, Some("spared")); self.hub.tell_paused_soon(); }
        // Read once the loop is back: the caller may be the event handler itself.
        self.handle.insert_idle(move |_| watch.refresh());
        Ok(())
    }
    /// Stop a unit of the work slice by its name, without waiting: the answer is `SessionEvent::Stopped(unit, result)`.
    /// Its brake is let go and a paused one is thawed first (`memory::stop_child_on`): a frozen process never sees the SIGTERM
    /// of the stop (p-mem-crit2 B5), and a held one with no swap left sleeps past it; either way the stop would wait out the
    /// unit's whole stop timeout holding its memory.
    pub fn stop_unit_named(&self, unit: &str) {
        let cgroup = self.hub.state.borrow().budget.as_ref().and_then(|watch| watch.cgroup());
        // Stopping: never paused again, whatever it was (critic 4 B2).
        self.hub.set_mark(unit, None);
        self.hub.state.borrow_mut().stopping.insert(unit.to_owned());
        self.hub.tell_paused_soon();
        // A child of the slice: its brake is let go and it is thawed on the worker, right before the stop (a frozen process
        // never sees the SIGTERM, p-mem-crit2 B5; a held one sleeps past it, p-int3).
        self.hub.call(match cgroup { Some(cgroup) => Call::StopChild(cgroup, unit.to_owned()), None => Call::StopUnit(unit.to_owned()) });
    }
    /// Read what the journal holds of a session, without waiting: the answer is `SessionEvent::Journal`.
    pub fn journal(&self, id: &str) { self.hub.call(Call::Journal(id.to_owned())); }
    /// Bring the window of a foreign terminal forward (`focus::activate_window_for`), without waiting: `SessionEvent::Focused`.
    pub fn focus(&self, pids: Vec<u32>) { self.hub.call(Call::Focus(pids)); }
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
impl<D> Drop for Sessions<'_, D> {
    fn drop(&mut self) { self.handle.remove(self.answers); self.hub.state.borrow_mut().budget = None; }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustam_proto::{Title, Alive};
    #[test]
    fn info_follows_observer_messages() {
        let welcome = Welcome { proto: 1, id: None, program_pid: Some(12), program_name: Some("sh".into()), cwd: Some("/tmp".into()),
            title: None, state: Some(ProgramState::Running), claude_session_id: None, agents: Agents::default(), stream_status: None, activity: None, cols: None, rows: None, build: None, claude: None };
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
    #[test]
    fn info_keeps_the_command_a_shell_runs_from_the_welcome_and_the_news() {
        use rustam_proto::Activity;
        let sleep = Activity { working: true, command: Some("sleep".into()) };
        let welcome = Welcome { proto: 1, id: None, program_pid: Some(12), program_name: Some("bash".into()), cwd: None, title: None,
            state: Some(ProgramState::Running), claude_session_id: None, agents: Agents::default(), stream_status: None, activity: Some(sleep.clone()), cols: None, rows: None, build: None, claude: None };
        let mut info = SessionInfo::from(&welcome);
        assert_eq!(info.activity, Some(sleep));
        let make = Activity { working: true, command: Some("make".into()) };
        assert!(info.apply(&Message::Activity(make.clone())));
        assert_eq!(info.activity, Some(make));
        assert!(info.apply(&Message::Activity(Activity { working: false, command: None })));
        assert_eq!(info.activity, Some(Activity { working: false, command: None }), "at the prompt no command is kept");
    }
    #[test]
    fn a_subagent_status_line_is_not_the_sessions_status() {
        use rustam_proto::osc7501::{StreamState, StreamStatus};
        let line = |state: StreamState, id: Option<&str>| StreamStatus { state, kind: None, app: Some("claude-code".into()),
            id: id.map(String::from), progress: None, title: None, msg: None, extra: Default::default() };
        // A session of before 26.11 hands on every line, the last in its welcome too (rustam-11: Clear of a subagent).
        let welcome = Welcome { proto: 1, id: None, program_pid: Some(12), program_name: Some("claude".into()), cwd: None, title: None,
            state: Some(ProgramState::Running), claude_session_id: None, agents: Agents::default(),
            stream_status: Some(line(StreamState::Clear, Some("a7468a4da2444390c"))), activity: None, cols: None, rows: None, build: None, claude: None };
        let mut info = SessionInfo::from(&welcome);
        assert_eq!(info.stream_status, None);
        assert!(info.apply(&Message::StreamStatus(line(StreamState::Working, None))));
        assert!(!info.apply(&Message::StreamStatus(line(StreamState::Working, Some("a1")))));
        assert!(!info.apply(&Message::StreamStatus(line(StreamState::Clear, Some("a1")))));
        assert_eq!(info.stream_status, Some(line(StreamState::Working, None)));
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
    /// The session's end of a pair closes for good, now. Dropping the descriptor is not that: a test beside this one
    /// that starts a process forks, and the forked copy of this descriptor keeps the socket open until that child
    /// calls exec — the window's end then sees no end of stream and its writes still succeed. `shutdown` ends the
    /// socket itself, whoever else holds a descriptor of it.
    fn hang_up(peer: UnixStream) { peer.shutdown(std::net::Shutdown::Both).unwrap(); }
    /// The main window tells the children it paused before the fence when the set changes, and only then (one notification
    /// per pause follows it); a window that does not govern tells nothing.
    #[test]
    fn the_children_paused_before_the_fence_are_told_when_they_change() {
        let loop_ = EventLoop::<()>::try_new().unwrap();
        let (hub, events, _) = rig(&loop_.handle(), Vec::new());
        let child = |unit: &str| Consumer { unit: unit.into(), session: Some("s".into()), command: "cargo test".into(), current: 1, swap: 0, frozen: true, cap: None, fence: crate::budget::Fence::None };
        let list = vec![child("a.scope"), child("b.scope")];
        hub.set_mark("a.scope", Some("paused"));
        hub.tell_paused(&list);
        assert!(events.borrow().is_empty(), "only the governing window tells");
        hub.state.borrow_mut().governor = Some(Rule { budget: 100, fence: 200 });
        hub.tell_paused(&list);
        hub.tell_paused(&list);
        let told = |e: &SessionEvent| match e { SessionEvent::FencePaused(p) => p.iter().map(|p| p.unit.clone()).collect::<Vec<_>>(), other => panic!("{other:?}") };
        assert_eq!(events.borrow().iter().map(told).collect::<Vec<_>>(), [vec!["a.scope".to_owned()]], "told once");
        hub.set_mark("a.scope", Some("spared"));
        hub.tell_paused(&list);
        hub.set_mark("b.scope", Some("paused"));
        hub.tell_paused(&list[..1]);
        assert_eq!(events.borrow().iter().map(told).collect::<Vec<_>>().last(), Some(&Vec::new()), "resumed, and b is gone from the slice");
        assert_eq!(events.borrow().len(), 2);
    }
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
        hang_up(peer);
        loop_.dispatch(Some(Duration::from_millis(20)), &mut ()).unwrap();
        assert!(matches!(&events.borrow()[..], [SessionEvent::Disconnected { id, ending: false, .. }] if id == "a"), "{:?}", events.borrow());
        assert!(hub.live_ids().is_empty(), "the dead record is gone");
        hub.reconnect("a").unwrap();
        assert_eq!((calls.get(), hub.live_ids()), (2, vec!["a".to_string()]));
        // The session ends: it says so before it closes.
        events.borrow_mut().clear();
        peer2.write_all(&encode_frame(&Message::Closing).unwrap()).unwrap();
        hang_up(peer2);
        loop_.dispatch(Some(Duration::from_millis(20)), &mut ()).unwrap();
        assert!(matches!(&events.borrow()[..], [SessionEvent::Disconnected { id, ending: true, .. }] if id == "a"), "{:?}", events.borrow());
    }
    #[test]
    fn a_failed_send_takes_the_dead_record_away_and_is_news_once_the_loop_is_back() {
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let (client, peer) = UnixStream::pair().unwrap();
        let (hub, events, _) = rig(&loop_.handle(), vec![client]);
        hub.unit_event(up("a"));
        assert!(hub.send("a", Message::Input(vec![0; crate::conn::MAX_QUEUED])).is_err(), "the connection gave the session up");
        assert!(hub.live_ids().is_empty(), "a session whose connection broke can be attached again");
        assert!(events.borrow().is_empty(), "not told from inside the call (the caller may be the event handler)");
        loop_.dispatch(Some(Duration::from_millis(20)), &mut ()).unwrap();
        assert!(matches!(&events.borrow()[..], [SessionEvent::Disconnected { id, ending: false, reason }] if id == "a" && !reason.is_empty()), "{:?}", events.borrow());
        drop(peer);
    }
    /// A session that hung up is not a failed send: the message goes nowhere and the end is told once, by the
    /// connection's reader, after what the session said before it went.
    #[test]
    fn a_send_to_a_session_that_hung_up_leaves_the_news_to_the_reader() {
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let (client, mut peer) = UnixStream::pair().unwrap();
        let (hub, events, _) = rig(&loop_.handle(), vec![client]);
        hub.unit_event(up("a"));
        peer.write_all(&encode_frame(&Message::Closing).unwrap()).unwrap();
        hang_up(peer);
        assert!(hub.send("a", Message::WhoIsAlive).is_ok());
        assert!(events.borrow().is_empty());
        loop_.dispatch(Some(Duration::from_millis(20)), &mut ()).unwrap();
        assert!(matches!(&events.borrow()[..], [SessionEvent::Disconnected { id, ending: true, .. }] if id == "a"), "{:?}", events.borrow());
        assert!(hub.live_ids().is_empty());
    }
    type Calls = Rc<RefCell<Vec<Call>>>;
    /// The calls of the hub are kept, not run: the test answers them when it likes (`Hub::answer`).
    fn keep_calls(hub: &Hub<'_, ()>) -> Calls {
        let calls: Calls = Rc::default();
        let kept = calls.clone();
        hub.state.borrow_mut().bus = Bus::Open(Rc::new(move |call| kept.borrow_mut().push(call)));
        calls
    }
    fn request() -> SessionRequest {
        SessionRequest { program: vec!["bash".into()], project_dir: "/tmp".into(), launch_name: "t".into(), cols: 80, rows: 24, cell_w: 8, cell_h: 16,
            colors: Default::default(), plugin_dirs: Vec::new(), resume: None, fork: false, rename: false, prompt: None, fullscreen: false, claude: false }
    }
    fn first_id(calls: &Calls) -> String {
        match calls.borrow().first() { Some(Call::Start(_, ids, _)) => ids[0].clone(), other => panic!("{other:?}") }
    }
    /// p-ovw (live rig, 26.11): `systemctl --user daemon-reload` made the manager say `UnitRemoved` and `UnitNew` of every
    /// session unit while the sessions ran on; the window took it for their end, and the chosen tab fell to the overview.
    /// A reload's going and coming of units is no news: at its end the window asks for the list of units, compares it,
    /// and a unit gone after the reload is told as before.
    #[test]
    fn a_reload_of_the_manager_ends_no_session() {
        let loop_ = EventLoop::<()>::try_new().unwrap();
        let (hub, events, _) = rig(&loop_.handle(), Vec::new());
        let calls = keep_calls(&hub);
        hub.unit_event(UnitEvent::Reloading);
        hub.unit_event(UnitEvent::Gone("x".into()));
        hub.unit_event(UnitEvent::Appeared("x".into()));
        assert!(events.borrow().is_empty() && calls.borrow().is_empty(), "{:?}", events.borrow());
        hub.unit_event(UnitEvent::Reloaded);
        assert!(matches!(calls.borrow()[..], [Call::Units(1)]), "the list is the window's own call: {:?}", calls.borrow());
        hub.reply(Reply::Units(1, Ok(vec![unit("x", "active")])));
        assert!(!events.borrow().iter().any(|e| matches!(e, SessionEvent::Removed(..))), "{:?}", events.borrow());
        hub.unit_event(UnitEvent::Gone("x".into()));
        assert!(matches!(events.borrow().last(), Some(SessionEvent::Removed(gone, _)) if gone == "x"), "after the reload a unit that goes is told");
    }
    fn removed(events: &Events) -> Vec<String> {
        events.borrow().iter().filter_map(|e| match e { SessionEvent::Removed(id, _) => Some(id.clone()), _ => None }).collect()
    }
    /// The units' news said after the reload's end and before the list's answer is newer than the list or as old as
    /// it: it waits, and is told after the list in its order. A session that ended in that time is told gone once the
    /// list is in, whatever the list says of it.
    #[test]
    fn the_units_news_between_a_reloads_end_and_its_list_is_told_after_the_list() {
        let loop_ = EventLoop::<()>::try_new().unwrap();
        let (hub, events, _) = rig(&loop_.handle(), Vec::new());
        let calls = keep_calls(&hub);
        hub.state.borrow_mut().launched.extend(["x".to_owned(), "y".to_owned()]);
        hub.unit_event(UnitEvent::Reloading);
        hub.unit_event(UnitEvent::Reloaded);
        hub.unit_event(UnitEvent::Gone("x".into()));
        assert!(removed(&events).is_empty(), "it waits for the list: {:?}", events.borrow());
        // the list was read before x went: it still names it; y ended in the reload itself
        hub.reply(Reply::Units(1, Ok(vec![unit("x", "activating")])));
        assert_eq!(removed(&events), vec!["y".to_owned(), "x".to_owned()], "the list's own news, then what waited");
        assert!(matches!(calls.borrow()[..], [Call::Units(1)]));
        // nothing waits any more: the next news is told at once
        hub.state.borrow_mut().launched.insert("z".to_owned());
        hub.unit_event(UnitEvent::Gone("z".into()));
        assert_eq!(removed(&events).last().map(String::as_str), Some("z"));
    }
    /// RU-122 (5): one session ends once. The list after a reload said it gone, and the unit's own news that waited for
    /// the list said it too: the window was told twice. A session that comes back is told gone again when it goes again.
    #[test]
    fn a_session_the_list_and_the_units_news_both_say_gone_is_told_gone_once() {
        let loop_ = EventLoop::<()>::try_new().unwrap();
        let (hub, events, _) = rig(&loop_.handle(), Vec::new());
        let _calls = keep_calls(&hub);
        hub.state.borrow_mut().launched.insert("x".to_owned());
        hub.unit_event(UnitEvent::Reloading);
        hub.unit_event(UnitEvent::Reloaded);
        hub.unit_event(UnitEvent::Gone("x".into()));
        hub.reply(Reply::Units(1, Ok(Vec::new())));
        assert_eq!(removed(&events), vec!["x".to_owned()], "{:?}", events.borrow());
        // the same news again, from anywhere, changes nothing
        hub.unit_event(UnitEvent::Gone("x".into()));
        assert_eq!(removed(&events), vec!["x".to_owned()], "{:?}", events.borrow());
        // it comes back (a unit of the same id is listed active) and goes again: that is news
        hub.unit_event(UnitEvent::Reloading);
        hub.unit_event(UnitEvent::Reloaded);
        hub.reply(Reply::Units(2, Ok(vec![unit("x", "activating")])));
        hub.unit_event(UnitEvent::Gone("x".into()));
        assert_eq!(removed(&events), vec!["x".to_owned(), "x".to_owned()], "{:?}", events.borrow());
    }
    /// Owner 27.11: two `daemon-reload` in a row. The second begins before the first one's list is answered: the first
    /// answer is not taken (it may have been read before the second reload ended), the second is, and what waited
    /// since the first reload's end is told after it.
    #[test]
    fn a_reload_begun_before_the_list_of_the_one_before_takes_the_wait_over() {
        let loop_ = EventLoop::<()>::try_new().unwrap();
        let (hub, events, _) = rig(&loop_.handle(), Vec::new());
        let calls = keep_calls(&hub);
        hub.state.borrow_mut().launched.extend(["x".to_owned(), "y".to_owned()]);
        hub.unit_event(UnitEvent::Reloading);
        hub.unit_event(UnitEvent::Reloaded);
        hub.unit_event(UnitEvent::Gone("x".into()));
        hub.unit_event(UnitEvent::Reloading);
        hub.unit_event(UnitEvent::Gone("y".into()));
        hub.unit_event(UnitEvent::Appeared("y".into()));
        hub.reply(Reply::Units(1, Ok(Vec::new())));
        assert!(removed(&events).is_empty(), "the first answer is no longer waited for: {:?}", events.borrow());
        hub.unit_event(UnitEvent::Reloaded);
        assert!(matches!(calls.borrow()[..], [Call::Units(1), Call::Units(2)]), "{:?}", calls.borrow());
        hub.reply(Reply::Units(2, Ok(vec![unit("y", "activating")])));
        assert_eq!(removed(&events), vec!["x".to_owned()], "y ran on through the second reload; x went between the two, the second list says so, once");
    }
    /// Critic 27.11, B2: a start job ended between two reloads and its session was closed during the second one. The
    /// job's end is told when the second reload begins (the session is attached while it lives), not after the second
    /// list, which no longer names it: the session is told gone, and nothing tries to attach it after that.
    #[test]
    fn nothing_older_than_the_list_of_a_later_reload_is_told_after_it() {
        let loop_ = EventLoop::<()>::try_new().unwrap();
        let (client, _peer) = UnixStream::pair().unwrap();
        let (hub, events, connects) = rig(&loop_.handle(), vec![client]);
        let _calls = keep_calls(&hub);
        hub.state.borrow_mut().launched.insert("x".to_owned());
        hub.unit_event(UnitEvent::Reloading);
        hub.unit_event(UnitEvent::Reloaded);
        hub.unit_event(UnitEvent::JobDone { job: 1, id: "x".into(), ok: true });
        hub.unit_event(UnitEvent::Appeared("x".into()));
        assert_eq!(connects.get(), 0, "it waits for the first list");
        hub.unit_event(UnitEvent::Reloading);
        assert_eq!(connects.get(), 1, "the job's end is told as the second reload begins");
        hub.unit_event(UnitEvent::Gone("x".into()));
        hub.unit_event(UnitEvent::Reloaded);
        hub.reply(Reply::Units(2, Ok(Vec::new())));
        assert_eq!(removed(&events), vec!["x".to_owned()]);
        assert_eq!(connects.get(), 1, "nothing is attached after the list that does not name it");
        assert!(!events.borrow().iter().any(|e| matches!(e, SessionEvent::ConnectFailed(..))), "{:?}", events.borrow());
        assert!(matches!(events.borrow().last(), Some(SessionEvent::Removed(..))), "{:?}", events.borrow());
    }
    /// No way out of a reload leaves the window waiting: a list that could not be read, the manager gone from the bus
    /// and the bus connection closed each end the wait and tell what was kept.
    #[test]
    fn a_reload_whose_list_never_comes_does_not_keep_the_units_news() {
        let loop_ = EventLoop::<()>::try_new().unwrap();
        let (hub, events, _) = rig(&loop_.handle(), Vec::new());
        let _calls = keep_calls(&hub);
        let wait_with = |id: &str| {
            hub.state.borrow_mut().launched.insert(id.to_owned());
            hub.unit_event(UnitEvent::Reloading);
            hub.unit_event(UnitEvent::Reloaded);
            hub.unit_event(UnitEvent::Gone(id.into()));
            assert!(!removed(&events).contains(&id.to_owned()));
        };
        wait_with("a");
        let asked = hub.state.borrow().lists;
        hub.reply(Reply::Units(asked, Err("no answer".into())));
        assert_eq!(removed(&events), vec!["a".to_owned()], "the list failed: {:?}", events.borrow());
        wait_with("b");
        hub.unit_event(UnitEvent::Lost("the manager left".into()));
        assert_eq!(removed(&events), vec!["a".to_owned(), "b".to_owned()]);
        wait_with("c");
        hub.closed("the connection closed".into(), false);
        assert_eq!(removed(&events), vec!["a".to_owned(), "b".to_owned(), "c".to_owned()]);
        // a reload that never ended (the manager went in the middle of it) is over with the manager's return
        hub.state.borrow_mut().launched.insert("d".to_owned());
        hub.unit_event(UnitEvent::Reloading);
        hub.unit_event(UnitEvent::Listed(Ok(vec![unit("d", "activating")])));
        hub.unit_event(UnitEvent::Gone("d".into()));
        assert_eq!(removed(&events).last().map(String::as_str), Some("d"));
    }
    /// RU-122(6): the list a reload's end asks for cannot even be asked (no bus connection and nobody to open one): the
    /// refusal is that call's answer, told from the loop, and it ends the wait as a list that failed does — the units'
    /// news kept for the list is told, the window hears that the units are lost, and a later reload waits again.
    #[test]
    fn a_reload_whose_list_cannot_be_asked_ends_its_wait_from_the_loop() {
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let (hub, events, _) = rig(&loop_.handle(), Vec::new());
        hub.state.borrow_mut().bus = Bus::Down;
        assert!(hub.state.borrow().restart.is_none(), "nobody opens the bus again");
        hub.state.borrow_mut().launched.insert("a".to_owned());
        hub.unit_event(UnitEvent::Reloading);
        hub.unit_event(UnitEvent::Reloaded);
        hub.unit_event(UnitEvent::Gone("a".into()));
        assert!(events.borrow().is_empty(), "nothing is told from inside the events: {:?}", events.borrow());
        assert!(matches!(hub.state.borrow().reload, Reload::Listing { .. }));
        loop_.dispatch(Some(Duration::ZERO), &mut ()).unwrap();
        assert!(matches!(&events.borrow()[..], [SessionEvent::UnitsLost(why), SessionEvent::Removed(gone, _)] if why == NOT_CONNECTED && gone == "a"), "{:?}", events.borrow());
        assert!(matches!(hub.state.borrow().reload, Reload::Idle), "the wait is over");
        // the next reload is a reload as any: its going and coming of units is no news
        hub.unit_event(UnitEvent::Reloading);
        hub.unit_event(UnitEvent::Gone("b".into()));
        assert_eq!(events.borrow().len(), 2, "{:?}", events.borrow());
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
    #[test]
    fn a_daemon_that_could_not_be_started_is_told_before_its_start_and_its_session_still_comes() {
        let loop_ = EventLoop::<()>::try_new().unwrap();
        let (hub, events, _) = rig(&loop_.handle(), Vec::new());
        let calls = keep_calls(&hub);
        let ticket = hub.start(request()).unwrap();
        let id = first_id(&calls);
        hub.unit_event(UnitEvent::Appeared(id.clone()));
        let failure = DaemonFailure { unit: rustam_proto::names::CODEX_DAEMON_UNIT.into(), why: "systemd ended its start: timeout".into() };
        hub.reply(Reply::Start(Some(failure.clone()), Box::new(SessionEvent::Started(ticket, Ok(PendingSession { id: id.clone(), job: 7 })))));
        let seen = events.borrow().clone();
        assert!(matches!(&seen[..], [SessionEvent::DaemonFailed(f), SessionEvent::Started(t, Ok(p)), ..] if *f == failure && *t == ticket && p.id == id), "{seen:?}");
        // A start whose daemon was there tells nothing of it.
        let ticket = hub.start(request()).unwrap();
        hub.reply(Reply::Start(None, Box::new(SessionEvent::Started(ticket, Err("no bus".into())))));
        assert!(matches!(&events.borrow()[seen.len()..], [SessionEvent::Started(t, Err(_))] if *t == ticket), "{:?}", events.borrow());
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
        hub.state.borrow_mut().bus = Bus::Opening { first: true, queued: Vec::new() };
        // Asked before the bus is open: kept, nothing fails, nothing is told.
        let ticket = hub.start(request()).unwrap();
        hub.run(Call::Journal("j".into())).unwrap();
        assert!(events.borrow().is_empty());
        let (run, calls) = kept_run();
        hub.opened(Ok((run, vec![unit("a", "active"), unit("b", "activating")])));
        assert!(matches!(&calls.borrow()[..], [Call::Start(t, ..), Call::Journal(j)] if *t == ticket && j == "j"), "the kept calls go, in order");
        assert!(matches!(&events.borrow()[..], [SessionEvent::UnitsReady(Ok(live))] if *live == vec!["a".to_string()]),
            "the first list is compared and the window learns what it is attached to: {:?}", events.borrow());
        hub.run(Call::Journal("k".into())).unwrap();
        assert_eq!(calls.borrow().len(), 3, "after the opening a call goes at once");
        // The connection closed and was opened again: the manager is back, its list compared.
        hub.closed("the session bus connection closed".into(), true);
        let (run, again) = kept_run();
        hub.opened(Ok((run, Vec::new())));
        let seen = events.borrow().clone();
        assert!(matches!(&seen[1..], [SessionEvent::UnitsLost(_), SessionEvent::UnitsBack, SessionEvent::Removed(gone, _)] if gone == "a"), "{seen:?}");
        hub.run(Call::Journal("l".into())).unwrap();
        assert_eq!((calls.borrow().len(), again.borrow().len()), (3, 1), "the calls go over the new connection");
        // It closed once more and the bus is not there: lost, and a start says so.
        hub.closed("the session bus connection closed".into(), true);
        hub.opened(Err("no bus".into()));
        assert!(matches!(events.borrow().last(), Some(SessionEvent::UnitsLost(why)) if why == "no bus"));
        assert!(hub.start(request()).is_err());
    }
    #[test]
    fn a_bus_that_cannot_be_reached_at_the_start_answers_the_kept_calls_and_is_ready_news() {
        let loop_ = EventLoop::<()>::try_new().unwrap();
        let (hub, events, _) = rig(&loop_.handle(), Vec::new());
        hub.state.borrow_mut().bus = Bus::Opening { first: true, queued: Vec::new() };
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
    #[test]
    fn calls_made_while_the_bus_connection_reopens_wait_for_it_and_go_after_units_back() {
        let loop_ = EventLoop::<()>::try_new().unwrap();
        let (hub, events, _) = rig(&loop_.handle(), Vec::new());
        let (dead, over_dead) = kept_run();
        hub.state.borrow_mut().bus = Bus::Open(dead);
        hub.closed("the session bus connection closed".into(), true);
        // Asked between the close and the new connection: none goes over the dead one, none fails.
        let ticket = hub.start(request()).unwrap();
        hub.call(Call::Stop("s".into()));
        hub.call(Call::Focus(vec![7]));
        assert!(over_dead.borrow().is_empty(), "nothing is sent over the closed connection");
        assert!(matches!(&events.borrow()[..], [SessionEvent::UnitsLost(_)]), "{:?}", events.borrow());
        let (run, calls) = kept_run();
        hub.opened(Ok((run, Vec::new())));
        assert!(matches!(&events.borrow()[1..], [SessionEvent::UnitsBack]), "{:?}", events.borrow());
        assert!(matches!(&calls.borrow()[..], [Call::Start(t, ..), Call::Stop(s), Call::Focus(p)] if *t == ticket && s == "s" && *p == vec![7]),
            "the kept calls go over the new connection, in their order: {:?}", calls.borrow());
    }
    #[test]
    fn a_failed_reconnection_answers_the_kept_calls_and_the_next_call_opens_the_bus_once() {
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let (hub, events, _) = rig(&loop_.handle(), Vec::new());
        let restarts = Rc::new(Cell::new(0));
        let counted = restarts.clone();
        hub.state.borrow_mut().restart = Some(Rc::new(move || counted.set(counted.get() + 1)));
        hub.state.borrow_mut().bus = Bus::Open(kept_run().0);
        hub.closed("the session bus connection closed".into(), true);
        hub.call(Call::Stop("s".into()));
        hub.opened(Err("no bus".into()));
        let seen = events.borrow().clone();
        assert!(matches!(&seen[..], [SessionEvent::UnitsLost(_), SessionEvent::Stopped(s, Err(why)), SessionEvent::UnitsLost(lost)]
            if s == "s" && why == "the systemd bus could not be reconnected: no bus" && lost == "no bus"), "{seen:?}");
        assert_eq!(restarts.get(), 0, "nothing opens the bus by itself");
        // A dropped connection the reader would not open again: down too.
        hub.closed("the session bus connection closed".into(), false);
        assert_eq!(restarts.get(), 0);
        // The next call is the event that opens it: one new reader, however many calls wait for it.
        events.borrow_mut().clear();
        let ticket = hub.start(request()).unwrap();
        hub.call(Call::Journal("j".into()));
        assert_eq!(restarts.get(), 1);
        loop_.dispatch(Some(Duration::ZERO), &mut ()).unwrap();
        assert!(events.borrow().is_empty(), "the calls wait for the opening: {:?}", events.borrow());
        let (run, calls) = kept_run();
        hub.opened(Ok((run, Vec::new())));
        assert!(matches!(&events.borrow()[..], [SessionEvent::UnitsBack]), "{:?}", events.borrow());
        assert!(matches!(&calls.borrow()[..], [Call::Start(t, ..), Call::Journal(j)] if *t == ticket && j == "j"), "{:?}", calls.borrow());
    }
    #[test]
    fn the_budget_calls_go_to_the_manager_and_are_answered_when_it_is_away() {
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let (hub, events, _) = rig(&loop_.handle(), Vec::new());
        let calls = keep_calls(&hub);
        let limits = MemoryLimits::for_machine(16 << 30, 8 << 30);
        hub.call(Call::Budget(Some(limits)));
        hub.call(Call::StopUnit("rustam-w-aaaaaaaaaaaa-1.scope".into()));
        assert!(matches!(&calls.borrow()[..], [Call::Budget(Some(_)), Call::StopUnit(unit)] if unit == "rustam-w-aaaaaaaaaaaa-1.scope"));
        hub.unit_event(UnitEvent::Lost("bus".into()));
        hub.call(Call::Budget(Some(limits)));
        hub.call(Call::Budget(None));
        hub.call(Call::StopUnit("rustam-w-aaaaaaaaaaaa-1.scope".into()));
        assert_eq!(calls.borrow().len(), 2, "the slice's calls do not go while the manager is away");
        loop_.dispatch(Some(Duration::ZERO), &mut ()).unwrap();
        // The set is answered with the error, the stop with its unit's name; the look for the slice says nothing.
        assert!(matches!(&events.borrow()[1..], [SessionEvent::BudgetSet(Err(why)), SessionEvent::Stopped(unit, Err(stop))]
            if why == AWAY && unit == "rustam-w-aaaaaaaaaaaa-1.scope" && stop == AWAY), "{:?}", events.borrow());
    }
    #[test]
    fn a_slice_found_is_followed_after_the_answer_to_its_set_and_a_failed_look_is_silent() {
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let (hub, events, _) = rig(&loop_.handle(), Vec::new());
        let slice = rustam_testdir::TestDir::new("sessions", "budget-slice");
        std::fs::write(slice.join("memory.current"), "10\n").unwrap();
        std::fs::write(slice.join("memory.events"), "high 0\n").unwrap();
        let sink = events.clone();
        let watch = BudgetWatch::new(&loop_.handle(), move |budget| sink.borrow_mut().push(SessionEvent::Budget(budget))).unwrap();
        hub.state.borrow_mut().budget = Some(Rc::new(watch));
        hub.reply(Reply::Slice { asked: false, cgroup: Err("not there".into()) });
        assert!(events.borrow().is_empty(), "a look that found nothing says nothing");
        hub.reply(Reply::Slice { asked: true, cgroup: Err("no bus".into()) });
        assert!(matches!(&events.borrow()[..], [SessionEvent::BudgetSet(Err(why))] if why == "no bus"), "{:?}", events.borrow());
        events.borrow_mut().clear();
        hub.reply(Reply::Slice { asked: true, cgroup: Ok(slice.path().to_owned()) });
        assert!(matches!(&events.borrow()[..], [SessionEvent::BudgetSet(Ok(())), SessionEvent::Budget(b)] if b.current == 10), "{:?}", events.borrow());
        loop_.dispatch(Some(Duration::ZERO), &mut ()).unwrap();
    }
    #[test]
    fn the_main_window_holds_the_largest_child_one_hold_at_a_time() {
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let (hub, _events, _) = rig(&loop_.handle(), Vec::new());
        let calls = keep_calls(&hub);
        let slice = rustam_testdir::TestDir::new("sessions", "budget-govern");
        let mib = 1u64 << 20;
        let write = |dir: &std::path::Path, files: &[(&str, String)]| { std::fs::create_dir_all(dir).unwrap(); for (name, text) in files { std::fs::write(dir.join(name), text).unwrap(); } };
        write(&slice, &[("memory.current", format!("{}\n", 1000 * mib)), ("memory.events", "high 1\n".into()), ("memory.high", format!("{}\n", 1000 * mib))]);
        write(&slice.join("rustam-w-abc123def456-7.scope"), &[("memory.current", format!("{}\n", 960 * mib)), ("memory.high", "max\n".into())]);
        write(&slice.join("rustam-w-abc123def456-8.scope"), &[("memory.current", format!("{}\n", 40 * mib)), ("memory.high", "max\n".into())]);
        let told = hub.clone();
        let watch = BudgetWatch::new(&loop_.handle(), move |budget| told.govern(&budget)).unwrap();
        hub.state.borrow_mut().budget = Some(Rc::new(watch));
        // A window that does not own the budget only looks.
        hub.reply(Reply::Slice { asked: false, cgroup: Ok(slice.path().to_owned()) });
        assert!(calls.borrow().is_empty(), "{:?}", calls.borrow());
        // The owner: the 960 MiB command is held at the target less the small one, the slice's high goes above the usage.
        hub.state.borrow_mut().governor = Some(Rule { budget: 1000 * mib, fence: 1500 * mib });
        let watch = hub.state.borrow().budget.clone().unwrap();
        watch.unwatch();
        watch.watch(slice.path()).unwrap();
        let held = |calls: &[Call]| calls.iter().filter_map(|c| match c { Call::Hold(_, hold) => Some(hold.clone()), _ => None }).collect::<Vec<_>>();
        assert_eq!(held(&calls.borrow()), vec![Hold { slice_high: 1050 * mib, caps: vec![("rustam-w-abc123def456-7.scope".into(), 950 * mib - 40 * mib)], release: Vec::new() }]);
        // No second hold while the first is on its way, whatever the slice says meanwhile.
        std::fs::write(slice.join("memory.current"), format!("{}\n", 1001 * mib)).unwrap();
        watch.refresh();
        assert_eq!(held(&calls.borrow()).len(), 1);
        // The answer (here: the brake in place, as the files now say) reads the slice again and nothing is left to do.
        std::fs::write(slice.join("rustam-w-abc123def456-7.scope/memory.high"), format!("{}\n", 910 * mib)).unwrap();
        std::fs::write(slice.join("memory.high"), format!("{}\n", 1050 * mib)).unwrap();
        hub.reply(Reply::Held(Ok(())));
        assert!(!hub.state.borrow().holding);
        assert_eq!(held(&calls.borrow()).len(), 1, "{:?}", calls.borrow());
        loop_.dispatch(Some(Duration::ZERO), &mut ()).unwrap();
    }
    #[test]
    fn while_the_manager_is_off_the_bus_its_calls_get_a_plain_answer_from_the_loop() {
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let (hub, events, _) = rig(&loop_.handle(), Vec::new());
        let calls = keep_calls(&hub);
        hub.unit_event(UnitEvent::Lost("the systemd manager left the session bus".into()));
        let start = hub.start(request());
        assert!(matches!(&start, Err(why) if why.to_string() == AWAY), "{start:?}");
        assert!(hub.state.borrow().starting.is_empty(), "a start refused is not waited for");
        hub.call(Call::Stop("s".into()));
        hub.call(Call::Journal("j".into()));
        assert!(matches!(&calls.borrow()[..], [Call::Journal(j)] if j == "j"), "the journal needs no manager: {:?}", calls.borrow());
        assert_eq!(events.borrow().len(), 1, "not answered from inside the call (the caller may be the event handler)");
        loop_.dispatch(Some(Duration::ZERO), &mut ()).unwrap();
        assert!(matches!(&events.borrow()[1..], [SessionEvent::Stopped(s, Err(why))] if s == "s" && why == AWAY), "{:?}", events.borrow());
        // The name is back: the calls go again.
        hub.unit_event(UnitEvent::Listed(Ok(Vec::new())));
        hub.call(Call::Stop("s".into()));
        assert!(matches!(calls.borrow().last(), Some(Call::Stop(s)) if s == "s"));
    }
}
