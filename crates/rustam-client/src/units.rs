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
pub enum UnitEvent { Appeared(String), Gone(String), JobDone { job: u32, id: String, ok: bool } }

pub(crate) fn connection() -> Result<Connection, String> { Connection::session().map_err(|e| e.to_string()) }
pub(crate) fn proxy(connection: &Connection) -> Result<Proxy<'_>, String> {
    Proxy::new(connection, BUS, PATH, IFACE).map_err(|e| e.to_string())
}
pub(crate) fn subscribe(proxy: &Proxy<'_>) -> Result<(), String> {
    proxy.call("Subscribe", &()).map_err(|e| e.to_string())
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
pub fn stop_session(id: &str) -> Result<(), String> {
    let unit = names::session_unit(id).ok_or_else(|| format!("неверный номер сессии: {id}"))?;
    let connection = connection()?;
    let _job: OwnedObjectPath = proxy(&connection)?.call("StopUnit", &(unit.as_str(), "replace")).map_err(|e| e.to_string())?;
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

/// Owns the one blocking bus reader and its calloop channel registration.
pub struct UnitSource<'l, D> { handle: LoopHandle<'l, D>, token: RegistrationToken, _reader: thread::JoinHandle<()> }
impl<'l, D: 'l> UnitSource<'l, D> {
    pub fn new(handle: &LoopHandle<'l, D>, on_event: impl FnMut(UnitEvent) + 'l) -> Result<(Self, Vec<UnitInfo>), String> {
        let connection = connection()?;
        let proxy = proxy(&connection)?;
        subscribe(&proxy)?;
        let signals = proxy.receive_all_signals().map_err(|e| e.to_string())?;
        let units = list_with_proxy(&proxy)?;
        let (sender, receiver) = channel::channel();
        let token = handle.insert_source(receiver, {
            let mut on_event = on_event;
            move |event, _, _| { if let channel::Event::Msg(event) = event { on_event(event); } }
        }).map_err(|e| e.to_string())?;
        let reader = thread::spawn(move || {
            for signal in signals {
                let message = signal;
                let event = match message.header().member().map(|m| m.as_str()) {
                    Some("UnitNew") => message.body().deserialize::<(String, OwnedObjectPath)>().ok()
                        .and_then(|(unit, _)| names::id_from_session_unit(&unit).map(|id| UnitEvent::Appeared(id.into()))),
                    Some("UnitRemoved") => message.body().deserialize::<(String, OwnedObjectPath)>().ok()
                        .and_then(|(unit, _)| names::id_from_session_unit(&unit).map(|id| UnitEvent::Gone(id.into()))),
                    Some("JobRemoved") => message.body().deserialize::<(u32, OwnedObjectPath, String, String)>().ok()
                        .and_then(|(job, _, unit, result)| names::id_from_session_unit(&unit).map(|id| UnitEvent::JobDone { job, id: id.into(), ok: result == "done" })),
                    _ => None,
                };
                if let Some(event) = event && sender.send(event).is_err() { break; }
            }
        });
        Ok((Self { handle: handle.clone(), token, _reader: reader }, units))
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
}
