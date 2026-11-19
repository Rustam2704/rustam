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
/// `send` answers `false` once the window's loop is gone.
fn forward_signals(signals: impl IntoIterator<Item = zbus::Message>, mut send: impl FnMut(UnitEvent) -> bool) {
    for message in signals {
        if let Some(event) = signal_event(&message) && !send(event) { return; }
    }
    send(UnitEvent::Lost(BUS_CLOSED.into()));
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

/// Owns the two blocking bus readers (the manager's signals; the owner of its name) and their calloop channel, and the
/// window's one connection to the session bus: the starts and stops of units go over it too (already subscribed).
pub struct UnitSource<'l, D> { handle: LoopHandle<'l, D>, token: RegistrationToken, connection: Connection, _readers: [thread::JoinHandle<()>; 2] }
impl<'l, D: 'l> UnitSource<'l, D> {
    pub fn new(handle: &LoopHandle<'l, D>, on_event: impl FnMut(UnitEvent) + 'l) -> Result<(Self, Vec<UnitInfo>), String> {
        let connection = connection()?;
        let proxy = proxy(&connection)?;
        subscribe(&proxy)?;
        let signals = proxy.receive_all_signals().map_err(|e| e.to_string())?;
        // Watched before the list is read, so a change of owner after the list is not missed.
        let owners = proxy.receive_owner_changed().map_err(|e| e.to_string())?;
        let units = list_with_proxy(&proxy)?;
        let (sender, receiver) = channel::channel();
        // The channel's own `Closed` (both readers ended) adds nothing: each reader sent its `Lost` before ending.
        let token = handle.insert_source(receiver, {
            let mut on_event = on_event;
            move |event, _, _| { if let channel::Event::Msg(event) = event { on_event(event); } }
        }).map_err(|e| e.to_string())?;
        let owner_sender = sender.clone();
        let signal_reader = thread::spawn(move || forward_signals(signals, |event| sender.send(event).is_ok()));
        let relist_on = connection.clone();
        let owner_reader = thread::spawn(move ||
            watch_owner(owners, || relist(&relist_on), |event| owner_sender.send(event).is_ok()));
        Ok((Self { handle: handle.clone(), token, connection, _readers: [signal_reader, owner_reader] }, units))
    }
    /// The bus connection the units are heard on (a clone shares it).
    pub(crate) fn connection(&self) -> &Connection { &self.connection }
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
