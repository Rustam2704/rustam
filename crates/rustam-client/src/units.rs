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
    /// Units can no longer be heard come and go: the bus connection closed, or the manager left the bus.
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
pub(crate) fn subscribe(proxy: &Proxy<'_>) -> Result<(), String> {
    proxy.call("Subscribe", &()).map_err(|e| e.to_string())
}
/// Subscribe again and list the units: what the manager that came back owes this window.
fn relist(connection: &Connection) -> Result<Vec<UnitInfo>, String> {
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
        Some("JobRemoved") => message.body().deserialize::<(u32, OwnedObjectPath, String, String)>().ok()
            .and_then(|(job, _, unit, result)| names::id_from_session_unit(&unit).map(|id| UnitEvent::JobDone { job, id: id.into(), ok: result == "done" })),
        _ => None,
    }
}
/// The manager's signals as unit events; the stream ends only with the bus connection, and that end is news too.
/// `send` answers `false` once the window's loop is gone; so does this then.
fn forward_signals(signals: impl IntoIterator<Item = zbus::Message>, mut send: impl FnMut(UnitEvent) -> bool) -> bool {
    for message in signals {
        if let Some(event) = signal_event(&message) && !send(event) { return false; }
    }
    send(UnitEvent::Lost(BUS_CLOSED.into()))
}
/// What the bus reader tells the window's loop: the window's bus connection is open, with the first list of units (at
/// the start, and once more after the connection closed), or it could not be opened; the news of a unit.
pub enum BusNews<C = Connection> { Opened(Result<(C, Vec<UnitInfo>), String>), Unit(UnitEvent) }
/// One opening of the bus: its connection, the first list of units, the manager's signals (they end with the
/// connection), and the watch of the manager's name, started once the opening is told.
struct Opened<C, S, W> { connection: C, units: Vec<UnitInfo>, signals: S, watch: W }
/// The bus reader. It owns the window's connection to the session bus: it opens it (connect, subscribe, list), tells
/// it, then follows the manager's signals. When the connection closes (the signals end) that is `Lost`, and the
/// connection is opened again once, as the return of the manager's name is listed once: a new connection is told as
/// `Opened` with its list (the window compares it), a failure as `Opened(Err)`, and then the reader ends — nothing
/// retries by itself. `send` answers `false` once the window's loop is gone: the reader ends there too.
fn follow_bus<C, S, W>(mut open: impl FnMut() -> Result<Opened<C, S, W>, String>, mut send: impl FnMut(BusNews<C>) -> bool)
where S: IntoIterator<Item = zbus::Message>, W: FnOnce() {
    loop {
        let opened = match open() { Ok(opened) => opened, Err(why) => { send(BusNews::Opened(Err(why))); return; } };
        let Opened { connection, units, signals, watch } = opened;
        if !send(BusNews::Opened(Ok((connection, units)))) { return; }
        watch();
        if !forward_signals(signals, |event| send(BusNews::Unit(event))) { return; }
    }
}
/// Open the window's connection to the session bus: subscribed to the manager, its signals and the owner of its name
/// watched before the list is read (a change after the list is not missed). Blocking: the bus reader's thread runs it.
fn open_bus(news: channel::Sender<BusNews>) -> Result<Opened<Connection, impl IntoIterator<Item = zbus::Message>, impl FnOnce()>, String> {
    let connection = connection()?;
    let proxy = proxy(&connection)?;
    subscribe(&proxy)?;
    let signals = proxy.receive_all_signals().map_err(|e| e.to_string())?;
    let owners = proxy.receive_owner_changed().map_err(|e| e.to_string())?;
    let units = list_with_proxy(&proxy)?;
    let relist_on = connection.clone();
    // The owner reader ends with its connection (its stream ends silently: the signal reader says `Lost`).
    let watch = move || { thread::spawn(move || watch_owner(owners, || relist(&relist_on), |event| news.send(BusNews::Unit(event)).is_ok())); };
    Ok(Opened { connection, units, signals, watch })
}
/// The owner of `org.freedesktop.systemd1` changes: no owner is `Lost`; a new owner is one `relist` (`Listed`), one per
/// change, with no retry of its own.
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
    let _job: OwnedObjectPath = proxy(connection)?.call("StopUnit", &(unit.as_str(), "replace")).map_err(|e| e.to_string())?;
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
            (_, PropValue::Micros(value)) => Value::new(value),
        };
        OwnedValue::try_from(value).map(|value| (name, value)).map_err(|e| e.to_string())
    }).collect()
}

/// Owns the bus reader (`follow_bus`, on a thread of its own: the window's loop never waits for the bus) and its
/// calloop channel. The window's one connection to the session bus comes from it as `BusNews::Opened`: the starts and
/// stops of units go over it too (already subscribed).
pub struct UnitSource<'l, D> { handle: LoopHandle<'l, D>, token: RegistrationToken }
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
        thread::spawn(move || follow_bus(|| open_bus(sender.clone()), |news| sender.send(news).is_ok()));
        Ok(Self { handle: handle.clone(), token })
    }
}
impl<D> Drop for UnitSource<'_, D> { fn drop(&mut self) { self.handle.remove(self.token); } }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn property_signatures() {
        let command = vec!["/usr/bin/rustam-session".into(), "--id".into(), "abc123def456".into()];
        let inherited_env = vec![("PATH".into(), "/bin".into()), ("CLAUDE_SECRET".into(), "strip".into())];
        let props = rustam_proto::unit::session_properties(rustam_proto::unit::SessionUnit {
            id: "abc123def456", project_dir: "/tmp", launch_name: "test", inherited_env: &inherited_env, command: &command,
        }).unwrap();
        let converted = dbus_properties(props).unwrap();
        let signatures: Vec<_> = converted.iter().map(|(name, value)| (name.as_str(), value.value_signature().to_string())).collect();
        assert_eq!(signatures, vec![("Type", "s".into()), ("Delegate", "b".into()), ("DelegateSubgroup", "s".into()),
            ("OOMPolicy", "s".into()), ("KillMode", "s".into()), ("TimeoutStopUSec", "t".into()),
            ("RuntimeDirectory", "as".into()), ("CollectMode", "s".into()), ("Restart", "s".into()),
            ("WorkingDirectory", "s".into()), ("Description", "s".into()), ("Environment", "as".into()), ("ExecStart", "a(sasb)".into())]);
        let exec = converted.iter().find(|(name, _)| name == "ExecStart").unwrap();
        let exec: Vec<(String, Vec<String>, bool)> = exec.1.try_clone().unwrap().try_into().unwrap();
        assert_eq!(exec, vec![(command[0].clone(), command, false)]);
    }
    #[test]
    fn the_end_of_the_signal_stream_is_news() {
        let mut events = Vec::new();
        forward_signals(std::iter::empty(), |event| { events.push(event); true });
        assert_eq!(events, vec![UnitEvent::Lost(BUS_CLOSED.into())]);
    }
    /// A news item of the bus reader, its connection a number.
    fn told(news: BusNews<u32>) -> Result<(u32, usize), String> {
        match news { BusNews::Opened(opened) => opened.map(|(c, units)| (c, units.len())), BusNews::Unit(event) => Err(format!("{event:?}")) }
    }
    #[test]
    fn a_closed_bus_connection_is_news_and_is_opened_again_once_with_its_list() {
        let unit = UnitInfo { id: "a".into(), unit: "rustam-session-a.service".into(), description: String::new(), active_state: "active".into() };
        // Two openings succeed (each connection closes: its signals end), the third cannot reach the bus.
        let mut tries = vec![Err("no bus".to_owned()), Ok(2), Ok(1)];
        let watched = std::cell::Cell::new(0);
        let mut news = Vec::new();
        follow_bus(|| tries.pop().unwrap().map(|connection| Opened { connection, units: vec![unit.clone()], signals: Vec::new(), watch: || watched.set(watched.get() + 1) }),
            |item| { news.push(told(item)); true });
        let lost = Err(format!("{:?}", UnitEvent::Lost(BUS_CLOSED.into())));
        assert_eq!(news, vec![Ok((1, 1)), lost.clone(), Ok((2, 1)), lost, Err("no bus".to_owned())],
            "opened; closed; opened again with its list; closed; the bus is not there: told, and no more tries");
        assert_eq!(watched.get(), 2, "the manager's name is watched on each open connection");
        // The window's loop is gone: the reader stops at the first news it cannot hand over, and opens no more.
        let mut opens = 0;
        follow_bus(|| { opens += 1; Ok(Opened { connection: 0u32, units: Vec::new(), signals: Vec::new(), watch: || {} }) }, |_| false);
        assert_eq!(opens, 1);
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
