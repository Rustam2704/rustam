mod event;
mod filter;
mod install;
mod session;
mod systemd;
mod update;

use rustam_proto::{ProgramState, names};
use rustam_client::{launch::SessionRequest, plugin};
use std::{env, path::PathBuf};
#[cfg(test)]
use rustam_proto::unit::PropValue;
use rustam_client::launch::is_claude;
use rustam_data::{ask, report};
#[cfg(test)]
use rustam_client::launch::add_environment;

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Run { name: Option<String>, project: Option<String>, detach: bool, nested: bool, plugin_dirs: Vec<PathBuf>, program: Vec<String> },
    Attach { id: String, options: session::AttachOptions },
    Ls { json: bool },
    End { id: String, all: bool },
    Paste { id: String, text: String },
    /// `source` is a file path or `-` (stdin); without `session` the session is `RUSTAM_SESSION`.
    Ask { source: String, session: Option<String> },
    /// `source` is a file path or `-` (stdin); without `session` the session is `RUSTAM_SESSION`.
    Report { source: String, session: Option<String> },
    PluginDir,
    /// Prints the platform key of this build (the name an update archive carries).
    Platform,
    /// Writes `BUILD.json` for the files in `dir`.
    Package { dir: PathBuf },
    /// `dir` is the package (default: the directory of this program); `prefix` replaces the user's own folders.
    Install { dir: Option<PathBuf>, prefix: Option<PathBuf> },
    /// `update`, `update --check`, `update --back` or `update --back --from-launcher`.
    Update(update::Mode),
    Help,
    Version,
}

fn parse(args: &[String]) -> Result<Command, String> {
    let Some((command, rest)) = args.split_first() else { return Ok(Command::Help) };
    if matches!(command.as_str(), "--help" | "-h" | "help") { return Ok(Command::Help) }
    if matches!(command.as_str(), "--version" | "-V") { return Ok(Command::Version) }
    match command.as_str() {
        "run" => {
            let (mut name, mut project, mut detach, mut nested, mut plugin_dirs) = (None, None, false, false, Vec::new());
            let mut pos = 0;
            while pos < rest.len() && rest[pos] != "--" {
                match rest[pos].as_str() {
                    "--name" | "--project" | "--plugin-dir" => {
                        let value = rest.get(pos + 1).filter(|s| !s.is_empty() && *s != "--").ok_or_else(|| format!("{} requires a value", rest[pos]))?.clone();
                        match rest[pos].as_str() {
                            "--name" => name = Some(value),
                            "--project" => project = Some(value),
                            _ => plugin_dirs.push(PathBuf::from(value)),
                        }
                        pos += 2;
                    }
                    "--detach" => { detach = true; pos += 1; }
                    "--nested" => { nested = true; pos += 1; }
                    other => return Err(format!("unknown run option: {other}")),
                }
            }
            if rest.get(pos).map(String::as_str) != Some("--") || pos + 1 == rest.len() {
                return Err("run requires -- <program> [arguments...]".into());
            }
            Ok(Command::Run { name, project, detach, nested, plugin_dirs, program: rest[pos + 1..].to_vec() })
        }
        "attach" => {
            let mut options = session::AttachOptions::default();
            let mut id = None;
            for arg in rest {
                match arg.as_str() {
                    "--resize" => options.resize = true,
                    "--no-take" => options.no_take = true,
                    "--nested" => options.nested = true,
                    other if id.is_none() && names::valid_id(other) => id = Some(other.to_owned()),
                    other => return Err(format!("invalid attach argument: {other}")),
                }
            }
            Ok(Command::Attach { id: id.ok_or("attach requires a session id")?, options })
        }
        "ls" if rest.is_empty() || rest == ["--json"] => Ok(Command::Ls { json: !rest.is_empty() }),
        "end" if (rest.len() == 1 || (rest.len() == 2 && rest[1] == "--all")) && names::valid_id(&rest[0]) =>
            Ok(Command::End { id: rest[0].clone(), all: rest.len() == 2 }),
        "paste" if rest.len() == 2 && names::valid_id(&rest[0]) && !rest[1].is_empty() =>
            Ok(Command::Paste { id: rest[0].clone(), text: rest[1].clone() }),
        "ask" => source_and_session("ask", rest).map(|(source, session)| Command::Ask { source, session }),
        "report" => source_and_session("report", rest).map(|(source, session)| Command::Report { source, session }),
        "plugin-dir" if rest.is_empty() => Ok(Command::PluginDir),
        "platform" if rest.is_empty() => Ok(Command::Platform),
        "package" if rest.len() == 1 && !rest[0].is_empty() && !rest[0].starts_with('-') => Ok(Command::Package { dir: rest[0].clone().into() }),
        "install" => {
            let (mut dir, mut prefix) = (None, None);
            let mut pos = 0;
            while pos < rest.len() {
                match rest[pos].as_str() {
                    "--prefix" => {
                        let value = rest.get(pos + 1).filter(|s| !s.is_empty() && !s.starts_with('-')).ok_or("install: --prefix requires a folder")?;
                        if prefix.replace(PathBuf::from(value)).is_some() { return Err("install: --prefix given twice".into()) }
                        pos += 2;
                    }
                    other if dir.is_none() && !other.is_empty() && !other.starts_with('-') => { dir = Some(PathBuf::from(other)); pos += 1; }
                    other => return Err(format!("invalid install argument: {other}")),
                }
            }
            Ok(Command::Install { dir, prefix })
        }
        "update" => match rest.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            [] => Ok(Command::Update(update::Mode::Update)),
            ["--check"] => Ok(Command::Update(update::Mode::Check)),
            ["--back"] => Ok(Command::Update(update::Mode::Back)),
            ["--back", "--from-launcher"] | ["--from-launcher", "--back"] => Ok(Command::Update(update::Mode::BackFromLauncher)),
            ["--from-launcher"] => Err("update: --from-launcher is only for --back".into()),
            ["--check", "--back"] | ["--back", "--check"] => Err("update: --check and --back cannot be given together".into()),
            _ => Err(format!("invalid update argument: {}", rest.join(" "))),
        },
        _ => Err(format!("invalid {command} command or arguments")),
    }
}

/// The arguments of `ask` and `report`: `FILE|- [--session ID]` in any order.
fn source_and_session(command: &str, rest: &[String]) -> Result<(String, Option<String>), String> {
    let (mut source, mut session) = (None, None);
    let mut pos = 0;
    while pos < rest.len() {
        match rest[pos].as_str() {
            "--session" => {
                let value = rest.get(pos + 1).filter(|s| ask::valid_session(s)).ok_or_else(|| format!("{command}: --session requires a session id"))?;
                session = Some(value.clone());
                pos += 2;
            }
            other if source.is_none() && !other.is_empty() && (other == "-" || !other.starts_with('-')) => {
                source = Some(other.to_owned());
                pos += 1;
            }
            other => return Err(format!("invalid {command} argument: {other}")),
        }
    }
    Ok((source.ok_or_else(|| format!("{command} requires a file (or - for stdin)"))?, session))
}

/// The exit codes of every command: the one list the commands return and `--help` prints.
pub(crate) mod exit {
    /// Any other failure: the bus, the socket, the file system, an unexpected answer.
    pub const ERROR: i32 = 1;
    /// The command line is wrong, or the command cannot run here (inside a session without `--nested`, no terminal).
    pub const USAGE: i32 = 2;
    /// The session did not take it: `paste` refused, or `attach` cut off because the terminal read too slowly.
    pub const NOT_TAKEN: i32 = 3;
    /// `attach --no-take`: the view is taken by another terminal or the window.
    pub const BUSY: i32 = 4;
    /// The session refused the view.
    pub const REFUSED: i32 = 5;
    /// `attach`, `end`, `paste`: there is no session with this id.
    pub const NO_SESSION: i32 = 6;
    /// Code and meaning, in the order `--help` lists them.
    pub const LIST: [(i32, &str); 6] = [
        (ERROR, "error"),
        (USAGE, "invalid command or arguments, or the command cannot run here (a rustam session without --nested, no terminal)"),
        (NOT_TAKEN, "the session did not take it (paste refused; attach cut off: the terminal read too slowly)"),
        (BUSY, "attach --no-take: the view is taken"),
        (REFUSED, "the session refused the view"),
        (NO_SESSION, "attach, end, paste: no such session"),
    ];
}

fn help_text() -> String {
    let mut text = format!("rustam-ctl — manage Rustam sessions\n\nCommands:\n  run [--name NAME] [--project DIR] [--detach] [--nested] [--plugin-dir DIR]... -- PROGRAM [ARGS...]\n               start a session and attach to it; prints the session id on stdout\n  attach [--resize] [--no-take] [--nested] ID   (--resize: join as the view from a terminal of another size;\n                                                 --no-take: exit with code {} if the view is taken;\n                                                 --nested: allow inside a rustam session)\n  ls [--json]\n  end ID [--all]\n  paste ID TEXT   put TEXT into Claude Code's input box of the session (refused when the box is not on screen)\n  ask FILE|- [--session ID]   give the owner a set of questions (JSON from FILE or stdin) in the window;\n                              the session is $RUSTAM_SESSION without --session; prints the set id on stdout\n  report FILE|- [--session ID]   show the owner a report (JSON from FILE or stdin) in the window's Reports panel;\n                                 the session is $RUSTAM_SESSION without --session; prints the report id on stdout\n  update   download the newest release, install it and restart the window on it\n  update --check   only tell whether a newer release exists\n  update --back   make the previous build the running one again\n  update --back --from-launcher   the same for the launcher's action: the outcome is a desktop notification,\n                                  and the window starts on that build when none was running\n  plugin-dir   create the Claude Code plugin and print its directory\n  platform   print the platform name of this build (as in rustam-<version>-<platform>.tar.gz)\n  --version, -V   print the version and the commit this program was built from\n  event NAME   hook handler of the plugin (reads the event JSON on stdin)\n\nExit codes:\n  0      done (attach: also when the session ended or another terminal took the view)\n",
        exit::BUSY);
    for (code, meaning) in exit::LIST { text.push_str(&format!("  {code:<6} {meaning}\n")) }
    text.push_str("  128+N  attach stopped by signal N (SIGHUP and SIGTERM leave the session running and give 0)\n");
    text
}

/// Why a command failed: a wrong command line and any other error exit with different codes.
#[derive(Debug, PartialEq, Eq)]
enum Failure {
    Usage(String),
    Error(String),
}
impl Failure {
    fn code(&self) -> i32 {
        match self {
            Failure::Usage(_) => exit::USAGE,
            Failure::Error(_) => exit::ERROR,
        }
    }
}

fn state_words(state: &ProgramState) -> String {
    match state {
        ProgramState::Running => "running".into(),
        ProgramState::CloseRequested => "asked to close".into(),
        ProgramState::Exited { code: Some(code), .. } => format!("exited with code {code}"),
        ProgramState::Exited { code: None, signal: Some(signal) } => format!("killed by signal {signal}"),
        ProgramState::Exited { .. } => "exited".into(),
        ProgramState::Leftover => "processes left over".into(),
    }
}

/// The id is the result of `run`, so it goes to stdout (`id=$(rustam-ctl run --detach …)`); messages go to stderr.
fn print_id(id: &str, out: &mut impl std::io::Write) -> Result<(), String> {
    writeln!(out, "{id}").and_then(|()| out.flush()).map_err(|e| e.to_string())
}

fn run(name: Option<String>, project: Option<String>, detach: bool, nested: bool, extra_plugin_dirs: Vec<PathBuf>, program: Vec<String>) -> Result<i32, String> {
    if let Some(text) = session::nested_refusal("run", env::var("RUSTAM_SESSION").ok().as_deref(), nested, detach) { return session::say(exit::USAGE, &text) }
    if !detach && !session::have_terminal() { return session::say(exit::USAGE, session::NEED_TERMINAL) }
    let project = match project {
        Some(dir) => std::fs::canonicalize(&dir).map_err(|e| format!("project {dir}: {e}"))?,
        None => env::current_dir().map_err(|e| e.to_string())?,
    };
    let launch_name = name.unwrap_or_else(|| project.file_name().unwrap_or_default().to_string_lossy().into_owned());
    let size = session::terminal_size();
    // Outside the window there are no settings naming Claude Code: the file name decides.
    let claude = program.first().is_some_and(|p| is_claude(p));
    let id = rustam_client::launch::start_session(SessionRequest { program, project_dir: project, launch_name,
        cols: size.cols, rows: size.rows, cell_w: size.cell_w, cell_h: size.cell_h,
        colors: Default::default(), plugin_dirs: extra_plugin_dirs, resume: None, fork: false, rename: false, prompt: None, fullscreen: false, claude }).map_err(|e| e.to_string())?;
    print_id(&id, &mut std::io::stdout())?;
    if let Some(line) = slice_note(rustam_instance::running(None)) { eprintln!("{line}") }
    if detach { Ok(0) } else { session::attach(&id, &session::AttachOptions { resize: true, no_take: false, nested }) }
}

/// What `run` says of the work slice. Its CPU class and memory limits are the main window's to set: it sets them at its
/// start, on the slice as it is, sessions already in it included. A session started with no main window (before it, after
/// a reboot) runs its heavy work without them until then, and `run` does not set them itself (a launch under another
/// `HOME` would put that home's budget over the owner's): it says so.
fn slice_note(window: Result<bool, String>) -> Option<String> {
    const UNTIL: &str = "the work slice has no CPU class and no memory limits until the main window starts (it sets them then, for this session too)";
    match window {
        Ok(true) => None,
        Ok(false) => Some(format!("rustam-ctl: no rustam window is running: {UNTIL}")),
        Err(why) => Some(format!("rustam-ctl: whether a rustam window runs could not be asked ({why}); if none does, {UNTIL}")),
    }
}

/// `ask`: the set read from `source` (`-` is `input`) is written under the root `env` gives, for the session given or
/// `RUSTAM_SESSION`; its id goes to `out`. No session is a wrong command line; a set that is not valid is an error.
fn ask_command(source: &str, session: Option<String>, env: &impl Fn(&str) -> Option<std::ffi::OsString>,
    input: &mut impl std::io::Read, out: &mut impl std::io::Write, now: std::time::SystemTime) -> Result<i32, String> {
    let session = match target_session("ask", session, env) { Ok(session) => session, Err(text) => return session::say(exit::USAGE, &text) };
    let bytes = read_source("ask", source, input)?;
    let set = ask::parse_input(&bytes).map_err(|e| format!("ask: {e}"))?;
    let root = ask::ask_root(env).map_err(|e| format!("ask: {e}"))?;
    // Where it came from, as a report's (`command_origin`): the window keeps the set in the history of its conversation.
    let origin = command_origin(&session, env);
    let id = ask::write_asked(&root, &session, &set, Some(&origin), now).map_err(|e| format!("ask: {}: {e}", root.join(&session).display()))?;
    print_id(&id, out)?;
    Ok(0)
}

/// `report`: like `ask`, for a report. The same title sent again is a new report, never a replacement.
fn report_command(source: &str, session: Option<String>, env: &impl Fn(&str) -> Option<std::ffi::OsString>,
    input: &mut impl std::io::Read, out: &mut impl std::io::Write, now: std::time::SystemTime) -> Result<i32, String> {
    let session = match target_session("report", session, env) { Ok(session) => session, Err(text) => return session::say(exit::USAGE, &text) };
    let bytes = read_source("report", source, input)?;
    let mut parsed = report::parse_input(&bytes).map_err(|e| format!("report: {e}"))?;
    parsed.origin = Some(command_origin(&session, env));
    let root = report::report_root(env).map_err(|e| format!("report: {e}"))?;
    let id = report::write_report(&root, &session, &parsed, now).map_err(|e| format!("report: {}: {e}", root.join(&session).display()))?;
    print_id(&id, out)?;
    Ok(0)
}

/// Where a set or a report came from is the command's word, not the input's: the session, and the Claude Code
/// conversation of the caller when it is for the caller's own session (Claude Code gives each command it runs
/// `CLAUDE_CODE_SESSION_ID`). The window completes the project.
fn command_origin(session: &str, env: &impl Fn(&str) -> Option<std::ffi::OsString>) -> report::Origin {
    let own = env("RUSTAM_SESSION").is_some_and(|s| s.to_str() == Some(session));
    let conversation = env("CLAUDE_CODE_SESSION_ID").and_then(|c| c.into_string().ok()).filter(|c| own && !c.trim().is_empty());
    report::Origin { session: session.to_owned(), conversation, project: None, checked: false, rule: 0 }
}

/// The session of `ask` and `report`: the one given, else `RUSTAM_SESSION`; the error is the line to tell.
fn target_session(command: &str, session: Option<String>, env: &impl Fn(&str) -> Option<std::ffi::OsString>) -> Result<String, String> {
    let session = session.or_else(|| env("RUSTAM_SESSION").and_then(|s| s.into_string().ok()).filter(|s| !s.is_empty()));
    let Some(session) = session else {
        return Err(format!("{command}: no session: run it inside a rustam session or give --session ID"));
    };
    if !ask::valid_session(&session) { return Err(format!("{command}: invalid session id {session:?}")) }
    Ok(session)
}

/// The bytes of `source`: the file, or `input` for `-`.
fn read_source(command: &str, source: &str, input: &mut impl std::io::Read) -> Result<Vec<u8>, String> {
    if source == "-" {
        let mut bytes = Vec::new();
        input.read_to_end(&mut bytes).map_err(|e| format!("{command}: stdin: {e}"))?;
        Ok(bytes)
    } else {
        std::fs::read(source).map_err(|e| format!("{command}: {source}: {e}"))
    }
}

fn execute(command: Command) -> Result<i32, String> {
    match command {
        Command::Help => { print!("{}", help_text()); Ok(0) }
        Command::Version => { println!("{}", rustam_proto::build::Build::own().line("rustam-ctl")); Ok(0) }
        Command::Run { name, project, detach, nested, plugin_dirs, program } => run(name, project, detach, nested, plugin_dirs, program),
        Command::Attach { id, options } => session::attach(&id, &options),
        Command::Ls { json } => systemd::list_sessions(json),
        Command::End { id, all } => session::end(&id, all),
        Command::Paste { id, text } => session::paste(&id, &text),
        Command::Ask { source, session } =>
            ask_command(&source, session, &|key| env::var_os(key), &mut std::io::stdin(), &mut std::io::stdout(), std::time::SystemTime::now()),
        Command::Report { source, session } =>
            report_command(&source, session, &|key| env::var_os(key), &mut std::io::stdin(), &mut std::io::stdout(), std::time::SystemTime::now()),
        Command::Platform => { println!("{}", rustam_update::feed::platform()); Ok(0) }
        Command::PluginDir => { println!("{}", plugin::plugin_dir()?.display()); Ok(0) }
        Command::Package { dir } => install::package(&dir, &mut std::io::stdout()).map(|()| 0),
        Command::Update(mode) => update::command(mode),
        Command::Install { dir, prefix } => {
            let dirs = install::dirs_for(prefix.as_deref(), &|key| env::var_os(key))?;
            let dir = match dir { Some(dir) => dir, None => install::own_dir()? };
            let asker = install::asker_for(prefix.as_deref(), &install::ask_window);
            install::install(&dirs, &dir, asker, &mut std::io::stdout(), &mut std::io::stderr()).map(|()| 0)
        }
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    // A hook handler never fails, whatever it was given: Claude Code would report a failed hook.
    if args.first().map(String::as_str) == Some("event") {
        event::run(args.get(1).map(String::as_str).unwrap_or(""));
        return;
    }
    match outcome(&args, execute) {
        Ok(code) => std::process::exit(code),
        Err(failure) => {
            match &failure {
                Failure::Usage(e) => eprintln!("rustam-ctl: {e}\nrustam-ctl --help lists the commands"),
                Failure::Error(e) => eprintln!("rustam-ctl: {e}"),
            }
            std::process::exit(failure.code())
        }
    }
}

/// The command line parsed and run by `execute`; a parse error is told apart from a failed command.
fn outcome(args: &[String], execute: impl FnOnce(Command) -> Result<i32, String>) -> Result<i32, Failure> {
    let command = parse(args).map_err(Failure::Usage)?;
    execute(command).map_err(Failure::Error)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn args(items: &[&str]) -> Vec<String> { items.iter().map(|s| (*s).into()).collect() }
    #[test]
    fn parse_commands() {
        assert!(matches!(parse(&args(&["run", "--name", "test", "--project", "/tmp", "--detach", "--", "claude", "-p"])), Ok(Command::Run { .. })));
        assert_eq!(parse(&args(&["attach", "abc123def456"])), Ok(Command::Attach { id: "abc123def456".into(), options: session::AttachOptions::default() }));
        assert_eq!(
            parse(&args(&["attach", "--resize", "abc123def456", "--no-take", "--nested"])),
            Ok(Command::Attach { id: "abc123def456".into(), options: session::AttachOptions { resize: true, no_take: true, nested: true } })
        );
        assert!(parse(&args(&["attach"])).is_err());
        assert!(parse(&args(&["attach", "abc123def456", "other"])).is_err());
        assert!(matches!(parse(&args(&["run", "--nested", "--", "bash"])), Ok(Command::Run { nested: true, .. })));
        assert_eq!(parse(&args(&["ls", "--json"])), Ok(Command::Ls { json: true }));
        assert_eq!(parse(&args(&["end", "abc123def456", "--all"])), Ok(Command::End { id: "abc123def456".into(), all: true }));
        assert_eq!(parse(&args(&["plugin-dir"])), Ok(Command::PluginDir));
        assert_eq!(parse(&args(&["platform"])), Ok(Command::Platform));
        assert!(parse(&args(&["platform", "x"])).is_err());
        assert!(help_text().contains("  platform   print the platform name"));
        assert_eq!(parse(&args(&["package", "/p"])), Ok(Command::Package { dir: "/p".into() }));
        assert!(parse(&args(&["package"])).is_err());
        assert!(parse(&args(&["package", "a", "b"])).is_err());
        assert_eq!(parse(&args(&["install"])), Ok(Command::Install { dir: None, prefix: None }));
        assert_eq!(parse(&args(&["install", "/d"])), Ok(Command::Install { dir: Some("/d".into()), prefix: None }));
        assert_eq!(parse(&args(&["install", "--prefix", "/p", "/d"])), Ok(Command::Install { dir: Some("/d".into()), prefix: Some("/p".into()) }));
        assert_eq!(parse(&args(&["install", "/d", "--prefix", "/p"])), Ok(Command::Install { dir: Some("/d".into()), prefix: Some("/p".into()) }));
        assert_eq!(parse(&args(&["update"])), Ok(Command::Update(update::Mode::Update)));
        assert_eq!(parse(&args(&["update", "--check"])), Ok(Command::Update(update::Mode::Check)));
        assert_eq!(parse(&args(&["update", "--back"])), Ok(Command::Update(update::Mode::Back)));
        assert_eq!(parse(&args(&["update", "--back", "--from-launcher"])), Ok(Command::Update(update::Mode::BackFromLauncher)));
        assert_eq!(parse(&args(&["update", "--from-launcher", "--back"])), Ok(Command::Update(update::Mode::BackFromLauncher)));
        for wrong in [&["update", "--check", "--back"][..], &["update", "--back", "--check"], &["update", "--bogus"], &["update", "--check", "--check"], &["update", "x"], &["update", "--from-launcher"], &["update", "--check", "--from-launcher"], &["update", "--back", "--from-launcher", "--check"], &["update", "--back", "--from-launcher", "--from-launcher"]] {
            assert!(parse(&args(wrong)).is_err(), "{wrong:?}");
        }
        for wrong in [&["install", "--prefix"][..], &["install", "a", "b"], &["install", "--bogus"], &["install", "--prefix", "/a", "--prefix", "/b"], &["install", "--prefix", "--x"]] {
            assert!(parse(&args(wrong)).is_err(), "{wrong:?}");
        }
        assert_eq!(parse(&args(&["paste", "abc123def456", "see /tmp/p"])), Ok(Command::Paste { id: "abc123def456".into(), text: "see /tmp/p".into() }));
        assert!(parse(&args(&["paste", "abc123def456"])).is_err());
        assert!(parse(&args(&["paste", "abc123def456", ""])).is_err());
        assert!(parse(&args(&["paste", "bad id", "x"])).is_err());
        assert_eq!(
            parse(&args(&["run", "--plugin-dir", "/a", "--plugin-dir", "/b", "--", "claude"])),
            Ok(Command::Run { name: None, project: None, detach: false, nested: false, plugin_dirs: vec!["/a".into(), "/b".into()], program: vec!["claude".into()] })
        );
        assert_eq!(parse(&args(&["--help"])), Ok(Command::Help));
        assert_eq!(parse(&args(&["--version"])), Ok(Command::Version));
        assert_eq!(parse(&args(&["-V"])), Ok(Command::Version));
    }
    #[test]
    fn program_name() {
        // Session ids are tested on the working `random_id` in `rustam_client::launch`.
        assert!(is_claude("/usr/bin/claude"));
        assert!(is_claude("claude"));
        assert!(!is_claude("claude-code"));
    }
    #[test]
    fn a_session_started_with_no_main_window_is_told_the_slice_has_no_limits_yet() {
        assert_eq!(slice_note(Ok(true)), None, "the main window runs and has set them");
        let alone = slice_note(Ok(false)).unwrap();
        assert!(alone.contains("no rustam window is running") && alone.contains("no CPU class and no memory limits until the main window starts"), "{alone}");
        assert!(slice_note(Err("no bus".into())).unwrap().contains("(no bus)"));
    }
    #[test]
    fn extra_environment_survives_claude_cleanup() {
        let mut properties = vec![("Environment".into(), PropValue::Strings(vec!["PATH=/bin".into(), "RUSTAM_PROTO=1".into()]))];
        add_environment(&mut properties, &[("CLAUDE_CODE_ENTRYPOINT".into(), "rustam".into()), ("PATH".into(), "/usr/bin".into())]).unwrap();
        assert_eq!(properties[0].1, PropValue::Strings(vec!["RUSTAM_PROTO=1".into(), "CLAUDE_CODE_ENTRYPOINT=rustam".into(), "PATH=/usr/bin".into()]));
    }
    #[test]
    fn states() {
        assert_eq!(state_words(&ProgramState::Running), "running");
        assert_eq!(state_words(&ProgramState::CloseRequested), "asked to close");
        assert_eq!(state_words(&ProgramState::Exited { code: Some(2), signal: None }), "exited with code 2");
        assert_eq!(state_words(&ProgramState::Exited { code: None, signal: Some(9) }), "killed by signal 9");
        assert_eq!(state_words(&ProgramState::Exited { code: None, signal: None }), "exited");
        assert_eq!(state_words(&ProgramState::Leftover), "processes left over");
    }
    #[test]
    fn a_wrong_command_line_exits_with_the_usage_code_and_a_failed_command_with_the_error_code() {
        let never = |_: Command| -> Result<i32, String> { panic!("a wrong command line must not run anything") };
        for wrong in [&["bogus"][..], &["run", "--name"], &["run", "--", ], &["attach"], &["ls", "extra"], &["end", "bad id"], &["paste", "abc123def456"]] {
            let failure = outcome(&args(wrong), never).unwrap_err();
            assert!(matches!(failure, Failure::Usage(_)), "{wrong:?}");
            assert_eq!(failure.code(), exit::USAGE, "{wrong:?}");
        }
        let failed = outcome(&args(&["end", "abc123def456"]), |_| Err("session socket closed".into())).unwrap_err();
        assert_eq!(failed, Failure::Error("session socket closed".into()));
        assert_eq!(failed.code(), exit::ERROR);
        assert_eq!(outcome(&args(&["attach", "abc123def456"]), |_| Ok(exit::NO_SESSION)), Ok(exit::NO_SESSION));
    }
    #[test]
    fn the_exit_codes_are_distinct_and_the_help_names_each() {
        let help = help_text();
        let mut codes: Vec<i32> = exit::LIST.iter().map(|(code, _)| *code).collect();
        for (code, meaning) in exit::LIST { assert!(help.contains(&format!("  {code:<6} {meaning}\n")), "{code}") }
        assert!(help.contains("  0 ") && help.contains("128+N"));
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), exit::LIST.len());
        assert!(!codes.contains(&0) && codes.iter().all(|code| *code < 128));
    }
    #[test]
    fn parse_ask() {
        assert_eq!(parse(&args(&["ask", "f.json"])), Ok(Command::Ask { source: "f.json".into(), session: None }));
        assert_eq!(parse(&args(&["ask", "-", "--session", "abc"])), Ok(Command::Ask { source: "-".into(), session: Some("abc".into()) }));
        assert_eq!(parse(&args(&["ask", "--session", "abc", "f.json"])), Ok(Command::Ask { source: "f.json".into(), session: Some("abc".into()) }));
        let never = |_: Command| -> Result<i32, String> { panic!("a wrong command line must not run anything") };
        for wrong in [&["ask"][..], &["ask", "--session", "abc"], &["ask", "f.json", "--session"], &["ask", "f", "--session", "../x"],
            &["ask", "a", "b"], &["ask", "--bogus"]] {
            assert!(matches!(outcome(&args(wrong), never), Err(Failure::Usage(_))), "{wrong:?}");
        }
    }
    #[test]
    fn ask_writes_one_set_under_the_state_root_and_prints_its_id() {
        let dir = rustam_testdir::TestDir::new("ctl-ask", "run");
        let state = dir.to_path_buf();
        let env = |session: Option<&'static str>| {
            let state = state.clone();
            move |key: &str| match key {
                "XDG_STATE_HOME" => Some(state.clone().into_os_string()),
                "RUSTAM_SESSION" => session.map(Into::into),
                "CLAUDE_CODE_SESSION_ID" => Some("conv-1".into()),
                _ => None,
            }
        };
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_millis(1_700_000_000_000);
        // An origin in the input is not taken: the command says where the set came from.
        let json = br#"{"title": "T", "questions": [{"short": "Which?", "options": ["a", "b"]}], "origin": {"session": "forged", "conversation": "x"}}"#;
        let mut out = Vec::new();
        assert_eq!(ask_command("-", None, &env(Some("sess1")), &mut &json[..], &mut out, now), Ok(0));
        assert_eq!(out, b"1700000000000-000\n");
        let root = state.join("rustam/ask");
        let (sets, log) = ask::read_sets(&root, "sess1");
        assert!(log.is_empty(), "{log:?}");
        assert_eq!(sets.len(), 1);
        assert_eq!((sets[0].id.as_str(), sets[0].title.as_deref(), sets[0].questions[0].options.len()), ("1700000000000-000", Some("T"), 2));
        assert_eq!(sets[0].origin, Some(report::Origin { session: "sess1".into(), conversation: Some("conv-1".into()), project: None, checked: false, rule: 0 }),
            "the caller's own session and conversation");
        let file = dir.join("set.json");
        std::fs::write(&file, json).unwrap();
        let mut out = Vec::new();
        assert_eq!(ask_command(file.to_str().unwrap(), Some("other".into()), &env(Some("sess1")), &mut &b""[..], &mut out, now), Ok(0));
        assert_eq!(ask::read_sets(&root, "other").0.len(), 1, "--session wins over RUSTAM_SESSION");
        assert_eq!(ask::read_sets(&root, "other").0[0].origin.as_ref().map(|o| (o.session.as_str(), o.conversation.clone())), Some(("other", None)),
            "another session's set is not of the caller's conversation");
        assert_eq!(ask_command("-", None, &env(None), &mut &json[..], &mut Vec::new(), now), Ok(exit::USAGE), "no session is a usage error");
        assert_eq!(ask_command("-", None, &env(Some("sess1")), &mut &br#"{"questions": []}"#[..], &mut Vec::new(), now),
            Err("ask: no questions: \"questions\" must list at least one".into()));
        assert_eq!(ask::read_sets(&root, "sess1").0.len(), 1, "nothing written for a wrong set");
    }
    #[test]
    fn parse_report() {
        assert_eq!(parse(&args(&["report", "r.json"])), Ok(Command::Report { source: "r.json".into(), session: None }));
        assert_eq!(parse(&args(&["report", "-", "--session", "abc"])), Ok(Command::Report { source: "-".into(), session: Some("abc".into()) }));
        assert_eq!(parse(&args(&["report", "--session", "abc", "r.json"])), Ok(Command::Report { source: "r.json".into(), session: Some("abc".into()) }));
        assert_eq!(parse(&args(&["report", "--session"])), Err("report: --session requires a session id".into()));
        assert_eq!(parse(&args(&["report", "a", "b"])), Err("invalid report argument: b".into()));
        let never = |_: Command| -> Result<i32, String> { panic!("a wrong command line must not run anything") };
        for wrong in [&["report"][..], &["report", "--session", "abc"], &["report", "f.json", "--session"], &["report", "f", "--session", "../x"],
            &["report", "a", "b"], &["report", "--bogus"]] {
            assert!(matches!(outcome(&args(wrong), never), Err(Failure::Usage(_))), "{wrong:?}");
        }
        assert!(help_text().contains("  report FILE|- [--session ID]   show the owner a report (JSON from FILE or stdin) in the window's Reports panel;\n"));
    }
    #[test]
    fn report_writes_one_report_under_the_state_root_and_prints_its_id() {
        let dir = rustam_testdir::TestDir::new("ctl-report", "run");
        let state = dir.to_path_buf();
        let env = |session: Option<&'static str>| {
            let state = state.clone();
            move |key: &str| match key {
                "XDG_STATE_HOME" => Some(state.clone().into_os_string()),
                "RUSTAM_SESSION" => session.map(Into::into),
                "CLAUDE_CODE_SESSION_ID" => Some("conv-1".into()),
                _ => None,
            }
        };
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_millis(1_700_000_000_000);
        let json = br#"{"title": "Night", "sections": [{"heading": "Done", "list": ["a", "b"]}], "origin": {"session": "forged", "conversation": "x"}}"#;
        let mut out = Vec::new();
        assert_eq!(report_command("-", None, &env(Some("sess1")), &mut &json[..], &mut out, now), Ok(0));
        assert_eq!(out, b"1700000000000-000\n");
        let root = state.join("rustam/report");
        let (reports, log) = report::read_reports(&root, "sess1");
        assert!(log.is_empty(), "{log:?}");
        assert_eq!(reports.len(), 1);
        assert_eq!((reports[0].id.as_str(), reports[0].input.title.as_str(), reports[0].input.sections[0].list.len(), reports[0].read),
            ("1700000000000-000", "Night", 2, false));
        assert_eq!(reports[0].input.origin, Some(report::Origin { session: "sess1".into(), conversation: Some("conv-1".into()), project: None, checked: false, rule: 0 }),
            "the file says which session and which Claude Code conversation wrote it, whatever the input said");
        let mut out = Vec::new();
        assert_eq!(report_command("-", None, &env(Some("sess1")), &mut &json[..], &mut out, now), Ok(0));
        assert_eq!(out, b"1700000000000-001\n");
        assert_eq!(report::read_reports(&root, "sess1").0.len(), 2, "the same title twice is two reports");
        let file = dir.join("report.json");
        std::fs::write(&file, json).unwrap();
        assert_eq!(report_command(file.to_str().unwrap(), Some("other".into()), &env(Some("sess1")), &mut &b""[..], &mut Vec::new(), now), Ok(0));
        assert_eq!(report::read_reports(&root, "other").0.len(), 1, "--session wins over RUSTAM_SESSION");
        assert_eq!(report::read_reports(&root, "other").0[0].input.origin.as_ref().map(|o| (o.session.as_str(), o.conversation.clone())), Some(("other", None)),
            "a report for another session does not carry the caller's conversation");
        assert_eq!(report::read_reports(&root, "sess1").0.len(), 2);
        assert_eq!(report_command("-", None, &env(None), &mut &json[..], &mut Vec::new(), now), Ok(exit::USAGE), "no session is a usage error");
        assert_eq!(report_command("-", None, &env(Some("sess1")), &mut &br#"{"title": "t", "sections": [{"heading": "h"}]}"#[..], &mut Vec::new(), now),
            Err("report: section 1: nothing in it".into()));
        assert_eq!(report::read_reports(&root, "sess1").0.len(), 2, "nothing written for a wrong report");
    }
    #[test]
    fn run_prints_the_session_id_on_stdout() {
        let mut out = Vec::new();
        print_id("abc123def456", &mut out).unwrap();
        assert_eq!(out, b"abc123def456\n");
    }
}
