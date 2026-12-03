//! The transient unit a hand-over starts the next window in: its own service, so the old window's end does not take it
//! down, with one end of a socket pair as its standard input (the hand-over's marks go over it).

use crate::{launch, units};
use rustam_proto::unit::PropValue;
use std::{ffi::OsString, os::fd::OwnedFd, path::Path};
use zbus::zvariant::{Fd, OwnedObjectPath, OwnedValue, Value};

/// How long a window that was asked to stop has before systemd kills it.
const STOP_TIMEOUT_MICROS: u64 = 5_000_000;
const STDIN_PROPERTY: &str = "StandardInputFileDescriptor";

/// The connection `start` and `stop` take: the session bus, where systemd's user manager is.
pub type Bus = zbus::blocking::Connection;

/// A connection to the session bus for `start` and `stop`.
pub fn connect() -> Result<Bus, String> {
    Bus::session().map_err(|e| format!("the session bus: {e}"))
}

/// The transient unit a hand-over starts the next window in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowUnit { pub name: String }

/// Pure: the property list (everything except the descriptor). `env` is this process's environment as `launch::unit_env`
/// filters it (what systemd told this unit about itself and every `CLAUDE*` variable are dropped; a variable that is not
/// UTF-8 is dropped and named in the returned notes) plus `extra` (which wins over an inherited variable of the same name).
pub fn properties(exe: &Path, args: &[&str], env: impl IntoIterator<Item = (OsString, OsString)>, extra: &[(String, String)]) -> (Vec<(String, PropValue)>, Vec<String>) {
    let inherited = launch::unit_env(env);
    let mut notes: Vec<String> = inherited.raw.iter()
        .map(|(key, _)| format!("the variable {key:?} is not UTF-8 and was not passed on to the window"))
        .collect();
    let mut command = vec![exe.to_string_lossy().into_owned()];
    command.extend(args.iter().map(|arg| (*arg).to_owned()));
    let environment = inherited.utf8.into_iter().map(|(key, value)| format!("{key}={value}")).collect();
    let mut properties = vec![
        ("Description".to_owned(), PropValue::String("rustam".into())),
        ("Slice".to_owned(), PropValue::String("app.slice".into())),
        ("CollectMode".to_owned(), PropValue::String("inactive-or-failed".into())),
        ("ExecStart".to_owned(), PropValue::Strings(command)),
        ("Environment".to_owned(), PropValue::Strings(environment)),
        ("TimeoutStopUSec".to_owned(), PropValue::Micros(STOP_TIMEOUT_MICROS)),
    ];
    if let Err(e) = launch::add_environment(&mut properties, extra) { notes.push(format!("the extra variables were not set: {e}")); }
    (properties, notes)
}

/// `StartTransientUnit(name, "fail", properties + StandardInputFileDescriptor, [])` on `connection` (the session bus).
/// `stdin` is closed here once systemd has answered: the caller keeps no copy of it.
pub fn start(connection: &zbus::blocking::Connection, name: &str, exe: &Path, args: &[&str], extra: &[(String, String)], stdin: OwnedFd) -> Result<WindowUnit, String> {
    exe.to_str().ok_or_else(|| format!("{}: path is not UTF-8", exe.display()))?;
    let (properties, _notes) = properties(exe, args, std::env::vars_os(), extra);
    let mut properties = units::dbus_properties(properties)?;
    let descriptor = OwnedValue::try_from(Value::from(Fd::from(&stdin))).map_err(|e| e.to_string())?;
    properties.push((STDIN_PROPERTY.to_owned(), descriptor));
    let aux: Vec<(String, Vec<(String, OwnedValue)>)> = Vec::new();
    let _job: OwnedObjectPath = units::proxy(connection)?
        .call("StartTransientUnit", &(name, "fail", properties, aux))
        .map_err(|e| format!("starting {name}: {e}"))?;
    Ok(WindowUnit { name: name.to_owned() })
}

/// `StopUnit(name, "replace")`; returns when systemd has taken the request, not when the unit is gone.
pub fn stop(connection: &zbus::blocking::Connection, name: &str) -> Result<(), String> {
    units::stop_unit_on(connection, name)
}

/// The interface of a service unit that holds how its main process ended.
const SERVICE_IFACE: &str = "org.freedesktop.systemd1.Service";
const PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";
/// The interface every unit has, with its `LoadState`.
const UNIT_IFACE: &str = "org.freedesktop.systemd1.Unit";

/// A unit whose end can be watched is `loaded`; any other state (`not-found` for one already collected) is an error.
fn loaded(unit: &str, state: &str) -> Result<(), String> {
    if state == "loaded" { Ok(()) } else { Err(format!("{unit} is {state}: its end can no longer be told")) }
}

/// How the main process of a unit ended, as its manager tells it: `code` is `ExecMainCode` (the `si_code` of the end:
/// 1 exited, 2 killed by a signal, 3 killed and dumped core), `status` is `ExecMainStatus` (the exit code, or the signal),
/// `result` is the service's `Result` (`signal`, `oom-kill`, `timeout`, …; empty when the manager did not say it). The
/// manager sets `Result` with the end of the main process (an out-of-memory kill is checked before the end is handled), so
/// the change that names the end names its result too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MainEnd { pub code: i32, pub status: i32, pub result: String }

/// `ExecMainCode` of a process killed by a signal (`CLD_KILLED`).
pub const KILLED: i32 = 2;
/// The service's `Result` when the kernel's (or systemd-oomd's) out-of-memory killer ended a process of it.
pub const OOM_KILL: &str = "oom-kill";

/// The watch over the end of a unit's main process, set up while the unit is loaded: the manager's word on the end comes
/// as a signal and is not missed, though the unit is collected right after it ends (`CollectMode=inactive-or-failed`
/// leaves nothing to ask then).
pub struct EndWatch { signals: zbus::blocking::MessageIterator, ended: Option<MainEnd> }

/// The object path systemd gives unit `name`: every byte that is not a letter or a digit (and a leading digit) is
/// `_` and two hex digits.
pub fn unit_path(name: &str) -> String {
    let mut path = String::from("/org/freedesktop/systemd1/unit/");
    for (at, byte) in name.bytes().enumerate() {
        if byte.is_ascii_alphabetic() || (byte.is_ascii_digit() && at > 0) { path.push(byte as char) } else { path.push_str(&format!("_{byte:02x}")) }
    }
    path
}

/// Starts to watch `unit`: the signal of its changes is subscribed first, then what it says now is read. A unit that is
/// not loaded is an error (its end, if it came, can no longer be told); one whose main process has ended already carries
/// that end.
pub fn watch_end(connection: &Bus, unit: &str) -> Result<EndWatch, String> {
    let manager = units::proxy(connection)?;
    units::subscribed(&manager)?;
    let path = unit_path(unit);
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(units::BUS)
        .and_then(|b| b.path(path.as_str()))
        .and_then(|b| b.interface(PROPERTIES_IFACE))
        .and_then(|b| b.member("PropertiesChanged"))
        .map_err(|e| e.to_string())?
        .build();
    let signals = zbus::blocking::MessageIterator::for_match_rule(rule, connection, None).map_err(|e| e.to_string())?;
    let get = |name: &str| -> Result<OwnedValue, String> {
        let reply = connection.call_method(Some(units::BUS), path.as_str(), Some(PROPERTIES_IFACE), "Get", &(SERVICE_IFACE, name)).map_err(|e| format!("{unit}: {e}"))?;
        reply.body().deserialize().map_err(|e| e.to_string())
    };
    // A unit already collected is not an error of the call: asked for, systemd loads a stub of it (`not-found`) whose main
    // process never ran, and no signal would ever name its end. Its end can no longer be told: an error, as the doc says.
    let state = connection.call_method(Some(units::BUS), path.as_str(), Some(PROPERTIES_IFACE), "Get", &(UNIT_IFACE, "LoadState"))
        .map_err(|e| format!("{unit}: {e}"))
        .and_then(|reply| reply.body().deserialize::<OwnedValue>().map_err(|e| e.to_string()))
        .and_then(|value| String::try_from(value).map_err(|e| e.to_string()))?;
    loaded(unit, &state)?;
    let int = |name: &str| get(name).and_then(|value| i32::try_from(value).map_err(|e| e.to_string()));
    let code = int("ExecMainCode")?;
    let ended = if code == 0 { None } else {
        let result = get("Result").ok().and_then(|value| String::try_from(value).ok()).unwrap_or_default();
        Some(MainEnd { code, status: int("ExecMainStatus")?, result })
    };
    Ok(EndWatch { signals, ended })
}

impl EndWatch {
    /// The end of the main process: what the watch found at its start, or the manager's next word on it. `Err`: the bus
    /// closed first.
    pub fn wait(mut self) -> Result<MainEnd, String> {
        if let Some(end) = self.ended { return Ok(end) }
        for message in &mut self.signals {
            let message = message.map_err(|e| e.to_string())?;
            let Ok((interface, changed, _)) = message.body().deserialize::<(String, std::collections::HashMap<String, OwnedValue>, Vec<String>)>() else { continue };
            if interface != SERVICE_IFACE { continue }
            if let Some(end) = main_end(&changed) { return Ok(end) }
        }
        Err("the session bus closed before the unit ended".into())
    }
}

/// The end a change of a service's properties tells: none while `ExecMainCode` is 0 (still running) or not among them.
fn main_end(changed: &std::collections::HashMap<String, OwnedValue>) -> Option<MainEnd> {
    let int = |name: &str| changed.get(name).and_then(|value| i32::try_from(value).ok());
    let code = int("ExecMainCode").filter(|code| *code != 0)?;
    let result = changed.get("Result").and_then(|value| <&str>::try_from(value).ok()).unwrap_or_default().to_owned();
    Some(MainEnd { code, status: int("ExecMainStatus").unwrap_or(0), result })
}

/// `app-rustam@<unix seconds>-<pid>.service`: the form desktops read as application `rustam` (the instance after the `@`);
/// `app-rustam-<…>.service` would parse as launcher `rustam`.
pub fn fresh_name() -> String {
    let seconds = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    format!("app-rustam@{seconds}-{}.service", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    fn os(text: &str) -> OsString { OsString::from(text) }
    fn find<'a>(properties: &'a [(String, PropValue)], name: &str) -> &'a PropValue {
        &properties.iter().find(|(key, _)| key == name).unwrap_or_else(|| panic!("no {name}")).1
    }

    #[test]
    fn only_a_loaded_unit_can_be_watched() {
        assert!(loaded("w.service", "loaded").is_ok());
        for state in ["not-found", "error", "masked", "merged", "stub", "bad-setting"] {
            assert!(loaded("w.service", state).unwrap_err().contains(state), "{state}");
        }
    }

    /// A unit that is gone (collected after its end, or never there) cannot be watched: systemd answers its properties
    /// with a stub's (`ExecMainCode` 0), so a watch over it would wait for an end no signal names. Needs the user's
    /// manager: `cargo test -p rustam-client gone_unit -- --ignored`.
    #[test]
    #[ignore]
    fn a_gone_unit_is_an_error_not_a_watch_that_never_ends() {
        let bus = connect().unwrap();
        let unit = format!("rustam-test-gone-{}.service", std::process::id());
        let error = watch_end(&bus, &unit).err().expect("a gone unit is an error");
        assert!(error.contains("not-found"), "{error}");
    }

    #[test]
    fn property_list_for_a_sample_environment() {
        let env = vec![
            (os("HOME"), os("/home/u")),
            (os("CLAUDECODE"), os("1")),
            (os("CLAUDE_CODE_SESSION_ID"), os("x")),
            (os("INVOCATION_ID"), os("abc")),
            (os("LANG"), os("C")),
            (os("BAD"), OsString::from_vec(vec![0xff, 0xfe])),
        ];
        let extra = [("LANG".to_owned(), "ru".to_owned()), ("NEW".to_owned(), "1".to_owned())];
        let (properties, notes) = properties(Path::new("/v/x/rustam"), &["--take-over"], env, &extra);
        assert_eq!(find(&properties, "Description"), &PropValue::String("rustam".into()));
        assert_eq!(find(&properties, "Slice"), &PropValue::String("app.slice".into()));
        assert_eq!(find(&properties, "CollectMode"), &PropValue::String("inactive-or-failed".into()));
        assert_eq!(find(&properties, "TimeoutStopUSec"), &PropValue::Micros(5_000_000));
        assert_eq!(find(&properties, "ExecStart"), &PropValue::Strings(vec!["/v/x/rustam".into(), "--take-over".into()]));
        assert_eq!(find(&properties, "Environment"), &PropValue::Strings(vec!["HOME=/home/u".into(), "LANG=ru".into(), "NEW=1".into()]));
        assert_eq!(properties.len(), 6, "nothing else is set: {properties:?}");
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("BAD"), "{notes:?}");
    }

    #[test]
    fn exec_start_has_the_shape_systemd_takes() {
        let (properties, _) = properties(Path::new("/v/x/rustam"), &["--take-over"], Vec::new(), &[]);
        let converted = units::dbus_properties(properties).unwrap();
        let signature = |name: &str| converted.iter().find(|(key, _)| key == name).unwrap().1.value_signature().to_string();
        assert_eq!(signature("ExecStart"), "a(sasb)");
        assert_eq!(signature("TimeoutStopUSec"), "t");
        assert_eq!(signature("Environment"), "as");
    }

    #[test]
    fn descriptor_property_has_type_h() {
        let (ours, _theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let fd: OwnedFd = ours.into();
        let value = OwnedValue::try_from(Value::from(Fd::from(&fd))).unwrap();
        assert_eq!(value.value_signature().to_string(), "h");
    }

    #[test]
    fn a_unit_path_is_escaped_as_systemd_does() {
        assert_eq!(unit_path("updprobe1.service"), "/org/freedesktop/systemd1/unit/updprobe1_2eservice");
        assert_eq!(unit_path("app-rustam@17-42.service"), "/org/freedesktop/systemd1/unit/app_2drustam_4017_2d42_2eservice");
        assert_eq!(unit_path("1a.service"), "/org/freedesktop/systemd1/unit/_31a_2eservice", "a leading digit is escaped");
    }

    #[test]
    fn the_end_of_a_main_process_is_read_from_a_change_that_names_it() {
        let change = |pairs: &[(&str, i32)]| pairs.iter().map(|(name, value)| ((*name).to_owned(), OwnedValue::from(*value))).collect::<std::collections::HashMap<_, _>>();
        let end = |code, status, result: &str| Some(MainEnd { code, status, result: result.into() });
        assert_eq!(main_end(&change(&[("ExecMainCode", 2), ("ExecMainStatus", 9)])), end(KILLED, 9, ""), "no Result in the change: none told");
        let mut oom = change(&[("ExecMainCode", 2), ("ExecMainStatus", 9)]);
        oom.insert("Result".into(), OwnedValue::try_from(Value::from(OOM_KILL)).unwrap());
        assert_eq!(main_end(&oom), end(KILLED, 9, OOM_KILL), "the result is read from the same change");
        assert_eq!(main_end(&change(&[("ExecMainCode", 1), ("ExecMainStatus", 101)])), end(1, 101, ""));
        assert_eq!(main_end(&change(&[("ExecMainCode", 0), ("ExecMainStatus", 0)])), None, "still running");
        assert_eq!(main_end(&change(&[("MainPID", 7)])), None, "a change that does not name the end");
    }

    #[test]
    fn fresh_name_is_app_rustam_at_seconds_pid() {
        let name = fresh_name();
        let middle = name.strip_prefix("app-rustam@").and_then(|rest| rest.strip_suffix(".service")).unwrap_or_else(|| panic!("{name}"));
        let (seconds, pid) = middle.split_once('-').unwrap_or_else(|| panic!("{name}"));
        assert!(!seconds.is_empty() && seconds.bytes().all(|b| b.is_ascii_digit()), "{name}");
        assert_eq!(pid, std::process::id().to_string());
    }
}
