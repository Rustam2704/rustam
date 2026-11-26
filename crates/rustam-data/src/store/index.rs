use super::types::SessionMeta;
use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::HashMap, fs::{self, File}, io::{self, BufRead, BufReader, Read, Seek, SeekFrom}, path::{Path, PathBuf}, time::UNIX_EPOCH};

const FIRST: u64 = 256 * 1024;
const LAST: u64 = 512 * 1024;
const COUNT_LIMIT: u64 = 4 * 1024 * 1024;

/// Raised when `parse_session` records something new: entries written by an older version do not have it.
/// 5: `SessionMeta::name` (the `custom-title` name) apart from `title`; version 4 wrote that name into `title`.
/// 6: `SessionMeta::renamed_at` (when the owner renamed the conversation in Claude Code).
const CACHE_VERSION: u32 = 6;
#[derive(Default, Serialize, Deserialize)]
struct Cache { #[serde(default)] version: u32, entries: HashMap<PathBuf, Entry> }
#[derive(Serialize, Deserialize)]
struct Entry { mtime_ns: u128, size: u64, session: SessionMeta }

#[derive(Default, Debug)]
pub struct ScanStats { pub hits: usize, pub misses: usize }

pub fn scan(transcripts: &Path, cache_path: &Path) -> (Vec<SessionMeta>, ScanStats) {
    let dirs: Vec<PathBuf> = fs::read_dir(transcripts)
        .ok()
        .into_iter()
        .flat_map(|d| d.flatten())
        .filter(|e| e.path().is_dir())
        .map(|e| e.path())
        .collect();
    scan_project_dirs(&dirs, cache_path, true)
}

/// How many transcripts are parsed at once at most (the work is reading and JSON; more threads than this gain nothing
/// on the owner's disk and take the cores from the window).
const PARSERS: usize = 8;

/// `parse_session` of every path, answers in the order of `paths` (`None`: the transcript does not parse). One path or
/// none is parsed here; more are shared between up to `PARSERS` threads that end with the call.
fn parse_side_by_side(paths: &[&Path]) -> Vec<Option<SessionMeta>> {
    let workers = std::thread::available_parallelism().map_or(1, std::num::NonZero::get).min(PARSERS).min(paths.len());
    if workers <= 1 { return paths.iter().map(|p| parse_session(p).ok()).collect(); }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut out: Vec<Option<SessionMeta>> = vec![None; paths.len()];
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers).map(|_| scope.spawn(|| {
            let mut done = Vec::new();
            loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(path) = paths.get(i) else { break };
                done.push((i, parse_session(path).ok()));
            }
            done
        })).collect();
        // A parser that panicked leaves its transcripts unparsed (`None`), as a transcript that does not parse.
        for done in handles.into_iter().filter_map(|h| h.join().ok()) {
            for (i, session) in done { out[i] = session; }
        }
    });
    out
}

/// `write_cache = false` for the frequent main-thread title poll: it reads the cache but never rewrites it (fsync).
pub fn scan_project_dirs(dirs: &[PathBuf], cache_path: &Path, write_cache: bool) -> (Vec<SessionMeta>, ScanStats) {
    let mut cache: Cache = fs::read(cache_path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let mut stats = ScanStats::default();
    let mut changed = false; // an entry was added or replaced (a transcript that fails to parse changes nothing)
    if cache.version != CACHE_VERSION { cache = Cache { version: CACHE_VERSION, entries: HashMap::new() }; changed = true; }
    // The transcripts in the order the folders give them; what the cache knows is taken at once (`Some`), the rest is
    // parsed below.
    let mut found: Vec<(PathBuf, u128, u64, Option<SessionMeta>)> = Vec::new();
    for dir in dirs {
        if !dir.is_dir() { continue; }
        if let Ok(files) = fs::read_dir(dir) {
            for file in files.flatten() {
                let path = file.path();
                if path.extension().is_none_or(|e| e != "jsonl") { continue; }
                // `<id>.orphaned-<n>.jsonl`: what Claude Code sets aside from a transcript; not a session of its own
                if path.file_name().is_some_and(|n| n.to_string_lossy().contains(".orphaned-")) { continue; }
                let Ok(meta) = file.metadata() else { continue };
                let size = meta.len();
                let mtime_ns = meta.modified().ok().and_then(|v| v.duration_since(UNIX_EPOCH).ok()).map(|v| v.as_nanos()).unwrap_or(0);
                let known = cache.entries.get(&path).filter(|e| e.size == size && e.mtime_ns == mtime_ns).map(|e| e.session.clone());
                if known.is_some() { stats.hits += 1; } else { stats.misses += 1; }
                found.push((path, mtime_ns, size, known));
            }
        }
    }
    // A first start (or a new cache version) parses every transcript: the files are independent, so the misses are
    // parsed side by side and the list is ready in a fraction of the time one thread took (3–5 s for 350 transcripts).
    let misses: Vec<&Path> = found.iter().filter(|f| f.3.is_none()).map(|f| f.0.as_path()).collect();
    let mut parsed = parse_side_by_side(&misses).into_iter();
    let mut newest: HashMap<String, SessionMeta> = HashMap::new();
    for (path, mtime_ns, size, known) in found {
        let session = match known {
            Some(session) => session,
            None => {
                let Some(Some(session)) = parsed.next() else { continue };
                cache.entries.insert(path, Entry { mtime_ns, size, session: session.clone() });
                changed = true;
                session
            }
        };
        match newest.get(&session.id) {
            Some(old) if old.last_activity >= session.last_activity => {},
            _ => { newest.insert(session.id.clone(), session); }
        }
    }
    let initial_len = cache.entries.len();
    cache.entries.retain(|path, _| path.exists());
    let pruned = cache.entries.len() != initial_len;
    if write_cache && (changed || pruned) {
        if let Some(parent) = cache_path.parent() { let _ = fs::create_dir_all(parent); }
        if let Ok(data) = serde_json::to_vec(&cache) { let _ = super::atomic_write(cache_path, &data); }
    }
    let mut sessions: Vec<_> = newest.into_values().collect();
    sessions.sort_by_key(|a| std::cmp::Reverse(a.last_activity));
    (sessions, stats)
}

#[derive(Default)]
struct ParseState {
    cwd: Option<PathBuf>, first: String, last: String, title: String,
    /// The name the conversation was given (`claude --name`, which the window passes to every session it starts, or
    /// Claude Code's `/rename`): Claude Code keeps it in `custom-title` records. Kept apart from the generated title
    /// (`SessionMeta::name`), as the old hub kept its name apart from `meta.title`.
    custom: String,
    /// The last change of the name seen (`SessionMeta::renamed_at`): the name it changed to and the time of the last
    /// record before it in the same read window. A change in the gap between the head and the tail of a big transcript
    /// is seen at the tail's first record of the new name: its time is the latest the change can have (Claude Code
    /// writes the name again every few dozen records, so a change is seldom far before it); with no record that has a
    /// time before it in the window, the change has none. The windows overlap in a small transcript: a window starts
    /// over from its own records.
    renamed: Option<(String, Option<i64>)>,
    /// Of the window being read: its last name (`custom-title`) and the time of its last record that has one.
    window_custom: Option<String>, window_time: Option<i64>,
    /// The last change of the name has met no record with a time yet: the next one, when it is `/rename`'s own record,
    /// gives the change its time (`is_rename_command`).
    rename_open: bool,
    started: Option<DateTime<Utc>>, activity: Option<DateTime<Utc>>,
    branch: Option<String>, count: i32,
    /// Records of a `claude -p` run / of a claude in a terminal were seen (`entrypoint`).
    sdk: bool, cli: bool,
}

fn text_of(item: &Value, kind: &str) -> String {
    let Some(content) = item.get("message").and_then(|m| m.get("content")) else { return String::new() };
    if kind == "user" { if let Some(s) = content.as_str() { return s.to_owned(); } }
    content.as_array().map(|blocks| blocks.iter().filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|b| b.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join(" ")).unwrap_or_default()
}
fn compact(s: &str, max: usize) -> String { s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(max).collect() }
/// The name a `custom-title` record gives the conversation (blank names are no name).
fn custom_title(item: &Value, kind: &str) -> Option<String> {
    if kind != "custom-title" { return None; }
    item.get("customTitle").and_then(Value::as_str).map(|t| compact(t, 200)).filter(|t| !t.is_empty())
}
/// Claude Code's record of the owner's `/rename` (`system`, `local_command`, its `<command-name>`).
fn is_rename_command(item: &Value) -> bool {
    item.get("type").and_then(Value::as_str) == Some("system")
        && item.get("subtype").and_then(Value::as_str) == Some("local_command")
        && item.get("content").and_then(Value::as_str).is_some_and(|c| c.contains("<command-name>/rename</command-name>"))
}
fn absorb(state: &mut ParseState, item: &Value, first_window: bool, count: bool) {
    if first_window {
        if state.cwd.is_none() { state.cwd = item.get("cwd").and_then(Value::as_str).map(PathBuf::from); }
        if state.branch.is_none() { state.branch = item.get("gitBranch").and_then(Value::as_str).map(str::to_owned); }
    }
    if let Some(t) = item.get("timestamp").and_then(super::timestamp::parse) {
        // `/rename` in Claude Code writes the new `custom-title` first and then, as the next record with a time, its own
        // `local_command` record: that is the time the owner renamed it, not the turn before (a window's Rename…
        // written just before it would else be later and win over the owner's last action).
        if std::mem::take(&mut state.rename_open) && is_rename_command(item) {
            if let Some((_, at)) = state.renamed.as_mut() { *at = Some(t.timestamp_millis()); }
        }
        if first_window && state.started.is_none() { state.started = Some(t); }
        state.activity = Some(state.activity.map_or(t, |a| a.max(t)));
        state.window_time = Some(t.timestamp_millis());
    }
    match item.get("entrypoint").and_then(Value::as_str) { Some("sdk-cli") => state.sdk = true, Some("cli") => state.cli = true, _ => {} }
    let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
    if kind == "ai-title" { if let Some(t) = item.get("aiTitle").and_then(Value::as_str) { state.title = compact(t, 200); } }
    if let Some(t) = custom_title(item, kind) {
        // The name before this record: this window's last, else the one an earlier window ended with.
        let before = state.window_custom.as_deref().or_else(|| Some(state.custom.as_str()).filter(|c| !c.is_empty()));
        if before.is_some_and(|before| before != t) {
            state.renamed = Some((t.clone(), state.window_time));
            state.rename_open = true;
        }
        state.window_custom = Some(t.clone());
        state.custom = t;
    }
    if !matches!(kind, "user" | "assistant") || item.get("isMeta").and_then(Value::as_bool) == Some(true) { return; }
    let text = text_of(item, kind);
    if text.trim().is_empty() { return; }
    if count { state.count += 1; }
    let Some(said) = said(item, kind, &text) else { return };
    if first_window && kind == "user" && state.first.is_empty() { state.first = compact(&said, 4096); }
    state.last = compact(&said, 200);
}
/// What a turn says to a reader of the list: its text without the `<system-reminder>` blocks. None for a turn that is
/// only Claude Code's own record (`SERVICE`, the summary a compaction leaves): such a turn is counted as a message, but
/// it is neither the first prompt nor the last text of the conversation.
fn said(item: &Value, kind: &str, text: &str) -> Option<String> {
    if item.get("isCompactSummary").and_then(Value::as_bool) == Some(true) { return None; }
    let text = super::transcript::strip_reminders(text);
    // The records stand in the user's place only: an answer that begins with such a tag is the answer's own text.
    let record = kind == "user" && super::transcript::is_service_record(&text);
    (!text.trim().is_empty() && !record).then_some(text)
}
fn read_first(path: &Path, state: &mut ParseState) -> io::Result<()> {
    let file = File::open(path)?;
    (state.window_custom, state.window_time, state.rename_open) = (None, None, false);
    let mut reader = BufReader::new(file.take(COUNT_LIMIT));
    let mut line = Vec::new();
    let mut total = 0u64;
    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 { break; }
        total += n as u64;
        if line.last() != Some(&b'\n') { break; }
        if let Ok(item) = serde_json::from_slice::<Value>(&line) { absorb(state, &item, true, false); }
        if total >= FIRST { break; }
    }
    Ok(())
}
fn read_window(path: &Path, start: u64, limit: u64, skip_partial: bool, state: &mut ParseState, first: bool, count: bool) -> io::Result<()> {
    let mut file = File::open(path)?;
    let partial = if skip_partial && start > 0 {
        file.seek(SeekFrom::Start(start - 1))?;
        let mut before = [0];
        file.read_exact(&mut before)?;
        before[0] != b'\n'
    } else { false };
    file.seek(SeekFrom::Start(start))?;
    (state.window_custom, state.window_time, state.rename_open) = (None, None, false);
    let mut reader = BufReader::new(file.take(limit));
    let mut line = Vec::new();
    if partial { reader.read_until(b'\n', &mut line)?; }
    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 { break; }
        if line.last() != Some(&b'\n') { break; }
        if let Ok(item) = serde_json::from_slice::<Value>(&line) { absorb(state, &item, first, count); }
    }
    Ok(())
}
pub fn parse_session(path: &Path) -> io::Result<SessionMeta> {
    let size = fs::metadata(path)?.len();
    let mut state = ParseState::default();
    read_first(path, &mut state)?;
    read_window(path, size.saturating_sub(LAST), LAST.min(size), size > LAST, &mut state, false, false)?;
    if size < COUNT_LIMIT {
        let mut counter = ParseState::default();
        // The pass that counts reads the whole file: the first prompt it meets is the conversation's when the first
        // window held none (its records were Claude Code's own, or one record filled it) — else the title is the file's id.
        read_window(path, 0, size, false, &mut counter, true, true)?;
        state.count = counter.count;
        if state.first.is_empty() { state.first = counter.first; }
    } else { state.count = -1; }
    let id = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let activity = state.activity.or(state.started).unwrap_or_else(|| Utc.timestamp_opt(0,0).single().unwrap());
    let started = state.started.unwrap_or(activity);
    let first = state.first;
    // A summary run of the window is known by how it is started, not by its prompt (RU-105, the owner's own prompt of
    // Settings → Prompts): `claude -p … --no-session-persistence` (`summary::run`) leaves no transcript, and a `-p` run
    // that did leave one has only `sdk-cli` records, so it is `headless` and listed nowhere. A conversation of a terminal
    // that begins with the summary's words is the owner's, not a delegate's.
    let delegate = first.starts_with("You are a delegate")
        || first.starts_with("You are an analyst delegate");
    let title = if !state.title.is_empty() { state.title } else if !first.is_empty() { compact(&first, 80) } else { id.clone() };
    let renamed_at = state.renamed.filter(|(to, _)| *to == state.custom).and_then(|(_, at)| at);
    Ok(SessionMeta { id, path: path.to_path_buf(), cwd: state.cwd.unwrap_or_default(), title, name: state.custom, renamed_at, first_prompt: first, last_text: state.last, last_activity: activity, started, git_branch: state.branch, msg_count: state.count, bytes: size, is_delegate: delegate, headless: state.sdk && !state.cli })
}

/// Read the generated title from the tail of a transcript without loading the whole file.
pub fn ai_title(path: &Path) -> Option<String> {
    let size = fs::metadata(path).ok()?.len();
    let start = size.saturating_sub(LAST);
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut reader = BufReader::new(file.take(LAST));
    let mut line = Vec::new();
    if start > 0 { reader.read_until(b'\n', &mut line).ok()?; }
    let mut title = None;
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line).ok()? == 0 { break; }
        if line.last() != Some(&b'\n') { break; }
        let Ok(item) = serde_json::from_slice::<Value>(&line) else { continue; };
        if item.get("type").and_then(Value::as_str) == Some("ai-title") {
            if let Some(value) = item.get("aiTitle").and_then(Value::as_str) { title = Some(compact(value, 200)); }
        }
    }
    title
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A session the window started is `claude --name p1-2`: Claude Code writes the name as `custom-title` records (at the
    /// start and again later). Once the session has ended, its saved row and reader keep that name, not the first
    /// request (the old hub kept the name it started the session with); a generated title does not replace it.
    #[test]
    fn the_name_given_to_the_session_is_the_title_of_the_saved_conversation() {
        let dir = crate::test_dir::TestDir::new("index", "custom-title");
        let path = dir.join("named.jsonl");
        let name = |n: &str| format!("{{\"type\":\"custom-title\",\"customTitle\":\"{n}\",\"sessionId\":\"x\"}}\n");
        let turn = |kind: &str, text: &str| format!("{{\"cwd\":\"/tmp\",\"type\":\"{kind}\",\"timestamp\":\"2026-11-25T23:38:00Z\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"{text}\"}}]}}}}\n");
        let ai = "{\"type\":\"ai-title\",\"aiTitle\":\"Single word reply\"}\n".to_string();
        fs::write(&path, [name("p1-2"), turn("user", "Reply with the single word: two"), turn("assistant", "two"), ai.clone(), name("p1-2")].concat()).unwrap();
        let meta = parse_session(&path).unwrap();
        assert_eq!((meta.name.as_str(), meta.shown_name(None)), ("p1-2", "p1-2"), "the name is the first line");
        assert_eq!(meta.title, "Single word reply", "the generated title is kept apart, not replaced by the name");
        assert_eq!(meta.first_prompt, "Reply with the single word: two", "the first request stays what it was");
        assert_eq!(ai_title(&path).as_deref(), Some("Single word reply"), "the live session's title poll is the title, not the name");
        assert_eq!(meta.shown_name(Some(("Mine", None))), "Mine", "the hub's own name of the conversation goes first");
        assert_eq!(meta.renamed_at, None, "the name of the start, written again, is no rename");
        // `/rename` later in the conversation: the last name wins; a blank name is no name
        fs::write(&path, [name("p1-2"), turn("user", "hello"), name("renamed"), name("  ")].concat()).unwrap();
        let meta = parse_session(&path).unwrap();
        assert_eq!((meta.name.as_str(), meta.title.as_str()), ("renamed", "hello"));
        let hello_at = Utc.with_ymd_and_hms(2026, 11, 25, 23, 38, 0).unwrap().timestamp_millis();
        assert_eq!(meta.renamed_at, Some(hello_at), "renamed after the turn before it");
        // without a name the generated title and then the first request are the title, as before
        fs::write(&path, [turn("user", "hello"), ai].concat()).unwrap();
        let meta = parse_session(&path).unwrap();
        assert_eq!((meta.name.as_str(), meta.title.as_str(), meta.shown_name(None)), ("", "Single word reply", "Single word reply"));
        fs::write(&path, turn("user", "hello")).unwrap();
        assert_eq!(parse_session(&path).unwrap().title, "hello");
    }

    /// w7-livefix A1 (live w6live4): Rename… → `win-name-a` in the window, then `/rename cc-name-b` in Claude Code with no
    /// turn between: Claude Code writes both `custom-title` records and then `/rename`'s `local_command` record. The
    /// change has the time of that record, so once the program has ended the owner's last action (`/rename`) still wins
    /// over the window's earlier Rename…; it had the turn's time before it, earlier than Rename…, and the tab went back.
    #[test]
    fn a_rename_in_claude_code_has_the_time_of_its_own_command_record() {
        let dir = crate::test_dir::TestDir::new("index", "rename-command");
        let path = dir.join("renamed.jsonl");
        let name = |n: &str| format!("{{\"type\":\"custom-title\",\"customTitle\":\"{n}\",\"sessionId\":\"x\"}}\n");
        let turn = |at: &str| format!("{{\"cwd\":\"/tmp\",\"type\":\"user\",\"timestamp\":\"{at}\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"Reply with the single word: pong\"}}]}}}}\n");
        let command = |what: &str, at: &str| format!("{{\"type\":\"system\",\"subtype\":\"local_command\",\"content\":\"<command-name>/{what}</command-name>\\n <command-args>cc-name-b</command-args>\",\"timestamp\":\"{at}\"}}\n");
        let at = |s: &str| s.parse::<DateTime<Utc>>().unwrap().timestamp_millis();
        fs::write(&path, [name("p1-4"), turn("2026-11-26T02:44:32.088Z"), name("p1-4"), name("win-name-a"), name("cc-name-b"),
            command("rename", "2026-11-26T02:44:43.420Z"), turn("2026-11-26T02:44:49.430Z")].concat()).unwrap();
        let meta = parse_session(&path).unwrap();
        assert_eq!((meta.name.as_str(), meta.renamed_at), ("cc-name-b", Some(at("2026-11-26T02:44:43.420Z"))));
        let window_rename = Some(at("2026-11-26T02:44:38Z"));
        assert_eq!(meta.shown_name(Some(("win-name-a", window_rename))), "cc-name-b", "the owner's last action wins after the end");
        // a window's Rename… alone (no command record after it) keeps the time of the turn before it
        fs::write(&path, [name("p1-4"), turn("2026-11-26T02:44:32.088Z"), name("win-name-a"), command("clear", "2026-11-26T02:44:43.420Z")].concat()).unwrap();
        assert_eq!(parse_session(&path).unwrap().renamed_at, Some(at("2026-11-26T02:44:32.088Z")), "another command is no rename");
    }

    /// p-names: the time of a rename in a big transcript, of which the head and the tail are read: a `/rename` in the
    /// tail has the time of the turn before it, also when the name before it is only in the head; one in the gap between
    /// the windows has the time of the turn before the tail's first record of the new name (the latest it can have).
    #[test]
    fn a_rename_has_the_time_of_the_turn_before_it_when_a_read_window_holds_it() {
        let dir = crate::test_dir::TestDir::new("index", "renamed-at");
        let path = dir.join("big.jsonl");
        let name = |n: &str| format!("{{\"type\":\"custom-title\",\"customTitle\":\"{n}\",\"sessionId\":\"x\"}}\n");
        let turn = |at: &str| format!("{{\"cwd\":\"/tmp\",\"type\":\"user\",\"timestamp\":\"{at}\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"{}\"}}]}}}}\n", "x".repeat(2000));
        let pad = |n: usize, at: &str| (0..n).map(|_| turn(at)).collect::<String>();
        let at = |s: &str| s.parse::<DateTime<Utc>>().unwrap().timestamp_millis();
        // in the tail window
        fs::write(&path, [name("p-1"), pad(400, "2026-11-26T01:00:00Z"), turn("2026-11-26T02:00:00Z"), name("mine"), name("mine")].concat()).unwrap();
        let meta = parse_session(&path).unwrap();
        assert_eq!((meta.name.as_str(), meta.renamed_at), ("mine", Some(at("2026-11-26T02:00:00Z"))));
        // in the gap between the head and the tail
        fs::write(&path, [name("p-1"), pad(200, "2026-11-26T01:00:00Z"), name("mine"), pad(300, "2026-11-26T02:00:00Z"), name("mine"), turn("2026-11-26T03:00:00Z")].concat()).unwrap();
        let meta = parse_session(&path).unwrap();
        assert_eq!((meta.name.as_str(), meta.renamed_at), ("mine", Some(at("2026-11-26T02:00:00Z"))));
        // the same name written again in the tail is no rename
        fs::write(&path, [name("mine"), pad(400, "2026-11-26T01:00:00Z"), name("mine"), turn("2026-11-26T03:00:00Z"), name("mine")].concat()).unwrap();
        assert_eq!(parse_session(&path).unwrap().renamed_at, None);
    }

    #[test]
    fn the_first_and_last_text_are_what_was_said_not_the_records_of_claude_code() {
        let dir = std::env::temp_dir().join(format!("hub-said-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.jsonl");
        let turn = |kind: &str, extra: &str, text: &str| format!("{{\"cwd\":\"/tmp\",\"type\":\"{kind}\",{extra}\"timestamp\":\"2026-11-22T00:00:00Z\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"{text}\"}}]}}}}\n");
        let lines = [
            turn("user", "", "<command-name>/clear</command-name>"),
            turn("user", "\"isCompactSummary\":true,", "This session is being continued from a previous conversation"),
            turn("user", "", "<system-reminder>be brief</system-reminder>build the list"),
            turn("assistant", "", "The list is built"),
            turn("user", "", "<task-notification><status>completed</status></task-notification>"),
            turn("user", "", "  <system-reminder>the date changed</system-reminder>"),
            turn("user", "", "<local-command-stdout>ok</local-command-stdout>"),
            turn("user", "", "<local-command-caveat>Caveat: the messages below were generated by the user</local-command-caveat>"),
            turn("user", "", "<command-message>exit</command-message>"),
            turn("user", "", "<bash-input>ls</bash-input>"),
            turn("user", "", "<bash-stdout>a b</bash-stdout>"),
            turn("user", "", "<command-name>/exit</command-name>"),
        ];
        fs::write(&path, lines.concat()).unwrap();
        let meta = parse_session(&path).unwrap();
        assert_eq!(meta.first_prompt, "build the list", "the first prompt is the first thing the owner said");
        assert_eq!(meta.title, "build the list");
        assert_eq!(meta.last_text, "The list is built", "a notification and a reminder after the answer do not replace it");
        assert_eq!(meta.msg_count, 12, "every turn is still counted");
        fs::write(&path, [turn("user", "", "show the tag"), turn("assistant", "", "<bash-input> is the tag")].concat()).unwrap();
        assert_eq!(parse_session(&path).unwrap().last_text, "<bash-input> is the tag", "an answer that begins with a tag is an answer");
        // Each kind of record alone, after a real exchange: none of them becomes the last text.
        for tag in crate::store::transcript::SERVICE {
            let record = format!("{tag}>x");
            fs::write(&path, [turn("user", "", "hello"), turn("user", "", &record)].concat()).unwrap();
            let meta = parse_session(&path).unwrap();
            assert_eq!((meta.title.as_str(), meta.last_text.as_str()), ("hello", "hello"), "{tag}");
        }
        let _ = fs::remove_dir_all(dir);
    }

    /// RU-105: a summary run is known by how the window starts it (`claude -p`: `sdk-cli` records, `headless`), whatever
    /// its prompt — the default one or the owner's own from Settings → Prompts. The default prompt's words at the start
    /// of a conversation in a terminal do not make it a delegate's (before, the start of the prompt did).
    #[test]
    fn a_summary_run_is_known_by_its_start_not_by_its_prompt() {
        let dir = crate::test_dir::TestDir::new("index", "summary-run");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.jsonl");
        let record = |entrypoint: &str, text: &str| format!("{{\"cwd\":\"/tmp\",\"entrypoint\":\"{entrypoint}\",\"type\":\"user\",\"timestamp\":\"2026-10-30T00:00:00Z\",\"message\":{{\"content\":\"{text}\"}}}}\n");
        for prompt in [super::super::summary::PROMPT, "Describe this project in two sentences for my list."] {
            fs::write(&path, record("sdk-cli", prompt)).unwrap();
            assert!(parse_session(&path).unwrap().headless, "a -p run is not listed: {prompt}");
        }
        fs::write(&path, record("cli", super::super::summary::PROMPT)).unwrap();
        let meta = parse_session(&path).unwrap();
        assert!(!meta.headless && !meta.is_delegate, "the owner's conversation that begins with the summary's words is his");
    }

    #[test]
    fn a_claude_p_run_is_headless_until_it_is_continued_in_a_terminal() {
        let dir = crate::test_dir::TestDir::new("index", "headless-run");
        fs::create_dir_all(&dir).unwrap();
        let record = |entrypoint: &str| format!("{{\"cwd\":\"/tmp\",\"entrypoint\":\"{entrypoint}\",\"type\":\"user\",\"timestamp\":\"2026-11-12T00:00:00Z\",\"message\":{{\"content\":\"hello\"}}}}\n");
        let path = dir.join("session.jsonl");
        fs::write(&path, record("sdk-cli")).unwrap();
        assert!(parse_session(&path).unwrap().headless);
        fs::write(&path, record("cli")).unwrap();
        assert!(!parse_session(&path).unwrap().headless);
        fs::write(&path, format!("{}{}", record("sdk-cli"), record("cli"))).unwrap();
        assert!(!parse_session(&path).unwrap().headless, "the owner took it over in a terminal");
        fs::write(&path, "{\"cwd\":\"/tmp\",\"type\":\"user\",\"timestamp\":\"2026-11-12T00:00:00Z\",\"message\":{\"content\":\"hello\"}}\n").unwrap();
        assert!(!parse_session(&path).unwrap().headless, "a record without the field (an older Claude Code) hides nothing");
    }

    #[test]
    fn cache_prunes_deleted_transcripts() {
        let root = crate::test_dir::TestDir::new("index", "cache-prune");
        fs::create_dir_all(&root).unwrap();
        let proj = root.join("transcripts/proj");
        fs::create_dir_all(&proj).unwrap();
        let f1 = proj.join("one.jsonl");
        let f2 = proj.join("two.jsonl");
        fs::write(&f1, "{\"cwd\":\"/tmp\",\"type\":\"user\",\"timestamp\":\"2026-10-30T00:00:00Z\",\"message\":{\"content\":\"1\"}}\n").unwrap();
        fs::write(&f2, "{\"cwd\":\"/tmp\",\"type\":\"user\",\"timestamp\":\"2026-10-30T00:00:00Z\",\"message\":{\"content\":\"2\"}}\n").unwrap();
        let cache_file = root.join("cache.json");
        let (sessions, stats) = scan(&root.join("transcripts"), &cache_file);
        assert_eq!(sessions.len(), 2);
        assert_eq!(stats.misses, 2);
        let cache: Cache = serde_json::from_slice(&fs::read(&cache_file).unwrap()).unwrap();
        assert_eq!(cache.entries.len(), 2);

        fs::remove_file(&f1).unwrap();
        let (sessions_after, stats_after) = scan(&root.join("transcripts"), &cache_file);
        assert_eq!(sessions_after.len(), 1);
        assert_eq!(stats_after.hits, 1);
        assert_eq!(stats_after.misses, 0);

        let cache_after: Cache = serde_json::from_slice(&fs::read(&cache_file).unwrap()).unwrap();
        assert_eq!(cache_after.entries.len(), 1);
        assert!(!cache_after.entries.contains_key(&f1));
        assert!(cache_after.entries.contains_key(&f2));
    }

    /// A first scan parses its transcripts side by side: every one is in the answer and in the cache under its own
    /// path, a transcript that does not parse is left out without taking a neighbour's place, and the second scan (all
    /// from the cache) gives the same list.
    #[test]
    fn a_first_scan_parses_side_by_side_and_answers_as_the_cache_does() {
        let root = std::env::temp_dir().join(format!("hub-scan-parallel-{}", std::process::id()));
        let proj = root.join("transcripts/proj");
        fs::create_dir_all(&proj).unwrap();
        for n in 0..40 {
            let line = format!("{{\"cwd\":\"/tmp/p{n}\",\"sessionId\":\"s{n}\",\"type\":\"user\",\"timestamp\":\"2026-10-30T00:00:{:02}Z\",\"message\":{{\"content\":\"m{n}\"}}}}\n", n % 60);
            fs::write(proj.join(format!("s{n}.jsonl")), line).unwrap();
        }
        fs::create_dir_all(proj.join("broken.jsonl")).unwrap(); // a folder with a transcript's name cannot be parsed
        let cache_file = root.join("cache.json");
        let (first, stats) = scan(&root.join("transcripts"), &cache_file);
        assert_eq!((first.len(), stats.hits, stats.misses), (40, 0, 41));
        let cache: Cache = serde_json::from_slice(&fs::read(&cache_file).unwrap()).unwrap();
        assert_eq!(cache.entries.len(), 40);
        for (path, entry) in &cache.entries {
            let n = path.file_stem().unwrap().to_string_lossy().trim_start_matches('s').to_owned();
            assert_eq!(entry.session.cwd, PathBuf::from(format!("/tmp/p{n}")), "the answer of {path:?} is its own");
        }
        let (second, stats) = scan(&root.join("transcripts"), &cache_file);
        assert_eq!((stats.hits, stats.misses), (40, 1));
        let ids = |list: &[SessionMeta]| { let mut ids: Vec<String> = list.iter().map(|s| s.id.clone()).collect(); ids.sort(); ids };
        assert_eq!(ids(&first), ids(&second));
        assert_eq!(parse_side_by_side(&[]).len(), 0);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn first_record_over_256_kib_parses_cwd() {
        let dir = crate::test_dir::TestDir::new("index", "large-first-record");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("session.jsonl");
        let long_prompt = "a".repeat(300_000);
        let content = format!("{{\"cwd\":\"/test/my/project\",\"type\":\"user\",\"timestamp\":\"2026-10-30T00:00:00Z\",\"message\":{{\"content\":\"{long_prompt}\"}}}}\n");
        fs::write(&file, content).unwrap();
        let meta = parse_session(&file).unwrap();
        assert_eq!(meta.cwd, PathBuf::from("/test/my/project"));
    }

    fn line(kind: &str, id: &str, text: &str) -> String {
        // an assistant's content is a list of blocks, as Claude Code writes it; a user's may be a plain string
        let content = if kind == "user" { format!("\"{text}\"") } else { format!("[{{\"type\":\"text\",\"text\":\"{text}\"}}]") };
        format!("{{\"type\":\"{kind}\",\"sessionId\":\"{id}\",\"cwd\":\"/w/alpha\",\"timestamp\":\"2026-11-19T10:00:00.000Z\",\"message\":{{\"role\":\"{kind}\",\"content\":{content}}}}}\n")
    }
    /// Writes `<root>/projects/<project>/<id>.jsonl` with one user line; returns the folder of the project and the file.
    fn transcript(root: &Path, project: &str, id: &str) -> (PathBuf, PathBuf) {
        let dir = root.join("projects").join(project);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{id}.jsonl"));
        fs::write(&path, line("user", id, "hello")).unwrap();
        (dir, path)
    }
    fn read_cache(path: &Path) -> Value { serde_json::from_slice(&fs::read(path).unwrap()).unwrap() }
    fn set_version(path: &Path, version: u32) {
        let mut cache = read_cache(path);
        cache["version"] = Value::from(version);
        fs::write(path, serde_json::to_vec(&cache).unwrap()).unwrap();
    }

    #[test]
    fn a_cache_that_is_not_json_is_rebuilt() {
        let root = crate::test_dir::TestDir::new("index", "a_cache_that_is_not_json_is_rebuilt");
        let (dir, path) = transcript(&root, "-w-alpha", "0b1c");
        let cache = root.join("index.json");
        fs::write(&cache, b"\x00 not json {{{").unwrap();
        let (sessions, stats) = scan_project_dirs(&[dir], &cache, true);
        assert_eq!(sessions.len(), 1);
        assert_eq!(stats.misses, 1);
        let written = read_cache(&cache);
        assert_eq!(written["version"], Value::from(CACHE_VERSION));
        assert!(written["entries"].get(path.to_string_lossy().as_ref()).is_some());
    }

    /// A conversation whose first 256 KiB are Claude Code's own records is still called by what the user first said.
    #[test]
    fn the_first_prompt_beyond_the_first_window_is_the_title() {
        let root = crate::test_dir::TestDir::new("index", "the_first_prompt_beyond_the_first_window");
        let (_, path) = transcript(&root, "-w-alpha", "late");
        let filler = "x".repeat(4000);
        let mut text = String::new();
        for _ in 0..80 { text.push_str(&line("user", "late", &format!("<task-notification>{filler}</task-notification>"))); }
        assert!(text.len() as u64 > FIRST);
        text.push_str(&line("user", "late", "what the user asked"));
        text.push_str(&line("assistant", "late", "the answer"));
        fs::write(&path, text).unwrap();
        let session = parse_session(&path).unwrap();
        assert_eq!((session.title.as_str(), session.first_prompt.as_str(), session.last_text.as_str()), ("what the user asked", "what the user asked", "the answer"));
        assert_eq!(session.msg_count, 82);
    }
    /// Many transcripts read at once (the scan after the cache's version changed): every one has its own answer, a path
    /// that is no file costs only itself, and the list is the one a scan from the cache gives.
    #[test]
    fn many_transcripts_read_at_once_give_each_its_own_session() {
        let root = crate::test_dir::TestDir::new("index", "many_transcripts_read_at_once");
        let mut dir = PathBuf::new();
        for n in 0..60 {
            let (project, path) = transcript(&root, "-w-alpha", &format!("id-{n:02}"));
            fs::write(&path, line("user", &format!("id-{n:02}"), &format!("text {n:02}"))).unwrap();
            dir = project;
        }
        let cache = root.join("index.json");
        let dirs = [dir];
        let mut paths: Vec<PathBuf> = (0..60).map(|n| dirs[0].join(format!("id-{n:02}.jsonl"))).collect();
        paths.insert(30, dirs[0].join("gone.jsonl"));
        let read = parse_side_by_side(&paths.iter().map(PathBuf::as_path).collect::<Vec<_>>());
        let ids: Vec<_> = read.iter().map(|s| s.as_ref().map(|s| s.id.clone())).collect();
        let mut expected: Vec<_> = (0..60).map(|n| Some(format!("id-{n:02}"))).collect();
        expected.insert(30, None);
        assert_eq!(ids, expected, "each answer at its path's place");
        let key = |list: &[SessionMeta]| { let mut k: Vec<_> = list.iter().map(|s| (s.id.clone(), s.first_prompt.clone())).collect(); k.sort(); k };
        let (first, stats) = scan_project_dirs(&dirs, &cache, true);
        assert_eq!((first.len(), stats.hits), (60, 0));
        assert!(first.iter().all(|s| s.first_prompt == format!("text {}", &s.id[3..])), "no session has another's text");
        let (again, stats) = scan_project_dirs(&dirs, &cache, true);
        assert_eq!(stats.hits, 60, "all of them are in the cache now");
        assert_eq!(key(&again), key(&first));
    }
    #[test]
    fn a_cache_of_another_version_is_rebuilt() {
        for other in [1u32, 99] {
            let root = crate::test_dir::TestDir::new("index", &format!("a_cache_of_another_version_is_rebuilt-{other}"));
            let (dir, _) = transcript(&root, "-w-alpha", "0b1c");
            let cache = root.join("index.json");
            let dirs = [dir];
            assert_eq!(scan_project_dirs(&dirs, &cache, true).1.misses, 1);
            set_version(&cache, other);
            let (sessions, stats) = scan_project_dirs(&dirs, &cache, true);
            assert_eq!(sessions.len(), 1, "version {other}");
            assert_eq!((stats.hits, stats.misses), (0, 1), "version {other}");
            assert_eq!(read_cache(&cache)["version"], Value::from(CACHE_VERSION), "version {other}");
            assert_eq!(scan_project_dirs(&dirs, &cache, true).1.hits, 1, "the rebuilt cache is used");
        }
    }

    #[test]
    fn an_entry_that_does_not_read_costs_the_cache_not_the_list() {
        let root = crate::test_dir::TestDir::new("index", "an_entry_that_does_not_read_costs_the_cache_not_the_list");
        let (dir, _) = transcript(&root, "-w-alpha", "0b1c");
        let cache = root.join("index.json");
        let dirs = [dir];
        scan_project_dirs(&dirs, &cache, true);
        let mut value = read_cache(&cache);
        let entries = value["entries"].as_object_mut().unwrap();
        let entry = entries.values_mut().next().unwrap();
        assert!(entry["session"].as_object_mut().unwrap().remove("title").is_some());
        fs::write(&cache, serde_json::to_vec(&value).unwrap()).unwrap();
        let (sessions, stats) = scan_project_dirs(&dirs, &cache, true);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].first_prompt, "hello");
        assert_eq!(stats.misses, 1);
        assert_eq!(read_cache(&cache)["entries"].as_object().unwrap().len(), 1);
    }

    #[test]
    fn without_the_right_a_broken_or_old_cache_is_not_touched() {
        let root = crate::test_dir::TestDir::new("index", "without_the_right_a_broken_or_old_cache_is_not_touched");
        let (dir, _) = transcript(&root, "-w-alpha", "0b1c");
        let cache = root.join("index.json");
        let dirs = [dir];
        fs::write(&cache, b"garbage").unwrap();
        let (sessions, _) = scan_project_dirs(&dirs, &cache, false);
        assert_eq!(sessions.len(), 1);
        assert_eq!(fs::read(&cache).unwrap(), b"garbage");

        scan_project_dirs(&dirs, &cache, true);
        set_version(&cache, 1);
        let before = fs::read(&cache).unwrap();
        let (sessions, stats) = scan_project_dirs(&dirs, &cache, false);
        assert_eq!(sessions.len(), 1);
        assert_eq!(stats.misses, 1);
        assert_eq!(fs::read(&cache).unwrap(), before);
    }

    #[test]
    fn two_scans_at_once_leave_a_cache_that_reads() {
        let root = crate::test_dir::TestDir::new("index", "two_scans_at_once_leave_a_cache_that_reads");
        let mut dirs = Vec::new();
        for p in 0..4 {
            for n in 0..10 {
                dirs.push(transcript(&root, &format!("-w-p{p}"), &format!("{p:02}{n:02}")).0);
            }
        }
        dirs.sort();
        dirs.dedup();
        assert_eq!(dirs.len(), 4);
        let cache_dir = root.join("cache");
        let cache = cache_dir.join("index.json");
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| for _ in 0..5 {
                    let (sessions, _) = scan_project_dirs(&dirs, &cache, true);
                    assert_eq!(sessions.len(), 40);
                });
            }
        });
        let written = read_cache(&cache);
        assert_eq!(written["version"], Value::from(CACHE_VERSION));
        assert_eq!(written["entries"].as_object().unwrap().len(), 40);
        let names: Vec<_> = fs::read_dir(&cache_dir).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(names, vec![std::ffi::OsString::from("index.json")], "no leftover temporary file");
    }

    #[test]
    fn a_cache_entry_is_reused_only_for_the_same_size_and_time() {
        let root = crate::test_dir::TestDir::new("index", "a_cache_entry_is_reused_only_for_the_same_size_and_time");
        let (dir, path) = transcript(&root, "-w-alpha", "0b1c");
        let cache = root.join("index.json");
        let dirs = [dir];
        assert_eq!(scan_project_dirs(&dirs, &cache, true).1.misses, 1);
        let (_, stats) = scan_project_dirs(&dirs, &cache, true);
        assert_eq!((stats.hits, stats.misses), (1, 0));
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        io::Write::write_all(&mut file, line("assistant", "0b1c", "the new last text").as_bytes()).unwrap();
        drop(file);
        let (sessions, stats) = scan_project_dirs(&dirs, &cache, true);
        assert_eq!((stats.hits, stats.misses), (0, 1));
        assert_eq!(sessions[0].last_text, "the new last text");
    }

    #[test]
    fn a_big_transcript_is_read_in_bounded_windows() {
        let root = crate::test_dir::TestDir::new("index", "a_big_transcript_is_read_in_bounded_windows");
        let (dir, path) = transcript(&root, "-w-alpha", "0b1c");
        let filler = format!("{{\"type\":\"progress\",\"timestamp\":\"2026-11-19T10:00:01.000Z\",\"data\":\"{}\"}}\n", "x".repeat(1000));
        let mut body = line("user", "0b1c", "the first prompt");
        while body.len() < 30 * 1024 * 1024 { body.push_str(&filler); }
        body.push_str(&line("assistant", "0b1c", "the last text"));
        fs::write(&path, body).unwrap();
        let started = std::time::Instant::now();
        let (sessions, stats) = scan_project_dirs(&[dir], &root.join("index.json"), true);
        assert!(started.elapsed() < std::time::Duration::from_secs(5), "took {:?}", started.elapsed());
        assert_eq!(stats.misses, 1);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].first_prompt, "the first prompt");
        assert_eq!(sessions[0].last_text, "the last text");
        assert_eq!(sessions[0].msg_count, -1);
    }
}
