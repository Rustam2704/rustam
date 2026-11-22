//! Pending Claude Code background tasks, read incrementally from the parent transcript.
use std::{collections::{HashMap, HashSet}, fs::{self, File}, io::{self, BufRead, BufReader, Seek, SeekFrom}, path::{Path, PathBuf}, sync::{Mutex, OnceLock}, time::SystemTime};

/// What has been read of one transcript, for one process of its session. `subject` says which: the file (its inode —
/// a path can come to name another file) and the process start the records are counted from. Read for another
/// subject, the tracker starts over: tasks of an earlier process died with it, and offsets into a replaced file
/// mean nothing.
#[derive(Default)]
pub struct TaskTracker { subject: Option<(u64, Option<String>)>, offset: u64, size: u64, modified: Option<SystemTime>, pending: HashSet<String> }

fn between<'a>(text: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let rest = text.split_once(start)?.1;
    Some(rest.split_once(end)?.0)
}
/// Launch = structured `toolUseResult` of a background Bash (`backgroundTaskId`) or an async Agent
/// (`status: async_launched` + `agentId`); finish = a `<task-notification>` with a non-running status, delivered as
/// a queue-operation or as a user message whose whole content is the notification, or a successful `TaskStop`
/// (structured result `task_id` + "Successfully stopped task…"): a stopped task gets no notification at all, so
/// without it every stopped task stayed "running" for the life of the session (owner 05.11). Free text that merely
/// mentions these strings (file dumps, diffs) is ignored. Records older than `since` (an earlier process of a
/// resumed session, whose tasks died with it) are skipped.
fn apply_record(record: &serde_json::Value, since: Option<&str>, pending: &mut HashSet<String>) {
    if let (Some(since), Some(ts)) = (since, record["timestamp"].as_str()) { if ts < since { return; } }
    let notification = |text: &str, pending: &mut HashSet<String>| {
        if !text.trim_start().starts_with("<task-notification>") { return; }
        if let (Some(id), Some(status)) = (between(text, "<task-id>", "</task-id>"), between(text, "<status>", "</status>")) {
            if !matches!(status.trim(), "running" | "working") { pending.remove(id.trim()); }
        }
    };
    match record["type"].as_str() {
        Some("user") => {
            let result = &record["toolUseResult"];
            if let Some(id) = result["backgroundTaskId"].as_str() { pending.insert(id.into()); }
            if let Some(id) = result["task_id"].as_str() {
                if result["message"].as_str().is_some_and(|m| m.starts_with("Successfully stopped task")) { pending.remove(id); }
            }
            if result["status"].as_str() == Some("async_launched") { if let Some(id) = result["agentId"].as_str() { pending.insert(id.into()); } }
            if let Some(text) = record["message"]["content"].as_str() { notification(text, pending); }
        }
        Some("queue-operation") => if let Some(text) = record["content"].as_str() { notification(text, pending); },
        _ => (),
    }
}

/// The transcript Claude Code writes for session `session_id` started in `cwd`.
pub fn transcript_path(cwd: &Path, session_id: &str) -> PathBuf {
    super::claude_dir().join("projects").join(super::sessions_fs::encode(cwd)).join(format!("{session_id}.jsonl"))
}

/// Claude Code's task output files: `<cache>/claude-tmp/claude-<uid>/<encoded cwd>/<session id>/tasks/<task id>.output`.
pub fn tasks_dir(cwd: &Path, session_id: &str) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let uid = fs::metadata("/proc/self").ok()?.uid();
    Some(dirs::cache_dir()?.join("claude-tmp").join(format!("claude-{uid}")).join(super::sessions_fs::encode(cwd)).join(session_id).join("tasks"))
}

/// A background command Claude Code killed (Esc, a stop, its own cleanup) gets no `<task-notification>` and no transcript
/// record at all; the only trace is the `[killed]` line it appends to the task's output file (seen 07.11: a task killed at
/// 11:44 kept its project on "background tasks" for the hour the session went on). So the output file is read too.
fn killed(tasks_dir: &Path, id: &str) -> bool {
    let Ok(mut file) = File::open(tasks_dir.join(format!("{id}.output"))) else { return false };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if file.seek(SeekFrom::Start(len.saturating_sub(64))).is_err() { return false; }
    let mut tail = Vec::new();
    if io::Read::read_to_end(&mut file, &mut tail).is_err() { return false; }
    String::from_utf8_lossy(&tail).trim_end().ends_with("[killed]")
}

/// Substrings one of which every line `apply_record` can act on contains.
const MARKERS: [&str; 4] = ["\"backgroundTaskId\"", "async_launched", "<task-notification>", "Successfully stopped task"];

pub fn detect_running_tasks(path: &Path, since: Option<&str>, tracker: &mut TaskTracker, tasks_dir: Option<&Path>) -> io::Result<bool> {
    let meta = fs::metadata(path)?;
    let modified = meta.modified().ok();
    let subject = Some((std::os::unix::fs::MetadataExt::ino(&meta), since.map(str::to_owned)));
    if tracker.subject != subject { *tracker = TaskTracker { subject, ..TaskTracker::default() }; }
    if tracker.size == meta.len() && tracker.modified == modified {
        if let Some(dir) = tasks_dir { tracker.pending.retain(|id| !killed(dir, id)); }
        return Ok(!tracker.pending.is_empty());
    }
    if meta.len() < tracker.offset { tracker.offset = 0; tracker.pending.clear(); }
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(tracker.offset))?;
    let mut reader = BufReader::new(file);
    loop {
        let start = tracker.offset;
        let mut line = Vec::new();
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 || line.last() != Some(&b'\n') { tracker.offset = start; break; }
        tracker.offset += n as u64;
        // Parsing a 20 MB transcript line by line is the cost; `apply_record` acts only on lines with one of these markers.
        let Ok(text) = std::str::from_utf8(&line) else { continue };
        if !MARKERS.iter().any(|m| text.contains(m)) { continue; }
        if let Ok(record) = serde_json::from_slice::<serde_json::Value>(&line) { apply_record(&record, since, &mut tracker.pending); }
    }
    tracker.size = meta.len(); tracker.modified = modified;
    if let Some(dir) = tasks_dir { tracker.pending.retain(|id| !killed(dir, id)); }
    Ok(!tracker.pending.is_empty())
}

/// `since`: the live process start (RFC 3339, UTC, millisecond precision like the transcript timestamps).
pub fn has_running_tasks(cwd: &Path, session_id: &str, since: Option<&str>) -> bool {
    let path = transcript_path(cwd, session_id);
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, TaskTracker>>> = OnceLock::new();
    let Ok(mut cache) = CACHE.get_or_init(|| Mutex::new(HashMap::new())).lock() else { return false };
    let tasks = tasks_dir(cwd, session_id);
    detect_running_tasks(&path, since, cache.entry(path.clone()).or_default(), tasks.as_deref()).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn launch_and_completion_are_tracked_incrementally() {
        let path = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/background-tasks.jsonl"));
        let lines: Vec<_> = fs::read_to_string(path).unwrap().lines().map(str::to_owned).collect();
        let copy = std::env::temp_dir().join(format!("hub-background-tasks-{}.jsonl", std::process::id()));
        fs::write(&copy, format!("{}\n{}\n", lines[0], lines[1])).unwrap();
        let mut tracker = TaskTracker::default();
        assert!(detect_running_tasks(&copy, None, &mut tracker, None).unwrap());
        assert_eq!(tracker.pending.len(), 2);
        let offset = tracker.offset;
        assert!(detect_running_tasks(&copy, None, &mut tracker, None).unwrap());
        assert_eq!(tracker.offset, offset);
        use std::io::Write;
        let mut file = fs::OpenOptions::new().append(true).open(&copy).unwrap();
        writeln!(file, "{}\n{}", lines[2], lines[3]).unwrap();
        assert!(!detect_running_tasks(&copy, None, &mut tracker, None).unwrap());
        assert_eq!(tracker.offset, fs::metadata(&copy).unwrap().len());
        fs::remove_file(copy).unwrap();
    }
    #[test]
    fn another_process_or_another_file_starts_the_tracker_over() {
        let dir = std::env::temp_dir().join(format!("hub-tracker-subject-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        let launch = |id: &str| format!("{{\"type\":\"user\",\"timestamp\":\"2026-11-02T10:00:00.000Z\",\"toolUseResult\":{{\"backgroundTaskId\":\"{id}\"}}}}\n");
        fs::write(&path, launch("b1")).unwrap();
        let mut tracker = TaskTracker::default();
        assert!(detect_running_tasks(&path, Some("2026-11-02T09:00:00.000Z"), &mut tracker, None).unwrap());
        // the session was resumed: a new process, started after that task — the task died with the old one
        assert!(!detect_running_tasks(&path, Some("2026-11-02T11:00:00.000Z"), &mut tracker, None).unwrap());
        assert!(tracker.pending.is_empty());
        // the path now names another file of the same length: it is read from its start, the old task is not kept
        let mut tracker = TaskTracker::default();
        assert!(detect_running_tasks(&path, None, &mut tracker, None).unwrap());
        let other = dir.join("other.jsonl");
        fs::write(&other, launch("c7")).unwrap();
        fs::rename(&other, &path).unwrap();
        assert!(detect_running_tasks(&path, None, &mut tracker, None).unwrap());
        assert_eq!(tracker.pending.iter().map(String::as_str).collect::<Vec<_>>(), ["c7"]);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn lines_without_markers_are_skipped_without_changing_the_result() {
        let copy = std::env::temp_dir().join(format!("hub-markers-{}.jsonl", std::process::id()));
        fs::write(&copy, concat!(
            "{\"type\":\"assistant\",\"message\":{\"content\":\"hello\"}}\n",
            "{\"type\":\"user\",\"toolUseResult\":{\"backgroundTaskId\":\"b1\"}}\n",
            "{\"type\":\"user\",\"message\":{\"content\":\"plain\"}}\n")).unwrap();
        let mut tracker = TaskTracker::default();
        assert!(detect_running_tasks(&copy, None, &mut tracker, None).unwrap());
        assert_eq!(tracker.pending.len(), 1);
        assert_eq!(tracker.offset, fs::metadata(&copy).unwrap().len());
        fs::remove_file(copy).unwrap();
    }
    #[test]
    fn stopped_task_is_finished() {
        let mut pending = HashSet::new();
        apply_record(&serde_json::json!({"type":"user","toolUseResult":{"backgroundTaskId":"b1"}}), None, &mut pending);
        apply_record(&serde_json::json!({"type":"user","toolUseResult":{"task_id":"b1","task_type":"local_bash",
            "message":"Error: no such task"}}), None, &mut pending);
        assert!(pending.contains("b1"));
        apply_record(&serde_json::json!({"type":"user","toolUseResult":{"task_id":"b1","task_type":"local_bash",
            "message":"Successfully stopped task: b1 (sleep 600)"}}), None, &mut pending);
        assert!(pending.is_empty());
    }
    #[test]
    fn mentions_in_free_text_and_older_process_are_ignored() {
        let mut pending = HashSet::new();
        let dump: serde_json::Value = serde_json::json!({"type":"user","timestamp":"2026-11-02T10:00:05.000Z","message":{"content":[{"type":"tool_result",
            "content":"agentId: zzz\nCommand running in background with ID: yyy\n<task-notification><task-id>b1</task-id><status>completed</status></task-notification>"}]}});
        apply_record(&dump, None, &mut pending);
        assert!(pending.is_empty());
        let old: serde_json::Value = serde_json::json!({"type":"user","timestamp":"2026-11-02T09:00:00.000Z","toolUseResult":{"backgroundTaskId":"b9"}});
        apply_record(&old, Some("2026-11-02T10:00:00.000Z"), &mut pending);
        assert!(pending.is_empty());
        apply_record(&old, None, &mut pending);
        assert!(pending.contains("b9"));
    }
    #[test]
    fn killed_marker_in_the_output_file_finishes_the_task() {
        let path = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/background-tasks.jsonl"));
        let lines: Vec<_> = fs::read_to_string(path).unwrap().lines().map(str::to_owned).collect();
        let dir = std::env::temp_dir().join(format!("hub-killed-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let copy = dir.join("t.jsonl");
        fs::write(&copy, format!("{}\n{}\n", lines[0], lines[1])).unwrap();
        let mut tracker = TaskTracker::default();
        assert!(detect_running_tasks(&copy, None, &mut tracker, Some(&dir)).unwrap());
        let ids: Vec<String> = tracker.pending.iter().cloned().collect();
        for id in &ids { fs::write(dir.join(format!("{id}.output")), "some output\n\n[killed]\n").unwrap(); }
        // the transcript did not change: the marker alone finishes the tasks
        assert!(!detect_running_tasks(&copy, None, &mut tracker, Some(&dir)).unwrap());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    #[ignore]
    fn live_background_task_signal() {
        let cwd = Path::new("/home/user/ai/claude/claude-hub");
        let id = "f3014830-286c-4e5e-9e45-aff02bc322a9";
        let path = super::super::claude_dir().join("projects").join(super::super::sessions_fs::encode(cwd)).join(format!("{id}.jsonl"));
        let mut tracker = TaskTracker::default();
        let running = detect_running_tasks(&path, None, &mut tracker, None).unwrap();
        println!("running={running}; signal=toolUseResult launch minus task-notification; pending={:?}", tracker.pending);
    }
}
