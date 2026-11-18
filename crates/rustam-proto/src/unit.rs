use crate::{PROTO, names};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropValue {
    String(String),
    Bool(bool),
    Strings(Vec<String>),
    Micros(u64),
}

pub struct SessionUnit<'a> {
    pub id: &'a str,
    pub project_dir: &'a str,
    pub launch_name: &'a str,
    pub inherited_env: &'a [(String, String)],
    /// Executable path followed by its arguments.
    pub command: &'a [String],
}

pub fn session_properties(input: SessionUnit<'_>) -> Option<Vec<(String, PropValue)>> {
    let runtime_dir = names::runtime_directory(input.id)?;
    if input.command.is_empty() {
        return None;
    }
    let mut env: BTreeMap<String, String> = input
        .inherited_env
        .iter()
        .filter(|(key, _)| !key.starts_with("CLAUDE"))
        .cloned()
        .collect();
    for (key, value) in [
        (names::SESSION_ENV, input.id),
        (names::PROJECT_ENV, input.project_dir),
        (names::PROTO_ENV, "1"),
        ("TERM", "xterm-256color"),
        ("COLORTERM", "truecolor"),
        ("TERM_PROGRAM", "rustam"),
    ] {
        env.insert(key.into(), value.into());
    }
    env.insert(names::PROTO_ENV.into(), PROTO.to_string());
    let env = env
        .into_iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    use PropValue::{Bool, Micros, String as S, Strings};
    Some(vec![
        ("Type".into(), S("notify".into())),
        ("Delegate".into(), Bool(true)),
        ("DelegateSubgroup".into(), S("main".into())),
        ("OOMPolicy".into(), S("continue".into())),
        ("KillMode".into(), S("control-group".into())),
        ("TimeoutStopUSec".into(), Micros(5_000_000)),
        ("RuntimeDirectory".into(), Strings(vec![runtime_dir])),
        ("CollectMode".into(), S("inactive-or-failed".into())),
        ("Restart".into(), S("no".into())),
        ("WorkingDirectory".into(), S(input.project_dir.into())),
        ("Description".into(), S(input.launch_name.into())),
        ("Environment".into(), Strings(env)),
        ("ExecStart".into(), Strings(input.command.to_vec())),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn props_and_clean_environment() {
        let props = session_properties(SessionUnit {
            id: "abc123def456",
            project_dir: "/project",
            launch_name: "Work",
            inherited_env: &[
                ("CLAUDE_CODE_X".into(), "bad".into()),
                ("PATH".into(), "/bin".into()),
            ],
            command: &[
                "/usr/bin/rustam-session".into(),
                "--id".into(),
                "abc123def456".into(),
            ],
        })
        .unwrap();
        let get = |key| &props.iter().find(|(name, _)| name == key).unwrap().1;
        let PropValue::Strings(env) = get("Environment") else {
            panic!("Environment type")
        };
        assert!(!env.iter().any(|s| s.starts_with("CLAUDE")));
        assert!(env.contains(&"PATH=/bin".into()));
        assert!(env.contains(&"RUSTAM_PROTO=1".into()));
        assert_eq!(get("TimeoutStopUSec"), &PropValue::Micros(5_000_000));
    }
}
