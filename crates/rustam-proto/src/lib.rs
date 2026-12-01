//! Shared wire contract and pure launch metadata for rustam processes.

/// What a binary is (`build::Build`): the crate `rustam-build`, under the name it always had here.
pub use rustam_build as build;
pub mod claude_launch;
pub mod frame;
pub mod names;
pub mod osc7501;
pub mod sock;
pub mod unit;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const PROTO: u32 = 1;

/// The biggest last-screen stream the `end` journal record carries. The session writes no bigger one and the
/// journal reader accepts no bigger one: a journal datagram must stay far below the socket's send limit, and the
/// reader's field threshold is 64 KiB.
pub const MAX_SCREEN_FIELD: usize = 48 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NegotiatedVersion {
    Compatible(u32),
    PeerNewer { common: u32, peer: u32 },
}

pub fn negotiate_version(peer: u32) -> NegotiatedVersion {
    if peer > PROTO {
        NegotiatedVersion::PeerNewer {
            common: PROTO,
            peer,
        }
    } else {
        NegotiatedVersion::Compatible(peer)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    View,
    Observer,
    Event,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub proto: u32,
    pub role: Role,
    #[serde(default)]
    pub cols: Option<u16>,
    #[serde(default)]
    pub rows: Option<u16>,
    #[serde(default)]
    pub cell_w: Option<u16>,
    #[serde(default)]
    pub cell_h: Option<u16>,
    #[serde(default)]
    pub colors: BTreeMap<String, String>,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub take: bool,
    /// What the sender is (version and commit); absent from a program older than this field.
    #[serde(default)]
    pub build: Option<build::Build>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Welcome {
    pub proto: u32,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub program_pid: Option<u32>,
    #[serde(default)]
    pub program_name: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub state: Option<ProgramState>,
    #[serde(default)]
    pub claude_session_id: Option<String>,
    #[serde(default)]
    pub agents: Agents,
    #[serde(default)]
    pub stream_status: Option<osc7501::StreamStatus>,
    /// Whether the program is at work now and, for a shell, the command that holds its terminal (`Activity`), for a
    /// program that does not tell its own status; absent from a session older than this field and for Claude Code,
    /// which tells its own. On the wire two keys of the welcome itself (`welcome_activity`).
    #[serde(flatten, with = "welcome_activity")]
    pub activity: Option<Activity>,
    /// Size of the session's screen in cells; absent from a session older than this field.
    #[serde(default)]
    pub cols: Option<u16>,
    #[serde(default)]
    pub rows: Option<u16>,
    /// What the session's program is (version and commit); absent from a session older than this field.
    #[serde(default)]
    pub build: Option<build::Build>,
    /// Whether the session's program is Claude Code, as its launcher told the session (`--claude`, whatever the file is
    /// called): the window, `rustam-ctl run` and any other launcher say it the same way. Absent from a session older
    /// than this field (`None`); an older window skips the key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resize {
    pub cols: u16,
    pub rows: u16,
    pub cell_w: u16,
    pub cell_h: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Colors {
    pub colors: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Focus {
    pub focused: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardStore {
    pub target: String,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardRequest {
    pub target: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EndMode {
    Close,
    All,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct End {
    pub mode: EndMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProgramState {
    Running,
    CloseRequested,
    Exited {
        code: Option<i32>,
        signal: Option<i32>,
    },
    Leftover,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Agent {
    #[serde(default)]
    pub background: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundTask {
    pub id: String,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Agents {
    #[serde(default)]
    pub by_id: BTreeMap<String, Agent>,
    #[serde(default)]
    pub tasks: Vec<BackgroundTask>,
}

impl Agents {
    pub fn start(&mut self, id: impl Into<String>) {
        self.by_id.insert(id.into(), Agent::default());
    }
    pub fn end(&mut self, id: &str) {
        self.by_id.remove(id);
    }
    pub fn mark_background(&mut self, id: &str) {
        if let Some(agent) = self.by_id.get_mut(id) {
            agent.background = true;
        }
    }
    pub fn replace(&mut self, agents: BTreeMap<String, Agent>, tasks: Vec<BackgroundTask>) {
        self.by_id = agents;
        self.tasks = tasks;
    }
    pub fn turn_interrupted(&mut self) {
        self.by_id.retain(|_, agent| agent.background);
    }
    pub fn clear(&mut self) {
        self.by_id.clear();
        self.tasks.clear();
    }
}

/// One process of the session's job. `command`: its command line with its arguments (empty from an older session, or
/// for a process that has none); `age`: how many seconds it had lived when the list was made (`None` from an older
/// session).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Process {
    pub pid: u32,
    pub comm: String,
    pub detached: bool,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub age: Option<u64>,
}

/// Observer → session: end this one process of the job (SIGTERM through a pidfd). A pid that is not in the job is left
/// alone. The session sends a fresh `Alive` to its observers when the process is gone (or at once when it was not
/// there). An older session skips the message as an unknown type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopProcess {
    pub pid: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Alive {
    pub time: String,
    pub processes: Vec<Process>,
    pub agents: Agents,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Title {
    pub title: String,
}

pub fn split_title(title: &str) -> (Option<char>, &str) {
    let mut chars = title.char_indices();
    if let (Some((_, symbol)), Some((end, ' '))) = (chars.next(), chars.next())
        && !symbol.is_alphanumeric()
        && !symbol.is_whitespace()
    {
        return (Some(symbol), &title[end + 1..]);
    }
    (None, title)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookEvent {
    pub name: String,
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rejected {
    pub reason: String,
}

/// The Claude Code conversation the program runs now. It becomes known after the start and changes on resume
/// or clear, so observers get it as its own message, not only in `Welcome`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeSession {
    pub id: String,
}

/// The session turned a view down; unlike `Busy` ("try again with the take flag") this one is final.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refused {
    pub reason: String,
}

/// Text for Claude Code's input box, put in as a paste by the session from its own screen: the session owns the
/// screen and the program, so it alone tells whether the box is there. A view and an observer alike may ask; the
/// view keeps its screen. `wait: false` — now or never, at the caret (the old hub's `paste_into_input`); `wait: true`
/// — once the box has been on screen `INPUT_SETTLE`, in front of the typed draft (`paste_when_input_ready`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Paste {
    /// The asker's own number of the request, given back in `Pasted`.
    pub id: u64,
    pub text: String,
    #[serde(default)]
    pub wait: bool,
    /// A paste into the terminal as its shown node makes it (framed when the program asked for bracketed paste), not
    /// into Claude Code's input box: the window's paste for a tab it no longer shows. Never `wait`. A session before
    /// this field reads it as an input box paste and refuses it when the box is not on screen.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub terminal: bool,
}

/// The session's answer to `Paste`: `refused` is `None` when the text went to the program, else why it did not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pasted {
    pub id: u64,
    #[serde(default)]
    pub refused: Option<String>,
}

/// Session → observer: whether the program is at work now, as the session sees it for a program that does not tell its
/// own status: a shell runs a command (the terminal's foreground process group is not the shell's), another program
/// is writing output (until it has been quiet for a while). Sent when it changes; the window takes a status the
/// program tells itself (OSC 7501) before it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    pub working: bool,
    /// The name of the command that holds a shell's terminal while it works (`/proc/<group>/comm`); `None` for any
    /// other program, at the prompt, when the name is unknown, and from a session older than this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}
/// How `Welcome` carries its `Activity`: as the welcome's own keys `activity` (the bool, read by every window since it
/// came) and `activity_command` (an older window skips it), never as a nested object an older window could not read.
mod welcome_activity {
    use super::Activity;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Wire {
        #[serde(rename = "activity")]
        working: bool,
        #[serde(rename = "activity_command", default, skip_serializing_if = "Option::is_none")]
        command: Option<String>,
    }
    pub fn serialize<S: Serializer>(activity: &Option<Activity>, serializer: S) -> Result<S::Ok, S::Error> {
        activity.as_ref().map(|a| Wire { working: a.working, command: a.command.clone() }).serialize(serializer)
    }
    /// A welcome without `activity` (an older session, Claude Code) reads `None`.
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Activity>, D::Error> {
        Ok(Option::<Wire>::deserialize(deserializer)?.map(|w| Activity { working: w.working, command: w.command }))
    }
}
/// The shells whose prompt is the rest of a session: a program of this name works while a command holds its terminal
/// (the session) and says so in its row (the window). `program_name` is the file name of the command; a login shell's
/// leading `-` is taken off.
pub fn is_shell(program_name: &str) -> bool {
    const SHELLS: &[&str] = &["sh", "bash", "zsh", "fish", "dash", "ksh", "mksh", "oksh", "yash", "tcsh", "csh", "nu", "elvish", "xonsh"];
    SHELLS.contains(&program_name.strip_prefix('-').unwrap_or(program_name))
}
/// Rows of the shown screen (0 is the top row) whose last cell wraps into the next row (`Message::SnapshotWraps`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotWraps {
    #[serde(default)]
    pub lines: Vec<u16>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_operations() {
        let mut a = Agents::default();
        a.start("a");
        a.start("b");
        a.end("missing");
        assert_eq!(a.by_id.len(), 2);
        a.mark_background("b");
        a.mark_background("missing");
        a.turn_interrupted();
        assert_eq!(a.by_id.keys().collect::<Vec<_>>(), vec![&"b".to_string()]);
        a.end("b");
        assert!(a.by_id.is_empty());
        let mut list = BTreeMap::new();
        list.insert("c".into(), Agent { background: true });
        a.replace(
            list,
            vec![BackgroundTask {
                id: "job".into(),
                kind: "shell".into(),
            }],
        );
        assert_eq!(a.tasks.len(), 1);
        assert!(a.by_id.contains_key("c"));
        a.clear();
        assert_eq!(a, Agents::default());
    }

    #[test]
    fn title_and_version() {
        assert_eq!(split_title("✳ Claude Code"), (Some('✳'), "Claude Code"));
        assert_eq!(split_title("◐ rustam-3"), (Some('◐'), "rustam-3"));
        assert_eq!(split_title("bash"), (None, "bash"));
        assert_eq!(
            negotiate_version(2),
            NegotiatedVersion::PeerNewer { common: 1, peer: 2 }
        );
        assert_eq!(negotiate_version(1), NegotiatedVersion::Compatible(1));
    }
}
