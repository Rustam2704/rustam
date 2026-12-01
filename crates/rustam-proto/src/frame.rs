use crate::{
    Agents, Alive, ClipboardRequest, ClipboardStore, Colors, End, Focus, Hello, HookEvent,
    ClaudeSession, Paste, Pasted, ProgramState, Refused, Rejected, Resize, Role, StopProcess, Title, Welcome, osc7501::StreamStatus,
    SnapshotWraps, Activity,
};
use std::io::{self, Write};

pub const MAX_BODY: usize = 16 * 1024 * 1024;

// A message is a short-lived value on its way into a frame: the size of the largest one does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Hello(Hello),
    Input(Vec<u8>),
    Resize(Resize),
    Colors(Colors),
    Focus(Focus),
    ClipboardData(Vec<u8>),
    Bye,
    Welcome(Welcome),
    Snapshot(Vec<u8>),
    SnapshotEnd,
    Output(Vec<u8>),
    ClipboardStore(ClipboardStore),
    ClipboardRequest(ClipboardRequest),
    Busy,
    Evicted,
    TooSlow,
    Closing,
    WhoIsAlive,
    End(End),
    Remove,
    ProgramState(ProgramState),
    Agents(Agents),
    Title(Title),
    Bell,
    Alive(Alive),
    StreamStatus(StreamStatus),
    HookEvent(HookEvent),
    Accepted,
    Rejected(Rejected),
    /// Session → view: the session's terminal core panicked and was rebuilt, so the session's core is now empty.
    /// The session has sent the program `winch`; the program redraws itself and the redraw comes as plain `Output`.
    /// No snapshot follows. The view empties its own core the same way and keeps its connection state as it was
    /// (a live view stays live and its input goes at once; an ended one stays ended; before `Welcome` it changes
    /// nothing and the snapshot that follows works as usual).
    CoreReset,
    Refused(Refused),
    ClaudeSession(ClaudeSession),
    Paste(Paste),
    Pasted(Pasted),
    /// Observer → session: end one process of the job (`StopProcess`).
    StopProcess(StopProcess),
    /// Session → view, between the last `Snapshot` piece and `SnapshotEnd`: rows of the shown screen whose last cell
    /// carries the wrap flag that the snapshot's byte stream cannot restore (the cursor waiting to wrap there is
    /// made by writing that cell again, which clears the flag). A view that does not know it skips it.
    SnapshotWraps(SnapshotWraps),
    /// Session → view: a text another client asked for (`rustam-ctl paste`) went to the program. The view shows the
    /// bottom of its terminal, as after a paste of its own. A view that does not know it skips it.
    TextPasted,
    /// Session → observer: whether the program is known to be at work now, for a program that does not tell its own
    /// status (`Activity`). A window that does not know it skips it.
    Activity(Activity),
}

#[derive(Debug)]
pub enum FrameError {
    TooLarge(u32),
    Json(serde_json::Error),
    Io(io::Error),
}

impl From<serde_json::Error> for FrameError {
    fn from(value: serde_json::Error) -> Self {
        Self::Json(value)
    }
}
impl From<io::Error> for FrameError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl Message {
    /// A connection begins with a Hello. A view must supply its initial geometry.
    pub fn first_role(&self) -> Option<Role> {
        let Self::Hello(hello) = self else {
            return None;
        };
        if hello.role == Role::View
            && (hello.cols.is_none()
                || hello.rows.is_none()
                || hello.cell_w.is_none()
                || hello.cell_h.is_none())
        {
            return None;
        }
        Some(hello.role)
    }

    pub fn allowed_from(&self, role: Role) -> bool {
        if let Self::Hello(hello) = self {
            return hello.role == role && self.first_role().is_some();
        }
        match role {
            Role::View => matches!(
                self,
                Self::Input(_)
                    | Self::Resize(_)
                    | Self::Colors(_)
                    | Self::Focus(_)
                    | Self::ClipboardData(_)
                    | Self::Bye
                    | Self::Paste(_)
            ),
            Role::Observer => matches!(self, Self::WhoIsAlive | Self::End(_) | Self::Remove | Self::Paste(_) | Self::StopProcess(_)),
            Role::Event => matches!(self, Self::HookEvent(_)),
        }
    }

    pub fn allowed_to(&self, role: Role) -> bool {
        match role {
            Role::View => matches!(
                self,
                Self::Welcome(_)
                    | Self::Snapshot(_)
                    | Self::SnapshotEnd
                    | Self::Output(_)
                    | Self::ClipboardStore(_)
                    | Self::ClipboardRequest(_)
                    | Self::Busy
                    | Self::Evicted
                    | Self::TooSlow
                    | Self::Closing
                    | Self::CoreReset
                    | Self::Refused(_)
                    | Self::Pasted(_)
                    | Self::SnapshotWraps(_)
                    | Self::TextPasted
            ),
            Role::Observer => matches!(
                self,
                Self::Welcome(_)
                    | Self::ProgramState(_)
                    | Self::Agents(_)
                    | Self::Title(_)
                    | Self::Bell
                    | Self::Alive(_)
                    | Self::StreamStatus(_)
                    | Self::Closing
                    | Self::CoreReset
                    | Self::ClaudeSession(_)
                    | Self::Pasted(_)
                    | Self::Activity(_)
            ),
            Role::Event => matches!(self, Self::Accepted | Self::Rejected(_)),
        }
    }

    pub fn type_number(&self) -> u16 {
        match self {
            Self::Hello(_) => 1,
            Self::Input(_) => 2,
            Self::Resize(_) => 3,
            Self::Colors(_) => 4,
            Self::Focus(_) => 5,
            Self::ClipboardData(_) => 6,
            Self::Bye => 7,
            Self::Welcome(_) => 8,
            Self::Snapshot(_) => 9,
            Self::SnapshotEnd => 10,
            Self::Output(_) => 11,
            Self::ClipboardStore(_) => 12,
            Self::ClipboardRequest(_) => 13,
            Self::Busy => 14,
            Self::Evicted => 15,
            Self::TooSlow => 16,
            Self::Closing => 17,
            Self::WhoIsAlive => 18,
            Self::End(_) => 19,
            Self::Remove => 20,
            Self::ProgramState(_) => 21,
            Self::Agents(_) => 22,
            Self::Title(_) => 23,
            Self::Bell => 24,
            Self::Alive(_) => 25,
            Self::StreamStatus(_) => 26,
            Self::HookEvent(_) => 27,
            Self::Accepted => 28,
            Self::Rejected(_) => 29,
            Self::CoreReset => 30,
            Self::Refused(_) => 31,
            Self::ClaudeSession(_) => 32,
            Self::Paste(_) => 33,
            Self::Pasted(_) => 34,
            Self::StopProcess(_) => 35,
            Self::SnapshotWraps(_) => 36,
            Self::TextPasted => 37,
            Self::Activity(_) => 38,
        }
    }

    fn body(&self) -> Result<Vec<u8>, serde_json::Error> {
        macro_rules! bodies {
            ($($variant:ident),* $(,)?) => {
                match self {
                    Self::Input(v) | Self::ClipboardData(v) | Self::Snapshot(v) | Self::Output(v) => Ok(v.clone()),
                    Self::Bye | Self::SnapshotEnd | Self::Busy | Self::Evicted | Self::TooSlow |
                    Self::Closing | Self::WhoIsAlive | Self::Remove | Self::Bell | Self::Accepted | Self::CoreReset |
                    Self::TextPasted => serde_json::to_vec(&()),
                    $(Self::$variant(v) => serde_json::to_vec(v),)*
                }
            }
        }
        bodies!(
            Hello,
            Resize,
            Colors,
            Focus,
            Welcome,
            ClipboardStore,
            ClipboardRequest,
            End,
            ProgramState,
            Agents,
            Title,
            Alive,
            StreamStatus,
            HookEvent,
            Rejected,
            Refused,
            ClaudeSession,
            Paste,
            Pasted,
            StopProcess,
            SnapshotWraps,
            Activity
        )
    }
}

fn known_type(kind: u16) -> bool {
    (1..=38).contains(&kind)
}

fn decode(kind: u16, body: &[u8]) -> Result<Message, serde_json::Error> {
    macro_rules! messages {
        ($($number:literal => $variant:ident),* $(,)?) => {
            match kind {
                2 => Ok(Message::Input(body.to_vec())),
                6 => Ok(Message::ClipboardData(body.to_vec())),
                9 => Ok(Message::Snapshot(body.to_vec())),
                11 => Ok(Message::Output(body.to_vec())),
                7 => { serde_json::from_slice::<()>(body)?; Ok(Message::Bye) },
                10 => { serde_json::from_slice::<()>(body)?; Ok(Message::SnapshotEnd) },
                14 => { serde_json::from_slice::<()>(body)?; Ok(Message::Busy) },
                15 => { serde_json::from_slice::<()>(body)?; Ok(Message::Evicted) },
                16 => { serde_json::from_slice::<()>(body)?; Ok(Message::TooSlow) },
                17 => { serde_json::from_slice::<()>(body)?; Ok(Message::Closing) },
                18 => { serde_json::from_slice::<()>(body)?; Ok(Message::WhoIsAlive) },
                20 => { serde_json::from_slice::<()>(body)?; Ok(Message::Remove) },
                24 => { serde_json::from_slice::<()>(body)?; Ok(Message::Bell) },
                28 => { serde_json::from_slice::<()>(body)?; Ok(Message::Accepted) },
                30 => { serde_json::from_slice::<()>(body)?; Ok(Message::CoreReset) },
                37 => { serde_json::from_slice::<()>(body)?; Ok(Message::TextPasted) },
                $($number => serde_json::from_slice(body).map(Message::$variant),)*
                _ => unreachable!("known types checked before decoding"),
            }
        }
    }
    messages!(1 => Hello, 3 => Resize, 4 => Colors, 5 => Focus, 8 => Welcome,
        12 => ClipboardStore, 13 => ClipboardRequest, 19 => End, 21 => ProgramState,
        22 => Agents, 23 => Title, 25 => Alive, 26 => StreamStatus, 27 => HookEvent,
        29 => Rejected, 31 => Refused, 32 => ClaudeSession, 33 => Paste, 34 => Pasted, 35 => StopProcess,
        36 => SnapshotWraps, 38 => Activity)
}

pub fn write_frame(message: &Message, writer: &mut impl Write) -> Result<(), FrameError> {
    let body = message.body()?;
    if body.len() > MAX_BODY {
        return Err(FrameError::TooLarge(body.len() as u32));
    }
    writer.write_all(&(body.len() as u32).to_le_bytes())?;
    writer.write_all(&message.type_number().to_le_bytes())?;
    writer.write_all(&body)?;
    Ok(())
}

pub fn encode_frame(message: &Message) -> Result<Vec<u8>, FrameError> {
    let mut frame = Vec::new();
    write_frame(message, &mut frame)?;
    Ok(frame)
}

#[derive(Default)]
pub struct FrameParser {
    header: [u8; 6],
    header_len: usize,
    kind: u16,
    body_len: usize,
    body: Vec<u8>,
    skip: usize,
}

impl FrameParser {
    /// Unknown types are consumed and omitted from the returned messages.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<Message>, FrameError> {
        let mut messages = Vec::new();
        let mut offset = 0;
        while offset < chunk.len() {
            if self.skip != 0 {
                let count = self.skip.min(chunk.len() - offset);
                self.skip -= count;
                offset += count;
                continue;
            }
            if self.header_len < 6 && self.body_len == 0 {
                let count = (6 - self.header_len).min(chunk.len() - offset);
                self.header[self.header_len..self.header_len + count]
                    .copy_from_slice(&chunk[offset..offset + count]);
                self.header_len += count;
                offset += count;
                if self.header_len != 6 {
                    break;
                }
                let size = u32::from_le_bytes(self.header[..4].try_into().unwrap());
                if size as usize > MAX_BODY {
                    return Err(FrameError::TooLarge(size));
                }
                self.kind = u16::from_le_bytes(self.header[4..6].try_into().unwrap());
                self.body_len = size as usize;
                self.header_len = 0;
                if !known_type(self.kind) {
                    self.skip = self.body_len;
                    self.body_len = 0;
                    continue;
                }
                if self.body_len == 0 {
                    messages.push(decode(self.kind, &[])?);
                    continue;
                }
            }
            let count = (self.body_len - self.body.len()).min(chunk.len() - offset);
            self.body.extend_from_slice(&chunk[offset..offset + count]);
            offset += count;
            if self.body.len() == self.body_len {
                messages.push(decode(self.kind, &self.body)?);
                self.body.clear();
                self.body_len = 0;
            }
        }
        Ok(messages)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Agent, BackgroundTask, EndMode, Process, Role, osc7501::StreamState};
    use std::collections::BTreeMap;

    fn examples() -> Vec<Message> {
        let agents = Agents {
            by_id: BTreeMap::from([("a".into(), Agent { background: true })]),
            tasks: vec![BackgroundTask {
                id: "b".into(),
                kind: "shell".into(),
            }],
        };
        let stream = StreamStatus {
            state: StreamState::Working,
            kind: None,
            app: Some("codex".into()),
            id: None,
            progress: None,
            title: None,
            msg: None,
            extra: BTreeMap::new(),
        };
        vec![
            Message::Hello(Hello {
                proto: 1,
                role: Role::View,
                cols: Some(80),
                rows: Some(24),
                cell_w: Some(8),
                cell_h: Some(16),
                colors: BTreeMap::new(),
                focused: true,
                take: false,
                build: None,
            }),
            Message::Input(vec![0, 1, 255]),
            Message::Resize(Resize {
                cols: 80,
                rows: 24,
                cell_w: 8,
                cell_h: 16,
            }),
            Message::Colors(Colors {
                colors: BTreeMap::from([("foreground".into(), "#fff".into())]),
            }),
            Message::Focus(Focus { focused: false }),
            Message::ClipboardData(vec![0, 255]),
            Message::Bye,
            Message::Welcome(Welcome {
                proto: 1,
                id: Some("abc123def456".into()),
                program_pid: Some(5),
                program_name: Some("claude".into()),
                cwd: Some("/tmp".into()),
                title: Some("Title".into()),
                state: Some(ProgramState::Running),
                claude_session_id: None,
                agents: agents.clone(),
                stream_status: Some(stream.clone()),
                activity: None, cols: Some(138),
                rows: Some(53),
                build: Some(crate::build::Build { version: "0.1.0".into(), release: false, commit: Some("9fd2ba5c0ffee".into()), commit_time: Some(1_795_953_600), dirty: true }),
                claude: Some(true),
            }),
            Message::Snapshot(vec![1, 2]),
            Message::SnapshotEnd,
            Message::Output(vec![3, 4]),
            Message::ClipboardStore(ClipboardStore {
                target: "c".into(),
                data: vec![1],
            }),
            Message::ClipboardRequest(ClipboardRequest { target: "p".into() }),
            Message::Busy,
            Message::Evicted,
            Message::TooSlow,
            Message::Closing,
            Message::WhoIsAlive,
            Message::End(End { mode: EndMode::All }),
            Message::Remove,
            Message::ProgramState(ProgramState::Exited {
                code: Some(0),
                signal: None,
            }),
            Message::Agents(agents.clone()),
            Message::Title(Title {
                title: "hello".into(),
            }),
            Message::Bell,
            Message::Alive(Alive {
                time: "2026-11-18T00:00:00Z".into(),
                processes: vec![Process {
                    pid: 1,
                    comm: "claude".into(),
                    detached: false,
                    command: "claude --resume abc".into(),
                    age: Some(75),
                }],
                agents,
            }),
            Message::StreamStatus(stream),
            Message::HookEvent(HookEvent {
                name: "SessionStart".into(),
                payload: serde_json::json!({"session_id":"abc"}),
            }),
            Message::Accepted,
            Message::Rejected(Rejected {
                reason: "wrong parent".into(),
            }),
            Message::CoreReset,
            Message::Refused(Refused {
                reason: "own session".into(),
            }),
            Message::ClaudeSession(ClaudeSession { id: "abc".into() }),
            Message::Paste(Paste { id: 7, text: "see /tmp/p".into(), wait: true, terminal: false }),
            Message::Paste(Paste { id: 8, text: "x".into(), wait: false, terminal: true }),
            Message::Pasted(Pasted { id: 7, refused: Some("not at the input box".into()) }),
            Message::StopProcess(StopProcess { pid: 42 }),
            Message::SnapshotWraps(SnapshotWraps { lines: vec![0, 4] }),
            Message::TextPasted,
            Message::Activity(Activity { working: true, command: None }),
            Message::Activity(Activity { working: true, command: Some("sleep".into()) }),
            Message::Welcome(Welcome {
                proto: 1, id: None, program_pid: Some(5), program_name: Some("bash".into()), cwd: None, title: None,
                state: Some(ProgramState::Running), claude_session_id: None, agents: Agents::default(), stream_status: None,
                activity: Some(Activity { working: true, command: Some("sleep".into()) }), cols: None, rows: None, build: None, claude: Some(false),
            }),
            Message::Welcome(Welcome {
                proto: 1, id: None, program_pid: Some(5), program_name: Some("bash".into()), cwd: None, title: None,
                state: Some(ProgramState::Running), claude_session_id: None, agents: Agents::default(), stream_status: None,
                activity: Some(Activity { working: false, command: None }), cols: None, rows: None, build: None, claude: None,
            }),
        ]
    }

    fn frame_of(kind: u16, body: &[u8]) -> Vec<u8> {
        let mut frame = (body.len() as u32).to_le_bytes().to_vec();
        frame.extend(kind.to_le_bytes());
        frame.extend(body);
        frame
    }

    /// The command name of a shell is an addition to `Activity` and `Welcome` (both JSON bodies): a session older than
    /// it sends neither and reads as before; the welcome keeps `activity` a bool, so an older window still reads it and
    /// skips `activity_command`.
    #[test]
    fn the_command_of_a_shell_is_an_optional_addition_older_peers_read_past() {
        let old = FrameParser::default().push(&frame_of(38, br#"{"working":true}"#)).unwrap();
        assert_eq!(old, vec![Message::Activity(Activity { working: true, command: None })]);
        let old = FrameParser::default().push(&frame_of(8, br#"{"proto":1,"activity":false}"#)).unwrap();
        let Message::Welcome(welcome) = &old[0] else { panic!() };
        assert_eq!(welcome.activity, Some(Activity { working: false, command: None }));
        let old = FrameParser::default().push(&frame_of(8, br#"{"proto":1}"#)).unwrap();
        let Message::Welcome(welcome) = &old[0] else { panic!() };
        assert_eq!(welcome.activity, None, "an older session, or Claude Code, tells no activity");
        // What a newer session writes: the welcome's own keys, the bool an older window reads.
        let welcome = Welcome {
            proto: 1, id: None, program_pid: None, program_name: None, cwd: None, title: None, state: None, claude_session_id: None,
            agents: Agents::default(), stream_status: None, activity: Some(Activity { working: true, command: Some("sleep".into()) }), cols: None, rows: None, build: None, claude: None,
        };
        let json: serde_json::Value = serde_json::from_slice(&Message::Welcome(welcome.clone()).body().unwrap()).unwrap();
        assert_eq!((json["activity"].clone(), json["activity_command"].clone()), (serde_json::json!(true), serde_json::json!("sleep")));
        let none = Welcome { activity: None, ..welcome };
        let json: serde_json::Value = serde_json::from_slice(&Message::Welcome(none).body().unwrap()).unwrap();
        assert!(json.get("activity").is_none() && json.get("activity_command").is_none(), "{json}");
        let json: serde_json::Value = serde_json::from_slice(&Message::Activity(Activity { working: false, command: None }).body().unwrap()).unwrap();
        assert_eq!(json, serde_json::json!({"working": false}), "an older window reads the same message as before");
    }

    /// The build is an addition to `Hello` and `Welcome` (JSON bodies, `PROTO` stays 1): it survives the wire, a peer
    /// older than it sends none and reads as before, and an older peer skips the key it does not know.
    #[test]
    fn the_build_of_a_peer_is_an_optional_addition_older_peers_read_past() {
        use crate::build::Build;
        let build = Build { version: "0.2.0".into(), release: true, commit: Some("9fd2ba5c0ffee".into()), commit_time: Some(1_795_953_600), dirty: false };
        let welcome = Message::Welcome(Welcome {
            proto: 1, id: None, program_pid: None, program_name: None, cwd: None, title: None, state: None, claude_session_id: None,
            agents: Agents::default(), stream_status: None, activity: None, cols: None, rows: None, build: Some(build.clone()), claude: None,
        });
        let hello = Message::Hello(Hello {
            proto: 1, role: Role::View, cols: None, rows: None, cell_w: None, cell_h: None, colors: BTreeMap::new(), focused: false, take: false,
            build: Some(build.clone()),
        });
        for message in [welcome, hello] {
            let frame = encode_frame(&message).unwrap();
            assert_eq!(FrameParser::default().push(&frame).unwrap(), [message]);
        }
        // a body without the key: an older peer
        let old = FrameParser::default().push(&frame_of(8, br#"{"proto":1}"#)).unwrap();
        assert!(matches!(&old[..], [Message::Welcome(w)] if w.build.is_none()), "{old:?}");
        let old = FrameParser::default().push(&frame_of(1, br#"{"proto":1,"role":"view"}"#)).unwrap();
        assert!(matches!(&old[..], [Message::Hello(h)] if h.build.is_none()), "{old:?}");
        // a body with a key this reader does not know: what an older peer does with ours
        let newer = FrameParser::default().push(&frame_of(8, br#"{"proto":1,"build":{"version":"0.2.0"},"from_the_future":[1]}"#)).unwrap();
        let [Message::Welcome(w)] = &newer[..] else { panic!("{newer:?}") };
        assert_eq!(w.build, Some(Build { version: "0.2.0".into(), release: false, commit: None, commit_time: None, dirty: false }));
    }

    /// Whether the program is Claude Code is an addition to `Welcome`: a session older than it says nothing (`None`), a
    /// newer one says it as a key of its own that an older window skips, and a welcome without it writes no key.
    #[test]
    fn the_claude_mark_of_a_session_is_an_optional_addition_older_peers_read_past() {
        let old = FrameParser::default().push(&frame_of(8, br#"{"proto":1,"program_name":"claude"}"#)).unwrap();
        assert!(matches!(&old[..], [Message::Welcome(w)] if w.claude.is_none()), "{old:?}");
        let new = FrameParser::default().push(&frame_of(8, br#"{"proto":1,"program_name":"cc-wrapper","claude":true}"#)).unwrap();
        assert!(matches!(&new[..], [Message::Welcome(w)] if w.claude == Some(true)), "{new:?}");
        let welcome = Welcome {
            proto: 1, id: None, program_pid: None, program_name: None, cwd: None, title: None, state: None, claude_session_id: None,
            agents: Agents::default(), stream_status: None, activity: None, cols: None, rows: None, build: None, claude: None,
        };
        let json: serde_json::Value = serde_json::from_slice(&Message::Welcome(welcome).body().unwrap()).unwrap();
        assert!(json.get("claude").is_none(), "{json}");
    }

    #[test]
    fn a_stop_of_one_process_is_asked_by_an_observer_only_and_an_older_list_reads() {
        let ask = Message::StopProcess(StopProcess { pid: 9 });
        assert_eq!(ask.type_number(), 35);
        assert!(ask.allowed_from(Role::Observer) && !ask.allowed_from(Role::View) && !ask.allowed_from(Role::Event));
        // An older session's list has no command line and no age.
        let body = br#"{"time":"t","processes":[{"pid":3,"comm":"sleep","detached":true}],"agents":{"by_id":{},"tasks":[]}}"#;
        let mut frame = (body.len() as u32).to_le_bytes().to_vec();
        frame.extend(25u16.to_le_bytes());
        frame.extend(body);
        let got = FrameParser::default().push(&frame).unwrap();
        assert!(matches!(got.as_slice(), [Message::Alive(a)] if a.processes[0].command.is_empty() && a.processes[0].age.is_none()), "{got:?}");
    }

    #[test]
    fn the_snapshot_wraps_and_a_foreign_paste_go_to_a_view_only() {
        let wraps = Message::SnapshotWraps(SnapshotWraps { lines: vec![2] });
        assert_eq!((wraps.type_number(), Message::TextPasted.type_number()), (36, 37));
        for m in [wraps, Message::TextPasted] {
            assert!(m.allowed_to(Role::View) && !m.allowed_to(Role::Observer) && !m.allowed_from(Role::View));
        }
        // a field the sender leaves out reads as empty
        let mut frame = 2u32.to_le_bytes().to_vec();
        frame.extend(36u16.to_le_bytes());
        frame.extend(b"{}");
        assert_eq!(FrameParser::default().push(&frame).unwrap(), [Message::SnapshotWraps(SnapshotWraps::default())]);
    }

    #[test]
    fn a_paste_is_asked_by_a_view_or_an_observer_and_answered_to_both() {
        let ask = Message::Paste(Paste { id: 1, text: "x".into(), wait: false, terminal: false });
        assert_eq!(ask.type_number(), 33);
        assert!(ask.allowed_from(Role::View) && ask.allowed_from(Role::Observer) && !ask.allowed_from(Role::Event));
        let answer = Message::Pasted(Pasted { id: 1, refused: None });
        assert_eq!(answer.type_number(), 34);
        assert!(answer.allowed_to(Role::View) && answer.allowed_to(Role::Observer) && !answer.allowed_to(Role::Event));
        // `wait` and `refused` may be left out by the sender
        let body = br#"{"id":3,"text":"t"}"#;
        let mut frame = (body.len() as u32).to_le_bytes().to_vec();
        frame.extend(33u16.to_le_bytes());
        frame.extend(body);
        assert_eq!(FrameParser::default().push(&frame).unwrap(), [Message::Paste(Paste { id: 3, text: "t".into(), wait: false, terminal: false })]);
    }

    #[test]
    fn every_message_round_trip_one_byte_at_a_time() {
        for message in examples() {
            let bytes = encode_frame(&message).unwrap();
            let mut parser = FrameParser::default();
            let mut got = vec![];
            for byte in bytes {
                got.extend(parser.push(&[byte]).unwrap());
            }
            assert_eq!(got, [message]);
        }
    }

    #[test]
    fn skips_unknown_then_reads_next() {
        let mut bytes = [3, 0, 0, 0, 0xff, 0xff, 1, 2, 3].to_vec();
        bytes.extend(encode_frame(&Message::Input(vec![7])).unwrap());
        assert_eq!(
            FrameParser::default().push(&bytes).unwrap(),
            [Message::Input(vec![7])]
        );
    }

    #[test]
    fn oversized_body_rejected_at_header() {
        let mut parser = FrameParser::default();
        let bytes = [1, 0, 0, 1, 2, 0];
        assert!(matches!(
            parser.push(&bytes),
            Err(FrameError::TooLarge(16_777_217))
        ));
    }

    #[test]
    fn unknown_json_fields_and_missing_optional_fields() {
        let body = br#"{"proto":1,"role":"observer","future":42}"#;
        let mut frame = (body.len() as u32).to_le_bytes().to_vec();
        frame.extend(1u16.to_le_bytes());
        frame.extend(body);
        let got = FrameParser::default().push(&frame).unwrap();
        let Message::Hello(hello) = &got[0] else {
            panic!()
        };
        assert!(!hello.focused);
        assert_eq!(hello.cols, None);
        assert_eq!(got[0].first_role(), Some(Role::Observer));
        assert!(!got[0].allowed_from(Role::View));
        assert!(got[0].allowed_from(Role::Observer));
        assert!(!Message::Accepted.allowed_to(Role::Observer));
        assert!(Message::Accepted.allowed_to(Role::Event));
    }

    #[test]
    fn refused_goes_to_a_view_and_welcome_without_size_still_reads() {
        let refused = Message::Refused(Refused { reason: "loop".into() });
        assert_eq!(refused.type_number(), 31);
        assert!(refused.allowed_to(Role::View));
        assert!(!refused.allowed_to(Role::Observer));
        assert!(!refused.allowed_from(Role::View));
        let body = br#"{"proto":1}"#;
        let mut frame = (body.len() as u32).to_le_bytes().to_vec();
        frame.extend(8u16.to_le_bytes());
        frame.extend(body);
        let got = FrameParser::default().push(&frame).unwrap();
        let Message::Welcome(welcome) = &got[0] else { panic!() };
        assert_eq!((welcome.cols, welcome.rows), (None, None));
    }
}
