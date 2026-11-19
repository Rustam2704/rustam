mod event;
mod filter;
mod session;
mod systemd;

use rustam_proto::{ProgramState, names};
use rustam_client::{launch::SessionRequest, plugin};
use std::{env, path::PathBuf};
#[cfg(test)]
use rustam_proto::unit::PropValue;
use rustam_client::launch::is_claude;
#[cfg(test)]
use rustam_client::launch::add_environment;
#[cfg(test)]
use std::{fs::File, io::Read};

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Run { name: Option<String>, project: Option<String>, detach: bool, nested: bool, plugin_dirs: Vec<PathBuf>, program: Vec<String> },
    Attach { id: String, options: session::AttachOptions },
    Ls { json: bool },
    End { id: String, all: bool },
    Paste { id: String, text: String },
    PluginDir,
    Help,
}

fn parse(args: &[String]) -> Result<Command, String> {
    let Some((command, rest)) = args.split_first() else { return Ok(Command::Help) };
    if matches!(command.as_str(), "--help" | "-h" | "help") { return Ok(Command::Help) }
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
        "plugin-dir" if rest.is_empty() => Ok(Command::PluginDir),
        _ => Err(format!("invalid {command} command or arguments")),
    }
}

fn help() {
    println!("rustam-ctl — manage Rustam sessions\n\nCommands:\n  run [--name NAME] [--project DIR] [--detach] [--nested] [--plugin-dir DIR]... -- PROGRAM [ARGS...]\n  attach [--resize] [--no-take] [--nested] ID   (--resize: join as the view from a terminal of another size;\n                                                 --no-take: exit with code 4 if the view is taken;\n                                                 --nested: allow inside a rustam session)\n  ls [--json]\n  end ID [--all]\n  paste ID TEXT   put TEXT into Claude Code's input box of the session (refused when the box is not on screen)\n  plugin-dir   create the Claude Code plugin and print its directory\n  event NAME   hook handler of the plugin (reads the event JSON on stdin)\n");
}

#[cfg(test)]
fn random_id() -> Result<String, String> {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut file = File::open("/dev/urandom").map_err(|e| e.to_string())?;
    let mut id = String::with_capacity(12);
    while id.len() < 12 {
        let mut byte = [0];
        file.read_exact(&mut byte).map_err(|e| e.to_string())?;
        if byte[0] < 252 { id.push(ALPHABET[(byte[0] % 36) as usize] as char) }
    }
    Ok(id)
}

fn state_words(state: &ProgramState) -> String {
    match state {
        ProgramState::Running => "работает".into(),
        ProgramState::CloseRequested => "просили закрыться".into(),
        ProgramState::Exited { code: Some(code), .. } => format!("завершилась с кодом {code}"),
        ProgramState::Exited { code: None, signal: Some(signal) } => format!("завершилась от сигнала {signal}"),
        ProgramState::Exited { .. } => "завершилась".into(),
        ProgramState::Leftover => "остались процессы".into(),
    }
}

fn run(name: Option<String>, project: Option<String>, detach: bool, nested: bool, extra_plugin_dirs: Vec<PathBuf>, program: Vec<String>) -> Result<i32, String> {
    if let Some(text) = session::nested_refusal("run", env::var("RUSTAM_SESSION").ok().as_deref(), nested, detach) { return session::say(2, &text) }
    if !detach && !session::have_terminal() { return session::say(2, session::NEED_TERMINAL) }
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
        colors: Default::default(), plugin_dirs: extra_plugin_dirs, resume: None, fork: false, prompt: None, fullscreen: false, claude }).map_err(|e| e.to_string())?;
    eprintln!("{id}");
    if detach { Ok(0) } else { session::attach(&id, &session::AttachOptions { resize: true, no_take: false, nested }) }
}

fn execute(command: Command) -> Result<i32, String> {
    match command {
        Command::Help => { help(); Ok(0) }
        Command::Run { name, project, detach, nested, plugin_dirs, program } => run(name, project, detach, nested, plugin_dirs, program),
        Command::Attach { id, options } => session::attach(&id, &options),
        Command::Ls { json } => systemd::list_sessions(json),
        Command::End { id, all } => session::end(&id, all),
        Command::Paste { id, text } => session::paste(&id, &text),
        Command::PluginDir => { println!("{}", plugin::plugin_dir()?.display()); Ok(0) }
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    // A hook handler never fails, whatever it was given: Claude Code would report a failed hook.
    if args.first().map(String::as_str) == Some("event") {
        event::run(args.get(1).map(String::as_str).unwrap_or(""));
        return;
    }
    let result = parse(&args).and_then(execute);
    match result {
        Ok(code) => std::process::exit(code),
        Err(e) => { eprintln!("rustam-ctl: {e}"); std::process::exit(1) }
    }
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
        assert_eq!(parse(&args(&["paste", "abc123def456", "see /tmp/p"])), Ok(Command::Paste { id: "abc123def456".into(), text: "see /tmp/p".into() }));
        assert!(parse(&args(&["paste", "abc123def456"])).is_err());
        assert!(parse(&args(&["paste", "abc123def456", ""])).is_err());
        assert!(parse(&args(&["paste", "bad id", "x"])).is_err());
        assert_eq!(
            parse(&args(&["run", "--plugin-dir", "/a", "--plugin-dir", "/b", "--", "claude"])),
            Ok(Command::Run { name: None, project: None, detach: false, nested: false, plugin_dirs: vec!["/a".into(), "/b".into()], program: vec!["claude".into()] })
        );
        assert_eq!(parse(&args(&["--help"])), Ok(Command::Help));
    }
    #[test]
    fn ids_and_program_name() {
        for _ in 0..20 { assert!(names::valid_id(&random_id().unwrap())); }
        assert!(is_claude("/usr/bin/claude"));
        assert!(is_claude("claude"));
        assert!(!is_claude("claude-code"));
    }
    #[test]
    fn extra_environment_survives_claude_cleanup() {
        let mut properties = vec![("Environment".into(), PropValue::Strings(vec!["PATH=/bin".into(), "RUSTAM_PROTO=1".into()]))];
        add_environment(&mut properties, &[("CLAUDE_CODE_ENTRYPOINT".into(), "rustam".into()), ("PATH".into(), "/usr/bin".into())]).unwrap();
        assert_eq!(properties[0].1, PropValue::Strings(vec!["RUSTAM_PROTO=1".into(), "CLAUDE_CODE_ENTRYPOINT=rustam".into(), "PATH=/usr/bin".into()]));
    }
    #[test]
    fn states() {
        assert_eq!(state_words(&ProgramState::Running), "работает");
        assert_eq!(state_words(&ProgramState::CloseRequested), "просили закрыться");
        assert_eq!(state_words(&ProgramState::Exited { code: Some(2), signal: None }), "завершилась с кодом 2");
        assert_eq!(state_words(&ProgramState::Exited { code: None, signal: Some(9) }), "завершилась от сигнала 9");
        assert_eq!(state_words(&ProgramState::Exited { code: None, signal: None }), "завершилась");
        assert_eq!(state_words(&ProgramState::Leftover), "остались процессы");
    }
}
