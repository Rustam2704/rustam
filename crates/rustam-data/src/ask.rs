//! Question sets Claude Code asks the owner: `rustam-ctl ask` writes a set, the window reads the sets of a session,
//! keeps the owner's draft next to each and removes a set once it is answered.
//!
//! Layout under the root (`$XDG_STATE_HOME/rustam/ask`): `<session>/<id>.json` is a set (pretty JSON of [`Input`]),
//! `<session>/<id>.answers.json` its draft, `<session>/own.cards.json` the owner's own cards for the session (his points
//! to send in one message; never a set). Files are written to a dotfile in the same folder and renamed into place, so
//! a reader sees a whole file or none, and dotfiles are never sets.
use std::{collections::HashMap, ffi::{CString, OsString}, fs, io::{self, Write}, os::{fd::{FromRawFd, OwnedFd}, unix::ffi::OsStrExt}, path::{Path, PathBuf}, time::{SystemTime, UNIX_EPOCH}};

use calloop::{generic::Generic, Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::import::rename_no_replace;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub short: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default)]
    pub multi: bool,
    /// Pictures shown under `short` (absolute paths); a click opens them in the window's viewer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
}

/// What `rustam-ctl ask` takes and what a set's file holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Input {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub questions: Vec<Question>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskSet { pub session: String, pub id: String, pub title: Option<String>, pub questions: Vec<Question> }

/// The owner's draft for a set; `answers[i]` is question `i` (missing entries = empty answer).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Draft {
    #[serde(default)]
    pub answers: Vec<Answer>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    #[serde(default)]
    pub chosen: Vec<usize>,
    #[serde(default)]
    pub text: String,
}

/// The owner's own cards of a session, in their order: each the text of one point or question of his, sent together
/// as one message. Written by the window alone; no file when there are none.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnCards {
    #[serde(default)]
    pub cards: Vec<String>,
}

const NO_QUESTIONS: &str = "no questions: \"questions\" must list at least one";
const ANSWERS: &str = ".answers.json";
/// The file of the owner's own cards in a session folder: not `<id>.json` of a set (a set id has no dot).
const CARDS: &str = "own.cards.json";

/// The JSON of a set, checked. Each error names its place: the field, or the question (1-based) and its option.
pub fn parse_input(bytes: &[u8]) -> Result<Input, String> {
    let value: Value = serde_json::from_slice(bytes).map_err(|e| format!("not valid JSON: {e}"))?;
    let Value::Object(mut map) = value else {
        return Err("not a JSON object: the input is {\"title\": ..., \"questions\": [...]}".into());
    };
    let title = match map.remove("title") {
        None | Some(Value::Null) => None,
        Some(v) => Some(serde_json::from_value::<String>(v).map_err(|e| format!("\"title\": {e}"))?),
    };
    let questions = match map.remove("questions") {
        None | Some(Value::Null) => Vec::new(),
        Some(v) => serde_json::from_value::<Vec<Value>>(v).map_err(|e| format!("\"questions\": {e}"))?,
    };
    if questions.is_empty() { return Err(NO_QUESTIONS.into()); }
    let questions = questions.into_iter().enumerate().map(|(i, v)| question(i + 1, v)).collect::<Result<Vec<_>, _>>()?;
    Ok(Input { title, questions })
}

fn question(n: usize, value: Value) -> Result<Question, String> {
    let q: Question = serde_json::from_value(value).map_err(|e| format!("question {n}: {e}"))?;
    if q.short.trim().is_empty() { return Err(format!("question {n}: \"short\" is empty")); }
    if let Some(m) = q.options.iter().position(|o| o.trim().is_empty()) {
        return Err(format!("question {n}, option {}: empty", m + 1));
    }
    if q.multi && q.options.is_empty() { return Err(format!("question {n}: \"multi\" without \"options\"")); }
    if let Some(m) = q.images.iter().position(|p| !p.starts_with('/')) {
        return Err(format!("question {n}, image {}: not an absolute path", m + 1));
    }
    Ok(q)
}

/// `$XDG_STATE_HOME/rustam/ask`, without the variable `$HOME/.local/state/rustam/ask`.
pub fn ask_root(env: &impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, String> {
    let base = match env("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(env("HOME").filter(|v| !v.is_empty()).ok_or("neither XDG_STATE_HOME nor HOME is set")?)
            .join(".local/state"),
    };
    Ok(base.join("rustam").join("ask"))
}

/// A session id (and a set id) that is one plain path part: `[A-Za-z0-9_-]`, 1 to 64 characters.
pub fn valid_session(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn invalid(what: &str, name: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, format!("invalid {what} {name:?}"))
}

fn session_dir(root: &Path, session: &str) -> io::Result<PathBuf> {
    if valid_session(session) { Ok(root.join(session)) } else { Err(invalid("session id", session)) }
}

fn checked_id(id: &str) -> io::Result<&str> {
    if valid_session(id) { Ok(id) } else { Err(invalid("set id", id)) }
}

/// The id of a set file's name: `<id>.json`, not a draft, not the owner's cards, not a dotfile.
fn set_id(name: &str) -> Option<&str> {
    if name.starts_with('.') || name.ends_with(ANSWERS) || name == CARDS { return None; }
    name.strip_suffix(".json").filter(|id| valid_session(id))
}

fn ignore_missing(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Writes `bytes` to `path` and puts them on the disk; `new` refuses a file that is already there.
fn write_synced(path: &Path, bytes: &[u8], new: bool) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true);
    if new { options.create_new(true); } else { options.create(true).truncate(true); }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn sync_dir(dir: &Path) {
    if let Ok(dir) = fs::File::open(dir) { let _ = dir.sync_all(); }
}

/// Writes a new set and returns its id, `<milliseconds of now, 13 digits>-<nnn>`: ids sort by time as strings. A set of
/// the same millisecond already there (or being written) takes the next `nnn`.
pub fn write_set(root: &Path, session: &str, input: &Input, now: SystemTime) -> io::Result<String> {
    let dir = session_dir(root, session)?;
    fs::create_dir_all(&dir)?;
    let mut bytes = serde_json::to_vec_pretty(input).map_err(io::Error::other)?;
    bytes.push(b'\n');
    let millis = now.duration_since(UNIX_EPOCH).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?.as_millis();
    for n in 0..=999u32 {
        let id = format!("{millis:013}-{n:03}");
        let temp = dir.join(format!(".{id}.tmp"));
        match write_synced(&temp, &bytes, true) {
            Ok(()) => {}
            // Another writer holds this id's temp file: its set takes this id.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => { let _ = fs::remove_file(&temp); return Err(e); }
        }
        match rename_no_replace(&temp, &dir.join(format!("{id}.json"))) {
            Ok(()) => { sync_dir(&dir); return Ok(id); }
            Err(e) => {
                let _ = fs::remove_file(&temp);
                if e.kind() != io::ErrorKind::AlreadyExists { return Err(e); }
            }
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("no free set id in {millis:013}-000 to -999")))
}

/// The sets of a session sorted by id, and a line `"<path>: <reason>"` for each file that is not a valid set.
pub fn read_sets(root: &Path, session: &str) -> (Vec<AskSet>, Vec<String>) {
    let (mut sets, mut log) = (Vec::new(), Vec::new());
    let Ok(dir) = session_dir(root, session) else { return (sets, log) };
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return (sets, log),
        Err(e) => { log.push(format!("{}: {e}", dir.display())); return (sets, log); }
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(set_id) else { continue };
        let path = entry.path();
        match fs::read(&path).map_err(|e| e.to_string()).and_then(|bytes| parse_input(&bytes)) {
            Ok(input) => sets.push(AskSet { session: session.into(), id: id.into(), title: input.title, questions: input.questions }),
            Err(reason) => log.push(format!("{}: {reason}", path.display())),
        }
    }
    sets.sort_by(|a, b| a.id.cmp(&b.id));
    log.sort();
    (sets, log)
}

/// The sessions that have a folder under the root, sorted.
pub fn sessions(root: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(root) else { return Vec::new() };
    let mut names: Vec<String> = entries.flatten()
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|entry| entry.file_name().to_str().filter(|name| valid_session(name)).map(str::to_owned))
        .collect();
    names.sort();
    names
}

/// The draft of a set; a missing or broken one is empty.
pub fn read_draft(root: &Path, session: &str, id: &str) -> Draft {
    let Ok(dir) = session_dir(root, session) else { return Draft::default() };
    let Ok(id) = checked_id(id) else { return Draft::default() };
    fs::read(dir.join(format!("{id}{ANSWERS}"))).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

/// Replaces the draft of a set.
pub fn write_draft(root: &Path, session: &str, id: &str, draft: &Draft) -> io::Result<()> {
    let dir = session_dir(root, session)?;
    let id = checked_id(id)?;
    let bytes = serde_json::to_vec_pretty(draft).map_err(io::Error::other)?;
    let temp = dir.join(format!(".{id}.answers.tmp"));
    if let Err(e) = write_synced(&temp, &bytes, false).and_then(|()| fs::rename(&temp, dir.join(format!("{id}{ANSWERS}")))) {
        let _ = fs::remove_file(&temp);
        return Err(e);
    }
    Ok(())
}

/// The owner's own cards of a session; a missing or broken file is none.
pub fn read_cards(root: &Path, session: &str) -> Vec<String> {
    let Ok(dir) = session_dir(root, session) else { return Vec::new() };
    fs::read(dir.join(CARDS)).ok().and_then(|bytes| serde_json::from_slice::<OwnCards>(&bytes).ok()).unwrap_or_default().cards
}

/// Replaces the owner's own cards of a session; none removes the file. The folder is made when it is not there yet.
pub fn write_cards(root: &Path, session: &str, cards: &[String]) -> io::Result<()> {
    let dir = session_dir(root, session)?;
    if cards.is_empty() { return ignore_missing(fs::remove_file(dir.join(CARDS))); }
    fs::create_dir_all(&dir)?;
    let bytes = serde_json::to_vec_pretty(&OwnCards { cards: cards.to_vec() }).map_err(io::Error::other)?;
    let temp = dir.join(".own.cards.tmp");
    if let Err(e) = write_synced(&temp, &bytes, false).and_then(|()| fs::rename(&temp, dir.join(CARDS))) {
        let _ = fs::remove_file(&temp);
        return Err(e);
    }
    Ok(())
}

/// The message of the owner's own cards: the empty ones left out; one card is its text as it is, several are a
/// numbered list with an empty line between the points and each point's further lines indented under its first.
pub fn own_text(cards: &[String]) -> String {
    let points: Vec<&str> = cards.iter().map(|c| c.trim_end()).filter(|c| !c.trim().is_empty()).collect();
    if let [one] = points.as_slice() { return (*one).to_owned(); }
    let items: Vec<String> = points.iter().enumerate().map(|(i, point)| {
        let mut lines = point.lines();
        let mut out = vec![format!("{}. {}", i + 1, lines.next().unwrap_or_default())];
        out.extend(lines.map(indent));
        out.join("\n")
    }).collect();
    items.join("\n\n")
}

/// Removes a set and its draft (the draft first: no draft is left without its set). Missing files are not an error.
pub fn remove_set(root: &Path, session: &str, id: &str) -> io::Result<()> {
    let dir = session_dir(root, session)?;
    let id = checked_id(id)?;
    ignore_missing(fs::remove_file(dir.join(format!("{id}{ANSWERS}"))))?;
    ignore_missing(fs::remove_file(dir.join(format!("{id}.json"))))
}

/// Removes the session's folder with everything in it. A missing one is not an error.
pub fn remove_session(root: &Path, session: &str) -> io::Result<()> {
    ignore_missing(fs::remove_dir_all(session_dir(root, session)?))
}

fn indent(line: &str) -> String {
    if line.trim().is_empty() { String::new() } else { format!("   {line}") }
}

/// The text the window sends back to Claude Code: each question with what was chosen and written.
pub fn answer_text(set: &AskSet, draft: &Draft) -> String {
    let header = match set.title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        Some(title) => format!("Answers to your questions: {title}"),
        None => "Answers to your questions:".into(),
    };
    let mut lines = vec![header, String::new()];
    let empty = Answer::default();
    for (i, question) in set.questions.iter().enumerate() {
        if i > 0 { lines.push(String::new()); }
        let mut short = question.short.trim_end().lines();
        lines.push(format!("{}. {}", i + 1, short.next().unwrap_or_default()));
        lines.extend(short.map(indent));
        let answer = draft.answers.get(i).unwrap_or(&empty);
        let chosen: Vec<&str> = question.options.iter().enumerate()
            .filter(|(n, _)| answer.chosen.contains(n)).map(|(_, option)| option.as_str()).collect();
        if !chosen.is_empty() { lines.push(format!("   Chosen: {}", chosen.join("; "))); }
        let text = answer.text.trim_end();
        lines.extend(text.lines().map(indent));
        if chosen.is_empty() && text.is_empty() { lines.push("   (no answer)".into()); }
    }
    lines.join("\n")
}

/// What changed under the root: the sets of one session, or anything (the event queue overflowed, the root went).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AskChange { Session(String), All }

const ROOT_MASK: u32 = libc::IN_CREATE | libc::IN_MOVED_TO | libc::IN_DELETE | libc::IN_MOVED_FROM;
const SESSION_MASK: u32 = libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE | libc::IN_DELETE | libc::IN_MOVED_FROM;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Watched { Root, Session(String) }

struct Watches { fd: i32, root: PathBuf, by_wd: HashMap<i32, Watched> }

impl Watches {
    fn add(&mut self, path: &Path, watched: Watched, mask: u32) -> io::Result<()> {
        let path = CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        // SAFETY: `fd` is our inotify descriptor and the C string lives through this call.
        let wd = unsafe { libc::inotify_add_watch(self.fd, path.as_ptr(), mask | libc::IN_ONLYDIR) };
        if wd < 0 { return Err(io::Error::last_os_error()); }
        self.by_wd.insert(wd, watched);
        Ok(())
    }

    /// Every session folder there is now; watching one again keeps its watch.
    fn add_sessions(&mut self) {
        for session in sessions(&self.root) {
            let path = self.root.join(&session);
            let _ = self.add(&path, Watched::Session(session), SESSION_MASK);
        }
    }

    /// A session folder moved away keeps its watch in the kernel: it is let go so its events are not read as this name.
    fn forget(&mut self, session: &str) {
        let gone: Vec<i32> = self.by_wd.iter().filter(|(_, w)| matches!(w, Watched::Session(s) if s == session)).map(|(wd, _)| *wd).collect();
        for wd in gone {
            self.by_wd.remove(&wd);
            // SAFETY: `fd` is our inotify descriptor; `wd` is a watch of it.
            unsafe { libc::inotify_rm_watch(self.fd, wd); }
        }
    }

    fn event(&mut self, wd: i32, mask: u32, name: &str, changes: &mut Vec<AskChange>) {
        let mut push = |change: AskChange| if !changes.contains(&change) { changes.push(change) };
        if mask & libc::IN_Q_OVERFLOW != 0 {
            self.add_sessions();
            push(AskChange::All);
            return;
        }
        let Some(watched) = self.by_wd.get(&wd).cloned() else { return };
        if mask & libc::IN_IGNORED != 0 {
            self.by_wd.remove(&wd);
            if watched == Watched::Root { push(AskChange::All); }
            return;
        }
        match watched {
            Watched::Root => {
                if mask & libc::IN_ISDIR == 0 || !valid_session(name) { return; }
                if mask & (libc::IN_CREATE | libc::IN_MOVED_TO) != 0 {
                    // Watched before it is announced: a set written in between is found when the session is read.
                    let path = self.root.join(name);
                    let _ = self.add(&path, Watched::Session(name.into()), SESSION_MASK);
                } else if mask & libc::IN_MOVED_FROM != 0 {
                    self.forget(name);
                }
                push(AskChange::Session(name.into()));
            }
            Watched::Session(session) => if set_id(name).is_some() { push(AskChange::Session(session)) },
        }
    }

    /// Every event waiting on the descriptor, as changes in their first order, each once.
    fn read(&mut self) -> Vec<AskChange> {
        const HEADER: usize = std::mem::size_of::<libc::inotify_event>();
        let mut changes = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            // SAFETY: the buffer is ours and `len` is its size.
            let n = unsafe { libc::read(self.fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted { continue; }
            let Ok(n) = usize::try_from(n) else { break };
            if n == 0 { break; }
            let mut at = 0;
            while at + HEADER <= n {
                // SAFETY: the kernel wrote a whole event header at `at`; it is read without assuming alignment.
                let event: libc::inotify_event = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(at).cast()) };
                let start = at + HEADER;
                let end = start + event.len as usize;
                let Some(name) = buf.get(start..end) else { break };
                let name = name.split(|b| *b == 0).next().unwrap_or_default();
                self.event(event.wd, event.mask, std::str::from_utf8(name).unwrap_or(""), &mut changes);
                at = end;
            }
        }
        if changes.contains(&AskChange::All) { changes = vec![AskChange::All]; }
        changes
    }
}

/// Watches the root for session folders and each session folder for its set files, and says which session changed.
/// Drafts and dotfiles (temp files) are not changes.
pub struct AskWatch<'l, D> {
    handle: LoopHandle<'l, D>,
    token: RegistrationToken,
}

impl<'l, D: 'l> AskWatch<'l, D> {
    /// `root` must exist; it is not created here.
    pub fn new(handle: &LoopHandle<'l, D>, root: &Path, mut on_change: impl FnMut(AskChange) + 'l) -> io::Result<Self> {
        // SAFETY: returns a new owned file descriptor or -1.
        let raw = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if raw < 0 { return Err(io::Error::last_os_error()); }
        // SAFETY: `raw` is a new descriptor nobody else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let mut watches = Watches { fd: raw, root: root.to_path_buf(), by_wd: HashMap::new() };
        watches.add(root, Watched::Root, ROOT_MASK)?;
        watches.add_sessions();
        let token = handle.insert_source(Generic::new(fd, Interest::READ, Mode::Level), move |_, _, _| {
            for change in watches.read() { on_change(change); }
            Ok(PostAction::Continue)
        }).map_err(|e| io::Error::other(e.error.to_string()))?;
        Ok(Self { handle: handle.clone(), token })
    }
}

impl<D> Drop for AskWatch<'_, D> {
    fn drop(&mut self) { self.handle.remove(self.token); }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;
    use calloop::EventLoop;
    use std::{cell::RefCell, rc::Rc, time::{Duration, Instant}};

    fn q(short: &str) -> Question { Question { short: short.into(), details: None, options: Vec::new(), multi: false, images: Vec::new() } }
    fn input() -> Input { Input { title: Some("Plan".into()), questions: vec![q("One?"), q("Two?")] } }
    fn at(millis: u64) -> SystemTime { UNIX_EPOCH + Duration::from_millis(millis) }
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    #[test]
    fn parse_good_and_minimal_input() {
        let full = br#"{"title": "Panel", "extra": 1, "questions": [
            {"short": "Which side?", "details": "Left or right", "options": ["Left", "Right"], "multi": true, "x": null},
            {"short": "Why?"}]}"#;
        let parsed = parse_input(full).unwrap();
        assert_eq!(parsed.title.as_deref(), Some("Panel"));
        assert_eq!(parsed.questions[0], Question { short: "Which side?".into(), details: Some("Left or right".into()),
            options: vec!["Left".into(), "Right".into()], multi: true, images: Vec::new() });
        assert_eq!(parsed.questions[1], q("Why?"));
        // Pictures under a question go through as they were given, and back out the same.
        let pictured = parse_input(br#"{"questions": [{"short": "Look", "images": ["/p/a.png", "/p/b.png"]}]}"#).unwrap();
        assert_eq!(pictured.questions[0].images, vec!["/p/a.png".to_owned(), "/p/b.png".to_owned()]);
        assert_eq!(serde_json::from_str::<Input>(&serde_json::to_string(&pictured).unwrap()).unwrap(), pictured);
        assert!(!serde_json::to_string(&input()).unwrap().contains("images"), "no pictures, no field");
        assert_eq!(parse_input(br#"{"questions": [{"short": "Only"}]}"#).unwrap(), Input { title: None, questions: vec![q("Only")] });
    }

    #[test]
    fn parse_errors_name_their_place() {
        let err = |s: &str| parse_input(s.as_bytes()).unwrap_err();
        assert!(err("{nope").starts_with("not valid JSON: "), "{}", err("{nope"));
        assert_eq!(err("{}"), NO_QUESTIONS);
        assert_eq!(err(r#"{"questions": []}"#), NO_QUESTIONS);
        assert_eq!(err(r#"{"questions": [{"short": "a"}, {"short": "  "}]}"#), "question 2: \"short\" is empty");
        assert_eq!(err(r#"{"questions": [{"short": "a"}, {"short": "b"}, {"short": "c", "options": [" ", "x"]}]}"#), "question 3, option 1: empty");
        assert_eq!(err(r#"{"questions": [{"short": "a", "multi": true}]}"#), "question 1: \"multi\" without \"options\"");
        assert_eq!(err(r#"{"questions": [{"short": "a"}, {"short": "b", "images": ["/p/a.png", "b.png"]}]}"#), "question 2, image 2: not an absolute path");
        assert_eq!(err(r#"{"questions": [{"short": "a"}, {"short": 5}]}"#), "question 2: invalid type: integer `5`, expected a string");
        assert_eq!(err(r#"{"questions": [{"details": "x"}]}"#), "question 1: missing field `short`");
        assert!(err(r#"{"questions": 3}"#).starts_with("\"questions\": invalid type"));
        assert!(err(r#"{"title": 3, "questions": [{"short": "a"}]}"#).starts_with("\"title\": invalid type"));
        assert!(err("[1]").starts_with("not a JSON object"));
    }

    #[test]
    fn root_and_session_ids() {
        let env = |pairs: &'static [(&'static str, &'static str)]| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| OsString::from(v));
        assert_eq!(ask_root(&env(&[("XDG_STATE_HOME", "/s"), ("HOME", "/h")])).unwrap(), PathBuf::from("/s/rustam/ask"));
        assert_eq!(ask_root(&env(&[("XDG_STATE_HOME", ""), ("HOME", "/h")])).unwrap(), PathBuf::from("/h/.local/state/rustam/ask"));
        assert!(ask_root(&env(&[])).is_err());
        assert!(valid_session("abc_DEF-123"));
        for bad in ["", "../x", "a/b", ".", "a b", &"x".repeat(65)] { assert!(!valid_session(bad), "{bad:?}") }
    }

    #[test]
    fn two_sets_of_one_millisecond_take_the_next_number() {
        let root = TestDir::new("ask", "write");
        let first = write_set(&root, "s1", &input(), at(1_700_000_000_123)).unwrap();
        let second = write_set(&root, "s1", &input(), at(1_700_000_000_123)).unwrap();
        assert_eq!((first.as_str(), second.as_str()), ("1700000000123-000", "1700000000123-001"));
        assert_eq!(names(&root.join("s1")), ["1700000000123-000.json", "1700000000123-001.json"], "no temp file left");
        let early = write_set(&root, "s1", &input(), at(5)).unwrap();
        assert_eq!(early, "0000000000005-000");
        let (sets, log) = read_sets(&root, "s1");
        assert!(log.is_empty(), "{log:?}");
        assert_eq!(sets.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), [early.as_str(), &first, &second], "sorted by time");
        assert_eq!(sets[0], AskSet { session: "s1".into(), id: early, title: Some("Plan".into()), questions: input().questions });
    }

    #[test]
    fn a_broken_set_is_skipped_and_named() {
        let root = TestDir::new("ask", "broken");
        write_set(&root, "s1", &input(), at(1)).unwrap();
        write_set(&root, "s1", &input(), at(3)).unwrap();
        let dir = root.join("s1");
        fs::write(dir.join("0000000000002-000.json"), b"{\"questions\": []}").unwrap();
        fs::write(dir.join("0000000000001-000.answers.json"), b"{}").unwrap();
        fs::write(dir.join(".0000000000004-000.tmp"), b"x").unwrap();
        fs::write(dir.join(".hidden.json"), b"x").unwrap();
        let (sets, log) = read_sets(&root, "s1");
        assert_eq!(sets.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["0000000000001-000", "0000000000003-000"]);
        assert_eq!(log, [format!("{}: {NO_QUESTIONS}", dir.join("0000000000002-000.json").display())]);
        assert_eq!(read_sets(&root, "missing"), (Vec::new(), Vec::new()));
        assert_eq!(read_sets(&root, "../s1"), (Vec::new(), Vec::new()));
        fs::create_dir(root.join("bad name")).unwrap();
        fs::write(root.join("file"), b"x").unwrap();
        assert_eq!(sessions(&root), ["s1"]);
        assert!(sessions(&root.join("none")).is_empty());
    }

    #[test]
    fn drafts_round_trip_and_a_broken_one_is_empty() {
        let root = TestDir::new("ask", "draft");
        let id = write_set(&root, "s1", &input(), at(1)).unwrap();
        assert_eq!(read_draft(&root, "s1", &id), Draft::default());
        let draft = Draft { answers: vec![Answer { chosen: vec![1], text: "because".into() }, Answer::default()] };
        write_draft(&root, "s1", &id, &draft).unwrap();
        assert_eq!(read_draft(&root, "s1", &id), draft);
        assert_eq!(names(&root.join("s1")), [format!("{id}.answers.json"), format!("{id}.json")], "no temp file left");
        assert_eq!(read_sets(&root, "s1").0.len(), 1, "a draft is not a set");
        fs::write(root.join("s1").join(format!("{id}.answers.json")), b"{broken").unwrap();
        assert_eq!(read_draft(&root, "s1", &id), Draft::default());
        assert_eq!(write_draft(&root, "../x", &id, &draft).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(write_draft(&root, "s1", "../x", &draft).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn own_cards_round_trip_are_not_a_set_and_none_is_no_file() {
        let root = TestDir::new("ask", "cards");
        assert!(read_cards(&root, "s1").is_empty());
        let cards = vec!["first\nsecond line".to_owned(), String::new(), "третий".to_owned()];
        write_cards(&root, "s1", &cards).unwrap();
        assert_eq!(read_cards(&root, "s1"), cards);
        assert_eq!(names(&root.join("s1")), [CARDS], "no temp file left");
        let id = write_set(&root, "s1", &input(), at(1)).unwrap();
        let (sets, log) = read_sets(&root, "s1");
        assert_eq!((sets.len(), log), (1, Vec::<String>::new()), "the cards' file is neither a set nor a broken one");
        assert_eq!(sets[0].id, id);
        write_cards(&root, "s1", &[]).unwrap();
        assert_eq!(names(&root.join("s1")), [format!("{id}.json")], "no cards: no file");
        write_cards(&root, "s1", &[]).unwrap();
        fs::write(root.join("s1").join(CARDS), b"{broken").unwrap();
        assert!(read_cards(&root, "s1").is_empty());
        assert_eq!(write_cards(&root, "../x", &cards).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn own_text_is_one_card_as_it_is_or_a_numbered_list() {
        let s = |v: &[&str]| v.iter().map(|t| t.to_string()).collect::<Vec<_>>();
        assert_eq!(own_text(&s(&["  just this\nand that\n\n"])), "  just this\nand that");
        assert_eq!(own_text(&s(&["", "only\n  two", "   "])), "only\n  two", "the empty ones do not count");
        assert_eq!(own_text(&s(&["первый пункт\nего вторая строка", "", "второй пункт\n\nпосле пустой"])),
            "1. первый пункт\n   его вторая строка\n\n2. второй пункт\n\n   после пустой");
        assert_eq!(own_text(&s(&["", " \n "])), "");
        assert_eq!(own_text(&[]), "");
    }

    #[test]
    fn removing_sets_and_sessions() {
        let root = TestDir::new("ask", "remove");
        let id = write_set(&root, "s1", &input(), at(1)).unwrap();
        let other = write_set(&root, "s1", &input(), at(2)).unwrap();
        write_draft(&root, "s1", &id, &Draft::default()).unwrap();
        remove_set(&root, "s1", &id).unwrap();
        assert_eq!(names(&root.join("s1")), [format!("{other}.json")]);
        remove_set(&root, "s1", &id).unwrap();
        remove_set(&root, "gone", &id).unwrap();
        fs::create_dir(root.join("x")).unwrap();
        assert_eq!(remove_set(&root, "../x", &id).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(remove_session(&root, "../x").unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(write_set(&root, "../x", &input(), at(1)).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        remove_session(&root, "s1").unwrap();
        assert!(!root.join("s1").exists() && root.join("x").exists());
        remove_session(&root, "s1").unwrap();
    }

    fn set(title: Option<&str>, questions: Vec<Question>) -> AskSet {
        AskSet { session: "s".into(), id: "1".into(), title: title.map(Into::into), questions }
    }

    #[test]
    fn answer_text_lists_each_question() {
        let pick = Question { short: "Side?".into(), details: Some("ignored".into()), options: vec!["Left".into(), "Right".into(), "Top".into()], multi: true, images: Vec::new() };
        let draft = Draft { answers: vec![
            Answer { chosen: vec![2, 0, 9], text: "both\n\n  and more  \n\n".into() },
            Answer { chosen: vec![], text: "  ".into() },
        ] };
        let text = answer_text(&set(Some("Panel"), vec![pick, q("Why?\nReally?"), q("Third?")]), &draft);
        assert_eq!(text, "Answers to your questions: Panel\n\n1. Side?\n   Chosen: Left; Top\n   both\n\n     and more\n\n2. Why?\n   Really?\n   (no answer)\n\n3. Third?\n   (no answer)");
        let only = Draft { answers: vec![Answer { chosen: vec![5], text: String::new() }] };
        assert_eq!(answer_text(&set(None, vec![q("One?")]), &only), "Answers to your questions:\n\n1. One?\n   (no answer)");
        let typed = Draft { answers: vec![Answer { chosen: vec![], text: "yes".into() }] };
        assert_eq!(answer_text(&set(None, vec![q("One?")]), &typed), "Answers to your questions:\n\n1. One?\n   yes");
    }

    type Seen = Rc<RefCell<Vec<AskChange>>>;
    fn until(loop_: &mut EventLoop<()>, done: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() { return false; }
            loop_.dispatch(Some(left), &mut ()).unwrap();
        }
        true
    }
    fn has(seen: &Seen, change: &AskChange) -> bool { seen.borrow().contains(change) }
    fn session(name: &str) -> AskChange { AskChange::Session(name.into()) }

    #[test]
    fn the_watch_names_the_session_of_a_set_and_ignores_drafts_and_dotfiles() {
        let root = TestDir::new("ask", "watch");
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let seen: Seen = Rc::new(RefCell::new(Vec::new()));
        let events = seen.clone();
        let _watch = AskWatch::new(&loop_.handle(), &root, move |change| events.borrow_mut().push(change)).unwrap();
        let id = write_set(&root, "s1", &input(), at(1)).unwrap();
        assert!(until(&mut loop_, || has(&seen, &session("s1"))), "a set in a new session folder is announced");
        // The folder's own watch is in place now: a second set comes through it.
        seen.borrow_mut().clear();
        write_set(&root, "s1", &input(), at(2)).unwrap();
        assert!(until(&mut loop_, || has(&seen, &session("s1"))), "a set in a known session folder is announced");
        seen.borrow_mut().clear();
        write_draft(&root, "s1", &id, &Draft { answers: vec![Answer::default()] }).unwrap();
        fs::write(root.join("s1/.note.json"), b"x").unwrap();
        write_cards(&root, "s1", &["mine".to_owned()]).unwrap();
        write_cards(&root, "s1", &[]).unwrap();
        // The marker: one queue keeps its order, so whatever the draft and the dotfile gave has been read once it comes.
        write_set(&root, "m", &input(), at(3)).unwrap();
        assert!(until(&mut loop_, || has(&seen, &session("m"))), "the marker came");
        assert!(!has(&seen, &session("s1")), "a draft, the owner's cards and a dotfile are not changes: {:?}", seen.borrow());
        seen.borrow_mut().clear();
        remove_session(&root, "s1").unwrap();
        assert!(until(&mut loop_, || has(&seen, &session("s1"))), "a removed session is announced");
        assert!(AskWatch::new(&loop_.handle(), &root.join("none"), |_| {}).is_err(), "the root must exist");
    }
}
