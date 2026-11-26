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
    /// When the owner gave `name` in Claude Code (milliseconds since the epoch): a `custom-title` record that changed
    /// the name before it (`/rename`, a later `claude --resume … --name`), at the time of the last record before that
    /// change. `None` for a name Claude Code took at its start (`claude --name`) and when the change was not in the
    /// windows of the transcript that are read: such a name is no action of the owner's (`Naming::given`).
    #[serde(default)]
    pub renamed_at: Option<i64>,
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
    /// What this conversation's name is chosen from (`Naming::name`): the hub's name of it and when it was given
    /// (`hub`), the name of its running Claude Code (`live`), the name of the window's tab it was started in (`launch`).
    /// The program's name is the running one's, else the transcript's. A running Claude Code's name was given at its
    /// `nameSince` when someone gave it (`nameSource` `user`, `peer`, `hook`); one it took by itself (`auto`: its
    /// `--resume` without `--name` takes the transcript's name and stamps a new `nameSince`; `derived`, `collision`) has
    /// the time the transcript says for that name (`renamed_at`), or none. Of an older Claude Code that writes no source,
    /// the transcript's time when it is the transcript's name, else its `nameSince` (a `/rename` not read yet).
    pub fn naming<'a>(&'a self, hub: Option<(&'a str, Option<i64>)>, live: Option<&'a LiveSession>, launch: Option<&'a str>) -> Naming<'a> {
        let saved = named(Some(self.name.as_str()));
        let saved_at = |n: &str| if Some(n) == saved { self.renamed_at } else { None };
        let running = live.and_then(|l| named(l.name.as_deref()).map(|n| (n, l)));
        let program = match running {
            Some((n, l)) => Some((n, match l.name_source.as_deref() {
                Some("auto" | "derived" | "collision") => saved_at(n),
                Some(_) => l.name_since,
                None => if Some(n) == saved { self.renamed_at } else { l.name_since },
            })),
            None => saved.map(|n| (n, self.renamed_at)),
        };
        Naming { hub: hub.and_then(|(n, at)| named(Some(n)).map(|n| (n, at))), program, launch: named(launch), title: named(Some(self.title.as_str())) }
    }
    /// The first line the conversation is shown by — `Naming::name` of what the store knows (no running program, no
    /// tab): the menus and messages of the store and the prompts that name it. A named conversation keeps its title: it
    /// is shown beside the name (`titled`) and found by the search.
    pub fn shown_name<'a>(&'a self, hub: Option<(&'a str, Option<i64>)>) -> &'a str {
        self.naming(hub, None, None).name().unwrap_or("")
    }
    /// The title, when the conversation is shown by a name that is not it (`shown_name`): the second line of the
    /// reader's head and of the row's tooltip. A conversation with neither a generated title nor a request has its id
    /// for a title (`shown_name`'s last resort): the id names nothing, so it is no title beside the name.
    pub fn titled(&self, shown: &str) -> Option<&str> {
        Some(self.title.trim()).filter(|t| !t.is_empty() && *t != shown.trim() && *t != self.id)
    }
}

fn named(n: Option<&str>) -> Option<&str> { n.map(str::trim).filter(|n| !n.is_empty()) }

/// The names a conversation can be shown by and when the owner gave each: the one rule of its name — its row, tab
/// head, reader, search, tray, menus and toasts, and the name a resume hands Claude Code. The name is one: the owner's
/// last action wins, wherever he took it — "Rename…" in the window (`hub`) or `/rename` in Claude Code (`program` with
/// a time). Times the programs stamp without him (a start, `--resume`, the window's `--name` on a resume) are no
/// action. A conversation never named shows the name its tab was started with (`launch`), else Claude Code's own name
/// (an outside `claude --name`), else its title.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Naming<'a> {
    /// The hub's name ("Rename…", the old hub's names: the registry's `session_names`) and when it was given (the
    /// registry's `session_named_at`; `None` from an older registry).
    pub hub: Option<(&'a str, Option<i64>)>,
    /// The name Claude Code has, and when the owner gave it there (`None`: a name it took at its start).
    pub program: Option<(&'a str, Option<i64>)>,
    /// The name of the window's tab the conversation runs or ran in (its `launch_name`).
    pub launch: Option<&'a str>,
    /// Claude Code's title (generated, else the first request, else the id).
    pub title: Option<&'a str>,
}
impl<'a> Naming<'a> {
    /// The name the owner gave, by his last action: the hub's, unless he renamed it in Claude Code after it. A hub name
    /// of an older registry has no time: no rename in Claude Code is known to be after it, so it stays. `None`: he
    /// never named it.
    pub fn given(&self) -> Option<&'a str> {
        let renamed = self.program.and_then(|(n, at)| at.map(|at| (n, at)));
        match (self.hub, renamed) {
            (Some((_, Some(hub_at))), Some((program, at))) if at > hub_at => Some(program),
            (Some((hub, _)), _) => Some(hub),
            (None, renamed) => renamed.map(|(n, _)| n),
        }
    }
    /// The name shown: the given one, else the tab's, else Claude Code's own, else the title.
    pub fn name(&self) -> Option<&'a str> {
        self.given().or(self.launch).or(self.program.map(|(n, _)| n)).or(self.title)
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
    /// Who gave `name` (Claude Code 2.1.322, read from its code): `user` (`claude --name`, `/rename`), `peer` (a rename
    /// over its messaging socket, `--name` of a session a peer started), `hook` (a SessionTitle hook); without anyone's
    /// action: `auto` (`--resume` without `--name`, a generated job name), `derived` (from the folder), `collision` (a
    /// suffix against a name another live session has). `None` from an older Claude Code.
    pub name_source: Option<String>,
    /// The socket on which the running Claude Code takes messages from other programs (`crate::peer`: "Rename…" of a
    /// running conversation reaches it there). `None` from an older Claude Code.
    pub messaging_socket_path: Option<PathBuf>,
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

