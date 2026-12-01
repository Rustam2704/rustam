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
    /// A CPU weight (D-Bus `t`): 1–10000, or [`CPU_WEIGHT_IDLE`].
    Weight(u64),
}
/// `CPUWeight=idle` as systemd takes it over the bus: the unit's cgroup gets `cpu.idle = 1`, and its processes run only
/// when no sibling cgroup wants the CPU (taken so by systemd 262, 27.11).
pub const CPU_WEIGHT_IDLE: u64 = 0;

const MIB: u64 = 1 << 20;

/// The memory limits of the sessions, in bytes: what one session's program group (`job/`) may use before it is throttled
/// (`memory.high`) and may push to swap (`memory.swap.max`), and what all sessions together may (`names::WORK_SLICE`).
/// Throttling, not killing: only the slice has a `MemoryMax`, as the last wall.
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
    /// The limits of the work slice with the owner's budget `all_gb` for all sessions (the setting
    /// `sessions_memory_gb`; zero or less: the machine's own; at least `MIN_BUDGET_GB`, at most the fence). The fence
    /// (`all_max`, 90% of the RAM) is never lifted: a budget above it is taken as the fence. The swap cap stays the
    /// machine's. One rule for every one that starts sessions: the window and `rustam-ctl run`.
    pub fn over(self, all_gb: f64) -> Self {
        const GIB: u64 = 1 << 30;
        let bytes = |gb: f64| ((gb.max(MIN_BUDGET_GB) * GIB as f64) as u64) / MIB * MIB;
        let all_high = if all_gb.is_finite() && all_gb > 0.0 { bytes(all_gb).min(self.all_max) } else { self.all_high };
        Self { all_high, ..self }
    }
}
/// The smallest budget for all sessions, in GB (`MemoryLimits::over`).
pub const MIN_BUDGET_GB: f64 = 1.0;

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
    /// The whole session is heavy work (Codex, a shell): its unit lives in the work slice, under the memory budget.
    /// A Claude Code session is not: it stays in the sessions slice, and only its commands are heavy (`rustam-work`).
    pub heavy: bool,
    /// The manager knows `DelegateSubgroup=` (systemd 254 and later; see [`supports_delegate_subgroup`]). An older one
    /// refuses the whole unit for an unknown property, so there it is not sent and the session makes its `main/` itself.
    pub delegate_subgroup: bool,
}

/// The first systemd that has `DelegateSubgroup=`.
const DELEGATE_SUBGROUP_SINCE: u64 = 254;

/// Whether a manager of this `Version` string (`"257.5-1-arch"`, `"252.30-1~deb12u2"`, `"249"`) takes `DelegateSubgroup=`.
/// A version that cannot be read is taken to be a new one: that is what was always sent.
pub fn supports_delegate_subgroup(version: &str) -> bool {
    let digits: String = version.trim().trim_start_matches('v').chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<u64>().map_or(true, |major| major >= DELEGATE_SUBGROUP_SINCE)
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
        (names::WORK_SLICE_ENV, names::WORK_SLICE),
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
    let mut properties = vec![
        ("Type".into(), S("notify".into())),
        ("Slice".into(), S(if input.heavy { names::WORK_SLICE } else { names::SESSIONS_SLICE }.into())),
        ("MemoryAccounting".into(), Bool(true)),
        ("Delegate".into(), Bool(true)),
    ];
    if input.delegate_subgroup { properties.push(("DelegateSubgroup".into(), S("main".into()))); }
    properties.extend([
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
    ]);
    Some(properties)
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
            heavy: false,
            delegate_subgroup: true,
        })
        .unwrap();
        let get = |key| &props.iter().find(|(name, _)| name == key).unwrap().1;
        assert_eq!(get("DelegateSubgroup"), &PropValue::String("main".into()));
        let PropValue::Strings(env) = get("Environment") else {
            panic!("Environment type")
        };
        assert!(env.contains(&"PATH=/bin".into()));
        assert!(env.contains(&"RUSTAM_PROTO=1".into()));
        assert!(env.contains(&"RUSTAM_WORK_SLICE=rustamwork.slice".into()), "the session is told where its heavy work goes");
        assert_eq!(get("TimeoutStopUSec"), &PropValue::Micros(5_000_000));
        assert_eq!(get("Slice"), &PropValue::String("app-rustam.slice".into()));
        assert_eq!(get("MemoryAccounting"), &PropValue::Bool(true));
        // The unit itself is never limited: the limit is its program group's (`job/`), set by the window, so the
        // session process in `main/` stays quick while its program is throttled.
        assert!(props.iter().all(|(name, _)| !name.starts_with("Memory") || name == "MemoryAccounting"), "{props:?}");
    }
    #[test]
    fn a_heavy_session_lives_in_the_work_slice_and_a_claude_one_does_not() {
        let slice = |heavy| {
            let props = session_properties(SessionUnit { id: "abc123def456", project_dir: "/p", launch_name: "n", inherited_env: &[],
                command: &["/bin/x".into()], heavy, delegate_subgroup: true }).unwrap();
            props.into_iter().find(|(name, _)| name == "Slice").unwrap().1
        };
        assert_eq!(slice(true), PropValue::String("rustamwork.slice".into()));
        assert_eq!(slice(false), PropValue::String("app-rustam.slice".into()));
    }
    #[test]
    fn a_launch_names_the_work_slice_over_what_it_inherited() {
        let inherited = [("RUSTAM_WORK_SLICE".to_owned(), "app-rustam-work.slice".to_owned())];
        let props = session_properties(SessionUnit { id: "abc123def456", project_dir: "/p", launch_name: "n", inherited_env: &inherited,
            command: &["/bin/x".into()], heavy: false, delegate_subgroup: true }).unwrap();
        let Some((_, PropValue::Strings(env))) = props.into_iter().find(|(name, _)| name == "Environment") else { panic!("Environment") };
        let said: Vec<&String> = env.iter().filter(|line| line.starts_with("RUSTAM_WORK_SLICE=")).collect();
        assert_eq!(said, [&"RUSTAM_WORK_SLICE=rustamwork.slice".to_owned()], "a session started from inside an older one is a new session");
    }
    #[test]
    fn delegate_subgroup_is_sent_only_when_the_manager_knows_it() {
        let has = |delegate_subgroup| {
            let props = session_properties(SessionUnit { id: "abc123def456", project_dir: "/p", launch_name: "n", inherited_env: &[],
                command: &["/bin/x".into()], heavy: false, delegate_subgroup }).unwrap();
            props.iter().any(|(name, _)| name == "DelegateSubgroup")
        };
        assert!(has(true));
        assert!(!has(false), "systemd before 254 refuses the whole unit for it");
    }
    #[test]
    fn manager_versions() {
        for (version, expected) in [("257.5-1-arch", true), ("254", true), ("254.1", true), ("253.9-1", false), ("252.30-1~deb12u2", false),
            ("249", false), ("249.11-0ubuntu3.12", false), ("v256.2", true), ("1000", true), ("", true), ("unknown", true)] {
            assert_eq!(supports_delegate_subgroup(version), expected, "{version:?}");
        }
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
