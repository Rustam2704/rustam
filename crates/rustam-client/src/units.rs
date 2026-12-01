use calloop::{channel, LoopHandle, RegistrationToken};
use rustam_proto::names;
use std::thread;
use zbus::{blocking::{Connection, Proxy}, zvariant::{OwnedObjectPath, OwnedValue, Value}};
use rustam_proto::unit::PropValue;

pub(crate) const BUS: &str = "org.freedesktop.systemd1";
pub(crate) const PATH: &str = "/org/freedesktop/systemd1";
pub(crate) const IFACE: &str = "org.freedesktop.systemd1.Manager";
type UnitRow = (String, String, String, String, String, String, OwnedObjectPath, u32, String, OwnedObjectPath);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitInfo { pub id: String, pub unit: String, pub description: String, pub active_state: String }

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnitEvent { Appeared(String), Gone(String), JobDone { job: u32, id: String, ok: bool },
    /// The manager begins a reload (`daemon-reload`, `Reloading(true)`): it unloads every unit and loads it again, saying
    /// `UnitRemoved` and `UnitNew` of units that run on all the while. Until the reload's end (`Reloaded`), those are no
    /// news of a session's end or start (p-ovw: the chosen tab fell to the overview).
    Reloading,
    /// The manager ended a reload (`Reloading(false)`). What the reload really ended or started is in the list of units
    /// as it left them: the window asks for it with a call of its own (`sessions::Call::Units`), never the bus reader.
    Reloaded,
    /// Units can no longer be heard come and go: the manager left the bus (the connection stays open; the closing of the
    /// connection itself is `BusNews::Closed`).
    Lost(String),
    /// The manager took its bus name again: subscribed anew and listed once, for this one change of owner.
    Listed(Result<Vec<UnitInfo>, String>) }

const BUS_CLOSED: &str = "the session bus connection closed";
const NAME_LOST: &str = "the systemd manager left the session bus";
/// systemd keeps its subscribers across `daemon-reexec`; a second `Subscribe` from one of them is this error.
const ALREADY_SUBSCRIBED: &str = "org.freedesktop.systemd1.AlreadySubscribed";

pub(crate) fn connection() -> Result<Connection, String> { Connection::session().map_err(|e| e.to_string()) }
pub(crate) fn proxy(connection: &Connection) -> Result<Proxy<'static>, String> {
    Proxy::new(connection, BUS, PATH, IFACE).map_err(|e| e.to_string())
}
/// Whether the user manager takes `DelegateSubgroup=` (systemd 254 and later), by its `Version` property, asked once per
/// process (the manager of a login does not change its version; a restart of it into a new package is one more process of
/// the window). A version that cannot be read is not cached and counts as new, which is what was always sent.
pub(crate) fn delegate_subgroup_supported(proxy: &Proxy<'_>) -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if let Some(known) = SUPPORTED.get() { return *known; }
    match proxy.get_property::<String>("Version") {
        Ok(version) => *SUPPORTED.get_or_init(|| rustam_proto::unit::supports_delegate_subgroup(&version)),
        Err(_) => true,
    }
}
pub(crate) fn subscribe(proxy: &Proxy<'_>) -> Result<(), String> {
    proxy.call("Subscribe", &()).map_err(|e| e.to_string())
}
/// Subscribe again and list the units: what the manager that came back owes this window.
pub(crate) fn relist(connection: &Connection) -> Result<Vec<UnitInfo>, String> {
    let proxy = proxy(connection)?;
    match proxy.call::<_, _, ()>("Subscribe", &()) {
        Ok(()) => {}
        Err(zbus::Error::MethodError(name, _, _)) if name.as_str() == ALREADY_SUBSCRIBED => {}
        Err(e) => return Err(e.to_string()),
    }
    list_with_proxy(&proxy)
}
/// The unit event of one manager signal; `None` for signals of other units and other members.
fn signal_event(message: &zbus::Message) -> Option<UnitEvent> {
    match message.header().member().map(|m| m.as_str()) {
        Some("UnitNew") => message.body().deserialize::<(String, OwnedObjectPath)>().ok()
            .and_then(|(unit, _)| names::id_from_session_unit(&unit).map(|id| UnitEvent::Appeared(id.into()))),
        Some("UnitRemoved") => message.body().deserialize::<(String, OwnedObjectPath)>().ok()
            .and_then(|(unit, _)| names::id_from_session_unit(&unit).map(|id| UnitEvent::Gone(id.into()))),
        Some("Reloading") => message.body().deserialize::<bool>().ok().map(|begins| if begins { UnitEvent::Reloading } else { UnitEvent::Reloaded }),
        Some("JobRemoved") => message.body().deserialize::<(u32, OwnedObjectPath, String, String)>().ok()
            .and_then(|(job, _, unit, result)| names::id_from_session_unit(&unit).map(|id| UnitEvent::JobDone { job, id: id.into(), ok: result == "done" })),
        _ => None,
    }
}
/// The manager's signals as unit events, until the stream ends (only with the bus connection). `send` answers `false`
/// once the window's loop is gone: then `None`. Otherwise whether the manager said anything over this connection — a
/// signal of any member is a successful exchange (a start or a stop made over it brings its own signals too).
///
/// The signals are handed on as they are, the two of a reload too: this makes no call. Until 27.11 the end of a reload
/// was told as the list of units read here (`relist`, a call on the connection whose signals this thread was not
/// taking meanwhile, see `pump`): the owner's window stopped there for good at 02:45:17, after two `daemon-reload` in a
/// row, and heard no unit come or go from then on (a tab closed at 02:52 stayed, a session started outside the window
/// was not attached). The list is the window's call now (`UnitEvent::Reloaded`).
fn forward_signals(signals: impl IntoIterator<Item = zbus::Message>, mut send: impl FnMut(UnitEvent) -> bool) -> Option<bool> {
    let mut exchanged = false;
    for message in signals {
        exchanged = true;
        if let Some(event) = signal_event(&message) && !send(event) { return None; }
    }
    Some(exchanged)
}
/// What the bus reader tells the window's loop: the window's bus connection is open, with the first list of units (at
/// the start, and once more after the connection closed), or it could not be opened; the open connection closed, and
/// whether the reader opens it again (`reopening`: an `Opened` comes next; otherwise the reader has ended); the news of a
/// unit.
pub enum BusNews<C = Connection> { Opened(Result<(C, Vec<UnitInfo>), String>), Closed { reason: String, reopening: bool }, Unit(UnitEvent) }
/// One opening of the bus: its connection, the first list of units, the manager's signals (they end with the
/// connection), and the watch of the manager's name, started once the opening is told.
struct Opened<C, S, W> { connection: C, units: Vec<UnitInfo>, signals: S, watch: W }
/// The bus reader. It owns the window's connection to the session bus: it opens it (connect, subscribe, list), tells
/// it, then follows the manager's signals. When the connection closes (the signals end) that is `Closed`, and the
/// connection is opened again once, as the return of the manager's name is listed once — when it earned it: the first
/// connection of a reader started with `initial` (the window's start) did, and so did any connection the manager said
/// something over (`forward_signals`). A reopened connection that closes with nothing heard over it (a bus that takes
/// the connection and drops it) is not opened again: `Closed` without `reopening`, and the reader ends; the window
/// starts a new reader on its next call (`Sessions`), never by itself. A new connection is told as `Opened` with its
/// list (the window compares it), a failure as `Opened(Err)`, and then the reader ends. `send` answers `false` once the
/// window's loop is gone: the reader ends there too.
fn follow_bus<C, S, W>(initial: bool, mut open: impl FnMut() -> Result<Opened<C, S, W>, String>, mut send: impl FnMut(BusNews<C>) -> bool)
where S: IntoIterator<Item = zbus::Message>, W: FnOnce() {
    let mut earned = initial;
    loop {
        let opened = match open() { Ok(opened) => opened, Err(why) => { send(BusNews::Opened(Err(why))); return; } };
        let Opened { connection, units, signals, watch } = opened;
        if !send(BusNews::Opened(Ok((connection, units)))) { return; }
        watch();
        let Some(exchanged) = forward_signals(signals, |event| send(BusNews::Unit(event))) else { return };
        let reopening = earned || exchanged;
        if !send(BusNews::Closed { reason: BUS_CLOSED.into(), reopening }) || !reopening { return; }
        earned = false;
    }
}
/// The pump of a connection's signals: a thread that does nothing but take them out of the connection's queue as they
/// come and keep them, in their order, for whoever reads them. zbus holds the signals of a stream in a queue of 64 and
/// reads nothing more from the connection's socket while a queue is full ("When the queue is full, no more messages
/// can be received until room is created"), the answer of a call included: a thread that owns a stream and waits for
/// the answer of a call on the same connection waits for ever once 64 signals stand before that answer (the reader's
/// list at a reload's end did, 27.11; its list at the opening could). The pump never waits for anything but the next
/// signal, so the queue never fills whatever the reader does. It ends with the stream (the connection closed), or at
/// the first signal nobody reads any more.
fn pump<S: IntoIterator<Item = zbus::Message> + Send + 'static>(signals: S) -> std::sync::mpsc::Receiver<zbus::Message> {
    let (keep, kept) = std::sync::mpsc::channel();
    thread::spawn(move || { for message in signals { if keep.send(message).is_err() { return; } } });
    kept
}
/// Open the window's connection to the session bus: subscribed to the manager, its signals and the owner of its name
/// watched before the list is read (a change after the list is not missed); the signals are pumped from then on, so
/// the calls made here and later wait behind none of them. Blocking: the bus reader's thread runs it.
fn open_bus(news: channel::Sender<BusNews>, stop: &Stop) -> Result<Opened<Connection, impl IntoIterator<Item = zbus::Message>, impl FnOnce()>, String> {
    let connection = connection()?;
    stop.register(&connection)?;
    let proxy = proxy(&connection)?;
    subscribe(&proxy)?;
    let signals = pump(proxy.receive_all_signals().map_err(|e| e.to_string())?);
    let owners = proxy.receive_owner_changed().map_err(|e| e.to_string())?;
    let units = list_with_proxy(&proxy)?;
    // What a launch killed between its file and its unit left is reset now, as the link to systemd opens: each such
    // directory is asked about under its lock (`launch::reset_left_env_files`).
    if let Some(runtime_root) = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from) {
        let loaded = |id: &str| { let unit = names::session_unit(id).ok_or("invalid session id")?; rows(&proxy, &unit).map(|rows| !rows.is_empty()) };
        for dir in crate::launch::reset_left_env_files(&runtime_root, loaded) { eprintln!("rustam: removed the env file a cut-short launch left in {}", dir.display()); }
    }
    let relist_on = connection.clone();
    // The owner reader ends with its connection (its stream ends silently: the signal reader says `Lost`).
    let watch = move || { thread::spawn(move || watch_owner(owners, || relist(&relist_on), |event| news.send(BusNews::Unit(event)).is_ok())); };
    Ok(Opened { connection, units, signals, watch })
}
/// The owner of `org.freedesktop.systemd1` changes: no owner is `Lost`; a new owner is one `relist` (`Listed`), one per
/// change, with no retry of its own. Its call waits on a thread that takes none of the manager's signals (the signal
/// reader goes on taking them), and its own queue holds only the changes of that one name.
fn watch_owner<T>(owners: impl IntoIterator<Item = Option<T>>, mut relist: impl FnMut() -> Result<Vec<UnitInfo>, String>,
    mut send: impl FnMut(UnitEvent) -> bool) {
    for owner in owners {
        let event = match owner { None => UnitEvent::Lost(NAME_LOST.into()), Some(_) => UnitEvent::Listed(relist()) };
        if !send(event) { return; }
    }
}
pub(crate) fn rows(proxy: &Proxy<'_>, pattern: &str) -> Result<Vec<UnitRow>, String> {
    proxy.call("ListUnitsByPatterns", &(Vec::<String>::new(), vec![pattern])).map_err(|e| e.to_string())
}
pub fn list_sessions() -> Result<Vec<UnitInfo>, String> {
    let connection = connection()?;
    list_with_proxy(&proxy(&connection)?)
}
pub(crate) fn list_with_proxy(proxy: &Proxy<'_>) -> Result<Vec<UnitInfo>, String> {
    Ok(rows(proxy, names::SESSION_UNIT_GLOB)?.into_iter().filter_map(|row| {
        let id = names::id_from_session_unit(&row.0)?.to_owned();
        Some(UnitInfo { id, unit: row.0, description: row.1, active_state: row.3 })
    }).collect())
}

/// Stop the unit of a session (`StopUnit(unit, "replace")` at the systemd manager of the user's bus).
pub fn stop_session(id: &str) -> Result<(), String> { stop_on(&connection()?, id) }
/// `stop_session` on this connection (the window's one, `Sessions`); blocking, so it runs on a worker thread there.
pub(crate) fn stop_on(connection: &Connection, id: &str) -> Result<(), String> {
    let unit = names::session_unit(id).ok_or_else(|| format!("invalid session id: {id}"))?;
    stop_unit_on(connection, &unit)
}
/// Stop any unit by its name (`StopUnit(unit, "replace")`): a heavy command's scope, a whole session's unit.
pub(crate) fn stop_unit_on(connection: &Connection, unit: &str) -> Result<(), String> {
    let _job: OwnedObjectPath = proxy(connection)?.call("StopUnit", &(unit, "replace")).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn dbus_properties(properties: Vec<(String, PropValue)>) -> Result<Vec<(String, OwnedValue)>, String> {
    properties.into_iter().map(|(name, value)| {
        let value = match (name.as_str(), value) {
            ("ExecStart", PropValue::Strings(command)) if !command.is_empty() =>
                Value::new(vec![(command[0].clone(), command, false)]),
            (_, PropValue::String(value)) => Value::new(value),
            (_, PropValue::Bool(value)) => Value::new(value),
            (_, PropValue::Strings(value)) => Value::new(value),
            (_, PropValue::Micros(value) | PropValue::Bytes(value) | PropValue::Weight(value)) => Value::new(value),
        };
        OwnedValue::try_from(value).map(|value| (name, value)).map_err(|e| e.to_string())
    }).collect()
}

/// Owns the bus reader (`follow_bus`, on a thread of its own: the window's loop never waits for the bus) and its
/// calloop channel. The window's one connection to the session bus comes from it as `BusNews::Opened`: the starts and
/// stops of units go over it too (already subscribed).
pub struct UnitSource<'l, D> { handle: LoopHandle<'l, D>, token: RegistrationToken, sender: channel::Sender<BusNews>, stop: Stop }
/// What ends the bus readers: they block on their connections' signal streams, which end when the connection closes.
/// The readers put each connection they open here; `stop` closes them all, and a connection opened after it is closed
/// at once and refused, so no reader opens the bus again once its source is dropped.
#[derive(Clone, Default)]
struct Stop(std::sync::Arc<std::sync::Mutex<StopSlot>>);
#[derive(Default)]
struct StopSlot { stopped: bool, connections: Vec<Connection> }
const STOPPED: &str = "the unit source was dropped";
impl Stop {
    fn slot(&self) -> std::sync::MutexGuard<'_, StopSlot> { self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) }
    fn register(&self, connection: &Connection) -> Result<(), String> {
        let mut slot = self.slot();
        if slot.stopped { let _ = connection.clone().close(); return Err(STOPPED.into()); }
        slot.connections.retain(|known| !known.is_closed());
        slot.connections.push(connection.clone());
        Ok(())
    }
    fn stop(&self) {
        let connections = { let mut slot = self.slot(); slot.stopped = true; std::mem::take(&mut slot.connections) };
        for connection in connections { let _ = connection.close(); }
    }
}
/// Start a bus reader on a thread of its own, its news into the window's channel.
fn spawn_reader(initial: bool, sender: channel::Sender<BusNews>, stop: Stop) {
    thread::spawn(move || follow_bus(initial, || open_bus(sender.clone(), &stop), |news| sender.send(news).is_ok()));
}
impl<'l, D: 'l> UnitSource<'l, D> {
    /// Start the bus reader; its news comes to `on_news` on the window's loop, the opening first. An error here: the
    /// channel could not join the loop (nothing was started).
    pub fn new(handle: &LoopHandle<'l, D>, on_news: impl FnMut(BusNews) + 'l) -> Result<Self, String> {
        let (sender, receiver) = channel::channel();
        // The channel's own `Closed` (the readers ended) adds nothing: each told its end before it.
        let token = handle.insert_source(receiver, {
            let mut on_news = on_news;
            move |event, _, _| { if let channel::Event::Msg(news) = event { on_news(news); } }
        }).map_err(|e| e.to_string())?;
        let stop = Stop::default();
        spawn_reader(true, sender.clone(), stop.clone());
        Ok(Self { handle: handle.clone(), token, sender, stop })
    }
    /// What starts a new bus reader once the last one has ended (its last news was `Closed` without `reopening`, or
    /// `Opened(Err)` after a close): its news comes to the same `on_news`, an `Opened` first. Its connection is a
    /// reconnection: it is opened again after a close only if the manager said something over it.
    pub fn restarter(&self) -> impl Fn() + 'static {
        let (sender, stop) = (self.sender.clone(), self.stop.clone());
        move || spawn_reader(false, sender.clone(), stop.clone())
    }
}
/// Dropping the source takes its channel out of the loop and closes the readers' bus connections: their signal streams
/// end and their threads return (a reader that is between two connections finds `Stop` refusing the next one).
impl<D> Drop for UnitSource<'_, D> { fn drop(&mut self) { self.handle.remove(self.token); self.stop.stop(); } }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn property_signatures() {
        let command = vec!["/usr/bin/rustam-session".into(), "--id".into(), "abc123def456".into()];
        let inherited_env = vec![("PATH".into(), "/bin".into()), ("CLAUDE_SECRET".into(), "strip".into())];
        let props = rustam_proto::unit::session_properties(rustam_proto::unit::SessionUnit {
            id: "abc123def456", project_dir: "/tmp", launch_name: "test", inherited_env: &inherited_env, command: &command, heavy: false, delegate_subgroup: true,
        }).unwrap();
        let converted = dbus_properties(props).unwrap();
        let signatures: Vec<_> = converted.iter().map(|(name, value)| (name.as_str(), value.value_signature().to_string())).collect();
        assert_eq!(signatures, vec![("Type", "s".into()), ("Slice", "s".into()), ("MemoryAccounting", "b".into()),
            ("Delegate", "b".into()), ("DelegateSubgroup", "s".into()),
            ("OOMPolicy", "s".into()), ("KillMode", "s".into()), ("TimeoutStopUSec", "t".into()),
            ("RuntimeDirectory", "as".into()), ("CollectMode", "s".into()), ("Restart", "s".into()),
            ("WorkingDirectory", "s".into()), ("Description", "s".into()), ("Environment", "as".into()), ("ExecStart", "a(sasb)".into())]);
        let exec = converted.iter().find(|(name, _)| name == "ExecStart").unwrap();
        let exec: Vec<(String, Vec<String>, bool)> = exec.1.try_clone().unwrap().try_into().unwrap();
        assert_eq!(exec, vec![(command[0].clone(), command, false)]);
    }
    /// A signal of the manager (`UnitNew` of a session unit, or `UnitFilesChanged` of no unit).
    fn signal(member: &str, unit: Option<&str>) -> zbus::Message {
        let builder = zbus::Message::signal(PATH, IFACE, member).unwrap();
        match unit {
            Some(unit) => builder.build(&(unit, OwnedObjectPath::try_from("/org/freedesktop/systemd1/unit/x").unwrap())).unwrap(),
            None => builder.build(&(true,)).unwrap(),
        }
    }
    #[test]
    fn the_end_of_the_signal_stream_says_whether_the_manager_spoke() {
        let mut events = Vec::new();
        assert_eq!(forward_signals(Vec::new(), |event| { events.push(event); true }), Some(false), "nothing heard");
        assert!(events.is_empty(), "the end itself is the reader's news (`Closed`), not a unit's");
        assert_eq!(forward_signals(vec![signal("UnitFilesChanged", None)], |event| { events.push(event); true }), Some(true),
            "a signal of no session unit is an exchange too");
        assert_eq!(forward_signals(vec![signal("UnitNew", Some("rustam-s-abc123def456.service"))], |_| false), None, "the loop is gone");
    }
    /// Owner 27.11 (two `daemon-reload` in a row left the window deaf): the reader hands the reload's two signals on as
    /// they are, in their place among the others, and makes no call of its own — `forward_signals` has nothing to call
    /// with. The burst behind the first reload's end is taken whole.
    #[test]
    fn a_reload_is_two_signals_handed_on_in_their_place_and_no_call() {
        let reloading = |begins: bool| zbus::Message::signal(PATH, IFACE, "Reloading").unwrap().build(&(begins,)).unwrap();
        let unit = "rustam-s-abc123def456.service";
        let mut signals = vec![reloading(true), signal("UnitRemoved", Some(unit)), signal("UnitNew", Some(unit)), reloading(false), reloading(true)];
        // the second reload's burst: more signals than the connection's queue holds (64)
        for _ in 0..200 { signals.push(signal("UnitRemoved", Some(unit))); signals.push(signal("UnitNew", Some(unit))); }
        signals.push(reloading(false));
        let mut events = Vec::new();
        assert_eq!(forward_signals(signals, |event| { events.push(event); true }), Some(true));
        assert_eq!(events.len(), 406);
        let (gone, came) = (UnitEvent::Gone("abc123def456".into()), UnitEvent::Appeared("abc123def456".into()));
        assert_eq!(events[..5], [UnitEvent::Reloading, gone, came, UnitEvent::Reloaded, UnitEvent::Reloading]);
        assert_eq!(events.last(), Some(&UnitEvent::Reloaded));
    }
    /// A news item of the bus reader, its connection a number.
    fn told(news: BusNews<u32>) -> Result<(u32, usize), String> {
        match news {
            BusNews::Opened(opened) => opened.map(|(c, units)| (c, units.len())),
            BusNews::Closed { reason, reopening } => Err(format!("closed: {reason}, reopening: {reopening}")),
            BusNews::Unit(event) => Err(format!("{event:?}")),
        }
    }
    fn closed(reopening: bool) -> Result<(u32, usize), String> { Err(format!("closed: {BUS_CLOSED}, reopening: {reopening}")) }
    #[test]
    fn a_closed_bus_connection_is_news_and_is_opened_again_once_with_its_list() {
        let unit = UnitInfo { id: "a".into(), unit: "rustam-session-a.service".into(), description: String::new(), active_state: "active".into() };
        // The manager speaks over the second connection: its close earns one more opening, which cannot reach the bus.
        let mut tries = vec![Err("no bus".to_owned()), Ok((2, vec![signal("UnitFilesChanged", None)])), Ok((1, Vec::new()))];
        let watched = std::cell::Cell::new(0);
        let mut news = Vec::new();
        follow_bus(true, || tries.pop().unwrap().map(|(connection, signals)| Opened { connection, units: vec![unit.clone()], signals, watch: || watched.set(watched.get() + 1) }),
            |item| { news.push(told(item)); true });
        assert_eq!(news, vec![Ok((1, 1)), closed(true), Ok((2, 1)), closed(true), Err("no bus".to_owned())],
            "opened; closed; opened again with its list; closed; the bus is not there: told, and no more tries");
        assert_eq!(watched.get(), 2, "the manager's name is watched on each open connection");
        // The window's loop is gone: the reader stops at the first news it cannot hand over, and opens no more.
        let mut opens = 0;
        follow_bus(true, || { opens += 1; Ok(Opened { connection: 0u32, units: Vec::new(), signals: Vec::new(), watch: || {} }) }, |_| false);
        assert_eq!(opens, 1);
    }
    #[test]
    fn a_bus_that_takes_the_connection_and_drops_it_is_opened_again_once_not_in_a_circle() {
        // Every opening succeeds and its connection closes at once, nothing heard over it.
        let (mut opens, mut news) = (0, Vec::new());
        follow_bus(true, || { opens += 1; Ok(Opened { connection: opens, units: Vec::new(), signals: Vec::new(), watch: || {} }) },
            |item| { news.push(told(item)); news.len() < 100 });
        assert_eq!(news, vec![Ok((1, 0)), closed(true), Ok((2, 0)), closed(false)],
            "the first connection's close is reopened once; the reopened one closed with nothing heard: the reader ends");
        assert_eq!(opens, 2);
        // A reader the window starts again (its next call) opens once, and ends at the same kind of close.
        let (mut opens, mut news) = (0, Vec::new());
        follow_bus(false, || { opens += 1; Ok(Opened { connection: opens, units: Vec::new(), signals: Vec::new(), watch: || {} }) },
            |item| { news.push(told(item)); news.len() < 100 });
        assert_eq!((opens, news), (1, vec![Ok((1, 0)), closed(false)]));
    }
    #[test]
    fn stopping_closes_the_readers_connections_and_ends_their_blocked_signal_streams() {
        let bus = crate::testbus::PrivateBus::start("units-stop");
        let open = || zbus::blocking::connection::Builder::address(bus.address.as_str()).unwrap().build().unwrap();
        let stop = Stop::default();
        let (ends, ended) = std::sync::mpsc::channel();
        for _ in 0..2 {
            let connection = open();
            stop.register(&connection).unwrap();
            let ends = ends.clone();
            // A reader as `follow_bus` and `watch_owner` are: blocked on the signals of its connection.
            std::thread::spawn(move || {
                let bus = Proxy::new(&connection, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus").unwrap();
                let signals = bus.receive_all_signals().unwrap();
                for _ in signals {}
                let _ = ends.send(());
            });
        }
        assert!(ended.recv_timeout(std::time::Duration::from_millis(300)).is_err(), "the readers block while the source lives");
        stop.stop();
        for _ in 0..2 { ended.recv_timeout(std::time::Duration::from_secs(10)).expect("a reader did not end with its connection"); }
        // A reader that opens its bus only now is refused, and what it opened is closed.
        let late = open();
        assert_eq!(stop.register(&late), Err(STOPPED.to_owned()));
        assert!(late.is_closed());
    }
    /// The owner's window, 27.11, on a bus of the test's own: a connection whose stream of the manager's signals nobody
    /// takes gets 300 of them, then makes a call. The answer stands behind the signals in the socket and is never read
    /// (the stream's queue holds 64): the call does not return. With the stream pumped it returns, and every signal is
    /// kept in its order.
    #[test]
    fn a_call_behind_an_undrained_stream_of_signals_never_returns_and_the_pump_lets_it_through() {
        use std::time::Duration;
        let bus = crate::testbus::PrivateBus::start("units-pump");
        let open = || zbus::blocking::connection::Builder::address(bus.address.as_str()).unwrap();
        let manager = open().name(BUS).unwrap().build().unwrap();
        let client = open().build().unwrap();
        let get_id = |connection: &Connection| connection.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "GetId", &()).is_ok();
        let signals = proxy(&client).unwrap().receive_all_signals().unwrap();
        let path = OwnedObjectPath::try_from("/org/freedesktop/systemd1/unit/x").unwrap();
        for n in 0..300 { manager.emit_signal(None::<zbus::names::BusName<'_>>, PATH, IFACE, "UnitNew", &(format!("rustam-s-{n:012}.service"), &path)).unwrap(); }
        // The bus has handed all of them on once it answers the manager itself.
        assert!(get_id(&manager));
        let (done, answer) = std::sync::mpsc::channel();
        let caller = client.clone();
        thread::spawn(move || { let _ = done.send(get_id(&caller)); });
        assert!(answer.recv_timeout(Duration::from_millis(1500)).is_err(), "nobody takes the signals: the call's answer is not read");
        let kept = pump(signals);
        assert_eq!(answer.recv_timeout(Duration::from_secs(10)), Ok(true), "the pump took the signals: the answer came");
        let units: Vec<UnitEvent> = (0..300).map(|_| kept.recv_timeout(Duration::from_secs(10)).ok().and_then(|m| signal_event(&m)).expect("a signal")).collect();
        assert_eq!(units.first(), Some(&UnitEvent::Appeared(format!("{:012}", 0))));
        assert_eq!(units.last(), Some(&UnitEvent::Appeared(format!("{:012}", 299))));
    }
    #[test]
    fn the_manager_leaving_is_news_and_its_return_lists_once() {
        let (mut lists, mut events) = (0, Vec::new());
        let unit = UnitInfo { id: "a".into(), unit: "rustam-session-a.service".into(), description: String::new(), active_state: "active".into() };
        watch_owner([None, Some(":1.9")], || { lists += 1; Ok(vec![unit.clone()]) }, |event| { events.push(event); true });
        assert_eq!(lists, 1, "one list for one return of the name");
        assert_eq!(events, vec![UnitEvent::Lost(NAME_LOST.into()), UnitEvent::Listed(Ok(vec![unit]))]);
        // The window's loop is gone: the reader stops at the first event it cannot hand over, and lists no more.
        let mut lists = 0;
        watch_owner([Some(":1.10"), Some(":1.11")], || { lists += 1; Ok(Vec::new()) }, |_| false);
        assert_eq!(lists, 1);
    }
}
