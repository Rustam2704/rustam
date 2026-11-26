//! Reads the records a rustam session leaves in the systemd journal.
//!
//! The session writes one record per life event (see `rustam-session`'s
//! `journal.rs`). The window uses them to rebuild a card for a tab whose
//! session died while the window was closed. Reading goes straight through
//! `libsystemd` (`sd_journal_*`); `journalctl` is never started.
use rustam_proto::{Alive, ProgramState};
use std::collections::BTreeMap;
use std::ffi::{c_int, c_void};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// One journal entry: its time and all its fields.
type Entry = (SystemTime, BTreeMap<String, String>);

/// What the journal knows about one session.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionRecord {
    pub id: String,
    /// Time of the `start` record.
    pub started: Option<SystemTime>,
    pub program: Option<String>,
    pub cwd: Option<String>,
    pub launch_name: Option<String>,
    pub pid: Option<u32>,
    /// The last id from `claude-session` records.
    pub claude_session_id: Option<String>,
    /// Every `claude-session` record in time order: when the session learned each conversation it ran (a `/clear` or a
    /// new `claude` in the same tab is a new one), so what it ran at a given time can be told (`conversation_at`).
    pub claude_sessions: Vec<(SystemTime, String)>,
    /// The last `state` record that parsed.
    pub state: Option<rustam_proto::ProgramState>,
    /// The last process list and the time of its record.
    pub alive: Option<(SystemTime, Alive)>,
    /// Time and reason of the `end` record; `None` means no end was recorded
    /// (the session crashed or is still alive).
    pub ended: Option<(SystemTime, String)>,
    /// The program's last screen, from the `end` record; `None` for a record of an older session or one whose
    /// screen was too big to be written.
    pub last_screen: Option<LastScreen>,
}

/// The widest and tallest last screen a record may name: far above any real terminal, far below a size that would
/// make the window allocate gigabytes for a forged or broken record.
const MAX_COLS: u16 = 1000;
const MAX_ROWS: u16 = 500;

/// The visible screen of a program at the end of its session: a stream of control sequences that an empty terminal
/// core of `cols` x `rows` turns into the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastScreen {
    pub cols: u16,
    pub rows: u16,
    pub bytes: Vec<u8>,
}

impl LastScreen {
    /// From the `RUSTAM_SCREEN_SIZE` (`<cols>x<rows>`) and `RUSTAM_SCREEN` fields; `None` when either is missing,
    /// the size does not parse, is zero or is bigger than `MAX_COLS` x `MAX_ROWS`, or the stream is longer than the
    /// session ever writes (`rustam_proto::MAX_SCREEN_FIELD`). The window builds a terminal core and a picture of
    /// `cols x rows` cells from this record, so the bound is set where the values come in.
    fn from_fields(fields: &BTreeMap<String, String>) -> Option<Self> {
        let (cols, rows) = fields.get("RUSTAM_SCREEN_SIZE")?.split_once('x')?;
        let (cols, rows) = (cols.parse::<u16>().ok()?, rows.parse::<u16>().ok()?);
        let bytes = fields.get("RUSTAM_SCREEN")?.as_bytes();
        let sane = (1..=MAX_COLS).contains(&cols) && (1..=MAX_ROWS).contains(&rows) && bytes.len() <= rustam_proto::MAX_SCREEN_FIELD;
        sane.then(|| Self { cols, rows, bytes: bytes.to_vec() })
    }
}

impl SessionRecord {
    fn new(id: String) -> Self {
        Self {
            id,
            started: None,
            program: None,
            cwd: None,
            launch_name: None,
            pid: None,
            claude_session_id: None,
            claude_sessions: Vec::new(),
            state: None,
            alive: None,
            ended: None,
            last_screen: None,
        }
    }

    /// The conversation the session ran at `time`: the last one it learned not after it; `None` when it had learned
    /// none by then (it ran no Claude Code yet).
    pub fn conversation_at(&self, time: SystemTime) -> Option<&str> { conversation_at(&self.claude_sessions, time) }

    fn apply(&mut self, time: SystemTime, fields: &BTreeMap<String, String>) {
        let Some(event) = fields.get("RUSTAM_EVENT") else {
            return;
        };
        match event.as_str() {
            "start" => {
                self.started.get_or_insert(time);
                if let Some(v) = fields.get("RUSTAM_PROGRAM") {
                    self.program = Some(v.clone());
                }
                if let Some(v) = fields.get("RUSTAM_CWD") {
                    self.cwd = Some(v.clone());
                }
                if let Some(v) = fields.get("RUSTAM_LAUNCH_NAME") {
                    self.launch_name = Some(v.clone());
                }
                if let Some(v) = fields.get("RUSTAM_PID").and_then(|v| v.parse().ok()) {
                    self.pid = Some(v);
                }
            }
            "claude-session" => {
                if let Some(v) = fields.get("RUSTAM_CLAUDE_SESSION").filter(|v| !v.is_empty()) {
                    self.claude_session_id = Some(v.clone());
                    self.claude_sessions.push((time, v.clone()));
                }
            }
            "state" => {
                // Old records hold debug text instead of JSON: skip them and
                // keep the earlier state.
                if let Some(state) = fields
                    .get("RUSTAM_STATE")
                    .and_then(|v| serde_json::from_str::<ProgramState>(v).ok())
                {
                    self.state = Some(state);
                }
            }
            "alive" => {
                if let Some(alive) = fields
                    .get("RUSTAM_ALIVE")
                    .and_then(|v| serde_json::from_str::<Alive>(v).ok())
                {
                    self.alive = Some((time, alive));
                }
            }
            "end" => {
                let reason = fields.get("RUSTAM_REASON").cloned().unwrap_or_default();
                self.ended = Some((time, reason));
                self.last_screen = LastScreen::from_fields(fields);
            }
            _ => {}
        }
    }
}

/// Of the conversations a session learned (`SessionRecord::claude_sessions`, in time order), the one it ran at `time`.
pub fn conversation_at(learned: &[(SystemTime, String)], time: SystemTime) -> Option<&str> {
    learned.iter().rev().find(|(at, _)| *at <= time).map(|(_, id)| id.as_str())
}

/// Builds a record from the journal entries of ONE session in time order.
/// The id is taken from the first entry that has `RUSTAM_SESSION`.
pub fn fold(
    records: impl Iterator<Item = (SystemTime, BTreeMap<String, String>)>,
) -> Option<SessionRecord> {
    let mut out: Option<SessionRecord> = None;
    for (time, fields) in records {
        if out.is_none() {
            let id = fields.get("RUSTAM_SESSION")?.clone();
            out = Some(SessionRecord::new(id));
        }
        if let Some(record) = out.as_mut() {
            record.apply(time, &fields);
        }
    }
    out
}

/// Splits interleaved entries by `RUSTAM_SESSION` (order of first appearance)
/// and folds each group.
pub fn fold_all(
    records: impl Iterator<Item = (SystemTime, BTreeMap<String, String>)>,
) -> Vec<SessionRecord> {
    let mut order: Vec<String> = Vec::new();
    let mut groups: BTreeMap<String, Vec<Entry>> = BTreeMap::new();
    for (time, fields) in records {
        let Some(id) = fields.get("RUSTAM_SESSION").cloned() else {
            continue;
        };
        if !groups.contains_key(&id) {
            order.push(id.clone());
        }
        groups.entry(id).or_default().push((time, fields));
    }
    order
        .into_iter()
        .filter_map(|id| groups.remove(&id).and_then(|g| fold(g.into_iter())))
        .collect()
}

/// All records of one session, by `RUSTAM_SESSION=<id>`, in time order.
/// `None` means the journal holds nothing for this id.
pub fn read_session(id: &str) -> Result<Option<SessionRecord>, String> {
    let mut journal = Journal::open()?;
    journal.add_match(&format!("RUSTAM_SESSION={id}"))?;
    let entries = journal.read_all()?;
    Ok(fold(entries.into_iter()))
}

/// Sessions with a `start` record not older than `since`.
pub fn sessions_since(since: SystemTime) -> Result<Vec<SessionRecord>, String> {
    scan_since(since).map(|(sessions, _)| sessions)
}

/// Like [`sessions_since`], also returns how many journal entries were read.
pub fn scan_since(since: SystemTime) -> Result<(Vec<SessionRecord>, usize), String> {
    let mut journal = Journal::open()?;
    journal.add_match("SYSLOG_IDENTIFIER=rustam-session")?;
    let micros = since
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX));
    journal.seek_realtime(micros)?;
    let entries = journal.read_all()?;
    let count = entries.len();
    let sessions = fold_all(entries.into_iter())
        .into_iter()
        .filter(|s| s.started.is_some_and(|t| t >= since))
        .collect();
    Ok((sessions, count))
}

mod ffi {
    use super::{c_int, c_void};

    #[repr(C)]
    pub struct SdJournal {
        _private: [u8; 0],
    }

    pub const SD_JOURNAL_LOCAL_ONLY: c_int = 1;
    pub const SD_JOURNAL_CURRENT_USER: c_int = 8;

    #[link(name = "systemd")]
    unsafe extern "C" {
        pub fn sd_journal_open(ret: *mut *mut SdJournal, flags: c_int) -> c_int;
        pub fn sd_journal_close(j: *mut SdJournal);
        pub fn sd_journal_add_match(j: *mut SdJournal, data: *const c_void, size: usize) -> c_int;
        pub fn sd_journal_seek_realtime_usec(j: *mut SdJournal, usec: u64) -> c_int;
        pub fn sd_journal_next(j: *mut SdJournal) -> c_int;
        pub fn sd_journal_get_realtime_usec(j: *mut SdJournal, ret: *mut u64) -> c_int;
        pub fn sd_journal_enumerate_data(
            j: *mut SdJournal,
            data: *mut *const c_void,
            length: *mut usize,
        ) -> c_int;
        pub fn sd_journal_restart_data(j: *mut SdJournal);
    }
}

/// Owner of one `sd_journal` handle; closed on drop.
struct Journal {
    raw: *mut ffi::SdJournal,
}

fn check(code: c_int, what: &str) -> Result<c_int, String> {
    if code < 0 {
        Err(format!("{what}: {}", std::io::Error::from_raw_os_error(-code)))
    } else {
        Ok(code)
    }
}

impl Journal {
    fn open() -> Result<Self, String> {
        let mut raw: *mut ffi::SdJournal = std::ptr::null_mut();
        // SAFETY: `raw` is a valid out pointer; on success libsystemd stores a handle in it.
        let code = unsafe {
            ffi::sd_journal_open(
                &mut raw,
                ffi::SD_JOURNAL_LOCAL_ONLY | ffi::SD_JOURNAL_CURRENT_USER,
            )
        };
        check(code, "sd_journal_open")?;
        Ok(Self { raw })
    }

    fn add_match(&mut self, expr: &str) -> Result<(), String> {
        // SAFETY: `raw` is a live handle; the pointer/length pair describes `expr`,
        // which libsystemd copies before returning.
        let code = unsafe {
            ffi::sd_journal_add_match(self.raw, expr.as_ptr().cast::<c_void>(), expr.len())
        };
        check(code, "sd_journal_add_match").map(|_| ())
    }

    fn seek_realtime(&mut self, micros: u64) -> Result<(), String> {
        // SAFETY: `raw` is a live handle.
        let code = unsafe { ffi::sd_journal_seek_realtime_usec(self.raw, micros) };
        check(code, "sd_journal_seek_realtime_usec").map(|_| ())
    }

    /// Reads every entry from the current position to the end, once.
    fn read_all(&mut self) -> Result<Vec<Entry>, String> {
        let mut out = Vec::new();
        loop {
            // SAFETY: `raw` is a live handle.
            let moved = check(unsafe { ffi::sd_journal_next(self.raw) }, "sd_journal_next")?;
            if moved == 0 {
                return Ok(out);
            }
            let mut usec: u64 = 0;
            // SAFETY: `raw` is a live handle positioned on an entry; `usec` is a valid out pointer.
            let code = unsafe { ffi::sd_journal_get_realtime_usec(self.raw, &mut usec) };
            check(code, "sd_journal_get_realtime_usec")?;
            out.push((
                UNIX_EPOCH + Duration::from_micros(usec),
                self.current_fields()?,
            ));
        }
    }

    fn current_fields(&mut self) -> Result<BTreeMap<String, String>, String> {
        let mut fields = BTreeMap::new();
        // SAFETY: `raw` is a live handle positioned on an entry.
        unsafe { ffi::sd_journal_restart_data(self.raw) };
        loop {
            let mut data: *const c_void = std::ptr::null();
            let mut len: usize = 0;
            // SAFETY: `raw` is a live handle; both out pointers are valid.
            let code = unsafe { ffi::sd_journal_enumerate_data(self.raw, &mut data, &mut len) };
            if check(code, "sd_journal_enumerate_data")? == 0 {
                return Ok(fields);
            }
            // SAFETY: on a positive return libsystemd guarantees `data` points at `len`
            // readable bytes valid until the next call on this handle; they are copied below.
            let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), len) };
            if let Some(eq) = bytes.iter().position(|&b| b == b'=') {
                let name = String::from_utf8_lossy(&bytes[..eq]).into_owned();
                let value = String::from_utf8_lossy(&bytes[eq + 1..]).into_owned();
                fields.insert(name, value);
            }
        }
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        // SAFETY: `raw` came from a successful `sd_journal_open` and is closed exactly once.
        unsafe { ffi::sd_journal_close(self.raw) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn rec(
        secs: u64,
        id: &str,
        event: &str,
        extra: &[(&str, &str)],
    ) -> (SystemTime, BTreeMap<String, String>) {
        let mut m = BTreeMap::new();
        m.insert("RUSTAM_SESSION".to_string(), id.to_string());
        m.insert("RUSTAM_EVENT".to_string(), event.to_string());
        for (k, v) in extra {
            m.insert((*k).to_string(), (*v).to_string());
        }
        (at(secs), m)
    }

    const ALIVE: &str = r#"{"time":"t","processes":[{"pid":7,"comm":"sleep","detached":false}],"agents":{}}"#;

    fn start(secs: u64, id: &str) -> (SystemTime, BTreeMap<String, String>) {
        rec(
            secs,
            id,
            "start",
            &[
                ("RUSTAM_PROGRAM", "claude"),
                ("RUSTAM_PID", "42"),
                ("RUSTAM_CWD", "/tmp/x"),
                ("RUSTAM_LAUNCH_NAME", "work"),
            ],
        )
    }

    #[test]
    fn full_life() {
        let list = vec![
            start(10, "s1"),
            rec(11, "s1", "claude-session", &[("RUSTAM_CLAUDE_SESSION", "c-1")]),
            rec(12, "s1", "claude-session", &[("RUSTAM_CLAUDE_SESSION", "c-2")]),
            rec(13, "s1", "state", &[("RUSTAM_STATE", "\"Running\"")]),
            rec(14, "s1", "alive", &[("RUSTAM_ALIVE", ALIVE)]),
            rec(15, "s1", "end", &[("RUSTAM_REASON", "ProgramExited")]),
        ];
        let r = fold(list.into_iter()).unwrap();
        assert_eq!(r.id, "s1");
        assert_eq!(r.started, Some(at(10)));
        assert_eq!(r.program.as_deref(), Some("claude"));
        assert_eq!(r.cwd.as_deref(), Some("/tmp/x"));
        assert_eq!(r.launch_name.as_deref(), Some("work"));
        assert_eq!(r.pid, Some(42));
        assert_eq!(r.claude_session_id.as_deref(), Some("c-2"));
        assert_eq!(r.claude_sessions, vec![(at(11), "c-1".to_string()), (at(12), "c-2".to_string())]);
        assert_eq!((r.conversation_at(at(10)), r.conversation_at(at(11)), r.conversation_at(at(12)), r.conversation_at(at(20))), (None, Some("c-1"), Some("c-2"), Some("c-2")));
        assert_eq!(r.state, Some(ProgramState::Running));
        let (t, alive) = r.alive.unwrap();
        assert_eq!(t, at(14));
        assert_eq!(alive.processes[0].pid, 7);
        assert_eq!(r.ended, Some((at(15), "ProgramExited".to_string())));
    }

    #[test]
    fn the_end_record_gives_the_last_screen_and_an_old_one_gives_none() {
        let screen = "\x1b[0m\x1b[0;31mred\r\nидея\x1b[0m";
        let with = vec![
            start(1, "s"),
            rec(2, "s", "end", &[("RUSTAM_REASON", "ProgramExited"), ("RUSTAM_SCREEN_SIZE", "80x24"), ("RUSTAM_SCREEN", screen)]),
        ];
        let r = fold(with.into_iter()).unwrap();
        assert_eq!(r.last_screen, Some(LastScreen { cols: 80, rows: 24, bytes: screen.as_bytes().to_vec() }));
        let old = vec![start(1, "s"), rec(2, "s", "end", &[("RUSTAM_REASON", "ProgramExited")])];
        assert_eq!(fold(old.into_iter()).unwrap().last_screen, None);
        let bad = vec![start(1, "s"), rec(2, "s", "end", &[("RUSTAM_SCREEN_SIZE", "0x24"), ("RUSTAM_SCREEN", screen)])];
        assert_eq!(fold(bad.into_iter()).unwrap().last_screen, None);
    }

    #[test]
    fn a_screen_past_the_size_or_stream_limit_is_no_screen_and_the_rest_of_the_record_reads_as_before() {
        let end = |size: &str, screen: &str| {
            let rec = rec(2, "s", "end", &[("RUSTAM_REASON", "ProgramExited"), ("RUSTAM_SCREEN_SIZE", size), ("RUSTAM_SCREEN", screen)]);
            fold(vec![start(1, "s"), rec].into_iter()).unwrap()
        };
        let widest = format!("{MAX_COLS}x{MAX_ROWS}");
        assert!(end(&widest, "x").last_screen.is_some(), "the limit itself is a screen");
        for size in [format!("{}x24", MAX_COLS + 1), format!("80x{}", MAX_ROWS + 1), "65535x65535".to_string()] {
            let r = end(&size, "x");
            assert_eq!(r.last_screen, None, "{size}");
            assert_eq!(r.ended, Some((at(2), "ProgramExited".to_string())), "the rest of the record is kept");
        }
        let full = "a".repeat(rustam_proto::MAX_SCREEN_FIELD);
        assert!(end("80x24", &full).last_screen.is_some(), "the longest stream the session writes is a screen");
        let r = end("80x24", &format!("{full}a"));
        assert_eq!(r.last_screen, None);
        assert_eq!(r.ended, Some((at(2), "ProgramExited".to_string())));
    }

    #[test]
    fn no_end_means_none() {
        let r = fold(vec![start(1, "s")].into_iter()).unwrap();
        assert_eq!(r.ended, None);
    }

    #[test]
    fn unparsable_state_is_skipped_and_keeps_earlier() {
        let list = vec![
            start(1, "s"),
            rec(2, "s", "state", &[("RUSTAM_STATE", r#"{"Exited":{"code":3,"signal":null}}"#)]),
            rec(3, "s", "state", &[("RUSTAM_STATE", "Exited { code: Some(3), signal: None }")]),
            rec(4, "s", "state", &[("RUSTAM_STATE", "Working")]),
        ];
        let r = fold(list.into_iter()).unwrap();
        assert_eq!(
            r.state,
            Some(ProgramState::Exited {
                code: Some(3),
                signal: None
            })
        );
    }

    #[test]
    fn empty_is_none() {
        assert_eq!(fold(std::iter::empty()), None);
    }

    #[test]
    fn interleaved_sessions_are_split() {
        let list = vec![
            start(1, "a"),
            start(2, "b"),
            rec(3, "a", "end", &[("RUSTAM_REASON", "ProgramExited")]),
            rec(4, "b", "claude-session", &[("RUSTAM_CLAUDE_SESSION", "cb")]),
        ];
        let all = fold_all(list.into_iter());
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, "a");
        assert!(all[0].ended.is_some());
        assert_eq!(all[0].claude_session_id, None);
        assert_eq!(all[1].id, "b");
        assert!(all[1].ended.is_none());
        assert_eq!(all[1].claude_session_id.as_deref(), Some("cb"));
    }
}
