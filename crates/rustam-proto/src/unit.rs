use crate::{PROTO, names};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropValue {
    String(String),
    Bool(bool),
    Strings(Vec<String>),
    Micros(u64),
    /// A size in bytes (D-Bus `t`); `u64::MAX` is "infinity".
    Bytes(u64),
}

const MIB: u64 = 1 << 20;

/// The memory limits of the sessions, in bytes: what one session may use before it is throttled (`MemoryHigh`) and may
/// push to swap (`MemorySwapMax`), and what all sessions together may (`app-rustam.slice`). Throttling, not killing: only
/// the slice has a `MemoryMax`, as the last wall.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryLimits { pub session_high: u64, pub session_swap: u64, pub all_high: u64, pub all_max: u64, pub all_swap: u64 }
impl MemoryLimits {
    /// 50 % of the RAM and 25 % of the swap for one session; 80 % of the RAM, 90 % of the RAM and 60 % of the swap for
    /// all of them. Each is rounded down to 1 MiB; no swap is a swap limit of 0.
    pub fn for_machine(ram: u64, swap: u64) -> Self {
        let part = |total: u64, percent: u64| (total / 100 * percent + total % 100 * percent / 100) / MIB * MIB;
        Self { session_high: part(ram, 50), session_swap: part(swap, 25), all_high: part(ram, 80), all_max: part(ram, 90), all_swap: part(swap, 60) }
    }
    /// `MemTotal` and `SwapTotal` of the text of `/proc/meminfo` (kB), as bytes.
    pub fn parse_meminfo(text: &str) -> Option<(u64, u64)> {
        let field = |name: &str| text.lines().find_map(|line| {
            let kb = line.strip_prefix(name)?.strip_prefix(':')?.trim().strip_suffix("kB")?.trim();
            kb.parse::<u64>().ok()?.checked_mul(1024)
        });
        Some((field("MemTotal")?, field("SwapTotal")?))
    }
    /// The limits of this machine (`/proc/meminfo`). An unreadable file gives no limits at all (infinity), never a guess.
    pub fn from_meminfo() -> Self {
        std::fs::read_to_string("/proc/meminfo").ok().and_then(|text| Self::parse_meminfo(&text))
            .map_or(Self { session_high: u64::MAX, session_swap: u64::MAX, all_high: u64::MAX, all_max: u64::MAX, all_swap: u64::MAX },
                |(ram, swap)| Self::for_machine(ram, swap))
    }
}

/// The cgroup directory of the unit `unit` that the process whose `/proc/<pid>/cgroup` text is `proc_cgroup_text` is in:
/// `/sys/fs/cgroup/<path up to and including the unit>`. The unit must be a component of the `0::` line, with at most
/// its subgroups (`main`, `job`, deeper) after it; any other process (a pid that was reused) gives `None`.
pub fn cgroup_of_unit(proc_cgroup_text: &str, unit: &str) -> Option<PathBuf> {
    let line = proc_cgroup_text.lines().find_map(|line| line.strip_prefix("0::"))?;
    let rest = line.strip_prefix('/')?;
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.iter().any(|part| part.is_empty() || *part == "." || *part == "..") { return None; }
    let at = parts.iter().position(|part| *part == unit)?;
    Some(parts[..=at].iter().fold(PathBuf::from("/sys/fs/cgroup"), |path, part| path.join(part)))
}

pub struct SessionUnit<'a> {
    pub id: &'a str,
    pub project_dir: &'a str,
    pub launch_name: &'a str,
    pub inherited_env: &'a [(String, String)],
    /// Executable path followed by its arguments.
    pub command: &'a [String],
    pub memory: &'a MemoryLimits,
}

pub fn session_properties(input: SessionUnit<'_>) -> Option<Vec<(String, PropValue)>> {
    let runtime_dir = names::runtime_directory(input.id)?;
    if input.command.is_empty() {
        return None;
    }
    // `inherited_env` comes cleaned of the caller's own variables (`names::claude_env`, `names::unit_only_env`) by the
    // one place that reads the caller's environment (`rustam-client` `launch::unit_env`).
    let mut env: BTreeMap<String, String> = input.inherited_env.iter().cloned().collect();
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
    use PropValue::{Bool, Bytes, Micros, String as S, Strings};
    Some(vec![
        ("Type".into(), S("notify".into())),
        ("Slice".into(), S(names::SESSIONS_SLICE.into())),
        ("MemoryAccounting".into(), Bool(true)),
        ("MemoryHigh".into(), Bytes(input.memory.session_high)),
        ("MemorySwapMax".into(), Bytes(input.memory.session_swap)),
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
            inherited_env: &[("PATH".into(), "/bin".into())],
            command: &[
                "/usr/bin/rustam-session".into(),
                "--id".into(),
                "abc123def456".into(),
            ],
            memory: &MemoryLimits::for_machine(16 << 30, 8 << 30),
        })
        .unwrap();
        let get = |key| &props.iter().find(|(name, _)| name == key).unwrap().1;
        let PropValue::Strings(env) = get("Environment") else {
            panic!("Environment type")
        };
        assert!(env.contains(&"PATH=/bin".into()));
        assert!(env.contains(&"RUSTAM_PROTO=1".into()));
        assert_eq!(get("TimeoutStopUSec"), &PropValue::Micros(5_000_000));
        assert_eq!(get("Slice"), &PropValue::String("app-rustam.slice".into()));
        assert_eq!(get("MemoryAccounting"), &PropValue::Bool(true));
        assert_eq!(get("MemoryHigh"), &PropValue::Bytes(8 << 30));
        assert_eq!(get("MemorySwapMax"), &PropValue::Bytes(2 << 30));
        assert!(props.iter().all(|(name, _)| name != "MemoryMax"), "a session is throttled, not killed");
    }
    #[test]
    fn limits_of_a_machine() {
        let gib = 1u64 << 30;
        let limits = MemoryLimits::for_machine(16 * gib, 8 * gib);
        assert_eq!(limits, MemoryLimits { session_high: 8 * gib, session_swap: 2 * gib, all_high: 13_107 * MIB, all_max: 14_745 * MIB, all_swap: 4_915 * MIB });
        // Rounded down to 1 MiB, never up.
        let odd = MemoryLimits::for_machine(16_000_000_001, 0);
        assert_eq!(odd.session_high, 7_629 * MIB);
        assert_eq!((odd.session_swap, odd.all_swap), (0, 0));
    }
    #[test]
    fn meminfo_text() {
        let text = "MemTotal:       16384000 kB\nMemFree:         1000 kB\nSwapTotal:       8192000 kB\n";
        assert_eq!(MemoryLimits::parse_meminfo(text), Some((16_384_000 * 1024, 8_192_000 * 1024)));
        assert_eq!(MemoryLimits::parse_meminfo("MemTotal: 1 kB\n"), None);
        assert_eq!(MemoryLimits::parse_meminfo("MemTotal: x kB\nSwapTotal: 0 kB\n"), None);
    }
    #[test]
    fn the_cgroup_of_a_unit_and_the_pid_reuse_guard() {
        let unit = "rustam-s-abc123def456.service";
        let base = "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/app.slice/app-rustam.slice/rustam-s-abc123def456.service";
        let at = |tail: &str| format!("0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-rustam.slice/{unit}{tail}\n");
        for tail in ["", "/job", "/main", "/job/deeper/er"] {
            assert_eq!(cgroup_of_unit(&at(tail), unit), Some(PathBuf::from(base)), "{tail:?}");
        }
        assert_eq!(cgroup_of_unit("0::/user.slice/other.service/job\n", unit), None);
        assert_eq!(cgroup_of_unit("0::/\n", unit), None);
        assert_eq!(cgroup_of_unit("1:name=x:/a\n", unit), None);
        assert_eq!(cgroup_of_unit(&format!("0::/a/../{unit}\n"), unit), None);
        assert_eq!(cgroup_of_unit(&format!("0::/a/{unit}x/job\n"), unit), None);
    }
}
