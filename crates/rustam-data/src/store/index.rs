use super::types::SessionMeta;
use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::HashMap, fs::{self, File}, io::{self, BufRead, BufReader, Read, Seek, SeekFrom}, path::{Path, PathBuf}, time::UNIX_EPOCH};

const FIRST: u64 = 256 * 1024;
const LAST: u64 = 512 * 1024;
const COUNT_LIMIT: u64 = 4 * 1024 * 1024;

/// Raised when `parse_session` records something new: entries written by an older version do not have it.
const CACHE_VERSION: u32 = 2;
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
fn absorb(state: &mut ParseState, item: &Value, first_window: bool, count: bool) {
    if first_window {
        if state.cwd.is_none() { state.cwd = item.get("cwd").and_then(Value::as_str).map(PathBuf::from); }
        if state.branch.is_none() { state.branch = item.get("gitBranch").and_then(Value::as_str).map(str::to_owned); }
    }
    if let Some(t) = item.get("timestamp").and_then(super::timestamp::parse) {
        if first_window && state.started.is_none() { state.started = Some(t); }
        state.activity = Some(state.activity.map_or(t, |a| a.max(t)));
    }
    match item.get("entrypoint").and_then(Value::as_str) { Some("sdk-cli") => state.sdk = true, Some("cli") => state.cli = true, _ => {} }
    let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
    if kind == "ai-title" { if let Some(t) = item.get("aiTitle").and_then(Value::as_str) { state.title = compact(t, 200); } }
    if !matches!(kind, "user" | "assistant") || item.get("isMeta").and_then(Value::as_bool) == Some(true) { return; }
    let text = text_of(item, kind);
    if text.trim().is_empty() { return; }
    if count { state.count += 1; }
    if first_window && kind == "user" && state.first.is_empty() { state.first = compact(&text, 4096); }
    state.last = compact(&text, 200);
}
fn read_first(path: &Path, state: &mut ParseState) -> io::Result<()> {
    let file = File::open(path)?;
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
        read_window(path, 0, size, false, &mut counter, false, true)?;
        state.count = counter.count;
    } else { state.count = -1; }
    let id = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let activity = state.activity.or(state.started).unwrap_or_else(|| Utc.timestamp_opt(0,0).single().unwrap());
    let started = state.started.unwrap_or(activity);
    let first = state.first;
    let summary_prefix: String = super::summary::PROMPT.chars().take(40).collect();
    let delegate = first.starts_with("You are a delegate")
        || first.starts_with("You are an analyst delegate")
        || first.starts_with(&summary_prefix);
    let title = if !state.title.is_empty() { state.title } else if !first.is_empty() { compact(&first, 80) } else { id.clone() };
    Ok(SessionMeta { id, path: path.to_path_buf(), cwd: state.cwd.unwrap_or_default(), title, first_prompt: first, last_text: state.last, last_activity: activity, started, git_branch: state.branch, msg_count: state.count, bytes: size, is_delegate: delegate, headless: state.sdk && !state.cli })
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

    #[test]
    fn summary_prompt_prefix_marked_as_delegate() {
        let dir = std::env::temp_dir().join(format!("hub-summary-delegate-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.jsonl");
        let prompt_prefix: String = super::super::summary::PROMPT.chars().take(50).collect();
        let content = format!("{{\"cwd\":\"/tmp\",\"type\":\"user\",\"timestamp\":\"2026-10-30T00:00:00Z\",\"message\":{{\"content\":\"{prompt_prefix} more text\"}}}}\n");
        fs::write(&path, content).unwrap();
        let meta = parse_session(&path).unwrap();
        assert!(meta.is_delegate);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_claude_p_run_is_headless_until_it_is_continued_in_a_terminal() {
        let dir = std::env::temp_dir().join(format!("hub-headless-{}", std::process::id()));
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
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cache_prunes_deleted_transcripts() {
        let root = std::env::temp_dir().join(format!("hub-cache-prune-{}", std::process::id()));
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
        let _ = fs::remove_dir_all(root);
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
        let dir = std::env::temp_dir().join(format!("hub-large-first-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("session.jsonl");
        let long_prompt = "a".repeat(300_000);
        let content = format!("{{\"cwd\":\"/test/my/project\",\"type\":\"user\",\"timestamp\":\"2026-10-30T00:00:00Z\",\"message\":{{\"content\":\"{long_prompt}\"}}}}\n");
        fs::write(&file, content).unwrap();
        let meta = parse_session(&file).unwrap();
        assert_eq!(meta.cwd, PathBuf::from("/test/my/project"));
        let _ = fs::remove_dir_all(dir);
    }
}
