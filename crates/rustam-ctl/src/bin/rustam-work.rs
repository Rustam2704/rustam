//! `rustam-work <command string>` — what Claude Code runs before each Bash command of a rustam session
//! (`CLAUDE_CODE_SHELL_PREFIX`). It puts itself into a transient scope of the session's work slice (`names::WORK_SLICE`,
//! which carries the one memory budget and the idle CPU class of all sessions' heavy work; the session's launch names it
//! in `RUSTAM_WORK_SLICE`), waits until systemd has moved it there, and then becomes
//! `/bin/bash -c <command string>`: the command and everything it starts is in the scope. The agent (Claude Code itself)
//! stays outside the slice and is never slowed.
//!
//! The scope is bound to the session's unit (`BindsTo=`): it ends with the session. When there is no session or no bus the
//! command runs all the same, outside the budget, with one line on stderr that says why.
//! For tests only: `RUSTAM_WORK_BIND` (the unit to bind to).
use rustam_proto::names;
use std::{os::unix::process::CommandExt, process::{Command, ExitCode}};
use zbus::{blocking::{Connection, Proxy}, zvariant::{OwnedObjectPath, Value}};

const BUS: &str = "org.freedesktop.systemd1";
const PATH: &str = "/org/freedesktop/systemd1";
const IFACE: &str = "org.freedesktop.systemd1.Manager";
const BIND_ENV: &str = "RUSTAM_WORK_BIND";
/// How long a stopped command may take before SIGKILL.
const STOP_TIMEOUT_USEC: u64 = 5_000_000;

/// What the scope of one command is made of.
#[derive(Debug, PartialEq, Eq)]
struct Plan { scope: String, slice: String, bind: String, description: String }

/// The scope of `command` run by process `pid`. `var` reads an environment variable. The error is why the command cannot
/// be put under the budget.
fn plan(command: &str, pid: u32, var: impl Fn(&str) -> Option<String>) -> Result<Plan, String> {
    let session = var(names::SESSION_ENV).filter(|id| !id.is_empty()).ok_or_else(|| format!("{} is not set", names::SESSION_ENV))?;
    let scope = names::work_scope(&session, pid).ok_or_else(|| format!("{} is not a session id: {session:?}", names::SESSION_ENV))?;
    let bind = match var(BIND_ENV).filter(|unit| !unit.is_empty()) {
        Some(unit) => unit,
        None => names::session_unit(&session).ok_or_else(|| format!("{} is not a session id: {session:?}", names::SESSION_ENV))?,
    };
    // The slice the session follows: a command put anywhere else is not the session's (it could not reach its socket).
    let slice = names::work_slice_of(var(names::WORK_SLICE_ENV));
    // The scope says what the command is, not Claude Code's wrapper around it (`names::shown_command`).
    Ok(Plan { scope, slice, bind, description: names::shown_command(command).chars().take(120).collect() })
}

/// The properties of `StartTransientUnit` for the scope that holds `pid`.
fn properties(plan: &Plan, pid: u32) -> Vec<(String, Value<'static>)> {
    vec![
        ("PIDs".into(), Value::new(vec![pid])),
        ("Slice".into(), Value::new(plan.slice.clone())),
        ("Description".into(), Value::new(plan.description.clone())),
        ("BindsTo".into(), Value::new(vec![plan.bind.clone()])),
        ("After".into(), Value::new(vec![plan.bind.clone()])),
        ("CollectMode".into(), Value::new("inactive-or-failed")),
        // A command that ignores SIGTERM is killed after 5 s, not 90: the session's own stop waits for its scopes (`After=`).
        ("TimeoutStopUSec".into(), Value::new(STOP_TIMEOUT_USEC)),
    ]
}

/// Ask systemd for the scope and wait for the job of that scope, and no other: it is done when this process is in it.
/// The manager's `JobRemoved` is subscribed to before the scope is asked for, so the job cannot finish unheard.
fn enter_scope(plan: &Plan, pid: u32) -> Result<(), String> {
    let connection = Connection::session().map_err(|e| format!("no session bus: {e}"))?;
    let manager = Proxy::new(&connection, BUS, PATH, IFACE).map_err(|e| e.to_string())?;
    manager.call::<_, _, ()>("Subscribe", &()).map_err(|e| format!("Subscribe: {e}"))?;
    let removed = manager.receive_signal("JobRemoved").map_err(|e| e.to_string())?;
    let none: Vec<(String, Vec<(String, Value<'_>)>)> = Vec::new();
    let job: OwnedObjectPath = manager.call("StartTransientUnit", &(plan.scope.as_str(), "fail", properties(plan, pid), none))
        .map_err(|e| format!("StartTransientUnit {}: {e}", plan.scope))?;
    for message in removed {
        let Ok((_, path, _, result)) = message.body().deserialize::<(u32, OwnedObjectPath, String, String)>() else { continue };
        if path != job { continue; }
        return if result == "done" { Ok(()) } else { Err(format!("the job of {} ended: {result}", plan.scope)) };
    }
    Err("the bus closed before the scope was started".into())
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let Some(command) = args.next() else {
        eprintln!("usage: rustam-work <shell command string> [name args...]");
        return ExitCode::from(2);
    };
    let rest: Vec<_> = args.collect();
    if rest.is_empty() && command == "--version" {
        println!("{}", rustam_proto::build::Build::own().line("rustam-work"));
        return ExitCode::SUCCESS;
    }
    let pid = std::process::id();
    let outcome = match command.to_str() {
        Some(text) => plan(text, pid, |name| std::env::var(name).ok()).and_then(|plan| enter_scope(&plan, pid)),
        None => Err("the command is not UTF-8".into()),
    };
    if let Err(why) = outcome { eprintln!("rustam-work: not under the memory budget: {why}"); }
    // Only on failure does `exec` come back.
    let error = Command::new("/bin/bash").arg("-c").arg(&command).args(&rest).exec();
    eprintln!("rustam-work: cannot run /bin/bash: {error}");
    ExitCode::from(127)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name| pairs.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_owned())
    }
    #[test]
    fn a_command_gets_a_scope_of_its_session_in_the_work_slice_bound_to_the_sessions_unit() {
        let plan = plan("cargo build", 4242, env(&[("RUSTAM_SESSION", "abc123def456"), ("RUSTAM_WORK_SLICE", "rustamwork.slice")])).unwrap();
        assert_eq!(plan, Plan { scope: "rustam-w-abc123def456-4242.scope".into(), slice: "rustamwork.slice".into(),
            bind: "rustam-s-abc123def456.service".into(), description: "cargo build".into() });
        // A session started before the slice moved names none: its commands stay where that session looks for them.
        let unnamed = super::plan("cargo build", 4242, env(&[("RUSTAM_SESSION", "abc123def456")])).unwrap();
        assert_eq!(unnamed.slice, "app-rustam-work.slice");
        assert_eq!(super::plan("x", 1, env(&[("RUSTAM_SESSION", "abc123def456"), ("RUSTAM_WORK_SLICE", "")])).unwrap().slice, "app-rustam-work.slice");
        let props = properties(&plan, 4242);
        let names: Vec<&str> = props.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["PIDs", "Slice", "Description", "BindsTo", "After", "CollectMode", "TimeoutStopUSec"]);
        let signature = |name: &str| props.iter().find(|(key, _)| key == name).unwrap().1.value_signature().to_string();
        assert_eq!((signature("PIDs").as_str(), signature("BindsTo").as_str(), signature("Slice").as_str(), signature("TimeoutStopUSec").as_str()), ("au", "as", "s", "t"));
        let wrapped = super::plan("source /s.sh 2>/dev/null || true && eval 'cargo test -p x' < /dev/null && pwd -P >| /tmp/c", 1, env(&[("RUSTAM_SESSION", "abc123def456")])).unwrap();
        assert_eq!(wrapped.description, "cargo test -p x", "the description is the command, not Claude Code's wrapper");
    }
    #[test]
    fn the_description_is_the_first_120_characters_and_the_test_overrides_win() {
        let long = "é".repeat(200);
        let plan = plan(&long, 1, env(&[("RUSTAM_SESSION", "test"), ("RUSTAM_WORK_SLICE", "pmem-x.slice"), ("RUSTAM_WORK_BIND", "pmem-x-sess.service")])).unwrap();
        assert_eq!(plan.description.chars().count(), 120);
        assert_eq!((plan.scope.as_str(), plan.slice.as_str(), plan.bind.as_str()), ("rustam-w-test-1.scope", "pmem-x.slice", "pmem-x-sess.service"));
    }
    #[test]
    fn no_session_means_no_scope_and_says_why() {
        assert!(plan("x", 1, env(&[])).unwrap_err().contains("RUSTAM_SESSION is not set"));
        assert!(plan("x", 1, env(&[("RUSTAM_SESSION", "")])).unwrap_err().contains("is not set"));
        // Without a test override of the bind, the session must be a real id: the unit to bind to is made from it.
        assert!(plan("x", 1, env(&[("RUSTAM_SESSION", "test")])).unwrap_err().contains("not a session id"));
        assert!(plan("x", 1, env(&[("RUSTAM_SESSION", "A B")])).unwrap_err().contains("not a session id"));
    }
}
