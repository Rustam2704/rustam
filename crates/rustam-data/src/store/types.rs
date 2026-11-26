use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Source { Roots, Transcript, Registry }

#[derive(Clone, Debug)]
pub struct Project {
    pub path: PathBuf,
    pub name: String,
    pub source: Source,
    pub summary: String,
    pub title: Option<String>,
    pub icon: Option<String>,
    pub tags: Vec<String>,
    pub pinned: bool,
    /// Manual rank among the pinned projects (lower is higher up); `None` until the owner has ordered or pinned it.
    pub pin_order: Option<u32>,
    pub archived: bool,
    pub last_activity: Option<DateTime<Utc>>,
    pub last_opened: Option<DateTime<Utc>>,
    pub key_files: Vec<PathBuf>,
    pub sessions: Vec<SessionMeta>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionMeta {
    pub id: String,
    pub path: PathBuf,
    pub cwd: PathBuf,
    /// Claude Code's title: the generated one (`ai-title`), else the first request, else the id.
    pub title: String,
    /// The name Claude Code has for the conversation (its last `custom-title`: `claude --name`, `/rename`), or empty.
    /// Apart from `title`; which one is shown is `shown_name`'s rule.
    #[serde(default)]
    pub name: String,
    pub first_prompt: String,
    pub last_text: String,
    pub last_activity: DateTime<Utc>,
    pub started: DateTime<Utc>,
    pub git_branch: Option<String>,
    /// -1 means a large transcript whose message count was not scanned.
    pub msg_count: i32,
    pub bytes: u64,
    pub is_delegate: bool,
    /// A `claude -p` run (every record read says `entrypoint: sdk-cli`): the session of an agent or a script, made
    /// for whoever started it. The hub lists none of them (owner 12.11) — `Store::scan_transcripts` leaves them out.
    /// One the owner later continued in a terminal has `cli` records and is an ordinary session.
    #[serde(default)]
    pub headless: bool,
}

impl LiveSession {
    /// `proc_start` as a number; `None` when the record has none (an older Claude Code).
    pub fn process_start(&self) -> Option<u64> { self.proc_start.as_deref().and_then(|v| v.parse().ok()) }
}

impl SessionMeta {
    pub fn message_count_label(&self) -> String {
        if self.msg_count < 0 { "many".into() } else { self.msg_count.to_string() }
    }
    /// The first line the conversation is shown by — its row, tab, reader, search result, menus and toasts — the one
    /// place of the rule: the name the hub keeps for it (`hub`: the registry's `session_names`, "Rename…" and the old
    /// hub's names; on a resume the hub gives Claude Code that name too), else the name Claude Code has for it (`name`:
    /// `claude --name`, `/rename`), else its title (`title`: generated, else the first request, else the id). A named
    /// conversation keeps its title: it is shown beside the name (`titled`) and found by the search.
    pub fn shown_name<'a>(&'a self, hub: Option<&'a str>) -> &'a str {
        [hub, Some(self.name.as_str()), Some(self.title.as_str())].into_iter().flatten().map(str::trim).find(|n| !n.is_empty()).unwrap_or("")
    }
    /// The title, when the conversation is shown by a name that is not it (`shown_name`): the second line of the
    /// reader's head and of the row's tooltip. A conversation with neither a generated title nor a request has its id
    /// for a title (`shown_name`'s last resort): the id names nothing, so it is no title beside the name.
    pub fn titled(&self, shown: &str) -> Option<&str> {
        Some(self.title.trim()).filter(|t| !t.is_empty() && *t != shown.trim() && *t != self.id)
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LiveSession {
    pub session_id: String,
    pub pid: u32,
    pub cwd: PathBuf,
    pub name: Option<String>,
    /// When the program took `name` (milliseconds since the epoch): at its start for `claude --name`, later for its
    /// `/rename`. `None` from an older Claude Code, and for a value that cannot be read (the record still counts).
    #[serde(deserialize_with = "super::timestamp::deserialize_lenient_millis")]
    pub name_since: Option<i64>,
    pub status: String,
    pub kind: String,
    #[serde(deserialize_with = "super::timestamp::deserialize_lenient_opt")]
    pub started_at: DateTime<Utc>,
    /// Start time of process `pid` in clock ticks since boot (field 22 of /proc/<pid>/stat), as Claude Code records it.
    pub proc_start: Option<String>,
    /// The title Claude Code generated for the conversation. Not in the session file: read from the transcript's tail
    /// by `read_live_with_tasks`, like `agents`.
    #[serde(skip)]
    pub title: Option<String>,
    /// This session has running background tasks / async agents. Not in the session file: computed off the UI thread by
    /// `read_live_with_tasks` and kept across synchronous `refresh_live` calls.
    #[serde(skip)]
    pub agents: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BgSession {
    pub id: String,
    #[serde(default)] pub state: String,
    #[serde(default)] pub status: String,
    pub cwd: PathBuf,
    pub name: Option<String>,
    pub session_id: Option<String>,
    pub waiting_for: Option<String>,
    #[serde(default)] pub pid: Option<u32>,
    #[serde(deserialize_with = "super::timestamp::deserialize_millis_or_iso")]
    pub started_at: DateTime<Utc>,
}

impl BgSession {
    /// The job's process still exists. A job whose process is gone is only a saved transcript (listed with the closed
    /// sessions), whatever its `state` still says (`claude agents --all` keeps finished jobs). This is the one test
    /// of "this conversation is held by a background job": the dot, the session column, and the guards of Resume,
    /// Delete and Move all ask it.
    pub fn alive(&self) -> bool { self.pid.is_some_and(|p| crate::sys::proc::alive(p, None)) }
}

