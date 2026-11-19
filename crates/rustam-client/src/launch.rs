use crate::{SessionId, plugin, units};
use rustam_proto::{claude_launch::{ClaudeLaunch, claude_command}, names, unit::{PropValue, SessionUnit, session_properties}};
use std::{env, fs::File, io::Read, path::{Path, PathBuf}};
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
fn prepared(request: &SessionRequest, id: &str) -> Result<Vec<(String, OwnedValue)>, String> {
    if request.program.is_empty() { return Err("empty program".into()); }
    let project = request.project_dir.to_str().ok_or("project path is not UTF-8")?;
    let (program, extra_env) = if request.claude {
        // The extra arguments of the program come after the message, which would make them part of it.
        if request.prompt.is_some() && request.resume.is_some() && request.program.len() > 1 { return Err("a first message cannot go with extra program arguments".into()); }
        let mut plugin_dirs = vec![plugin::plugin_dir()?];
        plugin_dirs.extend(request.plugin_dirs.iter().cloned());
        let (mut argv, env) = claude_command(ClaudeLaunch { name: &request.launch_name, plugin_dirs: &plugin_dirs, fullscreen: request.fullscreen, resume: request.resume.as_deref(), fork: request.fork, prompt: request.prompt.as_deref() });
        argv[0] = request.program[0].clone();
        argv.extend(request.program.iter().skip(1).cloned());
        (argv, env)
    } else { (request.program.clone(), Vec::new()) };
    let session_bin = crate::sibling_binary("rustam-session")?;
    let session_bin = session_bin.to_str().ok_or("session binary path is not UTF-8")?;
    let mut command = vec![session_bin.into(), "--id".into(), id.into(), "--name".into(), request.launch_name.clone(),
        "--cols".into(), request.cols.to_string(), "--rows".into(), request.rows.to_string(),
        "--cell-w".into(), request.cell_w.to_string(), "--cell-h".into(), request.cell_h.to_string()];
    if request.claude { command.push("--claude".into()); }
    command.push("--".into());
    command.extend(program);
    let inherited_env: Vec<_> = env::vars().collect();
    let mut properties = session_properties(SessionUnit { id, project_dir: project, launch_name: &request.launch_name,
        inherited_env: &inherited_env, command: &command }).ok_or("invalid session properties")?;
    add_environment(&mut properties, &extra_env)?;
    units::dbus_properties(properties)
}
fn start_with_proxy(proxy: &zbus::blocking::Proxy<'_>, request: &SessionRequest) -> Result<(PendingSession, OwnedObjectPath), StartError> {
    for attempt in 0..3 {
        let id = random_id()?;
        let unit = names::session_unit(&id).ok_or("invalid session id")?;
        let properties = prepared(request, &id)?;
        let aux: Vec<(String, Vec<(String, OwnedValue)>)> = Vec::new();
        let path: OwnedObjectPath = match proxy.call("StartTransientUnit", &(unit.as_str(), "fail", properties, aux)) {
            Ok(path) => path,
            Err(error) if error.to_string().contains("exists") || error.to_string().contains("Exists") => {
                if attempt < 2 { continue; } return Err(StartError::NameTaken);
            }
            Err(error) => return Err(StartError::Message(error.to_string())),
        };
        let job = path.as_str().rsplit('/').next().and_then(|n| n.parse().ok()).ok_or("invalid systemd job path")?;
        return Ok((PendingSession { id, job }, path));
    }
    Err(StartError::NameTaken)
}
pub fn start_session_nowait(request: SessionRequest) -> Result<PendingSession, StartError> {
    if request.claude { ensure_claude_daemon()?; }
    let connection = units::connection()?;
    let proxy = units::proxy(&connection)?;
    units::subscribe(&proxy)?;
    start_with_proxy(&proxy, &request).map(|(pending, _)| pending)
}
pub fn start_session(request: SessionRequest) -> Result<SessionId, StartError> {
    if request.claude { ensure_claude_daemon()?; }
    let connection = units::connection()?;
    let proxy = units::proxy(&connection)?;
    units::subscribe(&proxy)?;
    let mut signals = proxy.receive_signal("JobRemoved").map_err(|e| e.to_string())?;
    let (pending, path) = start_with_proxy(&proxy, &request)?;
    for signal in &mut signals {
        let (_, job_path, unit, result): (u32, OwnedObjectPath, String, String) = signal.body().deserialize().map_err(|e| e.to_string())?;
        if job_path == path && names::id_from_session_unit(&unit) == Some(pending.id.as_str()) {
            return if result == "done" { Ok(pending.id) } else { Err(StartError::JobFailed) };
        }
    }
    Err(StartError::Message("systemd JobRemoved stream ended before the job completed".into()))
}
pub fn ensure_claude_daemon() -> Result<(), StartError> {
    let connection = units::connection()?;
    let proxy = units::proxy(&connection)?;
    if !units::rows(&proxy, names::CLAUDE_DAEMON_UNIT)?.is_empty() { return Ok(()); }
    let executable = env::var_os("PATH").and_then(|paths| env::split_paths(&paths).map(|p| p.join("claude")).find(|p| p.is_file()))
        .ok_or("claude executable not found in PATH")?;
    let command = vec![executable.to_string_lossy().into_owned(), "daemon".into(), "run".into()];
    let environment: Vec<String> = env::vars().filter(|(k, _)| k != names::SESSION_ENV && !k.starts_with("CLAUDE")).map(|(k, v)| format!("{k}={v}")).collect();
    let properties = units::dbus_properties(vec![
        ("Description".into(), PropValue::String("Rustam Claude daemon".into())),
        ("Type".into(), PropValue::String("simple".into())),
        ("ExecStart".into(), PropValue::Strings(command)),
        ("Environment".into(), PropValue::Strings(environment)),
        ("Restart".into(), PropValue::String("no".into())),
        // A dead supervisor leaves no unit behind, so the next launch starts it again.
        ("CollectMode".into(), PropValue::String("inactive-or-failed".into())),
    ])?;
    let aux: Vec<(String, Vec<(String, OwnedValue)>)> = Vec::new();
    let result: Result<OwnedObjectPath, _> = proxy.call("StartTransientUnit", &(names::CLAUDE_DAEMON_UNIT, "fail", properties, aux));
    match result { Ok(_) => Ok(()), Err(e) if e.to_string().contains("exists") || e.to_string().contains("Exists") => Ok(()), Err(e) => Err(StartError::Message(e.to_string())) }
}
