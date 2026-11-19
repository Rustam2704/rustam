//! Show the window of a foreign terminal (KWin script on Wayland, `xdotool` on X11) and open a process monitor.
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{env, fs, path::{Path, PathBuf}};
use zbus::blocking::{Connection, Proxy};

const KWIN: &str = "org.kde.KWin";
const SCRIPTING_PATH: &str = "/Scripting";
const SCRIPTING_IFACE: &str = "org.kde.kwin.Scripting";
const SCRIPT_IFACE: &str = "org.kde.kwin.Script";
const SCRIPT_NAME: &str = "rustam-focus";

// original: `hub/sys/focus.rs:5` (parsing the stat line is moved out into `parent_from_stat`)
pub fn ancestors(pid: u32) -> Vec<u32> {
    let mut chain = Vec::new();
    let mut current = pid;
    for _ in 0..64 {
        if current == 0 || chain.contains(&current) { break; }
        chain.push(current);
        if current == 1 { break; }
        let Ok(stat) = fs::read_to_string(format!("/proc/{current}/stat")) else { break; };
        let Some(parent) = parent_from_stat(&stat) else { break; };
        current = parent;
    }
    chain
}

/// Parent pid from a `/proc/<pid>/stat` line. The command name is parenthesized and may itself contain spaces or ')'.
// original:`hub/sys/focus.rs:13-15`
fn parent_from_stat(stat: &str) -> Option<u32> {
    let (_, rest) = stat.rsplit_once(')')?;
    rest.split_whitespace().nth(1)?.parse().ok()
}

// original:`hub/sys/focus.rs:21`
fn kwin_script(pids: &[u32]) -> String {
    let list = pids.iter().map(u32::to_string).collect::<Vec<_>>().join(", ");
    format!("const pids = [{list}];\nfor (const w of workspace.windowList()) {{\n    if (pids.indexOf(w.pid) >= 0) {{\n        w.minimized = false;\n        workspace.activeWindow = w;\n        break;\n    }}\n}}\n")
}

// original: `hub/sys/focus.rs:26` (it calls KWin through zbus; the blocking proxy has no 5000 ms timeout per call)
fn kwin_proxy<'a>(connection: &'a Connection, path: &'a str, interface: &'a str) -> Result<Proxy<'a>, String> {
    Proxy::new(connection, KWIN, path, interface).map_err(|e| e.to_string())
}

/// The name and the file of one request's KWin script, unique per request (this process's pid and its count of
/// requests). KWin's `loadScript` refuses a name that is still loaded (it answers −1), so one fixed name made a request
/// fail whenever an earlier script of that name was left loaded (its `unloadScript` did not go through) or a request
/// ran at the same moment; a name of its own has nothing to collide with. The file is the request's own too.
fn script_for_request(dir: &Path) -> (String, PathBuf) {
    static REQUESTS: AtomicU64 = AtomicU64::new(0);
    let name = format!("{SCRIPT_NAME}-{}-{}", std::process::id(), REQUESTS.fetch_add(1, Ordering::Relaxed));
    let path = dir.join(format!("{name}.js"));
    (name, path)
}

/// The object of a script KWin loaded under `number` (`loadScript`'s answer); a negative number is KWin's refusal
/// (−1: the script was not loaded), an error like the other failures of showing a window.
fn script_object(number: i32, name: &str) -> Result<String, String> {
    if number < 0 { return Err(format!("KWin refused to load the script {name} (loadScript answered {number})")); }
    Ok(format!("/Scripting/Script{number}"))
}

// original: `hub/sys/focus.rs:31` (there the script name is constant; here each request has its own, `script_for_request`)
/// `connection`: the session bus connection to call KWin on (`None`: one of its own, opened here).
fn activate_kwin(pids: &[u32], connection: Option<&Connection>) -> Result<(), String> {
    let dir = env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(env::temp_dir);
    let (script_name, script_path) = script_for_request(&dir);
    fs::write(&script_path, kwin_script(pids)).map_err(|e| e.to_string())?;
    let result = (|| {
        let own;
        let connection = match connection { Some(connection) => connection, None => { own = Connection::session().map_err(|e| e.to_string())?; &own } };
        let path = script_path.to_str().ok_or("Invalid script path")?;
        let scripting = kwin_proxy(connection, SCRIPTING_PATH, SCRIPTING_IFACE)?;
        let number: i32 = scripting.call("loadScript", &(path, script_name.as_str())).map_err(|e| e.to_string())?;
        // Refused: nothing was loaded, so there is nothing to run or unload.
        let script_object = script_object(number, &script_name)?;
        let run = kwin_proxy(connection, &script_object, SCRIPT_IFACE)
            .and_then(|script| script.call::<_, _, ()>("run", &()).map_err(|e| e.to_string()));
        let unload = scripting.call::<_, _, bool>("unloadScript", &(script_name.as_str(),)).map(|_| ()).map_err(|e| e.to_string());
        run.and(unload)
    })();
    let _ = fs::remove_file(&script_path);
    result
}

// original:`hub/sys/focus.rs:50`
fn activate_x11(pids: &[u32]) -> Result<(), String> {
    for pid in pids {
        let output = Command::new("xdotool").args(["search", "--pid", &pid.to_string()])
            .output().map_err(|e| e.to_string())?;
        if !output.status.success() { continue; }
        if let Some(id) = String::from_utf8_lossy(&output.stdout).split_whitespace().next() {
            let status = Command::new("xdotool").args(["windowactivate", "--sync", id])
                .status().map_err(|e| e.to_string())?;
            return if status.success() { Ok(()) } else { Err(format!("xdotool windowactivate failed: {status}")) };
        }
    }
    Err("No window found for this process".into())
}

// original:`hub/sys/focus.rs:64`
pub fn activate_window_for(pids: &[u32]) -> Result<(), String> { activate_window_on(pids, None) }
/// `activate_window_for` with KWin called on this bus connection (the window's one, `Sessions`); blocking, so it runs
/// on a worker thread there.
pub fn activate_window_on(pids: &[u32], connection: Option<&Connection>) -> Result<(), String> {
    if env::var_os("WAYLAND_DISPLAY").is_some() { activate_kwin(pids, connection) } else { activate_x11(pids) }
}

/// Process monitor for `pid`: btop when `btop_installed`, otherwise htop. Returns (program, args).
// original:`hub/sys/focus.rs:76`
fn monitor_command(pid: u32, btop_installed: bool) -> (&'static str, Vec<String>) {
    let number = pid.to_string();
    if btop_installed { ("btop", vec!["--filter".into(), number]) } else { ("htop", vec!["-p".into(), number]) }
}

/// Terminal command line: kitty (`--title "<monitor> pid <pid>" <monitor> <args>`) or, as fallback, xterm (`-e <monitor> <args>`).
// original:`hub/sys/focus.rs:77-79,83-84`
fn terminal_args(terminal: &str, pid: u32, monitor: &str, monitor_args: &[String]) -> Vec<String> {
    let mut args = if terminal == "kitty" { vec!["--title".to_owned(), format!("{monitor} pid {pid}"), monitor.to_owned()] } else { vec!["-e".to_owned(), monitor.to_owned()] };
    args.extend(monitor_args.iter().cloned());
    args
}

/// The commands that open a process monitor filtered to `pid` in a new terminal, in the order to try: kitty, then
/// xterm when kitty is not installed; btop when installed, otherwise htop. The caller launches the first one that
/// starts through its own event loop (`rustam_data::sys::proc::spawn_detached`: the child is reaped by a pidfd
/// source, no waiting thread) — this crate starts nothing itself.
// original:`hub/sys/focus.rs:69`
pub fn monitor_commands(pid: u32) -> Vec<Command> {
    let (monitor, monitor_args) = monitor_command(pid, which("btop"));
    ["kitty", "xterm"].into_iter().map(|terminal| {
        let mut command = Command::new(terminal);
        command.args(terminal_args(terminal, pid, monitor, &monitor_args)).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
        command
    }).collect()
}

// original:`hub/sys/focus.rs:91`
fn which(program: &str) -> bool {
    env::var_os("PATH").map(|path| env::split_paths(&path).any(|dir| dir.join(program).is_file())).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_ancestors() {
        let pid = std::process::id();
        let chain = ancestors(pid);
        assert_eq!(chain.first(), Some(&pid));
        assert!(chain.len() <= 64);
        assert!(chain.last() == Some(&1) || chain.len() >= 2);
        let mut sorted = chain.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), chain.len());
    }

    #[test]
    fn zero_has_no_ancestors() { assert!(ancestors(0).is_empty()); }

    #[test]
    fn stat_with_parens_and_spaces() {
        assert_eq!(parent_from_stat("123 (a b) c) S 77 123 123 0 -1"), Some(77));
        assert_eq!(parent_from_stat("no parens"), None);
        assert_eq!(parent_from_stat("1 (x) S"), None);
    }

    #[test]
    fn script_text() {
        let expected = "const pids = [5, 7];\nfor (const w of workspace.windowList()) {\n    if (pids.indexOf(w.pid) >= 0) {\n        w.minimized = false;\n        workspace.activeWindow = w;\n        break;\n    }\n}\n";
        assert_eq!(kwin_script(&[5, 7]), expected);
    }

    #[test]
    fn every_request_loads_its_script_under_a_name_of_its_own() {
        let dir = Path::new("/run/user/test");
        let (first, first_path) = script_for_request(dir);
        let (second, second_path) = script_for_request(dir);
        assert_ne!(first, second, "a script left loaded by one request would make KWin refuse the next");
        assert_ne!(first_path, second_path);
        let prefix = format!("rustam-focus-{}-", std::process::id());
        assert!(first.starts_with(&prefix) && second.starts_with(&prefix), "{first} {second}");
        assert_eq!(first_path, dir.join(format!("{first}.js")));
    }

    #[test]
    fn a_script_kwin_refused_is_an_error_and_not_run() {
        assert_eq!(script_object(3, "rustam-focus-1-0"), Ok("/Scripting/Script3".to_owned()));
        assert_eq!(script_object(0, "rustam-focus-1-0"), Ok("/Scripting/Script0".to_owned()));
        assert_eq!(script_object(-1, "rustam-focus-1-0"),
            Err("KWin refused to load the script rustam-focus-1-0 (loadScript answered -1)".to_owned()));
    }

    #[test]
    fn monitor_commands() {
        let (monitor, args) = monitor_command(42, true);
        assert_eq!((monitor, args.as_slice()), ("btop", &["--filter".to_owned(), "42".to_owned()][..]));
        assert_eq!(terminal_args("kitty", 42, monitor, &args), ["--title", "btop pid 42", "btop", "--filter", "42"]);
        let (monitor, args) = monitor_command(42, false);
        assert_eq!((monitor, args.as_slice()), ("htop", &["-p".to_owned(), "42".to_owned()][..]));
        assert_eq!(terminal_args("xterm", 42, monitor, &args), ["-e", "htop", "-p", "42"]);
    }
}
