use std::path::{Path, PathBuf};

/// The slice every session unit lives in (`Slice=` of its properties); systemd nests it under `app.slice` by its name.
pub const SESSIONS_SLICE: &str = "app-rustam.slice";
/// The slice of ALL heavy work of all sessions (the commands of Claude Code sessions, whole Codex/shell sessions): it carries
/// the one memory budget of rustam (`MemoryHigh`, swap, the fence `MemoryMax`) and the CPU class of that work
/// (`CPUWeight=idle`: the desktop goes first). Its name has no dash, so systemd puts it right under the user manager, a
/// sibling of `app.slice`, `session.slice` and `background.slice`: a CPU class counts only among siblings, and a slice
/// nested in `app-rustam.slice` yielded to nothing of the desktop (measured 27.11, setup P322).
pub const WORK_SLICE: &str = "rustamwork.slice";
/// The work slice of a session whose launch named none: one started by a build from before 27.11.2026. It lives on while
/// such a session does; nothing new is put there.
pub const WORK_SLICE_UNNAMED: &str = "app-rustam-work.slice";
/// By this variable a launch tells its session where its heavy work goes (`unit::session_properties`). The session
/// follows the scopes of that slice (`rustam-session` `cgroup::Job`) and its program inherits the variable, so
/// `rustam-work` puts each command where the session looks for it — whatever build either of them is.
pub const WORK_SLICE_ENV: &str = "RUSTAM_WORK_SLICE";
/// The work slice of a session, from what its environment says in [`WORK_SLICE_ENV`] (`None`, empty: not said).
pub fn work_slice_of(said: Option<String>) -> String { said.filter(|slice| !slice.is_empty()).unwrap_or_else(|| WORK_SLICE_UNNAMED.into()) }
/// The prefix of a heavy command's scope: `rustam-w-<session id>-<pid>.scope`.
pub const WORK_SCOPE_PREFIX: &str = "rustam-w-";
/// What Claude Code runs before each Bash command (`CLAUDE_CODE_SHELL_PREFIX`).
pub const SHELL_PREFIX_ENV: &str = "CLAUDE_CODE_SHELL_PREFIX";
pub const SESSION_UNIT_GLOB: &str = "rustam-s-*.service";
pub const CLAUDE_DAEMON_UNIT: &str = "rustam-claude-daemon.service";
/// The unit of Codex's app server (`codex app-server daemon start`), one per user, shared by all Codex sessions.
pub const CODEX_DAEMON_UNIT: &str = "rustam-codex-daemon.service";
pub const SESSION_ENV: &str = "RUSTAM_SESSION";
pub const PROJECT_ENV: &str = "RUSTAM_PROJECT";
pub const PROTO_ENV: &str = "RUSTAM_PROTO";

/// The variables systemd gives one unit about itself (its runtime directory, its notify socket, its invocation, the
/// stream of its stdout …). They are true only for that unit's own process. Two owners keep them from travelling:
/// a launch does not put them into a new session's `Environment=` (an inherited `RUNTIME_DIRECTORY` took the place of
/// the new unit's own, and the new session tried to bind the socket of the session it was started from), and the
/// session process takes them out of its program's environment (the program is not the unit's main process).
pub const UNIT_ONLY_ENV: [&str; 18] = [
    "RUNTIME_DIRECTORY", "STATE_DIRECTORY", "CACHE_DIRECTORY", "LOGS_DIRECTORY", "CONFIGURATION_DIRECTORY",
    "CREDENTIALS_DIRECTORY", "NOTIFY_SOCKET", "INVOCATION_ID", "SYSTEMD_EXEC_PID", "MAINPID", "JOURNAL_STREAM",
    "LISTEN_PID", "LISTEN_FDS", "LISTEN_FDNAMES", "WATCHDOG_PID", "WATCHDOG_USEC", "MEMORY_PRESSURE_WATCH",
    "MEMORY_PRESSURE_WRITE",
];
/// Whether a variable is one of [`UNIT_ONLY_ENV`].
pub fn unit_only_env(name: &std::ffi::OsStr) -> bool { UNIT_ONLY_ENV.iter().any(|own| name == std::ffi::OsStr::new(own)) }
/// The variables of a running Claude Code (`CLAUDECODE`, `CLAUDE_CODE_CHILD_SESSION`, `CLAUDE_CODE_SESSION_ID` … — every
/// name that begins with `CLAUDE`). A program started from inside one inherits them; passed on to a new session, its
/// claude takes itself for a child of that one and writes no session file and no transcript. A launch drops them from
/// what it inherits (`rustam-client` `launch::unit_env`); what a launch sets for its own claude is added after that.
pub fn claude_env(name: &std::ffi::OsStr) -> bool { std::os::unix::ffi::OsStrExt::as_bytes(name).starts_with(b"CLAUDE") }

pub fn valid_id(id: &str) -> bool {
    id.len() == 12
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

pub fn session_unit(id: &str) -> Option<String> {
    valid_id(id).then(|| format!("rustam-s-{id}.service"))
}

pub fn id_from_session_unit(name: &str) -> Option<&str> {
    let id = name.strip_prefix("rustam-s-")?.strip_suffix(".service")?;
    valid_id(id).then_some(id)
}

/// A label of a session in a scope's name: lowercase letters and digits, at most 32 (a session's own id is 12; tests use
/// shorter ones). The name must stay one unit-name word, with no `-` of its own.
fn work_label(id: &str) -> bool { (1..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()) }
/// The scope of one heavy command of session `id` run by process `pid` (`rustam-work`).
pub fn work_scope(id: &str, pid: u32) -> Option<String> {
    work_label(id).then(|| format!("{WORK_SCOPE_PREFIX}{id}-{pid}.scope"))
}

/// The session a unit of the work slice belongs to: a command's scope `rustam-w-<id>-<pid>.scope` or a whole session's
/// unit `rustam-s-<id>.service`.
pub fn session_of_work_unit(name: &str) -> Option<&str> {
    if let Some(id) = id_from_session_unit(name) { return Some(id); }
    let rest = name.strip_prefix(WORK_SCOPE_PREFIX)?.strip_suffix(".scope")?;
    let (id, pid) = rest.split_once('-')?;
    (work_label(id) && !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}

pub fn runtime_directory(id: &str) -> Option<String> {
    valid_id(id).then(|| format!("rustam/s/{id}"))
}

/// The file in the session's runtime directory that carries the program's environment variables a unit cannot hold
/// (`--env-file`): one [`env_hex_arg`] line per variable. Written by the windows of older builds; a session still reads it.
pub const ENV_FILE: &str = "env";
/// The credential of a session's unit (`SetCredential=`) that carries the program's environment variables `Environment=`
/// cannot hold (`--env-credential`): one [`env_hex_arg`] line per variable. It travels inside the call that starts the
/// unit, so the unit owns it from its first instant: systemd shows it to the session in `$CREDENTIALS_DIRECTORY` and
/// removes it when the unit stops. No file of the window exists that a launch cut short could leave behind.
pub const ENV_CREDENTIAL: &str = "rustam-env";

pub fn socket_path(runtime_dir: &Path, id: &str) -> Option<PathBuf> {
    Some(runtime_dir.join(runtime_directory(id)?).join("sock"))
}

/// The session's `--env-hex` value for one environment variable: `hex(name)=hex(value)`, lowercase. Carries a variable
/// whose name or value is not UTF-8 through a unit's command line, which D-Bus allows to hold only UTF-8 strings.
pub fn env_hex_arg(name: &std::ffi::OsStr, value: &std::ffi::OsStr) -> String {
    use std::os::unix::ffi::OsStrExt;
    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
    format!("{}={}", hex(name.as_bytes()), hex(value.as_bytes()))
}

/// The variable an `--env-hex` value stands for (the inverse of [`env_hex_arg`]). The name must not be empty and, as
/// in any environment, must not contain `=` or NUL; the value must not contain NUL.
pub fn parse_env_hex(arg: &str) -> Result<(std::ffi::OsString, std::ffi::OsString), String> {
    use std::os::unix::ffi::OsStringExt;
    fn unhex(text: &str, what: &str) -> Result<Vec<u8>, String> {
        if !text.len().is_multiple_of(2) || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("invalid hex in the {what} of --env-hex: {text:?}"));
        }
        Ok((0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap_or(0)).collect())
    }
    let (name, value) = arg.split_once('=').ok_or_else(|| format!("--env-hex {arg:?} is not hex(name)=hex(value)"))?;
    let name = unhex(name, "name")?;
    let value = unhex(value, "value")?;
    if name.is_empty() {
        return Err(format!("--env-hex {arg:?} has an empty name"));
    }
    if name.iter().any(|&b| b == b'=' || b == 0) || value.contains(&0) {
        return Err(format!("--env-hex {arg:?} has a name with '=' or a NUL byte"));
    }
    Ok((std::ffi::OsString::from_vec(name), std::ffi::OsString::from_vec(value)))
}

/// The command a Claude Code Bash call runs, out of the string Claude Code hands its shell prefix (`rustam-work`): it wraps
/// the command as `source <snapshot> … && eval '<command>' < /dev/null && pwd -P >| <file>` (Claude Code 2.1.322, seen
/// live 26.11), so the shell word after the first ` && eval ` is the command. A string of any other form (a hook, the
/// status line, a later Claude Code) is shown as it is.
pub fn shown_command(text: &str) -> String {
    let Some(at) = text.find(" && eval ") else { return text.to_owned() };
    let mut chars = text[at + " && eval ".len()..].chars().peekable();
    let mut word = String::new();
    while let Some(c) = chars.next() {
        match c {
            '\'' => word.extend(chars.by_ref().take_while(|&c| c != '\'')),
            '"' => while let Some(c) = chars.next() {
                match c {
                    '"' => break,
                    '\\' if matches!(chars.peek(), Some('"' | '\\' | '$' | '`')) => word.extend(chars.next()),
                    c => word.push(c),
                }
            },
            '\\' => word.extend(chars.next()),
            c if c.is_whitespace() => break,
            c => word.push(c),
        }
    }
    if word.is_empty() { text.to_owned() } else { word }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_command_inside_claude_codes_wrapper_is_shown() {
        // The exact string Claude Code 2.1.322 gave its prefix for `echo "it's" 'a b' | tr a-z A-Z && printf '%s\n' $HOME`.
        let given = r#"source /h/.claude/shell-snapshots/snapshot-bash-1-x.sh 2>/dev/null || true && { shopt -u extglob || setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_EQUALS; } >/dev/null 2>&1 || true && { \builtin unalias -- 'which'; \builtin unset -f -- 'which'; } >/dev/null 2>&1 || true && eval 'echo "it'"'"'s" '"'"'a b'"'"' | tr a-z A-Z && printf '"'"'%s\n'"'"' $HOME' < /dev/null && pwd -P >| /tmp/claude-21c0-cwd"#;
        assert_eq!(shown_command(given), r#"echo "it's" 'a b' | tr a-z A-Z && printf '%s\n' $HOME"#);
        assert_eq!(shown_command("x && eval 'cargo build' < /dev/null"), "cargo build");
        assert_eq!(shown_command(r#"x && eval "a \"b\" \q" y"#), r#"a "b" \q"#);
        // Anything else is itself: a hook, the status line, an empty eval.
        assert_eq!(shown_command("/home/u/.claude/statusline.sh"), "/home/u/.claude/statusline.sh");
        assert_eq!(shown_command("a && eval  b"), "a && eval  b");
    }
    use super::*;
    #[test]
    fn env_hex_round_trips_bytes_that_are_not_utf8() {
        use std::os::unix::ffi::OsStrExt;
        let (name, value) = (std::ffi::OsStr::from_bytes(b"A\xffB"), std::ffi::OsStr::from_bytes(b"\x80v=1\n"));
        let arg = env_hex_arg(name, value);
        assert_eq!(arg, "41ff42=80763d310a");
        assert_eq!(parse_env_hex(&arg).unwrap(), (name.to_owned(), value.to_owned()));
        assert_eq!(parse_env_hex("41=").unwrap(), ("A".into(), "".into()));
        for bad in ["", "41", "=41", "4g=41", "41=4", "41=0g", "3d=41", "00=41", "41=00"] {
            assert!(parse_env_hex(bad).is_err(), "{bad:?} was accepted");
        }
    }
    /// A session is told its work slice by its launch; one that was told nothing was started before the slice moved, and
    /// its commands must stay where that session looks for them.
    #[test]
    fn a_session_told_no_work_slice_keeps_the_one_of_the_builds_before() {
        assert_eq!(work_slice_of(Some(WORK_SLICE.into())), "rustamwork.slice");
        assert_eq!(work_slice_of(Some("pmem-x.slice".into())), "pmem-x.slice");
        assert_eq!(work_slice_of(None), "app-rustam-work.slice");
        assert_eq!(work_slice_of(Some(String::new())), "app-rustam-work.slice");
        assert_ne!(WORK_SLICE, WORK_SLICE_UNNAMED);
    }
    #[test]
    fn work_scopes_name_their_session() {
        let id = "abc123def456";
        let scope = work_scope(id, 4242).unwrap();
        assert_eq!(scope, "rustam-w-abc123def456-4242.scope");
        assert_eq!(session_of_work_unit(&scope), Some(id));
        assert_eq!(session_of_work_unit(&session_unit(id).unwrap()), Some(id));
        for bad in ["rustam-w-abc123def456-.scope", "rustam-w-abc123def456-x1.scope", "rustam-w-BAD-1.scope", "rustam-w-abc123def456-1.service", "other.scope"] {
            assert_eq!(session_of_work_unit(bad), None, "{bad}");
        }
        assert_eq!(work_scope("BAD", 1), None);
        assert_eq!(work_scope("a-b", 1), None);
        assert_eq!(work_scope("test", 5).as_deref(), Some("rustam-w-test-5.scope"));
        assert_eq!(session_of_work_unit("rustam-w-test-5.scope"), Some("test"));
    }
    #[test]
    fn unit_and_socket() {
        let id = "abc123def456";
        assert_eq!(id_from_session_unit(&session_unit(id).unwrap()), Some(id));
        assert_eq!(session_unit("bad"), None);
        assert_eq!(id_from_session_unit("rustam-s-ABC123def456.service"), None);
        assert_eq!(
            socket_path(Path::new("/run/user/1000"), id).unwrap(),
            PathBuf::from("/run/user/1000/rustam/s/abc123def456/sock")
        );
    }
}
