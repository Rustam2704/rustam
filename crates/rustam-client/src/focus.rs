//! Show the window of a foreign terminal (KWin script, `hyprctl` or `swaymsg` on Wayland by the compositor, `xdotool` on
//! X11) and open a process monitor.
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
const UNSUPPORTED: &str = "Showing another program's window is not supported on this desktop";

/// How another program's window is brought to the front on this desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Method { X11, KWin, Hyprland, Sway, Unsupported }

/// The method of the desktop the environment `var` (a lookup of the process's variables) describes. On Wayland each
/// compositor has its own way: Hyprland and Sway say so by a variable of their own; KDE says so in `XDG_CURRENT_DESKTOP`
/// (or `KDE_FULL_SESSION`); a session that says nothing about its desktop is tried with KWin as it always was. Any other
/// desktop (GNOME…) does not let one program raise another's window.
fn method_for(var: impl Fn(&str) -> Option<String>) -> Method {
    let set = |name: &str| var(name).is_some_and(|value| !value.is_empty());
    if !set("WAYLAND_DISPLAY") { return Method::X11; }
    if set("HYPRLAND_INSTANCE_SIGNATURE") { return Method::Hyprland; }
    if set("SWAYSOCK") { return Method::Sway; }
    let desktop = var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    if desktop.is_empty() || set("KDE_FULL_SESSION") || desktop.split(':').any(|part| part.eq_ignore_ascii_case("KDE")) { Method::KWin }
    else { Method::Unsupported }
}

/// Whether `hyprctl dispatch` did its work: it answers `ok` (or nothing), and an error as text with a zero exit status.
fn hyprctl_done(exited_ok: bool, stdout: &str) -> bool { exited_ok && matches!(stdout.trim(), "" | "ok") }

/// Runs `program args` for each pid in turn (`args` makes them) until one of them is done (`done`: exit status, stdout).
fn activate_with(pids: &[u32], program: &str, args: impl Fn(u32) -> Vec<String>, done: impl Fn(bool, &str) -> bool) -> Result<(), String> {
    for pid in pids {
        let output = Command::new(program).args(args(*pid)).stdin(Stdio::null()).output().map_err(|e| format!("{program}: {e}"))?;
        if done(output.status.success(), &String::from_utf8_lossy(&output.stdout)) { return Ok(()); }
    }
    Err("No window found for this process".into())
}

/// `activate_window_for` with KWin called on this bus connection (the window's one, `Sessions`); blocking, so it runs
/// on a worker thread there. The way is the desktop's (`method_for`).
pub fn activate_window_on(pids: &[u32], connection: Option<&Connection>) -> Result<(), String> {
    match method_for(|name| env::var(name).ok()) {
        Method::X11 => activate_x11(pids),
        Method::KWin => activate_kwin(pids, connection),
        Method::Hyprland => activate_with(pids, "hyprctl", |pid| vec!["dispatch".into(), "focuswindow".into(), format!("pid:{pid}")], hyprctl_done),
        Method::Sway => activate_with(pids, "swaymsg", |pid| vec![format!("[pid={pid}]"), "focus".into()], |exited_ok, _| exited_ok),
        Method::Unsupported => Err(UNSUPPORTED.into()),
    }
}

/// Process monitor for `pid`: btop when `btop_installed`, otherwise htop. Returns (program, args).
// original:`hub/sys/focus.rs:76`
fn monitor_command(pid: u32, btop_installed: bool) -> (&'static str, Vec<String>) {
    let number = pid.to_string();
    if btop_installed { ("btop", vec!["--filter".into(), number]) } else { ("htop", vec!["-p".into(), number]) }
}

/// Terminal command line of the terminal program `terminal` (its file name decides): `xdg-terminal-exec` takes the command
/// as it is (`<monitor> <args>`), kitty `--title "<monitor> pid <pid>" <monitor> <args>`, gnome-terminal `-- <monitor> <args>`,
/// any other (konsole, xterm, `x-terminal-emulator`, a `$TERMINAL`) `-e <monitor> <args>`.
// original:`hub/sys/focus.rs:77-79,83-84`
fn terminal_args(terminal: &str, pid: u32, monitor: &str, monitor_args: &[String]) -> Vec<String> {
    let name = Path::new(terminal).file_name().and_then(|name| name.to_str()).unwrap_or(terminal);
    let mut args = match name {
        "xdg-terminal-exec" => vec![monitor.to_owned()],
        "kitty" => vec!["--title".to_owned(), format!("{monitor} pid {pid}"), monitor.to_owned()],
        "gnome-terminal" => vec!["--".to_owned(), monitor.to_owned()],
        _ => vec!["-e".to_owned(), monitor.to_owned()],
    };
    args.extend(monitor_args.iter().cloned());
    args
}

/// The terminal programs to try, in order: the desktop's own way (`xdg-terminal-exec`), the user's choice (`terminal_env`,
/// the variable `TERMINAL`, when it is set), Debian's alternative, then the well-known ones.
fn terminal_programs(terminal_env: Option<&str>) -> Vec<String> {
    let mut programs = vec!["xdg-terminal-exec".to_owned()];
    programs.extend(terminal_env.map(str::trim).filter(|terminal| !terminal.is_empty()).map(str::to_owned));
    for terminal in ["x-terminal-emulator", "kitty", "gnome-terminal", "konsole", "xterm"] {
        if !programs.iter().any(|known| known == terminal) { programs.push(terminal.to_owned()); }
    }
    programs
}

/// The commands that open a process monitor filtered to `pid` in a new terminal, in the order to try
/// (`terminal_programs`); btop when installed, otherwise htop. The caller launches the first one that
/// starts through its own event loop (`rustam_data::sys::proc::spawn_detached`: the child is reaped by a pidfd
/// source, no waiting thread) — this crate starts nothing itself.
// original:`hub/sys/focus.rs:69`
pub fn monitor_commands(pid: u32) -> Vec<Command> {
    let (monitor, monitor_args) = monitor_command(pid, which("btop"));
    terminal_programs(env::var("TERMINAL").ok().as_deref()).into_iter().map(|terminal| {
        let mut command = Command::new(&terminal);
        command.args(terminal_args(&terminal, pid, monitor, &monitor_args)).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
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
        assert_eq!(terminal_args("xdg-terminal-exec", 42, monitor, &args), ["htop", "-p", "42"]);
        assert_eq!(terminal_args("gnome-terminal", 42, monitor, &args), ["--", "htop", "-p", "42"]);
        assert_eq!(terminal_args("konsole", 42, monitor, &args), ["-e", "htop", "-p", "42"]);
        assert_eq!(terminal_args("x-terminal-emulator", 42, monitor, &args), ["-e", "htop", "-p", "42"]);
        // A `$TERMINAL` with a path is told by its file name.
        assert_eq!(terminal_args("/usr/bin/kitty", 42, monitor, &args), ["--title", "htop pid 42", "htop", "-p", "42"]);
        assert_eq!(terminal_args("/opt/term/foot", 42, monitor, &args), ["-e", "htop", "-p", "42"]);
    }

    #[test]
    fn terminals_are_tried_in_the_documented_order() {
        assert_eq!(terminal_programs(None), ["xdg-terminal-exec", "x-terminal-emulator", "kitty", "gnome-terminal", "konsole", "xterm"]);
        assert_eq!(terminal_programs(Some("foot")), ["xdg-terminal-exec", "foot", "x-terminal-emulator", "kitty", "gnome-terminal", "konsole", "xterm"]);
        assert_eq!(terminal_programs(Some("  ")), terminal_programs(None));
        assert_eq!(terminal_programs(Some("kitty")), ["xdg-terminal-exec", "kitty", "x-terminal-emulator", "gnome-terminal", "konsole", "xterm"]);
    }

    fn method(vars: &[(&str, &str)]) -> Method {
        method_for(|name| vars.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_owned()))
    }

    #[test]
    fn the_way_to_show_a_window_follows_the_compositor() {
        assert_eq!(method(&[]), Method::X11, "no Wayland: xdotool as always");
        assert_eq!(method(&[("DISPLAY", ":0"), ("XDG_CURRENT_DESKTOP", "GNOME")]), Method::X11);
        assert_eq!(method(&[("WAYLAND_DISPLAY", "wayland-1"), ("XDG_CURRENT_DESKTOP", "KDE")]), Method::KWin);
        assert_eq!(method(&[("WAYLAND_DISPLAY", "wayland-1"), ("XDG_CURRENT_DESKTOP", "ubuntu:KDE")]), Method::KWin);
        assert_eq!(method(&[("WAYLAND_DISPLAY", "wayland-1")]), Method::KWin, "a desktop that is not named is tried with KWin");
        assert_eq!(method(&[("WAYLAND_DISPLAY", "wayland-1"), ("HYPRLAND_INSTANCE_SIGNATURE", "abc"), ("XDG_CURRENT_DESKTOP", "Hyprland")]), Method::Hyprland);
        assert_eq!(method(&[("WAYLAND_DISPLAY", "wayland-1"), ("SWAYSOCK", "/run/user/1/sway.sock"), ("XDG_CURRENT_DESKTOP", "sway")]), Method::Sway);
        assert_eq!(method(&[("WAYLAND_DISPLAY", "wayland-0"), ("XDG_CURRENT_DESKTOP", "GNOME")]), Method::Unsupported);
        assert_eq!(method(&[("WAYLAND_DISPLAY", "wayland-0"), ("XDG_CURRENT_DESKTOP", "ubuntu:GNOME")]), Method::Unsupported);
        assert_eq!(method(&[("WAYLAND_DISPLAY", "wayland-0"), ("XDG_CURRENT_DESKTOP", "X-Cinnamon-like")]), Method::Unsupported);
        assert_eq!(UNSUPPORTED, "Showing another program's window is not supported on this desktop");
    }

    #[test]
    fn hyprctl_answers() {
        assert!(hyprctl_done(true, "ok\n"));
        assert!(hyprctl_done(true, ""));
        assert!(!hyprctl_done(true, "Window not found"));
        assert!(!hyprctl_done(false, "ok"));
    }
}
