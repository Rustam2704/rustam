use crate::{SessionId, plugin, units};
use rustam_proto::{claude_launch::{ClaudeLaunch, claude_command}, names, unit::{PropValue, SessionUnit, session_properties}};
use std::{env, ffi::OsString, fs::File, io::Read, path::{Path, PathBuf}};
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
/// The not-UTF-8 inherited variables that go to the session's file (`write_env_file`), less those whose name the unit's
/// own `Environment=` of `properties` sets: the session applies its file over `Environment=`, so an inherited copy of a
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
/// properties and the variables for the session's file (`launch_wins`; empty: no file).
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
    let build = |env_file: bool| -> Result<Vec<(String, PropValue)>, String> {
        let mut command = vec![session_bin.into(), "--id".into(), id.into(), "--name".into(), request.launch_name.clone(),
            "--cols".into(), request.cols.to_string(), "--rows".into(), request.rows.to_string(),
            "--cell-w".into(), request.cell_w.to_string(), "--cell-h".into(), request.cell_h.to_string()];
        if request.claude { command.push("--claude".into()); }
        // The values go in a private file of the session's directory (`write_env_file`), never in the command line, which
        // every user of the machine can read in /proc.
        if env_file { command.push("--env-file".into()); }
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
    Ok((if raw.is_empty() { properties } else { build(true)? }, raw))
}
/// The session's runtime directory: the `RuntimeDirectory=` of its unit, `<runtime root>/rustam/s/<id>`.
fn session_dir(runtime_root: &Path, id: &str) -> Result<PathBuf, String> {
    Ok(runtime_root.join(names::runtime_directory(id).ok_or("invalid session id")?))
}
/// The folder of the sessions' runtime directories: the parent of every `session_dir`.
fn sessions_root(runtime_root: &Path) -> PathBuf { runtime_root.join("rustam/s") }
/// An exclusive `flock` of the session's directory `dir`, held while the lock lives. `wait`: wait for it; otherwise
/// `None` when someone holds it. The launcher holds it from before the file is in the directory until systemd answered
/// the start, so its holder is alive for as long as the file has no unit; the kernel lets it go however the holder ends.
fn lock_dir(dir: &Path, wait: bool) -> std::io::Result<Option<File>> {
    use std::os::fd::AsRawFd;
    let folder = File::open(dir)?;
    let how = if wait { libc::LOCK_EX } else { libc::LOCK_EX | libc::LOCK_NB };
    // SAFETY: `folder` is an open descriptor for the whole call.
    if unsafe { libc::flock(folder.as_raw_fd(), how) } == 0 { return Ok(Some(folder)); }
    let error = std::io::Error::last_os_error();
    if error.kind() == std::io::ErrorKind::WouldBlock { Ok(None) } else { Err(error) }
}
/// Writes the variables of `raw` to the file `env` of the session's runtime directory `dir`, which it creates (0700):
/// the file is new (`O_EXCL`, no symlink followed) and for its owner only (0600). The window made both, so it owns them
/// until the unit runs: it holds the directory's lock (`lock_dir`, returned) from before the file is made. On a failure
/// here nothing it made stays. A directory or file that was there already is an error and is left alone.
fn write_env_file(dir: &Path, raw: &[(OsString, OsString)]) -> std::io::Result<File> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if let Some(parent) = dir.parent() { std::fs::create_dir_all(parent)?; }
    std::fs::DirBuilder::new().mode(0o700).create(dir)?;
    let file = dir.join(names::ENV_FILE);
    let written = lock_dir(dir, true).and_then(|lock| lock.ok_or_else(|| std::io::Error::other("the session directory's lock")))
        .and_then(|lock| std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&file)
            .and_then(|mut f| {
                let text: String = raw.iter().map(|(name, value)| names::env_hex_arg(name, value) + "\n").collect();
                f.write_all(text.as_bytes()).inspect_err(|_| { let _ = std::fs::remove_file(&file); })
            }).map(|()| lock));
    if written.is_err() { let _ = std::fs::remove_dir(dir); }
    written
}
/// The explicit reset, when the window's link to systemd opens (`units::open_bus`), of what a launch killed between
/// writing the file `env` and sending its unit left in `<runtime root>/rustam/s/<id>`: nobody else would take it, and it
/// would stay until the machine stops. A directory is such a leftover when it has the file, its lock is free (no
/// launcher is between the file and systemd's answer: `write_env_file`) and, asked while that lock is held, systemd has
/// no unit of its id (`loaded`; a unit that has it reads and removes the file itself, and systemd removes the directory
/// when the unit stops). The others are not touched. Returns the directories removed.
pub fn reset_left_env_files(runtime_root: &Path, loaded: impl Fn(&str) -> Result<bool, String>) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(sessions_root(runtime_root)) else { return Vec::new() };
    let mut removed = Vec::new();
    for entry in entries.flatten() {
        let Some(id) = entry.file_name().to_str().filter(|id| names::valid_id(id)).map(str::to_owned) else { continue };
        let dir = entry.path();
        let file = dir.join(names::ENV_FILE);
        if file.symlink_metadata().is_err() { continue; }
        let Ok(Some(_lock)) = lock_dir(&dir, false) else { continue };
        // Under the lock: the file is still there and no unit of this id is loaded.
        if file.symlink_metadata().is_err() || loaded(&id) != Ok(false) { continue; }
        if std::fs::remove_file(&file).is_ok() && std::fs::remove_dir(&dir).is_ok() { removed.push(dir); }
    }
    removed
}
/// Takes back what `write_env_file` made, when the unit did not start.
fn remove_env_file(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(names::ENV_FILE));
    let _ = std::fs::remove_dir(dir);
}
/// One try of a start: makes the properties of the unit and, when there are variables for the session's file, the file
/// (in the directory under `runtime_root`); `send` starts the unit. A unit that did not start leaves no file: the
/// window made it and takes it back. `Err` is a failure before anything was sent, `Ok(Err)` the answer of `send`. A
/// directory or file of this id that is there already belongs to someone else (a unit of that name is running, or its
/// leftover is): the id is taken, which is `taken` — the same answer as a taken unit name, so the next id is tried —
/// and what is there stays.
fn attempt<T, E>(request: &SessionRequest, id: &str, inherited: &LaunchEnv, delegate_subgroup: bool, runtime_root: Option<&Path>,
    taken: impl FnOnce() -> E, send: impl FnOnce(Vec<(String, PropValue)>) -> Result<T, E>) -> Result<Result<T, E>, String> {
    let (properties, raw) = prepared(request, id, inherited, delegate_subgroup)?;
    let dir = if raw.is_empty() { None } else {
        let dir = session_dir(runtime_root.ok_or("XDG_RUNTIME_DIR is not set")?, id)?;
        match write_env_file(&dir, &raw) {
            Ok(lock) => Some((dir, lock)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(Err(taken())),
            Err(e) => return Err(format!("{}: {e}", dir.display())),
        }
    };
    let sent = send(properties);
    // The directory's lock is let go only after systemd answered (and a refused unit's file is taken back under it).
    if let (Err(_), Some((dir, _lock))) = (&sent, &dir) { remove_env_file(dir); }
    drop(dir);
    Ok(sent)
}
/// `next_id`: the id of each try (a taken unit name is tried again, three times in all, with the next one).
fn start_with_proxy(proxy: &zbus::blocking::Proxy<'_>, request: &SessionRequest, mut next_id: impl FnMut() -> Result<String, String>) -> Result<(PendingSession, OwnedObjectPath), StartError> {
    let inherited_env = unit_env(env::vars_os());
    let runtime_root = env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let delegate_subgroup = units::delegate_subgroup_supported(proxy);
    for attempt_no in 0..3 {
        let id = next_id()?;
        let unit = names::session_unit(&id).ok_or("invalid session id")?;
        let sent = attempt(request, &id, &inherited_env, delegate_subgroup, runtime_root.as_deref(), || StartError::NameTaken, |properties| {
            let properties = units::dbus_properties(properties)?;
            let aux: Vec<(String, Vec<(String, OwnedValue)>)> = Vec::new();
            proxy.call::<_, _, OwnedObjectPath>("StartTransientUnit", &(unit.as_str(), "fail", properties, aux))
                .map_err(|error| if unit_exists(&error) { StartError::NameTaken } else { StartError::Message(error.to_string()) })
        })?;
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
    if request.claude { ensure_claude_daemon(request.program.first().ok_or("empty program")?)?; }
    let connection = units::connection()?;
    let proxy = units::proxy(&connection)?;
    units::subscribe(&proxy)?;
    start_with_proxy(&proxy, &request, random_id).map(|(pending, _)| pending)
}
/// The ids of one start's three tries, made before it is sent: whoever sends it knows them before systemd answers.
pub fn start_ids() -> Result<[String; 3], String> { Ok([random_id()?, random_id()?, random_id()?]) }
/// `start_session_nowait` over a connection that already hears the units (the window's one, `Sessions`): no new
/// connection and no `Subscribe` of its own; the ids of its tries are `ids` (`start_ids`). Blocking: a worker thread's.
pub(crate) fn start_on(connection: &zbus::blocking::Connection, request: &SessionRequest, ids: &[String]) -> Result<PendingSession, StartError> {
    if request.claude { ensure_daemon_on(connection, request.program.first().ok_or("empty program")?)?; }
    let proxy = units::proxy(connection)?;
    let mut ids = ids.iter();
    start_with_proxy(&proxy, request, || ids.next().cloned().ok_or_else(|| "no session id left".to_owned())).map(|(pending, _)| pending)
}
pub fn start_session(request: SessionRequest) -> Result<SessionId, StartError> {
    if request.claude { ensure_claude_daemon(request.program.first().ok_or("empty program")?)?; }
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
/// Starts the Claude Code daemon (`<program> daemon run`) unless its unit is there. `program` is the Claude Code
/// program the session runs — `claude_bin` of the window's settings, which may be a wrapper under another name.
pub fn ensure_claude_daemon(program: &str) -> Result<(), StartError> { ensure_daemon_on(&units::connection()?, program) }
fn ensure_daemon_on(connection: &zbus::blocking::Connection, program: &str) -> Result<(), StartError> {
    let proxy = units::proxy(connection)?;
    // The daemon's unit takes the UTF-8 variables only: it is not a session and has no `--env-hex`.
    ensure_daemon_with(program, env::var_os("PATH"), unit_env(env::vars_os()).utf8,
        || Ok(!units::rows(&proxy, names::CLAUDE_DAEMON_UNIT)?.is_empty()),
        |properties| {
            let properties = units::dbus_properties(properties)?;
            let aux: Vec<(String, Vec<(String, OwnedValue)>)> = Vec::new();
            let result: Result<OwnedObjectPath, _> = proxy.call("StartTransientUnit", &(names::CLAUDE_DAEMON_UNIT, "fail", properties, aux));
            // Another launch started it meanwhile: the daemon is there, which is what was asked.
            match result { Ok(_) => Ok(()), Err(e) if unit_exists(&e) => Ok(()), Err(e) => Err(StartError::Message(e.to_string())) }
        })
}
/// The daemon's start with the bus calls passed in: `running` asks whether its unit exists, `start` starts the unit.
fn ensure_daemon_with(program: &str, path_var: Option<OsString>, inherited_env: Vec<(String, String)>,
    running: impl FnOnce() -> Result<bool, StartError>, start: impl FnOnce(Vec<(String, PropValue)>) -> Result<(), StartError>) -> Result<(), StartError> {
    if running()? { return Ok(()); }
    let executable = daemon_executable(program, path_var)?;
    let executable = executable.to_str().ok_or_else(|| format!("{}: path is not UTF-8", executable.display()))?;
    let command = vec![executable.to_owned(), "daemon".into(), "run".into()];
    let environment: Vec<String> = inherited_env.into_iter().filter(|(k, _)| k != names::SESSION_ENV).map(|(k, v)| format!("{k}={v}")).collect();
    start(vec![
        ("Description".into(), PropValue::String("Rustam Claude daemon".into())),
        ("Type".into(), PropValue::String("simple".into())),
        ("ExecStart".into(), PropValue::Strings(command)),
        ("Environment".into(), PropValue::Strings(environment)),
        ("Restart".into(), PropValue::String("no".into())),
        // A dead supervisor leaves no unit behind, so the next launch starts it again.
        ("CollectMode".into(), PropValue::String("inactive-or-failed".into())),
    ])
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
    /// unit's `Environment=` nor the bytes for the session's env file carry them; the launch's own for its claude stays.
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
        assert_eq!(raw, inherited.raw, "no name of the launch's own: the file has them all");
        let env = environment(&properties);
        assert!(env.contains(&"PATH=/bin".to_owned()) && env.contains(&"HOME=/home/u".to_owned()), "{env:?}");
        assert!(!env.iter().any(|entry| entry.starts_with("BAD_VALUE")), "{env:?}");
        let Some((_, PropValue::Strings(exec))) = properties.iter().find(|(name, _)| name == "ExecStart") else { panic!("no ExecStart") };
        let split = exec.iter().position(|a| a == "--").expect("no -- in the session command");
        assert!(exec[..split].iter().any(|a| a == "--env-file"), "{exec:?}");
        assert!(!exec.iter().any(|a| a == "--env-hex" || a.contains("4241445f56414c5545") || a.contains("61ff62")), "{exec:?}");
        assert!(exec[..split].iter().all(|a| a.is_ascii()), "{exec:?}");
        // Nothing for the file: no key either.
        let plain = prepared(&request(false), "abc123def456", &unit_env(vec![("PATH".into(), "/bin".into())]), true).unwrap().0;
        let Some((_, PropValue::Strings(exec))) = plain.iter().find(|(name, _)| name == "ExecStart") else { panic!("no ExecStart") };
        assert!(!exec.iter().any(|a| a == "--env-file" || a == "--env-hex"), "{exec:?}");
    }
    #[test]
    fn the_launchs_own_value_wins_over_an_inherited_one_that_is_not_utf8() {
        // An older session's variables, not UTF-8, inherited by a launch from inside it: the session would apply its file
        // over `Environment=`, so the program would get the old session's id and slice.
        let inherited = unit_env(vec![(names::WORK_SLICE_ENV.into(), bad()), (names::SESSION_ENV.into(), bad()), ("TERM".into(), bad()),
            ("BAD_VALUE".into(), bad())]);
        assert_eq!(inherited.raw.len(), 4);
        let (properties, raw) = prepared(&request(false), "abc123def456", &inherited, true).unwrap();
        assert_eq!(raw, vec![("BAD_VALUE".into(), bad())], "only the variable the launch does not set goes to the file");
        let env = environment(&properties);
        assert!(env.contains(&format!("{}={}", names::WORK_SLICE_ENV, names::WORK_SLICE)) && env.contains(&format!("{}=abc123def456", names::SESSION_ENV)), "{env:?}");
        // Only copies of the launch's own: no file and no `--env-file` at all.
        let (properties, raw) = prepared(&request(false), "abc123def456", &unit_env(vec![(names::SESSION_ENV.into(), bad())]), true).unwrap();
        assert!(raw.is_empty());
        let Some((_, PropValue::Strings(exec))) = properties.iter().find(|(name, _)| name == "ExecStart") else { panic!("no ExecStart") };
        assert!(!exec.iter().any(|a| a == "--env-file"), "{exec:?}");
        // The launch writes the file of what is left only.
        let root_dir = rustam_testdir::TestDir::new("launch", "own-wins");
        let root: &Path = &root_dir;
        attempt(&request(false), "abc123def456", &inherited, true, Some(root), || "taken", |_| Ok::<_, &str>(())).unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(root.join("rustam/s/abc123def456/env")).unwrap(), "4241445f56414c5545=61ff62\n");
    }
    #[test]
    fn the_variables_go_to_a_private_file_and_a_failed_try_takes_it_back() {
        use std::os::unix::fs::PermissionsExt;
        let root_dir = rustam_testdir::TestDir::new("launch", "env-file");
        let root: &Path = &root_dir;
        let inherited = unit_env(vec![("PATH".into(), "/bin".into()), ("BAD_VALUE".into(), bad())]);
        let dir = root.join("rustam/s/abc123def456");
        let sent = attempt(&request(false), "abc123def456", &inherited, true, Some(root), || "taken", |properties| {
            // At the moment the unit is sent the file is there, for its owner only, and the command line has no value.
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!((mode(&dir), mode(&dir.join("env"))), (0o700, 0o600));
            assert_eq!(std::fs::read_to_string(dir.join("env")).unwrap(), "4241445f56414c5545=61ff62\n");
            let Some((_, PropValue::Strings(exec))) = properties.iter().find(|(name, _)| name == "ExecStart") else { panic!("no ExecStart") };
            assert!(exec.iter().any(|a| a == "--env-file") && !exec.iter().any(|a| a == "--env-hex" || a.contains("61ff62")), "{exec:?}");
            // The launcher holds the directory's lock while systemd is asked: a reset meanwhile leaves the file.
            assert!(lock_dir(&dir, false).unwrap().is_none(), "the lock is free while the unit is sent");
            Err::<(), _>("refused")
        }).unwrap();
        assert_eq!(sent, Err("refused"));
        assert!(!dir.exists(), "the failed try left its directory");
        // A started unit owns the directory from then on: the window leaves it.
        attempt(&request(false), "abc123def456", &inherited, true, Some(root), || "taken", |_| Ok::<_, &str>(())).unwrap().unwrap();
        assert!(dir.join("env").is_file());
        // A directory that is there already (a running unit of that id has it) is not touched and is no failure of the
        // start: the id is taken, so the next one is tried; nothing is sent, and the file there stays.
        let mut sent_to_systemd = false;
        let again = attempt(&request(false), "abc123def456", &inherited, true, Some(root), || "taken", |_| { sent_to_systemd = true; Ok::<_, &str>(()) });
        assert_eq!(again, Ok(Err("taken")));
        assert!(!sent_to_systemd);
        assert_eq!(std::fs::read_to_string(dir.join("env")).unwrap(), "4241445f56414c5545=61ff62\n");
        // The next id starts, beside the directory that is there.
        attempt(&request(false), "abc123def457", &inherited, true, Some(root), || "taken", |_| Ok::<_, &str>(())).unwrap().unwrap();
        assert!(root.join("rustam/s/abc123def457/env").is_file() && dir.join("env").is_file());
    }
    /// A launch killed between its file and its unit leaves the directory with the file and a free lock: the reset at
    /// the next opening of the link to systemd removes it. A launch between its file and systemd's answer (the lock
    /// held), a unit systemd has (it takes the file itself), a running unit's directory without the file, an unknown
    /// answer of systemd and a name that is no session id are left.
    #[test]
    fn the_file_of_a_launch_cut_short_is_reset_and_nothing_else() {
        // The locks this test lets go must be free when it looks: no other test's child may hold a copy of them.
        let _no_spawn = crate::testbus::no_spawn();
        let root_dir = rustam_testdir::TestDir::new("launch", "env-reset");
        let root: &Path = &root_dir;
        let raw = [(OsString::from("BAD"), bad())];
        let (left, starting, loaded, asked_error) = ("aaaaaaaaaaa1", "aaaaaaaaaaa2", "aaaaaaaaaaa3", "aaaaaaaaaaa4");
        for id in [left, loaded, asked_error] { drop(write_env_file(&session_dir(root, id).unwrap(), &raw).unwrap()); }
        let _launcher = write_env_file(&session_dir(root, starting).unwrap(), &raw).unwrap();
        let running = session_dir(root, "aaaaaaaaaaa5").unwrap();
        std::fs::create_dir_all(&running).unwrap();
        let other = sessions_root(root).join("not-an-id");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join(names::ENV_FILE), "x").unwrap();
        assert_eq!(session_dir(root, left).unwrap().parent(), Some(sessions_root(root).as_path()));
        let asked = std::cell::RefCell::new(Vec::new());
        let removed = reset_left_env_files(root, |id| {
            asked.borrow_mut().push(id.to_owned());
            match id { id if id == loaded => Ok(true), id if id == asked_error => Err("no bus".into()), _ => Ok(false) }
        });
        assert_eq!(removed, vec![session_dir(root, left).unwrap()]);
        assert!(!session_dir(root, left).unwrap().exists());
        for id in [starting, loaded, asked_error] { assert!(session_dir(root, id).unwrap().join("env").is_file(), "{id}"); }
        assert!(running.is_dir() && other.join(names::ENV_FILE).is_file());
        let mut asked = asked.into_inner();
        asked.sort();
        assert_eq!(asked, [left, loaded, asked_error], "systemd is asked only about a file whose launcher is gone");
        // The launcher is done: its file is the next reset's.
        drop(_launcher);
        assert_eq!(reset_left_env_files(root, |_| Ok(false)).len(), 3);
    }
    /// Stops the transient unit of a live test by its exact name when the test ends, also by a panic.
    struct StopUnit(String);
    impl Drop for StopUnit {
        fn drop(&mut self) {
            let _spawn = crate::testbus::no_spawn();
            let _ = std::process::Command::new("systemctl").args(["--user", "stop", &self.0]).status();
        }
    }
    /// Live, on the user's systemd: a unit started by the window's own path (`attempt`: the file in the session's
    /// directory, then the unit that declares that directory as its `RuntimeDirectory=`) hands the program a variable
    /// that is not UTF-8 as the bytes it was, and the file is gone once the session has read it. systemd keeps what is in
    /// a runtime directory that was there before the unit started; the whole scheme stands on it. The unit has a name of
    /// its own (a window lists `rustam-s-*` only) and the session writes its journal records to the test's socket.
    /// The logic without systemd is covered by `the_variables_go_to_a_private_file_and_a_failed_try_takes_it_back`
    /// (the window's side) and `rustam-session`'s `env_file_reaches_the_program_as_bytes_and_is_taken` (the session's).
    #[test]
    #[ignore = "starts a real transient unit in the user's systemd session; run on purpose after `cargo build --workspace`: \
        cargo test -p rustam-client a_live_unit_gets_the_bytes -- --ignored"]
    fn a_live_unit_gets_the_bytes_from_the_file_in_its_runtime_directory() {
        let work = rustam_testdir::TestDir::new("launch", "live-env");
        let work: &Path = &work;
        // The test executable may sit deep in the build directory: the built session is in the nearest folder above it.
        let session_bin = env::current_exe().unwrap().ancestors().skip(1).map(|dir| dir.join("rustam-session")).find(|p| p.is_file())
            .expect("rustam-session is not built: run `cargo build --workspace` first");
        let runtime_root = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR"));
        let id = random_id().unwrap();
        let unit = format!("qf7-live-{id}.service");
        let (out, listing) = (work.join("out.txt"), work.join("listing.txt"));
        let script = format!("printf %s \"$QF7_RAW\" | od -An -tx1 > {out}; ls \"$RUNTIME_DIRECTORY\" > {listing}",
            out = out.display(), listing = listing.display());
        let mut request = request(false);
        request.program = vec!["sh".into(), "-c".into(), script];
        let inherited = unit_env(vec![("PATH".into(), env::var_os("PATH").unwrap_or_default()), ("QF7_RAW".into(), OsString::from_vec(vec![0xff, 0xfe]))]);
        assert_eq!(inherited.raw.len(), 1);
        let journal = work.join("journal");
        let _journal = std::os::unix::net::UnixDatagram::bind(&journal).unwrap();
        let dir = session_dir(&runtime_root, &id).unwrap();
        let _stop = StopUnit(unit.clone());
        let connection = units::connection().unwrap();
        let proxy = units::proxy(&connection).unwrap();
        let sent = attempt(&request, &id, &inherited, true, Some(&runtime_root), || "taken".to_owned(), |mut properties| {
            assert!(dir.join("env").is_file(), "the file is there before the unit starts");            let Some((_, PropValue::Strings(exec))) = properties.iter_mut().find(|(name, _)| name == "ExecStart") else { panic!("no ExecStart") };
            // The session built beside the test, and its journal records to the test's socket.
            exec[0] = session_bin.to_str().unwrap().to_owned();
            exec.splice(1..1, ["--journal".to_owned(), journal.to_str().unwrap().to_owned()]);
            let properties = units::dbus_properties(properties)?;
            let aux: Vec<(String, Vec<(String, OwnedValue)>)> = Vec::new();
            proxy.call::<_, _, OwnedObjectPath>("StartTransientUnit", &(unit.as_str(), "fail", properties, aux)).map_err(|e| e.to_string())
        }).unwrap();
        sent.expect("systemd did not start the unit");
        let mut waited = 0;
        while !listing.exists() && waited < 300 { std::thread::sleep(std::time::Duration::from_millis(50)); waited += 1; }
        let printed = std::fs::read_to_string(&out).expect("the program did not run");
        assert_eq!(printed.trim(), "ff fe", "the program got other bytes than the window had");
        let listed = std::fs::read_to_string(&listing).unwrap();
        assert!(!listed.lines().any(|l| l == "env"), "the program started with the file still in the directory: {listed:?}");
        assert!(!dir.join("env").exists(), "the file stayed after the session read it");
    }
    #[test]
    fn no_variables_for_the_file_no_file() {
        let root_dir = rustam_testdir::TestDir::new("launch", "no-env-file");
        let root: &Path = &root_dir;
        let inherited = unit_env(vec![("PATH".into(), "/bin".into())]);
        attempt(&request(false), "abc123def456", &inherited, true, Some(root), || (), |_| Ok::<_, ()>(())).unwrap().unwrap();
        assert!(!root.join("rustam").exists());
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
        ensure_daemon_with("/opt/x/cc-wrapper", None, unit_env(vec![("PATH".into(), "/bin".into()), ("CLAUDE_X".into(), "1".into()), (names::SESSION_ENV.into(), "id".into())]).utf8,
            || Ok(false), |properties| { started = Some(properties); Ok(()) }).unwrap();
        let properties = started.expect("the daemon's unit was not started");
        let exec = properties.iter().find(|(name, _)| name == "ExecStart").map(|(_, value)| value.clone());
        assert_eq!(exec, Some(PropValue::Strings(vec!["/opt/x/cc-wrapper".into(), "daemon".into(), "run".into()])));
        assert_eq!(environment(&properties), vec!["PATH=/bin".to_owned()]);
        // A running daemon is left alone.
        ensure_daemon_with("/opt/x/cc-wrapper", None, Vec::new(), || Ok(true), |_| panic!("started twice")).unwrap();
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
