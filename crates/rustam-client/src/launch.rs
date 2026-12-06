use crate::{SessionId, plugin, units};
use rustam_proto::{claude_launch::{ClaudeLaunch, claude_command}, names, unit::{PropValue, SessionUnit, session_properties}};
use std::{env, ffi::OsString, fs::File, io::Read, path::{Path, PathBuf}, sync::Mutex};
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

#[derive(Debug, Clone)]
pub struct SessionRequest {
    pub program: Vec<String>, pub project_dir: PathBuf, pub launch_name: String,
    pub cols: u16, pub rows: u16, pub cell_w: u16, pub cell_h: u16,
    pub colors: std::collections::BTreeMap<String, String>, pub plugin_dirs: Vec<PathBuf>,
    /// The Claude Code conversation to continue (`claude --resume`); only for a `claude` program.
    pub resume: Option<String>,
    /// With `resume`: `--fork-session`, a new conversation that continues the old one.
    pub fork: bool,
    /// With `resume`: `launch_name` is the hub's own name of the conversation and Claude Code takes it (`--name`).
    pub rename: bool,
    /// With `resume`: the first message of the resumed conversation (after `--` in claude's command line).
    pub prompt: Option<String>,
    /// `claude_fullscreen` of the hub's config: Claude Code's own full-screen renderer; only for a `claude` program.
    pub fullscreen: bool,
    /// The program is Claude Code: it gets the event plugin, the launch keys and the renderer, the Claude Code daemon is
    /// started for it, and its session takes the plugin's events. Said by whoever starts it: the window — the program is
    /// `claude_bin` of its settings, under any file name; `rustam-ctl run` — the file is called `claude` (`is_claude`).
    pub claude: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartError { Message(String), NameTaken, JobFailed }
impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self { Self::Message(s) => f.write_str(s), Self::NameTaken => f.write_str("session unit name is occupied after three attempts"), Self::JobFailed => f.write_str("the session process failed before it was ready") }
    }
}
impl std::error::Error for StartError {}
impl From<String> for StartError { fn from(s: String) -> Self { Self::Message(s) } }
impl From<&str> for StartError { fn from(s: &str) -> Self { Self::Message(s.into()) } }
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSession { pub id: SessionId, pub job: u32 }

fn random_id() -> Result<String, String> {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut file = File::open("/dev/urandom").map_err(|e| e.to_string())?;
    let mut id = String::with_capacity(12);
    while id.len() < 12 { let mut byte = [0]; file.read_exact(&mut byte).map_err(|e| e.to_string())?; if byte[0] < 252 { id.push(ALPHABET[(byte[0] % 36) as usize] as char); } }
    Ok(id)
}
pub fn is_claude(program: &str) -> bool { Path::new(program).file_name().is_some_and(|name| name == "claude") }
/// The program is Codex: the file is called `codex` (the window's Codex sessions run `codex`, found in `PATH`).
pub fn is_codex(program: &str) -> bool { Path::new(program).file_name().is_some_and(|name| name == "codex") }
/// The error systemd answers `StartTransientUnit` with when a unit of that name already exists.
const UNIT_EXISTS: &str = "org.freedesktop.systemd1.UnitExists";
/// The unit name is taken: told by the D-Bus error name, not by its text (the text is free-form and may be translated).
fn unit_exists(error: &zbus::Error) -> bool { matches!(error, zbus::Error::MethodError(name, ..) if name.as_str() == UNIT_EXISTS) }
/// The environment of a launch in two parts. D-Bus strings, and with them systemd's `Environment=` entries, are UTF-8
/// only: the variables whose name and value are UTF-8 go in `Environment=` (`utf8`); the others (`raw`) cannot, and
/// go to the session as `--env-hex` arguments, as bytes. Reading the environment with `env::vars()` would panic on them.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct LaunchEnv { pub(crate) utf8: Vec<(String, String)>, pub(crate) raw: Vec<(OsString, OsString)> }
pub(crate) fn unit_env(vars: impl IntoIterator<Item = (OsString, OsString)>) -> LaunchEnv {
    let mut env = LaunchEnv::default();
    for (key, value) in vars {
        // What systemd told the launching unit about itself is not the new unit's (`names::UNIT_ONLY_ENV`), nor what the
        // launching Claude Code told its own children (`names::claude_env`): with them the new session's claude writes no
        // session file and no transcript. Both parts are cleaned here, the not-UTF-8 one too.
        if names::unit_only_env(&key) || names::claude_env(&key) { continue; }
        match (key.into_string(), value.into_string()) {
            (Ok(key), Ok(value)) => env.utf8.push((key, value)),
            (key, value) => env.raw.push((key.map_or_else(|k| k, OsString::from), value.map_or_else(|v| v, OsString::from))),
        }
    }
    env
}
pub fn add_environment(properties: &mut [(String, PropValue)], extra: &[(String, String)]) -> Result<(), String> {
    if extra.is_empty() { return Ok(()) }
    let (_, PropValue::Strings(environment)) = properties.iter_mut().find(|(name, _)| name == "Environment")
        .ok_or("session properties have no Environment")? else { return Err("Environment has the wrong type".into()) };
    for (key, value) in extra {
        environment.retain(|entry| entry.split_once('=').is_none_or(|(name, _)| name != key));
        environment.push(format!("{key}={value}"));
    }
    Ok(())
}
/// `CLAUDE_CODE_SHELL_PREFIX=<path of rustam-work>` for a Claude Code session (the path must be UTF-8: it is a D-Bus string).
fn shell_prefix_env(work_bin: &Path) -> Result<(String, String), String> {
    let path = work_bin.to_str().ok_or("rustam-work path is not UTF-8")?;
    Ok((names::SHELL_PREFIX_ENV.into(), path.into()))
}
/// A file that can be run: without it every command of the session would end with 127 (critic p-mem-crit2 C1).
fn runnable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}
/// Variables as bytes (names and values that are not UTF-8).
type RawEnv = Vec<(OsString, OsString)>;
/// The not-UTF-8 inherited variables that go to the session's credential (`prepared`), less those whose name the unit's
/// own `Environment=` of `properties` sets: the session applies its credential over `Environment=`, so an inherited copy of a
/// variable the launch sets (`RUSTAM_SESSION`, `RUSTAM_WORK_SLICE`) would reach the program over the launch's value.
/// The UTF-8 copies are replaced in `Environment=` itself (`session_properties`); these are dropped here.
fn launch_wins(properties: &[(String, PropValue)], raw: &[(OsString, OsString)]) -> RawEnv {
    use std::os::unix::ffi::OsStrExt;
    let set: Vec<&[u8]> = match properties.iter().find(|(name, _)| name == "Environment") {
        Some((_, PropValue::Strings(env))) => env.iter().map(|entry| entry.split_once('=').map_or(entry.as_str(), |(name, _)| name).as_bytes()).collect(),
        _ => Vec::new(),
    };
    raw.iter().filter(|(name, _)| !set.contains(&name.as_bytes())).cloned().collect()
}
/// `delegate_subgroup`: the manager takes `DelegateSubgroup=` (`units::delegate_subgroup_supported`). Gives the unit's
/// properties and the variables of the session's credential (`launch_wins`; empty: no credential).
///
/// The variables that are not UTF-8 travel as bytes in the unit's own credential (`SetCredential=`, named
/// `names::ENV_CREDENTIAL`), inside the very call that starts the unit: the unit owns them from its first instant,
/// systemd hands them to the session in `$CREDENTIALS_DIRECTORY` and removes them when the unit stops. A file the window
/// wrote before the call (as builds before this one did) had no owner while the window was between the file and the
/// call: a window killed there left it until the machine stopped.
fn prepared(request: &SessionRequest, id: &str, inherited: &LaunchEnv, delegate_subgroup: bool) -> Result<(Vec<(String, PropValue)>, RawEnv), String> {
    let inherited_env = &inherited.utf8[..];
    if request.program.is_empty() { return Err("empty program".into()); }
    let project = request.project_dir.to_str().ok_or("project path is not UTF-8")?;
    let (program, extra_env) = if request.claude {
        // The extra arguments of the program come after the message, which would make them part of it.
        if request.prompt.is_some() && request.resume.is_some() && request.program.len() > 1 { return Err("a first message cannot go with extra program arguments".into()); }
        let mut plugin_dirs = vec![plugin::plugin_dir()?];
        plugin_dirs.extend(request.plugin_dirs.iter().cloned());
        let (mut argv, env) = claude_command(ClaudeLaunch { name: &request.launch_name, plugin_dirs: &plugin_dirs, fullscreen: request.fullscreen, resume: request.resume.as_deref(), fork: request.fork, rename: request.rename, prompt: request.prompt.as_deref() });
        argv[0] = request.program[0].clone();
        argv.extend(request.program.iter().skip(1).cloned());
        let mut env = env;
        // Claude Code runs every Bash command as `<prefix> '<command>'`: `rustam-work` puts it under the memory budget, the
        // agent itself stays outside it.
        // A rustam-work that is not there (an install that missed it) gives no prefix: the commands then run in the session's
        // own group, outside the budget, instead of failing one by one.
        let work = crate::sibling_binary("rustam-work")?;
        if runnable(&work) { env.push(shell_prefix_env(&work)?); }
        else { eprintln!("rustam: {} is not there: the commands of this session are not under the memory budget", work.display()); }
        (argv, env)
    } else { (request.program.clone(), Vec::new()) };
    let session_bin = crate::sibling_binary("rustam-session")?;
    let session_bin = session_bin.to_str().ok_or("session binary path is not UTF-8")?;
    let build = |credential: bool| -> Result<Vec<(String, PropValue)>, String> {
        let mut command = vec![session_bin.into(), "--id".into(), id.into(), "--name".into(), request.launch_name.clone(),
            "--cols".into(), request.cols.to_string(), "--rows".into(), request.rows.to_string(),
            "--cell-w".into(), request.cell_w.to_string(), "--cell-h".into(), request.cell_h.to_string()];
        if request.claude { command.push("--claude".into()); }
        // The conversation the program continues is the session's from its start (`rustam-session --claude-session`): the
        // very id that stands after `--resume`. A branch (`fork`) is a new conversation, which only Claude Code can name.
        if let Some(conversation) = request.resume.as_deref().filter(|_| request.claude && !request.fork) { command.extend(["--claude-session".into(), conversation.into()]); }
        // The values go in the unit's credential, never in the command line, which every user of the machine can read
        // in /proc.
        if credential { command.push("--env-credential".into()); }
        command.push("--".into());
        command.extend(program.iter().cloned());
        // A program that is not Claude Code (Codex, a shell) is heavy work whole: its unit is in the work slice.
        let mut properties = session_properties(SessionUnit { id, project_dir: project, launch_name: &request.launch_name,
            inherited_env, command: &command, heavy: !request.claude, delegate_subgroup }).ok_or("invalid session properties")?;
        add_environment(&mut properties, &extra_env)?;
        Ok(properties)
    };
    // The names `Environment=` sets do not depend on the command: the file's variables are known from the first build.
    let properties = build(false)?;
    let raw = launch_wins(&properties, &inherited.raw);
    if raw.is_empty() { return Ok((properties, raw)); }
    let mut properties = build(true)?;
    let text: String = raw.iter().map(|(name, value)| names::env_hex_arg(name, value) + "\n").collect();
    properties.push(("SetCredential".into(), PropValue::Credentials(vec![(names::ENV_CREDENTIAL.into(), text.into_bytes())])));
    Ok((properties, raw))
}
/// `next_id`: the id of each try (a taken unit name is tried again, three times in all, with the next one).
fn start_with_proxy(proxy: &zbus::blocking::Proxy<'_>, request: &SessionRequest, mut next_id: impl FnMut() -> Result<String, String>) -> Result<(PendingSession, OwnedObjectPath), StartError> {
    let inherited_env = unit_env(env::vars_os());
    let delegate_subgroup = units::delegate_subgroup_supported(proxy);
    for attempt_no in 0..3 {
        let id = next_id()?;
        let unit = names::session_unit(&id).ok_or("invalid session id")?;
        let properties = units::dbus_properties(prepared(request, &id, &inherited_env, delegate_subgroup)?.0)?;
        let aux: Vec<(String, Vec<(String, OwnedValue)>)> = Vec::new();
        let sent = proxy.call::<_, _, OwnedObjectPath>("StartTransientUnit", &(unit.as_str(), "fail", properties, aux))
            .map_err(|error| if unit_exists(&error) { StartError::NameTaken } else { StartError::Message(error.to_string()) });
        let path = match sent {
            Ok(path) => path,
            Err(StartError::NameTaken) => {
                if attempt_no < 2 { continue; } return Err(StartError::NameTaken);
            }
            Err(error) => return Err(error),
        };
        let job = path.as_str().rsplit('/').next().and_then(|n| n.parse().ok()).ok_or("invalid systemd job path")?;
        return Ok((PendingSession { id, job }, path));
    }
    Err(StartError::NameTaken)
}
pub fn start_session_nowait(request: SessionRequest) -> Result<PendingSession, StartError> {
    daemon_for(&request, units::connection);
    let connection = units::connection()?;
    let proxy = units::proxy(&connection)?;
    units::subscribe(&proxy)?;
    start_with_proxy(&proxy, &request, random_id).map(|(pending, _)| pending)
}
/// The ids of one start's three tries, made before it is sent: whoever sends it knows them before systemd answers.
pub fn start_ids() -> Result<[String; 3], String> { Ok([random_id()?, random_id()?, random_id()?]) }
/// `start_session_nowait` over a connection that already hears the units (the window's one, `Sessions`): no new
/// connection and no `Subscribe` of its own; the ids of its tries are `ids` (`start_ids`). Blocking: a worker thread's.
/// Beside the start's answer: the daemon of the launch that could not be started (the session starts all the same).
pub(crate) fn start_on(connection: &zbus::blocking::Connection, request: &SessionRequest, ids: &[String]) -> (Option<DaemonFailure>, Result<PendingSession, StartError>) {
    let daemon = daemon_for(request, || Ok(connection.clone()));
    let started = units::proxy(connection).map_err(StartError::from).and_then(|proxy| {
        let mut ids = ids.iter();
        start_with_proxy(&proxy, request, || ids.next().cloned().ok_or_else(|| "no session id left".to_owned())).map(|(pending, _)| pending)
    });
    (daemon, started)
}
pub fn start_session(request: SessionRequest) -> Result<SessionId, StartError> {
    daemon_for(&request, units::connection);
    let connection = units::connection()?;
    let proxy = units::proxy(&connection)?;
    units::subscribe(&proxy)?;
    let mut signals = proxy.receive_signal("JobRemoved").map_err(|e| e.to_string())?;
    let (pending, path) = start_with_proxy(&proxy, &request, random_id)?;
    for signal in &mut signals {
        let (_, job_path, unit, result): (u32, OwnedObjectPath, String, String) = signal.body().deserialize().map_err(|e| e.to_string())?;
        if job_path == path && names::id_from_session_unit(&unit) == Some(pending.id.as_str()) {
            return if result == "done" { Ok(pending.id) } else { Err(StartError::JobFailed) };
        }
    }
    Err(StartError::Message("systemd JobRemoved stream ended before the job completed".into()))
}
/// A daemon the program of a session raises for itself, detached, one per user, outliving the session. Raised by the
/// program, it lives in the unit of the session that raised it first, and that unit outlives its program, held by the
/// daemon. Started first in a unit of its own, it lives there, and the program finds it running and raises none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Daemon {
    /// Claude Code's supervisor (`<program> daemon run`). The program is `claude_bin` of the window's settings, which may
    /// be a wrapper under another name: the launch says it is Claude Code (`SessionRequest::claude`).
    Claude,
    /// Codex's app server (`<program> app-server daemon start`), for a program whose file is called `codex`.
    Codex,
}
impl Daemon {
    /// The daemon a launch needs and the program that starts it; none for any other program.
    fn of(request: &SessionRequest) -> Option<(Self, &str)> {
        let program = request.program.first()?;
        if request.claude { Some((Self::Claude, program)) } else if is_codex(program) { Some((Self::Codex, program)) } else { None }
    }
    fn unit(self) -> &'static str { match self { Self::Claude => names::CLAUDE_DAEMON_UNIT, Self::Codex => names::CODEX_DAEMON_UNIT } }
    /// The properties of its unit: `executable` is the program's file, `environment` the launch's variables.
    fn properties(self, executable: String, environment: Vec<String>) -> Vec<(String, PropValue)> {
        let (description, kind, command) = match self {
            Self::Claude => ("Rustam Claude daemon", "simple", vec![executable, "daemon".into(), "run".into()]),
            // `daemon start` spawns the app server and exits once the server is published (its pid file and control
            // socket): the start job ends there. systemd takes the one process left as the main PID (`daemon.pid` is JSON,
            // which `PIDFile=` cannot read), and the unit ends when it exits. A server already running elsewhere leaves
            // nothing behind: the unit ends at once with its job done, and that server stays where it is.
            Self::Codex => ("Rustam Codex daemon", "forking", vec![executable, "app-server".into(), "daemon".into(), "start".into()]),
        };
        let mut properties = vec![
            ("Description".into(), PropValue::String(description.into())),
            ("Type".into(), PropValue::String(kind.into())),
            ("ExecStart".into(), PropValue::Strings(command)),
            ("Environment".into(), PropValue::Strings(environment)),
            ("Restart".into(), PropValue::String("no".into())),
            // A start that hangs (Codex's `daemon start` never ending) is ended by systemd after these seconds, not after its
            // default of 90: the session waits for the start job (`start_unit`), and then starts without the daemon.
            ("TimeoutStartUSec".into(), PropValue::Micros(DAEMON_START_TIMEOUT_MICROS)),
            // A dead daemon leaves no unit behind, so the next launch starts it again.
            ("CollectMode".into(), PropValue::String("inactive-or-failed".into())),
        ];
        // Codex's app server runs the agent and its commands: heavy work, in the work slice as a whole Codex session is.
        if self == Self::Codex { properties.push(("Slice".into(), PropValue::String(names::WORK_SLICE.into()))); }
        properties
    }
}
/// How long systemd lets a daemon's start run: the starts measured take 0.04–0.5 s.
const DAEMON_START_TIMEOUT_MICROS: u64 = 5_000_000;
/// A daemon a launch needed that could not be started: its unit (`names::CODEX_DAEMON_UNIT`, `names::CLAUDE_DAEMON_UNIT`)
/// and why. The session started all the same: its program raises the daemon itself, as it does without rustam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonFailure { pub unit: String, pub why: String }
/// The daemon of a launch, when it needs one, before its session: a daemon that cannot be started is given back (the
/// window tells it) and the session starts all the same.
fn daemon_for(request: &SessionRequest, connection: impl FnOnce() -> Result<zbus::blocking::Connection, String>) -> Option<DaemonFailure> {
    let (daemon, program) = Daemon::of(request)?;
    let error = connection().map_err(StartError::Message).and_then(|connection| ensure_daemon_on(&connection, daemon, program)).err()?;
    eprintln!("rustam: {} could not be started ({error}): the session starts without it", daemon.unit());
    Some(DaemonFailure { unit: daemon.unit().to_owned(), why: error.to_string() })
}
/// What this process knows of each daemon's starts (`Daemon as usize`): whether its last start that was waited for
/// failed. Its lock is held through a whole start, so the launches that come meanwhile wait for that start, not one of
/// their own. The record only spares the wait: after a failure the next launches still start the unit, and the record
/// goes at the next start that is done or once the unit is found active. A new window begins knowing nothing.
static DAEMON_STARTS: [Mutex<bool>; 2] = [Mutex::new(false), Mutex::new(false)];
/// Whether a daemon's start waits for the end of its job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wait {
    /// The result of the start job (`JobRemoved`) is waited for and given.
    ForJob,
    /// The start is asked for and not waited for: the last one failed, and each launch that waited would wait for
    /// systemd's timeout again.
    No,
}
/// Starts the daemon's unit unless it is active, and waits for the start job: a Codex session started before that job
/// ended would find no server and raise one in its own unit. A job that ended otherwise than `done` is an error, and the
/// session starts all the same: its program then raises the daemon itself, as it does without rustam.
fn ensure_daemon_on(connection: &zbus::blocking::Connection, daemon: Daemon, program: &str) -> Result<(), StartError> {
    let proxy = units::proxy(connection)?;
    // The daemon's unit takes the UTF-8 variables only: it is not a session and has no `--env-hex`.
    ensure_daemon_with(daemon, program, env::var_os("PATH"), unit_env(env::vars_os()).utf8, &DAEMON_STARTS[daemon as usize],
        || Ok(units::rows(&proxy, daemon.unit())?.iter().any(|row| row.3 == "active")),
        |properties, wait| start_unit(&proxy, daemon.unit(), units::dbus_properties(properties)?, wait))
}
/// Starts `unit` (`StartTransientUnit`; a unit that exists takes `StartUnit`, which joins the start job of another launch
/// or, for an active unit, is done at once). `Wait::ForJob`: gives the result of that job (`done`, `failed`, …) once
/// systemd removes it. The bus hands this connection the `JobRemoved` of this unit alone, asked for before the start: none
/// of another unit's stands in the queue before the answers, and the job's own is not missed. `Wait::No`: `None` once
/// systemd has taken the start.
fn start_unit(proxy: &zbus::blocking::Proxy<'_>, unit: &str, properties: Vec<(String, OwnedValue)>, wait: Wait) -> Result<Option<String>, StartError> {
    let removed = match wait {
        Wait::ForJob => {
            units::subscribed(proxy)?;
            Some(proxy.receive_signal_with_args("JobRemoved", &[(2, unit)]).map_err(|e| e.to_string())?)
        }
        Wait::No => None,
    };
    let aux: Vec<(String, Vec<(String, OwnedValue)>)> = Vec::new();
    let job: OwnedObjectPath = match proxy.call("StartTransientUnit", &(unit, "fail", properties, aux)) {
        Ok(job) => job,
        Err(e) if unit_exists(&e) => proxy.call("StartUnit", &(unit, "fail")).map_err(|e| e.to_string())?,
        Err(e) => return Err(StartError::Message(e.to_string())),
    };
    let Some(removed) = removed else { return Ok(None) };
    for signal in removed {
        let (_, path, _, result): (u32, OwnedObjectPath, String, String) = signal.body().deserialize().map_err(|e| e.to_string())?;
        if path == job { return Ok(Some(result)); }
    }
    Err(StartError::Message(format!("systemd JobRemoved stream ended before the start of {unit} completed")))
}
/// The daemon's start with the bus calls passed in: `running` asks whether its unit is active, `start` starts the unit
/// and, when asked to wait, gives the result of its job. `failed` is the daemon's record in `DAEMON_STARTS`, held through
/// the start: a start whose job failed sets it, and while it is set a launch still starts the unit but does not wait
/// (the session may then raise a server of its own, as without rustam). A start that is done, or a unit found active,
/// clears it.
fn ensure_daemon_with(daemon: Daemon, program: &str, path_var: Option<OsString>, inherited_env: Vec<(String, String)>, failed: &Mutex<bool>,
    running: impl FnOnce() -> Result<bool, StartError>, start: impl FnOnce(Vec<(String, PropValue)>, Wait) -> Result<Option<String>, StartError>) -> Result<(), StartError> {
    // A start that panicked left nothing half-written: the record is whole either way.
    let mut failed = failed.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if running()? { *failed = false; return Ok(()); }
    let executable = daemon_executable(program, path_var)?;
    let executable = executable.to_str().ok_or_else(|| format!("{}: path is not UTF-8", executable.display()))?;
    let environment: Vec<String> = inherited_env.into_iter().filter(|(k, _)| k != names::SESSION_ENV).map(|(k, v)| format!("{k}={v}")).collect();
    let properties = daemon.properties(executable.to_owned(), environment);
    if *failed {
        start(properties, Wait::No)?;
        eprintln!("rustam: {} failed to start before: started again without waiting for it", daemon.unit());
        return Ok(());
    }
    match start(properties, Wait::ForJob)? {
        Some(result) if result != "done" => {
            *failed = true;
            Err(StartError::Message(format!("systemd ended its start: {result}")))
        }
        _ => Ok(()),
    }
}
/// The file systemd runs: a path (`/opt/x/cc-wrapper`) as it is, made absolute; a bare name is looked up in the
/// window's `PATH`, which systemd's own search path does not include (`~/.local/bin`).
fn daemon_executable(program: &str, path_var: Option<OsString>) -> Result<PathBuf, String> {
    if program.contains('/') { return std::path::absolute(program).map_err(|e| format!("{program}: {e}")); }
    path_var.and_then(|paths| env::split_paths(&paths).map(|p| p.join(program)).find(|p| p.is_file()))
        .ok_or_else(|| format!("{program} executable not found in PATH"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;
    use zbus::message::Message;

    fn bad() -> OsString { OsString::from_vec(b"a\xffb".to_vec()) }
    fn request(claude: bool) -> SessionRequest {
        SessionRequest { program: vec!["bash".into()], project_dir: "/tmp".into(), launch_name: "test".into(), cols: 80, rows: 24, cell_w: 8, cell_h: 16,
            colors: Default::default(), plugin_dirs: Vec::new(), resume: None, fork: false, rename: false, prompt: None, fullscreen: false, claude }
    }
    fn environment(properties: &[(String, PropValue)]) -> Vec<String> {
        match properties.iter().find(|(name, _)| name == "Environment") { Some((_, PropValue::Strings(env))) => env.clone(), other => panic!("Environment: {other:?}") }
    }
    /// An error reply of systemd to `StartTransientUnit`, as zbus hands it to the caller.
    fn reply(name: &str, text: &str) -> zbus::Error {
        let call = Message::method_call("/org/freedesktop/systemd1", "StartTransientUnit").unwrap()
            .destination("org.freedesktop.systemd1").unwrap().interface("org.freedesktop.systemd1.Manager").unwrap().build(&()).unwrap();
        zbus::Error::from(Message::error(&call.header(), name).unwrap().build(&(text,)).unwrap())
    }

    #[test]
    fn what_systemd_told_the_launching_unit_about_itself_does_not_go_to_the_new_session() {
        // A launch from inside a session (`rustam-ctl run --nested`): the caller's environment holds the caller
        // session's own runtime directory. Passed on, it replaced the new unit's and the new session failed to start.
        let vars = vec![("PATH".into(), "/bin".into()), ("RUNTIME_DIRECTORY".into(), "/run/user/1000/rustam/s/aaaaaaaaaaaa".into()),
            ("NOTIFY_SOCKET".into(), "/run/user/1000/systemd/notify".into()), ("INVOCATION_ID".into(), "cf9e".into()),
            ("SYSTEMD_EXEC_PID".into(), "1".into()), ("JOURNAL_STREAM".into(), "8:1".into()), ("RUSTAM_PROJECT".into(), "/w".into())];
        let inherited = unit_env(vars);
        assert_eq!(inherited.utf8, vec![("PATH".to_owned(), "/bin".to_owned()), ("RUSTAM_PROJECT".to_owned(), "/w".to_owned())]);
        assert!(inherited.raw.is_empty());
        let env = environment(&prepared(&request(false), "abc123def456", &inherited, true).unwrap().0);
        assert!(!env.iter().any(|entry| names::UNIT_ONLY_ENV.iter().any(|own| entry.starts_with(&format!("{own}=")))), "{env:?}");
    }
    /// A window or a `rustam-ctl run` started from inside Claude Code holds that program's own variables; a claude in
    /// the new session that got them took itself for its child and wrote no session file and no transcript. Neither the
    /// unit's `Environment=` nor the bytes for the session's credential carry them; the launch's own for its claude stays.
    #[test]
    fn what_the_launching_claude_told_its_children_does_not_go_to_the_new_session() {
        let vars = vec![("PATH".into(), "/bin".into()), ("CLAUDECODE".into(), "1".into()), ("CLAUDE_CODE_CHILD_SESSION".into(), "1".into()),
            ("CLAUDE_CODE_SESSION_ID".into(), "0b6f".into()), ("CLAUDE_CODE_ENTRYPOINT".into(), "cli".into()), ("CLAUDE_RAW".into(), bad())];
        let inherited = unit_env(vars);
        assert_eq!(inherited, LaunchEnv { utf8: vec![("PATH".to_owned(), "/bin".to_owned())], raw: Vec::new() });
        let mut properties = prepared(&request(false), "abc123def456", &inherited, true).unwrap().0;
        assert!(!environment(&properties).iter().any(|entry| entry.starts_with("CLAUDE")), "{:?}", environment(&properties));
        // What `prepared` adds for a claude of its own (`claude_command`) comes after the cleaning and stays.
        add_environment(&mut properties, &[("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN".into(), "1".into())]).unwrap();
        let env = environment(&properties);
        let claude: Vec<&String> = env.iter().filter(|entry| entry.starts_with("CLAUDE")).collect();
        assert_eq!(claude, vec!["CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1"], "{env:?}");
    }
    #[test]
    fn only_a_file_that_can_be_run_is_a_prefix() {
        let dir = rustam_testdir::TestDir::new("launch", "runnable");
        let file = dir.join("rustam-work");
        std::fs::write(&file, "#!/bin/sh\n").unwrap();
        assert!(!runnable(&file), "not executable");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(runnable(&file));
        assert!(!runnable(&dir.join("missing")));
        assert!(!runnable(&dir), "a directory is not a program");
    }
    #[test]
    fn a_claude_session_gets_the_work_prefix_and_a_non_claude_one_lives_in_the_work_slice() {
        let (key, value) = shell_prefix_env(Path::new("/opt/rustam/bin/rustam-work")).unwrap();
        assert_eq!((key.as_str(), value.as_str()), ("CLAUDE_CODE_SHELL_PREFIX", "/opt/rustam/bin/rustam-work"));
        // It survives the cleaning of the launcher's own CLAUDE* variables: it is added after it, as the launch's own.
        let mut properties = prepared(&request(false), "abc123def456", &unit_env(vec![("CLAUDE_CODE_SHELL_PREFIX".into(), "/x".into())]), true).unwrap().0;
        assert!(!environment(&properties).iter().any(|e| e.starts_with("CLAUDE")), "inherited ones are dropped");
        add_environment(&mut properties, &[(key, value)]).unwrap();
        assert!(environment(&properties).contains(&"CLAUDE_CODE_SHELL_PREFIX=/opt/rustam/bin/rustam-work".to_owned()));
        let slice = |properties: &[(String, PropValue)]| properties.iter().find(|(name, _)| name == "Slice").map(|(_, v)| v.clone());
        assert_eq!(slice(&properties), Some(PropValue::String(names::WORK_SLICE.into())), "a program that is not claude is heavy whole");
    }
    #[test]
    fn a_variable_that_is_not_utf8_goes_to_the_session_as_bytes() {
        let vars = vec![("PATH".into(), "/bin".into()), ("BAD_VALUE".into(), bad()), (bad(), "x".into()), ("HOME".into(), "/home/u".into())];
        let inherited = unit_env(vars);
        assert_eq!(inherited.utf8, vec![("PATH".to_owned(), "/bin".to_owned()), ("HOME".to_owned(), "/home/u".to_owned())]);
        assert_eq!(inherited.raw, vec![("BAD_VALUE".into(), bad()), (bad(), "x".into())]);
        let (properties, raw) = prepared(&request(false), "abc123def456", &inherited, true).unwrap();
        assert_eq!(raw, inherited.raw, "no name of the launch's own: the credential has them all");
        let env = environment(&properties);
        assert!(env.contains(&"PATH=/bin".to_owned()) && env.contains(&"HOME=/home/u".to_owned()), "{env:?}");
        assert!(!env.iter().any(|entry| entry.starts_with("BAD_VALUE")), "{env:?}");
        let Some((_, PropValue::Strings(exec))) = properties.iter().find(|(name, _)| name == "ExecStart") else { panic!("no ExecStart") };
        let split = exec.iter().position(|a| a == "--").expect("no -- in the session command");
        assert!(exec[..split].iter().any(|a| a == "--env-credential"), "{exec:?}");
        assert!(!exec.iter().any(|a| a == "--env-file" || a == "--env-hex" || a.contains("4241445f56414c5545") || a.contains("61ff62")), "{exec:?}");
        assert!(exec[..split].iter().all(|a| a.is_ascii()), "{exec:?}");
        assert_eq!(credential(&properties).as_deref(), Some("4241445f56414c5545=61ff62\n61ff62=78\n".as_bytes()), "the bytes travel in the unit's credential");
        // Nothing for the credential: no key and no credential either.
        let plain = prepared(&request(false), "abc123def456", &unit_env(vec![("PATH".into(), "/bin".into())]), true).unwrap().0;
        let Some((_, PropValue::Strings(exec))) = plain.iter().find(|(name, _)| name == "ExecStart") else { panic!("no ExecStart") };
        assert!(!exec.iter().any(|a| a == "--env-credential" || a == "--env-file" || a == "--env-hex"), "{exec:?}");
        assert!(!plain.iter().any(|(name, _)| name == "SetCredential"));
    }
    /// A session started to continue a conversation is told which one (`--claude-session`), so it says it from its
    /// first welcome; a branch and a new session have none to tell, and no other program has conversations.
    #[test]
    fn a_resume_tells_the_session_its_conversation_and_a_branch_does_not() {
        let command = |request: &SessionRequest| -> Vec<String> {
            let properties = prepared(request, "abc123def456", &unit_env(vec![("PATH".into(), "/bin".into())]), true).unwrap().0;
            let Some((_, PropValue::Strings(exec))) = properties.iter().find(|(name, _)| name == "ExecStart") else { panic!("no ExecStart") };
            let split = exec.iter().position(|a| a == "--").expect("no -- in the session command");
            exec[..split].to_vec()
        };
        let claude = |resume: Option<&str>, fork: bool| SessionRequest { program: vec!["claude".into()], resume: resume.map(str::to_owned), fork, ..request(true) };
        let told = |own: &[String]| own.iter().position(|a| a == "--claude-session").map(|at| own[at + 1].clone());
        assert_eq!(told(&command(&claude(Some("c-1"), false))).as_deref(), Some("c-1"));
        assert_eq!(told(&command(&claude(Some("c-1"), true))), None, "a branch is a new conversation");
        assert_eq!(told(&command(&claude(None, false))), None);
        assert_eq!(told(&command(&SessionRequest { resume: Some("c-1".into()), ..request(false) })), None, "not Claude Code");
    }
    /// The bytes of the session's credential among the unit's properties (`SetCredential`), if any.
    fn credential(properties: &[(String, PropValue)]) -> Option<Vec<u8>> {
        let (_, PropValue::Credentials(all)) = properties.iter().find(|(name, _)| name == "SetCredential")? else { panic!("SetCredential has the wrong type") };
        assert_eq!(all.len(), 1, "{all:?}");
        all.iter().find(|(name, _)| name == names::ENV_CREDENTIAL).map(|(_, bytes)| bytes.clone())
    }
    #[test]
    fn the_launchs_own_value_wins_over_an_inherited_one_that_is_not_utf8() {
        // An older session's variables, not UTF-8, inherited by a launch from inside it: the session would apply its
        // credential over `Environment=`, so the program would get the old session's id and slice.
        let inherited = unit_env(vec![(names::WORK_SLICE_ENV.into(), bad()), (names::SESSION_ENV.into(), bad()), ("TERM".into(), bad()),
            ("BAD_VALUE".into(), bad())]);
        assert_eq!(inherited.raw.len(), 4);
        let (properties, raw) = prepared(&request(false), "abc123def456", &inherited, true).unwrap();
        assert_eq!(raw, vec![("BAD_VALUE".into(), bad())], "only the variable the launch does not set goes to the credential");
        let env = environment(&properties);
        assert!(env.contains(&format!("{}={}", names::WORK_SLICE_ENV, names::WORK_SLICE)) && env.contains(&format!("{}=abc123def456", names::SESSION_ENV)), "{env:?}");
        // The credential holds what is left only.
        assert_eq!(credential(&properties).as_deref(), Some("4241445f56414c5545=61ff62\n".as_bytes()));
        // Only copies of the launch's own: no credential and no `--env-credential` at all.
        let (properties, raw) = prepared(&request(false), "abc123def456", &unit_env(vec![(names::SESSION_ENV.into(), bad())]), true).unwrap();
        assert!(raw.is_empty() && credential(&properties).is_none());
        let Some((_, PropValue::Strings(exec))) = properties.iter().find(|(name, _)| name == "ExecStart") else { panic!("no ExecStart") };
        assert!(!exec.iter().any(|a| a == "--env-credential"), "{exec:?}");
    }
    /// Stops the transient unit of a live test by its exact name when the test ends, also by a panic.
    struct StopUnit(String);
    impl Drop for StopUnit {
        fn drop(&mut self) {
            let _ = std::process::Command::new("systemctl").args(["--user", "stop", &self.0]).status();
        }
    }
    /// Live, on the user's systemd: a unit started with the window's own properties (`prepared`: the bytes in the unit's
    /// credential) hands the program a variable that is not UTF-8 as the bytes it was; the window made no file, the
    /// program does not see the credentials' folder, and systemd removes the credential with the unit. The unit has a
    /// name of its own (a window lists `rustam-s-*` only) and the session writes its journal records to the test's
    /// socket. The logic without systemd is covered by `a_variable_that_is_not_utf8_goes_to_the_session_as_bytes` (the
    /// window's side) and `rustam-session`'s `env_credential_reaches_the_program_as_bytes` (the session's).
    #[test]
    #[ignore = "starts a real transient unit in the user's systemd session; run on purpose after `cargo build --workspace`: \
        cargo test -p rustam-client a_live_unit_gets_the_bytes -- --ignored"]
    fn a_live_unit_gets_the_bytes_from_its_credential() {
        let work = rustam_testdir::TestDir::new("launch", "live-env");
        let work: &Path = &work;
        // The test executable may sit deep in the build directory: the built session is in the nearest folder above it.
        let session_bin = env::current_exe().unwrap().ancestors().skip(1).map(|dir| dir.join("rustam-session")).find(|p| p.is_file())
            .expect("rustam-session is not built: run `cargo build --workspace` first");
        let runtime_root = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR"));
        let id = random_id().unwrap();
        let unit = format!("qf7-live-{id}.service");
        let (out, listing) = (work.join("out.txt"), work.join("listing.txt"));
        let script = format!("printf %s \"$QF7_RAW\" | od -An -tx1 > {out}; printf '%s|' \"x$CREDENTIALS_DIRECTORY\" > {listing}; ls \"$RUNTIME_DIRECTORY\" >> {listing}",
            out = out.display(), listing = listing.display());
        let mut request = request(false);
        request.program = vec!["sh".into(), "-c".into(), script];
        let inherited = unit_env(vec![("PATH".into(), env::var_os("PATH").unwrap_or_default()), ("QF7_RAW".into(), OsString::from_vec(vec![0xff, 0xfe]))]);
        assert_eq!(inherited.raw.len(), 1);
        let journal = work.join("journal");
        let _journal = std::os::unix::net::UnixDatagram::bind(&journal).unwrap();
        let _stop = StopUnit(unit.clone());
        let connection = units::connection().unwrap();
        let proxy = units::proxy(&connection).unwrap();
        let (mut properties, _) = prepared(&request, &id, &inherited, true).unwrap();
        let Some((_, PropValue::Strings(exec))) = properties.iter_mut().find(|(name, _)| name == "ExecStart") else { panic!("no ExecStart") };
        // The session built beside the test, and its journal records to the test's socket.
        exec[0] = session_bin.to_str().unwrap().to_owned();
        exec.splice(1..1, ["--journal".to_owned(), journal.to_str().unwrap().to_owned()]);
        let properties = units::dbus_properties(properties).unwrap();
        let aux: Vec<(String, Vec<(String, OwnedValue)>)> = Vec::new();
        let _: OwnedObjectPath = proxy.call("StartTransientUnit", &(unit.as_str(), "fail", properties, aux)).expect("systemd did not start the unit");
        let mut waited = 0;
        while !listing.exists() && waited < 300 { std::thread::sleep(std::time::Duration::from_millis(50)); waited += 1; }
        let printed = std::fs::read_to_string(&out).expect("the program did not run");
        assert_eq!(printed.trim(), "ff fe", "the program got other bytes than the window had");
        let listed = std::fs::read_to_string(&listing).unwrap();
        // (systemd would expand a `${…}` of the command line itself: the script names the variable without braces)
        assert!(listed.starts_with("x|"), "the program sees the unit's credentials: {listed:?}");
        assert!(!listed.lines().any(|l| l.ends_with("env")), "a file of the variables is in the runtime directory: {listed:?}");
        let credentials = runtime_root.join("credentials").join(&unit);
        drop(_stop);
        assert!(!credentials.exists(), "the credential outlived its unit: {}", credentials.display());
    }
    /// Stops each unit by its exact name, the last named first, when a live test ends, also by a panic.
    struct StopUnits(Vec<String>);
    impl Drop for StopUnits {
        fn drop(&mut self) {
            for unit in self.0.iter().rev() { let _ = std::process::Command::new("systemctl").args(["--user", "stop", unit]).output(); }
        }
    }
    /// The unit state `systemctl --user is-active` says (`active`, `inactive`, `failed`, …).
    fn is_active(unit: &str) -> String {
        let out = std::process::Command::new("systemctl").args(["--user", "is-active", unit]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }
    /// The cgroup directory of a running unit of the user's manager.
    fn cgroup_dir(unit: &str) -> PathBuf {
        let out = std::process::Command::new("systemctl").args(["--user", "show", "-p", "ControlGroup", "--value", unit]).output().unwrap();
        let path = String::from_utf8(out.stdout).unwrap();
        assert!(!path.trim().is_empty(), "{unit} has no cgroup");
        Path::new("/sys/fs/cgroup").join(path.trim().trim_start_matches('/'))
    }
    /// The scope of session `id` (`rustam-w-<id>-<pid>.scope`) that lies in the slice's cgroup directory now.
    fn work_scope_in(slice: &Path, id: &str) -> Option<String> {
        let prefix = format!("{}{id}-", names::WORK_SCOPE_PREFIX);
        std::fs::read_dir(slice).ok()?.flatten().filter_map(|entry| entry.file_name().into_string().ok())
            .find(|name| name.starts_with(&prefix) && name.ends_with(".scope"))
    }
    /// The program states a session told its journal so far (`RUSTAM_STATE=` of each "Program state changed" record).
    fn states_told(journal: &std::os::unix::net::UnixDatagram, text: &mut String) -> Vec<String> {
        told(journal, text).lines().filter_map(|line| line.strip_prefix("RUSTAM_STATE=")).map(str::to_owned).collect()
    }
    /// A whole session (the real `rustam-session`, with the window's own properties from `prepared`) as unit `unit` in
    /// `slice`, told that `slice` is the work slice it follows. Its program is `script` under `sh -c`; its journal records
    /// go to `journal_path`. The session takes the unit's name and slice of the test (a window lists `rustam-s-*` only).
    fn start_session_in(proxy: &zbus::blocking::Proxy<'_>, session_bin: &Path, id: &str, unit: &str, slice: &str, journal_path: &Path, script: String) {
        let mut request = request(false);
        request.program = vec!["sh".into(), "-c".into(), script];
        // The session works in the folder of its journal socket: the test's own.
        request.project_dir = journal_path.parent().unwrap().to_owned();
        let (mut properties, _) = prepared(&request, id, &unit_env(env::vars_os()), true).unwrap();
        for (name, value) in &mut properties {
            match (name.as_str(), value) {
                ("Slice", PropValue::String(set)) => *set = slice.to_owned(),
                ("Environment", PropValue::Strings(env)) => {
                    let var = format!("{}=", names::WORK_SLICE_ENV);
                    for entry in env.iter_mut().filter(|entry| entry.starts_with(&var)) { *entry = format!("{var}{slice}"); }
                }
                ("ExecStart", PropValue::Strings(exec)) => {
                    exec[0] = session_bin.to_str().unwrap().to_owned();
                    exec.splice(1..1, ["--journal".to_owned(), journal_path.to_str().unwrap().to_owned()]);
                }
                _ => (),
            }
        }
        let aux: Vec<(String, Vec<(String, OwnedValue)>)> = Vec::new();
        let _: OwnedObjectPath = proxy.call("StartTransientUnit", &(unit, "fail", units::dbus_properties(properties).unwrap(), aux)).expect("systemd did not start the session");
    }
    /// Live, on the user's systemd: a whole session follows the work slice it was told (`RUSTAM_WORK_SLICE`) and no other.
    /// The program of each of two sessions starts a command under the real `rustam-work` (which puts it into a scope
    /// `rustam-w-<id>-<pid>.scope` of the slice it is told) and ends with the command still running. The session `a`
    /// follows the slice its command's scope is in: it says "Leftover" (the program is gone, the command is alive), stays
    /// up, and says "Exited" once the scope is stopped. The session `b` has a scope of its own id too, but in the slice of
    /// `a`, which is not `b`'s: it says "Exited" at once with that scope alive. The slices, the two sessions and the
    /// scopes have names of the test's own and are stopped by name at its end. What systemd is not needed for is covered
    /// by `rustam-session`'s tests of `cgroup.rs` (`own_scope_cases`, `union_of_job_and_own_scopes`,
    /// `follows_a_scope_through_the_slice_appearing`: the names, the union, the events, over plain directories) and
    /// `rules.rs` (a populated job holds the program in "Leftover"); `slice_dir_cases` is the name of the slice's directory.
    #[test]
    #[ignore = "starts two sessions, two slices and two scopes (qf7slice*, qf7-follow-*, rustam-w-<id>-*) in the user's systemd \
        session; run on purpose after `cargo build --workspace`: cargo test -p rustam-client a_live_session_follows -- --ignored"]
    fn a_live_session_follows_the_slice_it_is_told_and_no_other() {
        let work = rustam_testdir::TestDir::new("launch", "live-follow");
        let work: &Path = &work;
        let session_bin = env::current_exe().unwrap().ancestors().skip(1).map(|dir| dir.join("rustam-session")).find(|p| p.is_file())
            .expect("rustam-session is not built: run `cargo build --workspace` first");
        let work_bin = session_bin.with_file_name("rustam-work");
        assert!(work_bin.is_file(), "rustam-work is not built: run `cargo build --workspace` first");
        let (id_a, id_b) = (random_id().unwrap(), random_id().unwrap());
        let (slice_a, slice_b) = (format!("qf7slicea{id_a}.slice"), format!("qf7sliceb{id_b}.slice"));
        let (unit_a, unit_b) = (format!("qf7-follow-{id_a}.service"), format!("qf7-follow-{id_b}.service"));
        // Stopped last first: the scopes, then the sessions, then the slices.
        let mut stop = StopUnits(vec![slice_a.clone(), slice_b.clone(), unit_a.clone(), unit_b.clone()]);
        let connection = units::connection().unwrap();
        let proxy = units::proxy(&connection).unwrap();
        for slice in [&slice_a, &slice_b] {
            let started = std::process::Command::new("systemctl").args(["--user", "start", slice]).output().unwrap();
            assert!(started.status.success(), "start {slice}: {}", String::from_utf8_lossy(&started.stderr));
        }
        let (cgroup_a, cgroup_b) = (cgroup_dir(&slice_a), cgroup_dir(&slice_b));
        let (flag_a, flag_b) = (work.join("end-a"), work.join("end-b"));
        // `trap '' HUP`: the pty's hangup at the program's end does not reach the command (Codex's own tools do the same).
        let script = |bind: &str, scope_slice: &str, flag: &Path| format!(
            "trap '' HUP; RUSTAM_WORK_BIND='{bind}' RUSTAM_WORK_SLICE='{scope_slice}' '{work}' 'exec sleep 300' >/dev/null 2>&1 & \
             while [ ! -e '{flag}' ]; do sleep 0.1; done", work = work_bin.display(), flag = flag.display());
        let journal = |name: &str| {
            let path = work.join(format!("journal-{name}"));
            let socket = std::os::unix::net::UnixDatagram::bind(&path).unwrap();
            socket.set_read_timeout(Some(std::time::Duration::from_millis(100))).unwrap();
            (path, socket)
        };
        let ((path_a, journal_a), (path_b, journal_b)) = (journal("a"), journal("b"));
        // `a`: its command's scope is in `a`'s slice. `b`: the session follows its own slice, its command's scope is in `a`'s.
        start_session_in(&proxy, &session_bin, &id_a, &unit_a, &slice_a, &path_a, script(&unit_a, &slice_a, &flag_a));
        start_session_in(&proxy, &session_bin, &id_b, &unit_b, &slice_b, &path_b, script(&unit_b, &slice_a, &flag_b));
        assert!(until(15, || work_scope_in(&cgroup_a, &id_a).is_some() && work_scope_in(&cgroup_a, &id_b).is_some()), "the commands got no scope in {slice_a}");
        let (scope_a, scope_b) = (work_scope_in(&cgroup_a, &id_a).unwrap(), work_scope_in(&cgroup_a, &id_b).unwrap());
        stop.0.push(scope_b.clone());
        stop.0.push(scope_a.clone());
        assert!(work_scope_in(&cgroup_b, &id_a).is_none() && work_scope_in(&cgroup_b, &id_b).is_none(), "a scope is in the slice of `b`");
        // Both programs end now, each with its command alive in a scope.
        std::fs::write(&flag_a, "").unwrap();
        std::fs::write(&flag_b, "").unwrap();
        let (mut text_a, mut text_b) = (String::new(), String::new());
        let said_b = until(15, || states_told(&journal_b, &mut text_b).iter().any(|state| state.contains("Exited") || state.contains("Leftover")));
        let (states_a, states_b) = (states_told(&journal_a, &mut text_a), states_told(&journal_b, &mut text_b));
        eprintln!("a: {states_a:?}\nb: {states_b:?}");
        assert!(said_b, "b said nothing about its program ending: {states_b:?}");
        // `b`: its own id's scope is alive, in another slice than the one it follows: the program's end is the session's.
        assert_eq!(is_active(&scope_b), "active", "the scope of b is gone");
        assert!(states_b.iter().any(|state| state.contains("Exited")) && !states_b.iter().any(|state| state.contains("Leftover")), "b saw a scope of another slice: {states_b:?}");
        // `a`: the scope of its slice keeps it at "Leftover", and the session stays up.
        assert!(until(15, || states_told(&journal_a, &mut text_a).iter().any(|state| state.contains("Leftover"))), "a did not see the scope of its slice: {text_a:?}");
        assert!(!states_told(&journal_a, &mut text_a).iter().any(|state| state.contains("Exited")), "a ended with a scope alive: {text_a:?}");
        assert_eq!(is_active(&scope_a), "active");
        assert_eq!(is_active(&unit_a), "active", "the session ended while its command was alive");
        // The command's scope goes: the session hears it (an event of the scope's `cgroup.events`) and says "Exited".
        let stopped = std::process::Command::new("systemctl").args(["--user", "stop", &scope_a]).output().unwrap();
        assert!(stopped.status.success(), "stop {scope_a}: {}", String::from_utf8_lossy(&stopped.stderr));
        assert!(until(15, || states_told(&journal_a, &mut text_a).iter().any(|state| state.contains("Exited"))), "a did not hear its scope end: {text_a:?}");
        drop(stop);
        for unit in [&unit_a, &unit_b, &slice_a, &slice_b] { assert_ne!(is_active(unit), "active", "{unit} outlived the test"); }
    }
    /// Median and maximum of ten timings, in seconds with milliseconds.
    fn median_max(times: &mut [std::time::Duration]) -> String {
        times.sort();
        format!("median {:.3} s, max {:.3} s", times[times.len() / 2].as_secs_f64(), times[times.len() - 1].as_secs_f64())
    }
    /// A load of `n` busy loops at the normal priority in a unit of its own (`systemd-run`), stopped by name when it drops.
    struct Load(String);
    impl Load {
        fn start(unit: String, n: usize) -> Load {
            let script = format!("{}wait", "(while :; do :; done) & ".repeat(n));
            let run = std::process::Command::new("systemd-run").args(["--user", "--collect", &format!("--unit={unit}"), "sh", "-c", &script]).output().unwrap();
            assert!(run.status.success(), "systemd-run {unit}: {}", String::from_utf8_lossy(&run.stderr));
            Load(unit)
        }
    }
    impl Drop for Load {
        fn drop(&mut self) { let _ = std::process::Command::new("systemctl").args(["--user", "stop", &self.0]).status(); }
    }
    /// A measurement, not a check: how long three waits of the session's design take in a slice with `CPUWeight=idle` (as the
    /// work slice has) with the cores free and with every core busy with normal-priority loops of another unit. (1) the first
    /// answer of a session to an observer (`blocking::observe_once`, the window waits 1 s for it); (2) the time from "end
    /// all" to the program's death by SIGKILL when the program ignores SIGTERM (`GRACE`, 3 s in `rustam-session`);
    /// (3) the stop of a command's scope whose command ignores SIGTERM (`TimeoutStopUSec` 5 s of `rustam-work`'s scope).
    /// Ten runs of each, each way; the load runs for one measurement at a time and for under three minutes.
    #[test]
    #[ignore = "measurement: busies every core for up to two minutes in all, in units of its own (qf7load-*, qf7idle*, qf7-meas-*); \
        run on purpose after `cargo build --workspace`: cargo test -p rustam-client the_waits_of_a_session -- --ignored --nocapture"]
    fn the_waits_of_a_session_in_an_idle_slice_with_and_without_busy_cores() {
        use rustam_proto::{End, EndMode, frame::Message};
        use std::time::{Duration, Instant};
        let work = rustam_testdir::TestDir::new("launch", "live-measure");
        let work: &Path = &work;
        let session_bin = env::current_exe().unwrap().ancestors().skip(1).map(|dir| dir.join("rustam-session")).find(|p| p.is_file())
            .expect("rustam-session is not built: run `cargo build --workspace` first");
        let work_bin = session_bin.with_file_name("rustam-work");
        assert!(work_bin.is_file(), "rustam-work is not built: run `cargo build --workspace` first");
        let cores = std::thread::available_parallelism().unwrap().get();
        let tag = random_id().unwrap();
        let slice = format!("qf7idle{tag}.slice");
        let mut stop = StopUnits(vec![slice.clone()]);
        let started = std::process::Command::new("systemctl").args(["--user", "start", &slice]).output().unwrap();
        assert!(started.status.success(), "start {slice}: {}", String::from_utf8_lossy(&started.stderr));
        let set = std::process::Command::new("systemctl").args(["--user", "set-property", "--runtime", &slice, "CPUWeight=idle"]).output().unwrap();
        assert!(set.status.success(), "set-property: {}", String::from_utf8_lossy(&set.stderr));
        let shown = std::process::Command::new("systemctl").args(["--user", "show", "-p", "CPUWeight", &slice]).output().unwrap();
        eprintln!("{slice}: {}", String::from_utf8_lossy(&shown.stdout).trim());
        assert_eq!(String::from_utf8_lossy(&shown.stdout).trim(), "CPUWeight=idle");
        let connection = units::connection().unwrap();
        let proxy = units::proxy(&connection).unwrap();
        let journal_of = |name: &str| {
            let path = work.join(format!("journal-{name}"));
            let socket = std::os::unix::net::UnixDatagram::bind(&path).unwrap();
            socket.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
            (path, socket)
        };
        // A session in the slice, ready when an observer is answered (the wait for that is not measured).
        let mut start = |kind: &str, script: String| -> (String, String, std::os::unix::net::UnixDatagram) {
            let id = random_id().unwrap();
            let unit = format!("qf7-meas-{kind}-{id}.service");
            stop.0.push(unit.clone());
            let (path, socket) = journal_of(&format!("{kind}-{id}"));
            start_session_in(&proxy, &session_bin, &id, &unit, &slice, &path, script);
            assert!(until(30, || crate::blocking::observe_once(&id, Duration::from_secs(5)).is_ok()), "{unit} did not answer");
            (id, unit, socket)
        };
        let loaded_for = |what: &str, run: &mut dyn FnMut() -> Vec<Duration>| {
            let free = run();
            let load = Load::start(format!("qf7load-{what}-{tag}.service"), cores);
            let busy = run();
            drop(load);
            (free, busy)
        };
        let mut table = Vec::new();

        // (1) The first answer of a settled session, ten connections each way.
        let (id, _unit, _journal) = start("observe", "exec sleep 600".to_owned());
        let (mut free, mut busy) = loaded_for("observe", &mut || (0..10).map(|_| { let at = Instant::now(); crate::blocking::observe_once(&id, Duration::from_secs(5)).expect("no answer"); at.elapsed() }).collect());
        table.push(("first answer to an observer (expected < 1 s)", median_max(&mut free), median_max(&mut busy)));

        // (2) "End all" to the program's death, a program that ignores SIGTERM; a new session for each run.
        let mut end_all = || -> Vec<Duration> {
            (0..10).map(|_| {
                let (id, _unit, socket) = start("end", "trap '' TERM; while :; do sleep 0.2; done".to_owned());
                let mut text = String::new();
                let at = Instant::now();
                crate::blocking::request(&id, Message::End(End { mode: EndMode::All }), Duration::from_secs(10)).expect("End all was not taken");
                loop {
                    let said = states_told(&socket, &mut text);
                    if said.iter().any(|state| state.contains("Exited")) { break at.elapsed(); }
                    assert!(at.elapsed() < Duration::from_secs(20), "the program did not end: {text:?}");
                }
            }).collect()
        };
        let (mut free, mut busy) = loaded_for("end", &mut end_all);
        table.push(("end all to SIGKILL (GRACE 3 s)", median_max(&mut free), median_max(&mut busy)));

        // (3) The stop of a scope whose command ignores SIGTERM: the scopes of `rustam-work`, bound to a unit of the test.
        let id = random_id().unwrap();
        let bind = format!("qf7-meas-bind-{id}.service");
        stop.0.push(bind.clone());
        let run = std::process::Command::new("systemd-run").args(["--user", "--collect", &format!("--unit={bind}"), "sleep", "900"]).output().unwrap();
        assert!(run.status.success(), "systemd-run: {}", String::from_utf8_lossy(&run.stderr));
        let slice_cgroup = cgroup_dir(&slice);
        let mut stop_scope = || -> Vec<Duration> {
            (0..10).map(|_| {
                let mut child = std::process::Command::new(&work_bin).arg("trap '' TERM; while :; do sleep 0.2; done")
                    .env("RUSTAM_SESSION", &id).env(names::WORK_SLICE_ENV, &slice).env("RUSTAM_WORK_BIND", &bind)
                    .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
                let scope = names::work_scope(&id, child.id()).unwrap();
                // The loop runs once `cgroup.procs` of the scope holds the shell and a `sleep` (the trap is set before the first).
                assert!(until(30, || std::fs::read_to_string(slice_cgroup.join(&scope).join("cgroup.procs")).is_ok_and(|procs| procs.lines().count() >= 2)), "{scope} did not run its loop");
                let at = Instant::now();
                let stopped = std::process::Command::new("systemctl").args(["--user", "stop", &scope]).output().unwrap();
                let took = at.elapsed();
                assert!(stopped.status.success(), "stop {scope}: {}", String::from_utf8_lossy(&stopped.stderr));
                let _ = child.wait();
                took
            }).collect()
        };
        let (mut free, mut busy) = loaded_for("scope", &mut stop_scope);
        table.push(("stop of a scope that ignores SIGTERM (TimeoutStopUSec 5 s)", median_max(&mut free), median_max(&mut busy)));

        for (what, free, busy) in &table { eprintln!("{what}\n    cores free: {free}\n    {cores} cores busy: {busy}"); }
        drop(stop);
    }
    /// The `codex app-server --listen` processes of the machine and the cgroup each one lives in.
    fn app_servers() -> Vec<(u32, String)> {
        let pids = std::fs::read_dir("/proc").unwrap().filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<u32>().ok());
        pids.filter_map(|pid| {
            let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
            let args: Vec<&[u8]> = cmdline.split(|b| *b == 0).collect();
            (args.get(1) == Some(&&b"app-server"[..]) && args.get(2) == Some(&&b"--listen"[..])).then_some(())?;
            Some((pid, std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?.trim().to_owned()))
        }).collect()
    }
    /// The processes of `unit` whose file is called `codex`.
    fn codex_in(unit: &str) -> Vec<u32> {
        use std::os::unix::ffi::OsStrExt;
        let pids = std::fs::read_dir("/proc").unwrap().filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<u32>().ok());
        pids.filter(|pid| {
            let cgroup = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap_or_default();
            let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            let first = cmdline.split(|b| *b == 0).next().unwrap_or_default();
            cgroup.contains(&format!("/{unit}")) && Path::new(std::ffi::OsStr::from_bytes(first)).file_name().is_some_and(|name| name == "codex")
        }).collect()
    }
    fn until(seconds: u64, mut done: impl FnMut() -> bool) -> bool {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
        loop {
            if done() { return true; }
            if std::time::Instant::now() > end { return false; }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    /// What the session told its journal socket so far, as text.
    fn told(journal: &std::os::unix::net::UnixDatagram, text: &mut String) -> String {
        let mut buffer = vec![0; 65536];
        while let Ok(n) = journal.recv(&mut buffer) { text.push_str(&String::from_utf8_lossy(&buffer[..n])); }
        text.clone()
    }
    /// `codex` in a session unit started with the window's own properties (`prepared`) under a name of the test's (a window
    /// lists `rustam-s-*` only), its journal records to the test's socket. Then the test waits six seconds, the time Codex
    /// takes to raise its app server, ends `codex` with SIGTERM and gives the app servers it saw and what the session said.
    fn codex_session(proxy: &zbus::blocking::Proxy<'_>, work: &Path, session_bin: &Path, codex: &Path) -> (Vec<(u32, String)>, String, StopUnit, String) {
        let id = random_id().unwrap();
        let unit = format!("qf7-codex-{id}.service");
        let journal_path = work.join(format!("journal-{id}"));
        let journal = std::os::unix::net::UnixDatagram::bind(&journal_path).unwrap();
        journal.set_read_timeout(Some(std::time::Duration::from_millis(100))).unwrap();
        let stop = StopUnit(unit.clone());
        let mut request = request(false);
        request.program = vec![codex.to_str().unwrap().to_owned()];
        request.project_dir = work.to_owned();
        let (mut properties, _) = prepared(&request, &id, &unit_env(env::vars_os()), true).unwrap();
        let Some((_, PropValue::Strings(exec))) = properties.iter_mut().find(|(name, _)| name == "ExecStart") else { panic!("no ExecStart") };
        exec[0] = session_bin.to_str().unwrap().to_owned();
        exec.splice(1..1, ["--journal".to_owned(), journal_path.to_str().unwrap().to_owned()]);
        let aux: Vec<(String, Vec<(String, OwnedValue)>)> = Vec::new();
        let _: OwnedObjectPath = proxy.call("StartTransientUnit", &(unit.as_str(), "fail", units::dbus_properties(properties).unwrap(), aux)).expect("systemd did not start the session");
        assert!(until(5, || !codex_in(&unit).is_empty()), "codex did not start in {unit}");
        std::thread::sleep(std::time::Duration::from_secs(6));
        let servers = app_servers();
        for pid in codex_in(&unit) { let _ = std::process::Command::new("kill").arg(pid.to_string()).status(); }
        let mut text = String::new();
        until(10, || { let said = told(&journal, &mut text); said.contains("Exited") || said.contains("Leftover") });
        std::thread::sleep(std::time::Duration::from_millis(500));
        (servers, told(&journal, &mut text), stop, unit)
    }
    #[test]
    #[ignore = "runs the real codex (no message goes to the model) in units of the user's systemd session and stops its app \
        server at the end; run on purpose, with no app server running, after `cargo build --workspace`: \
        cargo test -p rustam-client a_live_codex -- --ignored --nocapture"]
    fn a_live_codex_session_ends_with_its_program_once_the_app_server_has_a_unit_of_its_own() {
        assert_eq!(app_servers(), Vec::new(), "an app server runs already: this test starts from none");
        let work = rustam_testdir::TestDir::new("launch", "live-codex");
        let work: &Path = &work;
        let session_bin = env::current_exe().unwrap().ancestors().skip(1).map(|dir| dir.join("rustam-session")).find(|p| p.is_file())
            .expect("rustam-session is not built: run `cargo build --workspace` first");
        let codex = daemon_executable("codex", env::var_os("PATH")).expect("codex is not in PATH");
        let codex_cmd = |args: &[&str]| { let _ = std::process::Command::new(&codex).args(args).output(); };
        let _stop_server = StopServer(codex.clone());
        // As the window's connection: subscribed already.
        let connection = units::connection().unwrap();
        let proxy = units::proxy(&connection).unwrap();
        units::subscribe(&proxy).unwrap();
        let active = || units::rows(&proxy, names::CODEX_DAEMON_UNIT).unwrap().iter().any(|row| row.3 == "active");
        let ensure = || ensure_daemon_on(&connection, Daemon::Codex, "codex").unwrap();

        // Before: `codex` alone raises the server in its session's unit, and the session outlives it with "processes left over".
        let (servers, said, stop, unit) = codex_session(&proxy, work, &session_bin, &codex);
        eprintln!("without the unit: servers {servers:?}");
        assert!(servers.len() == 1 && servers[0].1.contains(&unit), "codex raised no server in its session: {servers:?}");
        assert!(said.contains("Leftover") && !said.contains("Exited"), "the session with the server in it: {said:?}");
        drop(stop);
        assert!(until(10, || app_servers().is_empty()), "the server outlived the session's unit");

        // (a) No server: the launch raises the unit, the server lives in it, `codex` raises none and its session ends with it.
        ensure();
        let servers = app_servers();
        eprintln!("(a) after the launch's start: active {}, servers {servers:?}", active());
        assert!(active() && servers.len() == 1 && servers[0].1.contains(names::CODEX_DAEMON_UNIT), "{servers:?}");
        ensure();
        assert_eq!(app_servers(), servers, "a second launch starts nothing");
        let (seen, said, _stop, _) = codex_session(&proxy, work, &session_bin, &codex);
        eprintln!("(a) codex in its session: servers {seen:?}");
        assert_eq!(seen, servers, "codex raised a server of its own");
        assert!(said.contains("Exited") && !said.contains("Leftover"), "the session did not end with its program: {said:?}");

        // (b) The server stopped: its unit goes with it, and the next launch raises both again.
        codex_cmd(&["app-server", "daemon", "stop"]);
        assert!(until(10, || !active() && app_servers().is_empty()), "the unit outlived its server");
        assert!(units::rows(&proxy, names::CODEX_DAEMON_UNIT).unwrap().is_empty(), "the unit of a dead server is left");
        ensure();
        let servers = app_servers();
        eprintln!("(b) after the stop and a new launch: active {}, servers {servers:?}", active());
        assert!(active() && servers.len() == 1 && servers[0].1.contains(names::CODEX_DAEMON_UNIT), "{servers:?}");
        codex_cmd(&["app-server", "daemon", "stop"]);
        assert!(until(10, || units::rows(&proxy, names::CODEX_DAEMON_UNIT).unwrap().is_empty() && app_servers().is_empty()));

        // (c) A server raised outside rustam (here in a unit of the test's): the launch's start ends at once and leaves it.
        let foreign = format!("qf7-foreign-{}.service", random_id().unwrap());
        let _stop_foreign = StopUnit(foreign.clone());
        let properties = units::dbus_properties(vec![("Type".into(), PropValue::String("oneshot".into())), ("RemainAfterExit".into(), PropValue::Bool(true)),
            ("ExecStart".into(), PropValue::Strings(vec![codex.to_str().unwrap().into(), "app-server".into(), "daemon".into(), "start".into()]))]).unwrap();
        let aux: Vec<(String, Vec<(String, OwnedValue)>)> = Vec::new();
        let _: OwnedObjectPath = proxy.call("StartTransientUnit", &(foreign.as_str(), "fail", properties, aux)).unwrap();
        assert!(until(15, || app_servers().iter().any(|(_, cgroup)| cgroup.contains(&foreign))), "the foreign server did not start");
        let servers = app_servers();
        ensure();
        eprintln!("(c) after the launch's start: unit listed {}, servers {:?}", !units::rows(&proxy, names::CODEX_DAEMON_UNIT).unwrap().is_empty(), app_servers());
        assert!(units::rows(&proxy, names::CODEX_DAEMON_UNIT).unwrap().is_empty(), "the launch's unit stays without a server");
        assert_eq!(app_servers(), servers);
        let (seen, said, _stop, _) = codex_session(&proxy, work, &session_bin, &codex);
        assert_eq!(seen, servers, "codex raised a server of its own");
        assert!(said.contains("Exited") && !said.contains("Leftover"), "the session did not end with its program: {said:?}");
    }
    /// Stops the app server when the live test ends, also by a panic.
    struct StopServer(PathBuf);
    impl Drop for StopServer {
        fn drop(&mut self) { let _ = std::process::Command::new(&self.0).args(["app-server", "daemon", "stop"]).output(); }
    }
    #[test]
    #[ignore = "starts a unit of the test's own name in the user's systemd session, a daemon whose start hangs (`sleep 60`, \
        ended by systemd after 5 s), seven times; takes about 30 s: \
        cargo test -p rustam-client a_live_hanging -- --ignored --nocapture"]
    fn a_live_hanging_daemon_start_is_waited_for_once_by_all_the_launches_that_need_it() {
        let sleep = daemon_executable("sleep", env::var_os("PATH")).expect("sleep is not in PATH");
        let sleep = sleep.to_str().unwrap();
        let unit = format!("qf7-hang-{}.service", random_id().unwrap());
        let _stop = StopUnit(unit.clone());
        // The jobs systemd makes for the unit, counted apart.
        let jobs = std::sync::Arc::new(Mutex::new(0));
        { let (jobs, unit) = (jobs.clone(), unit.clone()); std::thread::spawn(move || {
            let connection = units::connection().unwrap();
            let proxy = units::proxy(&connection).unwrap();
            units::subscribe(&proxy).unwrap();
            for _ in proxy.receive_signal_with_args("JobNew", &[(2, unit.as_str())]).unwrap() { *jobs.lock().unwrap() += 1; }
        }); }
        std::thread::sleep(std::time::Duration::from_millis(300));
        let jobs_now = || { std::thread::sleep(std::time::Duration::from_millis(300)); *jobs.lock().unwrap() };
        // The window's one connection, shared by its worker threads.
        let connection = units::connection().unwrap();
        // The Codex daemon's unit as a launch makes it, with `sleep 60` for `codex app-server daemon start` and outside the
        // work slice.
        let hanging = |mut properties: Vec<(String, PropValue)>| {
            properties.retain(|(name, _)| name != "Slice");
            for (name, value) in &mut properties { if name == "ExecStart" { *value = PropValue::Strings(vec![sleep.into(), "60".into()]); } }
            units::dbus_properties(properties)
        };
        let launch = |failed: &Mutex<bool>| {
            let proxy = units::proxy(&connection).unwrap();
            let begun = std::time::Instant::now();
            let result = ensure_daemon_with(Daemon::Codex, sleep, None, Vec::new(), failed,
                || Ok(units::rows(&proxy, &unit)?.iter().any(|row| row.3 == "active")),
                |properties, wait| start_unit(&proxy, &unit, hanging(properties)?, wait));
            (format!("{:.1}", begun.elapsed().as_secs_f32()).parse::<f32>().unwrap(), result.is_ok())
        };
        let together = |first: &Mutex<bool>, second: &Mutex<bool>| std::thread::scope(|scope| {
            let one = scope.spawn(|| launch(first));
            let two = scope.spawn(|| launch(second));
            (one.join().unwrap(), two.join().unwrap())
        });
        // Each launch without a record of its own, as before: two one after the other, then two at once.
        let (one, two) = (launch(&Mutex::default()), launch(&Mutex::default()));
        let sequential_jobs = jobs_now();
        let (three, four) = together(&Mutex::default(), &Mutex::default());
        let together_jobs = jobs_now() - sequential_jobs;
        eprintln!("without the record: one after the other {one:?} {two:?} ({sequential_jobs} jobs); at once {three:?} {four:?} ({together_jobs} jobs)");
        // With the record: the first waits, the next starts the unit again and does not wait.
        let record = Mutex::default();
        let (five, six) = (launch(&record), launch(&record));
        let recorded_jobs = jobs_now() - sequential_jobs - together_jobs;
        // The start that was not waited for ends by systemd's timeout before the next round.
        std::thread::sleep(std::time::Duration::from_millis(5_500));
        // At once with the record: one start, both wait for it.
        let record = Mutex::default();
        let (seven, eight) = together(&record, &record);
        let joined_jobs = jobs_now() - sequential_jobs - together_jobs - recorded_jobs;
        eprintln!("with the record: one after the other {five:?} {six:?} ({recorded_jobs} jobs); at once {seven:?} {eight:?} ({joined_jobs} jobs)");
        assert!(one.0 >= 4.5 && two.0 >= 4.5 && sequential_jobs == 2, "each launch waited for a start of its own before");
        assert!(five.0 >= 4.5 && !five.1 && six.0 < 1.0 && six.1 && recorded_jobs == 2, "a failed start is waited for once, and the next is still made");
        assert!(seven.0 >= 4.5 && eight.0 >= 4.5 && joined_jobs == 2 && (seven.1 != eight.1),
            "two launches at once wait for one start, one tells it; the other then starts the unit again without waiting");
    }
    #[test]
    fn a_taken_unit_name_is_told_by_the_error_name_in_any_language() {
        assert!(unit_exists(&reply(UNIT_EXISTS, "Unit rustam-abc.service was already loaded or has a fragment file.")));
        assert!(unit_exists(&reply(UNIT_EXISTS, "Юнит rustam-abc.service уже загружен.")));
        // Another error whose text happens to say "exists" is a real failure, not a taken name.
        assert!(!unit_exists(&reply("org.freedesktop.DBus.Error.InvalidArgs", "Directory /x exists already")));
        assert!(!unit_exists(&zbus::Error::Failure("Unit exists".into())));
    }
    #[test]
    fn the_daemon_runs_the_configured_claude_program() {
        let mut started = None;
        ensure_daemon_with(Daemon::Claude, "/opt/x/cc-wrapper", None, unit_env(vec![("PATH".into(), "/bin".into()), ("CLAUDE_X".into(), "1".into()), (names::SESSION_ENV.into(), "id".into())]).utf8,
            &Mutex::default(), || Ok(false), |properties, _| { started = Some(properties); Ok(Some("done".into())) }).unwrap();
        let properties = started.expect("the daemon's unit was not started");
        let exec = properties.iter().find(|(name, _)| name == "ExecStart").map(|(_, value)| value.clone());
        assert_eq!(exec, Some(PropValue::Strings(vec!["/opt/x/cc-wrapper".into(), "daemon".into(), "run".into()])));
        assert_eq!(property(&properties, "Type"), Some(PropValue::String("simple".into())));
        assert_eq!(property(&properties, "Slice"), None, "Claude Code's daemon is not heavy work");
        assert_eq!(environment(&properties), vec!["PATH=/bin".to_owned()]);
        // A running daemon is left alone.
        ensure_daemon_with(Daemon::Claude, "/opt/x/cc-wrapper", None, Vec::new(), &Mutex::default(), || Ok(true),|_, _| panic!("started twice")).unwrap();
    }
    fn property(properties: &[(String, PropValue)], name: &str) -> Option<PropValue> {
        properties.iter().find(|(n, _)| n == name).map(|(_, value)| value.clone())
    }
    #[test]
    fn the_codex_daemon_is_codex_app_server_in_a_unit_that_lives_with_the_server() {
        let mut started = None;
        ensure_daemon_with(Daemon::Codex, "/opt/x/codex", None, unit_env(vec![("PATH".into(), "/bin".into()), (names::SESSION_ENV.into(), "id".into())]).utf8,
            &Mutex::default(), || Ok(false), |properties, _| { started = Some(properties); Ok(Some("done".into())) }).unwrap();
        let properties = started.expect("the daemon's unit was not started");
        assert_eq!(property(&properties, "ExecStart"), Some(PropValue::Strings(vec!["/opt/x/codex".into(), "app-server".into(), "daemon".into(), "start".into()])));
        // `daemon start` exits once the server is up: the unit follows the server it leaves, not the command, and goes
        // with it; a unit that stayed "active" after its server died would keep the next launch from starting one.
        assert_eq!(property(&properties, "Type"), Some(PropValue::String("forking".into())));
        assert_eq!(property(&properties, "RemainAfterExit"), None);
        assert_eq!(property(&properties, "CollectMode"), Some(PropValue::String("inactive-or-failed".into())));
        assert_eq!(property(&properties, "Slice"), Some(PropValue::String(names::WORK_SLICE.into())), "the server runs Codex's commands");
        // a `daemon start` that hangs is ended by systemd within seconds (critic 5, B1: its default of 90 s held the session)
        assert_eq!(property(&properties, "TimeoutStartUSec"), Some(PropValue::Micros(5_000_000)));
        assert_eq!(environment(&properties), vec!["PATH=/bin".to_owned()]);
        ensure_daemon_with(Daemon::Codex, "/opt/x/codex", None, Vec::new(), &Mutex::default(), || Ok(true),|_, _| panic!("started twice")).unwrap();
    }
    #[test]
    fn a_daemon_start_that_failed_is_still_made_but_not_waited_for_until_one_is_done_or_the_unit_is_active() {
        // A `daemon start` that hangs held each Codex launch for systemd's timeout (5 s), one launch after another; and
        // once one failed, the daemon was never started again in that window (critic 6, B2).
        let starts = std::cell::RefCell::new(Vec::new());
        let failed = Mutex::new(false);
        let launch = |active: bool, result: &str| ensure_daemon_with(Daemon::Codex, "/opt/x/codex", None, Vec::new(), &failed,
            || Ok(active), |_, wait| { starts.borrow_mut().push(wait); Ok((wait == Wait::ForJob).then(|| result.to_owned())) });
        assert_eq!(launch(false, "timeout"), Err(StartError::Message("systemd ended its start: timeout".into())));
        assert!(*failed.lock().unwrap());
        // The next launches start the unit all the same, wait for nothing and tell nothing again.
        assert_eq!(launch(false, "timeout"), Ok(()));
        assert_eq!(launch(false, "timeout"), Ok(()));
        assert_eq!(*starts.borrow(), [Wait::ForJob, Wait::No, Wait::No], "a start after a failure is still asked for");
        assert!(*failed.lock().unwrap(), "a start not waited for tells nothing");
        // The unit found active (one of those starts came up, or it was raised elsewhere): the record goes, and the next
        // start is waited for again.
        assert_eq!(launch(true, "timeout"), Ok(()));
        assert!(!*failed.lock().unwrap());
        assert_eq!(launch(false, "done"), Ok(()));
        assert_eq!((starts.borrow().last(), *failed.lock().unwrap()), (Some(&Wait::ForJob), false));
        // A start that could not be asked (a bus error) is told, and sets nothing: it waited for nothing.
        let refused = ensure_daemon_with(Daemon::Codex, "/opt/x/codex", None, Vec::new(), &failed, || Ok(false), |_, _| Err("no bus".into()));
        assert_eq!((refused, *failed.lock().unwrap()), (Err(StartError::Message("no bus".into())), false));
    }
    #[test]
    fn a_launch_during_a_daemon_start_waits_for_that_start_and_after_its_failure_starts_the_unit_without_waiting() {
        let codex = "/opt/x/codex";
        let failed: &'static Mutex<bool> = Box::leak(Box::default());
        let log = std::sync::Arc::new(Mutex::new(Vec::new()));
        let (begun, wait_begun) = std::sync::mpsc::channel();
        let (release, wait_release) = std::sync::mpsc::channel::<()>();
        let first = { let log = log.clone(); std::thread::spawn(move || {
            ensure_daemon_with(Daemon::Codex, codex, None, Vec::new(), failed, || Ok(false), |_, _| {
                log.lock().unwrap().push("first starts");
                begun.send(()).unwrap();
                wait_release.recv().unwrap();
                log.lock().unwrap().push("first's job ends");
                Ok(Some("timeout".to_owned()))
            })
        }) };
        wait_begun.recv().unwrap();
        let second = { let log = log.clone(); std::thread::spawn(move || {
            ensure_daemon_with(Daemon::Codex, codex, None, Vec::new(), failed, || { log.lock().unwrap().push("second looks"); Ok(false) },
                |_, wait| { log.lock().unwrap().push(if wait == Wait::No { "second starts, not waiting" } else { "second waits" }); Ok(None) })
        }) };
        // Time for the second launch to reach the start, were it not held.
        std::thread::sleep(std::time::Duration::from_millis(200));
        release.send(()).unwrap();
        assert!(first.join().unwrap().is_err());
        assert_eq!(second.join().unwrap(), Ok(()), "the second launch is told nothing: the first told the failure");
        assert_eq!(*log.lock().unwrap(), ["first starts", "first's job ends", "second looks", "second starts, not waiting"]);
    }
    #[test]
    fn a_launch_gets_the_daemon_of_its_program() {
        let launch = |program: &str, claude: bool| SessionRequest { program: vec![program.into(), "--x".into()], ..request(claude) };
        assert_eq!(Daemon::of(&launch("/opt/x/cc-wrapper", true)), Some((Daemon::Claude, "/opt/x/cc-wrapper")));
        assert_eq!(Daemon::of(&launch("codex", false)), Some((Daemon::Codex, "codex")));
        assert_eq!(Daemon::of(&launch("/usr/local/bin/codex", false)), Some((Daemon::Codex, "/usr/local/bin/codex")));
        assert_eq!(Daemon::of(&launch("codex-task", false)), None);
        assert_eq!(Daemon::of(&launch("bash", false)), None);
        assert_eq!(Daemon::of(&SessionRequest { program: Vec::new(), ..request(true) }), None);
        assert!(is_codex("/usr/bin/codex") && is_codex("codex") && !is_codex("codex-task") && !is_codex("/opt/codex/claude"));
    }
    /// A systemd manager on a test's bus. Each start emits, before its answer, `JobRemoved` of another unit and of another
    /// job of the started unit (`done` both), then of its own job with `result`; a unit that `exists` refuses
    /// `StartTransientUnit` as systemd does.
    struct Manager { exists: bool, result: &'static str, calls: std::sync::Arc<std::sync::Mutex<Vec<&'static str>>> }
    #[derive(Debug, zbus::DBusError)]
    #[zbus(prefix = "org.freedesktop.systemd1")]
    enum ManagerError { #[zbus(error)] ZBus(zbus::Error), UnitExists(String) }
    #[zbus::interface(name = "org.freedesktop.systemd1.Manager")]
    impl Manager {
        fn subscribe(&self) {}
        async fn start_transient_unit(&self, #[zbus(connection)] connection: &zbus::Connection, name: String, _mode: String,
            _properties: Vec<(String, OwnedValue)>, _aux: Vec<(String, Vec<(String, OwnedValue)>)>) -> Result<OwnedObjectPath, ManagerError> {
            self.calls.lock().unwrap().push("StartTransientUnit");
            if self.exists { return Err(ManagerError::UnitExists(format!("Unit {name} was already loaded or has a fragment file."))); }
            self.job(connection, &name, 7).await
        }
        async fn start_unit(&self, #[zbus(connection)] connection: &zbus::Connection, name: String, _mode: String) -> Result<OwnedObjectPath, ManagerError> {
            self.calls.lock().unwrap().push("StartUnit");
            self.job(connection, &name, 9).await
        }
    }
    impl Manager {
        async fn job(&self, connection: &zbus::Connection, unit: &str, id: u32) -> Result<OwnedObjectPath, ManagerError> {
            let path = |n: u32| OwnedObjectPath::try_from(format!("/org/freedesktop/systemd1/job/{n}")).unwrap();
            for (n, unit, result) in [(id - 1, "rustam-s-aaaaaaaaaaaa.service", "done"), (id + 1, unit, "done"), (id, unit, self.result)] {
                connection.emit_signal(None::<zbus::names::BusName<'_>>, "/org/freedesktop/systemd1", "org.freedesktop.systemd1.Manager", "JobRemoved", &(n, path(n), unit, result)).await?;
            }
            Ok(path(id))
        }
    }
    #[test]
    fn the_daemon_start_waits_for_its_own_job_and_joins_the_job_of_a_unit_that_exists() {
        for (tag, exists, result, calls) in [("new", false, "failed", vec!["StartTransientUnit"]), ("exists", true, "done", vec!["StartTransientUnit", "StartUnit"])] {
            let bus = crate::testbus::PrivateBus::start(&format!("launch-daemon-{tag}"));
            let open = || zbus::blocking::connection::Builder::address(bus.address.as_str()).unwrap();
            let called = std::sync::Arc::default();
            let _manager = open().serve_at("/org/freedesktop/systemd1", Manager { exists, result, calls: std::sync::Arc::clone(&called) }).unwrap()
                .name("org.freedesktop.systemd1").unwrap().build().unwrap();
            let client = open().build().unwrap();
            let proxy = units::proxy(&client).unwrap();
            // The result is the started job's, read from its own `JobRemoved`, not that of another job of the unit.
            assert_eq!(start_unit(&proxy, names::CODEX_DAEMON_UNIT, Vec::new(), Wait::ForJob), Ok(Some(result.to_owned())), "{tag}");
            assert_eq!(*called.lock().unwrap(), calls, "{tag}");
            // Not waiting: the same calls, and no result.
            called.lock().unwrap().clear();
            assert_eq!(start_unit(&proxy, names::CODEX_DAEMON_UNIT, Vec::new(), Wait::No), Ok(None), "{tag}");
            assert_eq!(*called.lock().unwrap(), calls, "{tag}");
        }
    }
    #[test]
    fn a_bare_program_name_is_found_in_the_path() {
        let dir = rustam_testdir::TestDir::new("launch", "path");
        let file = dir.join("cc-wrapper");
        std::fs::write(&file, "").unwrap();
        let path_var = Some(env::join_paths(["/nonexistent-w54b", dir.to_str().unwrap()]).unwrap());
        let found = daemon_executable("cc-wrapper", path_var.clone());
        let missing = daemon_executable("claude-w54b-missing", path_var);
        assert_eq!(found, Ok(file));
        assert_eq!(missing, Err("claude-w54b-missing executable not found in PATH".into()));
    }
    #[test]
    fn session_ids_are_valid() {
        for _ in 0..20 { assert!(names::valid_id(&random_id().unwrap())); }
        assert!(is_claude("/usr/bin/claude"));
        assert!(is_claude("claude"));
        assert!(!is_claude("claude-code"));
    }
}
