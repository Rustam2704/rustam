//! Reports Claude Code shows the owner: `rustam-ctl report` writes a report, the window's Reports panel reads the
//! reports of a session, marks the ones the owner has read and removes the ones he throws away.
//!
//! Layout under the root (`$XDG_STATE_HOME/rustam/report`): `<session>/<id>.json` is a report (pretty JSON of
//! [`Input`]), `<session>/<id>.read` the empty mark of a report the owner has read. Files are written to a dotfile in
//! the same folder and renamed into place, so a reader sees a whole file or none, and dotfiles are never reports.
//! `<session>/images/` holds the copies of the reports' pictures, made when a report is written and named in it.
//! The same title sent again is a new report: the folder is the history, the newest [`KEEP`] of all sessions.
//!
//! A report carries where it came from ([`Origin`]): the rustam session and the Claude Code conversation that wrote it,
//! and the project the session ran in. `rustam-ctl report` writes what its caller knows; the window completes the rest
//! once, from the session's tab or its journal, and marks it `checked`. So the store is its own index: who wrote a report
//! is read from the report, not from the systemd journal, which rotates.
//!
//! The window reads the store on a worker thread ([`Worker`]): its loop gets each session's reports as an event, never
//! reads a file itself. The worker keeps what it read ([`Scanner`]): a change reads only the files that changed.
use std::{collections::{BTreeMap, HashMap}, ffi::OsString, fs, io, os::unix::fs::MetadataExt, path::{Path, PathBuf}, sync::mpsc, time::{SystemTime, UNIX_EPOCH}};

use calloop::{channel, LoopHandle};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{files::{ignore_missing, invalid, session_dir, state_root, sync_dir, valid_session, write_new, write_synced}, item_watch::FolderWatch};
pub use crate::files::{remove_session, sessions};
/// What changed under the root: the reports of one session, or anything (the event queue overflowed, the root went).
pub use crate::item_watch::Change as ReportChange;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Table {
    #[serde(default)]
    pub head: Vec<String>,
    #[serde(default)]
    pub rows: Vec<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Section {
    pub heading: String,
    #[serde(default)]
    pub open: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub list: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<Table>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
}

/// Where a report came from. Every field but the session may be missing: a report written before there was an origin
/// has none at all, a session without Claude Code has no conversation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    /// The rustam session that wrote it (its folder's name).
    pub session: String,
    /// The Claude Code conversation (`CLAUDE_CODE_SESSION_ID` of the caller), when it was one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<String>,
    /// The folder of the project the session ran in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// The window completed it (from the session's tab or its journal): what is missing now stays missing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub checked: bool,
    /// The rule the window completed it by (`ORIGIN_RULE`). Absent (0): the first rule, which gave an old report the
    /// conversation its live tab ran at the time of the check (after a `/clear`, not the report's): a newer window
    /// completes it again.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub rule: u32,
}

/// The window's rule of completing an origin: the conversation is the one the session ran when it wrote the report (its
/// journal's `claude-session` records not after the report's time); a live tab's is never taken for it.
pub const ORIGIN_RULE: u32 = 2;

impl Origin {
    /// Completed by the current rule: nothing more to ask.
    pub fn done(&self) -> bool { self.checked && self.rule >= ORIGIN_RULE }
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(n: &u32) -> bool { *n == 0 }

/// When a report was written: the milliseconds its id begins with (`files::write_new`).
pub fn written(id: &str) -> Option<SystemTime> {
    let millis: u64 = id.split('-').next()?.parse().ok()?;
    Some(UNIX_EPOCH + std::time::Duration::from_millis(millis))
}

/// What `rustam-ctl report` takes and what a report's file holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Input {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default)]
    pub sections: Vec<Section>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report { pub session: String, pub id: String, pub input: Input, pub read: bool }

const READ: &str = ".read";

/// The JSON of a report, checked. Each error names its place: the field, or the section (1-based) and its item.
pub fn parse_input(bytes: &[u8]) -> Result<Input, String> {
    let value: Value = serde_json::from_slice(bytes).map_err(|e| format!("not valid JSON: {e}"))?;
    let Value::Object(mut map) = value else {
        return Err("not a JSON object: the input is {\"title\": ..., \"summary\": ..., \"sections\": [...]}".into());
    };
    let title = match map.remove("title") {
        None | Some(Value::Null) => return Err("\"title\": missing".into()),
        Some(v) => serde_json::from_value::<String>(v).map_err(|e| format!("\"title\": {e}"))?,
    };
    if title.trim().is_empty() { return Err("\"title\": empty".into()); }
    if title.contains(['\n', '\r']) { return Err("\"title\": a line break in it (the title is one line)".into()); }
    let summary = match map.remove("summary") {
        None | Some(Value::Null) => None,
        Some(v) => Some(serde_json::from_value::<String>(v).map_err(|e| format!("\"summary\": {e}"))?),
    };
    let sections = match map.remove("sections") {
        None | Some(Value::Null) => Vec::new(),
        Some(v) => serde_json::from_value::<Vec<Value>>(v).map_err(|e| format!("\"sections\": {e}"))?,
    };
    let sections = sections.into_iter().enumerate().map(|(i, v)| section(i + 1, v)).collect::<Result<Vec<_>, _>>()?;
    let origin = match map.remove("origin") {
        None | Some(Value::Null) => None,
        Some(v) => Some(serde_json::from_value::<Origin>(v).map_err(|e| format!("\"origin\": {e}"))?),
    };
    Ok(Input { title, summary, sections, origin })
}

fn section(n: usize, value: Value) -> Result<Section, String> {
    let s: Section = serde_json::from_value(value).map_err(|e| format!("section {n}: {e}"))?;
    if s.heading.trim().is_empty() { return Err(format!("section {n}: \"heading\" is empty")); }
    if let Some(m) = s.list.iter().position(|item| item.trim().is_empty()) {
        return Err(format!("section {n}, list item {}: empty", m + 1));
    }
    let head = s.table.as_ref().map_or(0, |t| t.head.len());
    if let Some((m, row)) = s.table.iter().flat_map(|t| t.rows.iter().enumerate()).find(|(_, row)| head > 0 && row.len() != head) {
        return Err(format!("section {n}, table: row {} has {} cells, the head has {head}", m + 1, row.len()));
    }
    if let Some(m) = s.images.iter().position(|path| !path.starts_with('/')) {
        return Err(format!("section {n}, image {}: not an absolute path", m + 1));
    }
    let text = s.text.as_deref().is_some_and(|t| !t.trim().is_empty());
    let table = s.table.as_ref().is_some_and(|t| !t.head.is_empty() || !t.rows.is_empty());
    if !text && s.list.is_empty() && !table && s.images.is_empty() { return Err(format!("section {n}: nothing in it")); }
    Ok(s)
}

/// `$XDG_STATE_HOME/rustam/report`, without the variable `$HOME/.local/state/rustam/report`.
pub fn report_root(env: &impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, String> {
    state_root(env, "report")
}

fn checked_id(id: &str) -> io::Result<&str> {
    if valid_session(id) { Ok(id) } else { Err(invalid("report id", id)) }
}

/// The id of a report file's name: `<id>.json`, not a read mark, not a dotfile.
fn report_id(name: &str) -> Option<&str> {
    if name.starts_with('.') { return None; }
    name.strip_suffix(".json").filter(|id| valid_session(id))
}

fn is_report(name: &str) -> bool { report_id(name).is_some() }

/// The most reports the store keeps, all sessions together (the window's one store): a new one beyond it takes the place
/// of the oldest.
pub const KEEP: usize = 200;
/// The folder in a session's folder that holds the copies of its reports' pictures.
const IMAGES: &str = "images";
/// A picture bigger than this is not copied: the report keeps its path (the window's reader takes no bigger one).
const IMAGE_LIMIT: u64 = 64 << 20;
/// The most bytes the picture copies of the whole store hold (all sessions together). A window shot at 1500×1000 is
/// 0.1–0.25 MB and a 4K screen shot 1–5 MB, so 256 MiB holds the newest ~1000 window shots or ~50–250 4K ones, and one
/// picture at [`IMAGE_LIMIT`] still fits. Without it [`KEEP`] reports of pictures at [`IMAGE_LIMIT`] would be ~12.8 GB.
pub const IMAGES_KEEP: u64 = 256 << 20;

/// Writes a new report and returns its id, `<milliseconds of now, 13 digits>-<nnn>`: ids sort by time as strings. A
/// report of the same millisecond already there (or being written) takes the next `nnn`.
///
/// The report's pictures are copied into the store first (`copy_images`), so it shows them after the files it named are
/// gone (a shot in `/tmp`, a work folder cleaned). The new report in place, the store keeps the newest [`KEEP`]: the
/// oldest go with their marks and pictures (`prune`), and the picture copies of the whole store stay within
/// [`IMAGES_KEEP`] bytes, the oldest copies going first (`prune_images`) — when a report comes, not on a timer.
pub fn write_report(root: &Path, session: &str, input: &Input, now: SystemTime) -> io::Result<String> {
    write_report_keeping(root, session, input, now, KEEP)
}

fn write_report_keeping(root: &Path, session: &str, input: &Input, now: SystemTime, keep: usize) -> io::Result<String> {
    write_report_limited(root, session, input, now, keep, IMAGES_KEEP)
}

fn write_report_limited(root: &Path, session: &str, input: &Input, now: SystemTime, keep: usize, images_keep: u64) -> io::Result<String> {
    let dir = session_dir(root, session)?;
    let mut input = input.clone();
    let copies = copy_images(&dir, &mut input, now);
    let mut bytes = serde_json::to_vec_pretty(&input).map_err(io::Error::other)?;
    bytes.push(b'\n');
    let id = match write_new(root, session, &bytes, now) {
        Ok(id) => id,
        Err(e) => {
            for copy in &copies { let _ = fs::remove_file(copy); }
            let _ = fs::remove_dir(dir.join(IMAGES));
            return Err(e);
        }
    };
    if let Err(e) = prune(root, keep, &id) { eprintln!("rustam: reports: keeping the newest {keep}: {e}"); }
    if let Err(e) = prune_images(root, images_keep, &copies) { eprintln!("rustam: reports: keeping the newest {images_keep} bytes of pictures: {e}"); }
    Ok(id)
}

/// Copies each picture the report names into `<session>/images/` and names the copy in its place. A picture that cannot
/// be read, is not a file or is over [`IMAGE_LIMIT`] keeps its own path (the window shows its name on a plate when it is
/// gone). One file named twice in the report (by its device and inode) is copied once: the second mention gets the first
/// copy's path. The copies made.
fn copy_images(dir: &Path, input: &mut Input, now: SystemTime) -> Vec<PathBuf> {
    let millis = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let images = dir.join(IMAGES);
    let mut copies = Vec::new();
    let mut made: HashMap<(u64, u64), String> = HashMap::new();
    let mut n = 0u32;
    for path in input.sections.iter_mut().flat_map(|s| s.images.iter_mut()) {
        let from = Path::new(path.as_str());
        if from.parent() == Some(images.as_path()) { continue; }
        let meta = fs::metadata(from).ok().filter(|m| m.is_file() && m.len() <= IMAGE_LIMIT);
        let Some((name, meta)) = from.file_name().and_then(|n| n.to_str()).zip(meta) else { continue };
        let file = (meta.dev(), meta.ino());
        if let Some(copy) = made.get(&file) { path.clone_from(copy); continue; }
        n += 1;
        let to = images.join(format!("{millis:013}-{}-{n:03}-{name}", std::process::id()));
        match copy_new(from, &to) {
            Ok(()) => { *path = to.to_string_lossy().into_owned(); made.insert(file, path.clone()); copies.push(to); }
            Err(e) => eprintln!("rustam: reports: picture {}: kept by its path: {e}", from.display()),
        }
    }
    copies
}

/// Copies a file to a path that must not exist yet; a copy cut short is removed.
fn copy_new(from: &Path, to: &Path) -> io::Result<()> {
    if let Some(parent) = to.parent() { fs::create_dir_all(parent)?; }
    let mut source = fs::File::open(from)?;
    let mut target = fs::OpenOptions::new().write(true).create_new(true).open(to)?;
    if let Err(e) = io::copy(&mut source, &mut target) { let _ = fs::remove_file(to); return Err(e); }
    Ok(())
}

/// The store keeps the newest `keep` reports of all sessions; the older ones go (`remove_report`). `newest` stays
/// whatever the clocks say.
fn prune(root: &Path, keep: usize, newest: &str) -> io::Result<()> {
    let mut all: Vec<(String, String)> = Vec::new();
    for session in sessions(root) {
        let Ok(entries) = fs::read_dir(session_dir(root, &session)?) else { continue };
        for entry in entries.flatten() {
            if let Some(id) = entry.file_name().to_str().and_then(report_id) { all.push((id.to_owned(), session.clone())); }
        }
    }
    if all.len() <= keep { return Ok(()); }
    all.sort();
    let over = all.len() - keep;
    for (id, session) in all.into_iter().filter(|(id, _)| id != newest).take(over) {
        remove_report(root, &session, &id)?;
    }
    Ok(())
}

/// The picture copies of all sessions together stay within `limit` bytes: they are taken newest first (a copy's name
/// begins with the milliseconds of its write, so the name order is the time order) and the ones from the point where the
/// sum passes the limit on are removed. `own`, the copies of the report just written, always stay and count first, even
/// when they alone are over the limit. Only the copies go: an older report stays and shows the missing picture by its
/// name. An `images` folder left empty goes.
fn prune_images(root: &Path, limit: u64, own: &[PathBuf]) -> io::Result<()> {
    let mut folders = Vec::new();
    let mut copies: Vec<(OsString, PathBuf, u64)> = Vec::new();
    for session in sessions(root) {
        let images = session_dir(root, &session)?.join(IMAGES);
        let Ok(entries) = fs::read_dir(&images) else { continue };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_file() { copies.push((entry.file_name(), entry.path(), meta.len())); }
        }
        folders.push(images);
    }
    copies.sort_by(|a, b| b.0.cmp(&a.0));
    let mut sum: u64 = copies.iter().filter(|(_, path, _)| own.contains(path)).map(|(_, _, size)| size).sum();
    let mut over = false;
    for (_, path, size) in &copies {
        if own.contains(path) { continue; }
        over = over || sum.saturating_add(*size) > limit;
        if over { ignore_missing(fs::remove_file(path))?; } else { sum += size; }
    }
    for images in folders {
        if let Err(e) = fs::remove_dir(&images) {
            if !matches!(e.kind(), io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotFound) { return Err(e); }
        }
    }
    Ok(())
}

/// The reports of a session sorted by id, and a line `"<path>: <reason>"` for each file that is not a valid report.
pub fn read_reports(root: &Path, session: &str) -> (Vec<Report>, Vec<String>) { Scanner::new(root.to_path_buf()).session(session) }

/// What tells a report file changed: its length and its modification time.
type Stamp = (u64, Option<SystemTime>);

/// The reader of the store that keeps what it read: each report file with its stamp, so the next read of a session reads
/// only the files that are new or changed (an origin written into a report, a report rewritten) and lists the folder
/// for the rest.
pub struct Scanner { root: PathBuf, known: HashMap<String, BTreeMap<String, (Stamp, Input)>> }

#[cfg(test)]
thread_local! {
    /// The report files read on this thread (the tests' count).
    static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Scanner {
    pub fn new(root: PathBuf) -> Self { Self { root, known: HashMap::new() } }
    /// The session's reports now, sorted by id, and a line `"<path>: <reason>"` for each file that is not a valid report.
    pub fn session(&mut self, session: &str) -> (Vec<Report>, Vec<String>) {
        let (mut reports, mut log) = (Vec::new(), Vec::new());
        let Ok(dir) = session_dir(&self.root, session) else { return (reports, log) };
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => { self.known.remove(session); return (reports, log); }
            Err(e) => { log.push(format!("{}: {e}", dir.display())); return (reports, log); }
        };
        let mut files: Vec<(String, Stamp)> = Vec::new();
        let mut marks: std::collections::HashSet<String> = std::collections::HashSet::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if let Some(id) = name.strip_suffix(READ).filter(|id| !name.starts_with('.') && valid_session(id)) { marks.insert(id.to_owned()); continue; }
            let Some(id) = report_id(name) else { continue };
            let stamp = entry.metadata().map(|m| (m.len(), m.modified().ok())).unwrap_or((0, None));
            files.push((id.to_owned(), stamp));
        }
        let old = self.known.remove(session).unwrap_or_default();
        let mut now = BTreeMap::new();
        for (id, stamp) in files {
            let input = match old.get(&id) {
                Some((was, input)) if *was == stamp => input.clone(),
                _ => {
                    #[cfg(test)] READS.with(|n| n.set(n.get() + 1));
                    let path = dir.join(format!("{id}.json"));
                    match fs::read(&path).map_err(|e| e.to_string()).and_then(|bytes| parse_input(&bytes)) {
                        Ok(input) => input,
                        Err(reason) => { log.push(format!("{}: {reason}", path.display())); continue; }
                    }
                }
            };
            now.insert(id, (stamp, input));
        }
        for (id, (_, input)) in &now {
            reports.push(Report { session: session.into(), id: id.clone(), input: input.clone(), read: marks.contains(id) });
        }
        if !now.is_empty() { self.known.insert(session.to_owned(), now); }
        log.sort();
        (reports, log)
    }
    /// The sessions with a folder under the root and the ones read before (a folder that went has no reports now).
    pub fn sessions(&self) -> Vec<String> {
        let mut names: std::collections::BTreeSet<String> = sessions(&self.root).into_iter().collect();
        names.extend(self.known.keys().cloned());
        names.into_iter().collect()
    }
    /// Does a job; each session read is told to `out`.
    pub fn run(&mut self, job: Job, out: &mut impl FnMut(Read)) {
        let start = matches!(job, Job::Start);
        match job {
            Job::Start | Job::All => for session in self.sessions() { self.tell(&session, start, out); },
            Job::Session(session) => self.tell(&session, false, out),
            Job::Mark(session, ids) => for id in ids {
                if let Err(e) = mark_read(&self.root, &session, &id) { eprintln!("rustam: reports: mark {session}/{id}: {e}"); }
            },
            Job::Remove(session, id) => if let Err(e) = remove_report(&self.root, &session, &id) { eprintln!("rustam: reports: remove {session}/{id}: {e}"); },
            Job::Origin(session, id, origin) => if let Err(e) = write_origin(&self.root, &session, &id, origin) { eprintln!("rustam: reports: origin {session}/{id}: {e}"); },
        }
    }
    fn tell(&mut self, session: &str, start: bool, out: &mut impl FnMut(Read)) {
        let (reports, bad) = self.session(session);
        for line in bad { eprintln!("rustam: reports: skipped {line}"); }
        out(Read { session: session.to_owned(), reports, start });
    }
}

/// What the window asks of the store's worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Job {
    /// The window's start: every session is read.
    Start,
    /// Anything may have changed (the watch's queue overflowed, the root went): every session is read.
    All,
    /// The session's folder changed: it is read (only its changed files).
    Session(String),
    /// The owner saw these reports of the session.
    Mark(String, Vec<String>),
    /// The owner's «×» on a report.
    Remove(String, String),
    /// The window completed a report's origin.
    Origin(String, String, Origin),
}

/// A session's reports as the worker read them; `start`: read at the window's start (not news).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Read { pub session: String, pub reports: Vec<Report>, pub start: bool }

/// The store's worker: a thread that does the window's jobs one at a time, in their order, and gives each read back to
/// the window's loop as an event.
pub struct Worker { jobs: mpsc::Sender<Job> }

impl Worker {
    pub fn spawn<'l, D: 'l>(handle: &LoopHandle<'l, D>, root: PathBuf, mut on_read: impl FnMut(Read) + 'l) -> io::Result<Self> {
        let (jobs, inbox) = mpsc::channel::<Job>();
        let (sender, reads) = channel::channel::<Read>();
        handle.insert_source(reads, move |event, _, _| if let channel::Event::Msg(read) = event { on_read(read) })
            .map_err(|e| io::Error::other(e.to_string()))?;
        std::thread::Builder::new().name("reports".into()).spawn(move || {
            let mut scanner = Scanner::new(root);
            // The window gone, its end of the channel goes: the thread ends with the last job.
            for job in inbox { scanner.run(job, &mut |read| { let _ = sender.send(read); }); }
        })?;
        Ok(Self { jobs })
    }
    pub fn send(&self, job: Job) { let _ = self.jobs.send(job); }
    /// A sender for the watch's callback.
    pub fn sender(&self) -> mpsc::Sender<Job> { self.jobs.clone() }
}

/// Writes the origin into the report's file (in its place, whole: a temp dotfile renamed over it). A report gone is not
/// an error.
pub fn write_origin(root: &Path, session: &str, id: &str, origin: Origin) -> io::Result<()> {
    let dir = session_dir(root, session)?;
    let id = checked_id(id)?;
    let path = dir.join(format!("{id}.json"));
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut input = parse_input(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if input.origin.as_ref() == Some(&origin) { return Ok(()); }
    input.origin = Some(origin);
    let mut bytes = serde_json::to_vec_pretty(&input).map_err(io::Error::other)?;
    bytes.push(b'\n');
    let temp = dir.join(format!(".{id}.origin"));
    write_synced(&temp, &bytes, false)?;
    if let Err(e) = fs::rename(&temp, &path) { let _ = fs::remove_file(&temp); return Err(e); }
    sync_dir(&dir);
    Ok(())
}

/// Marks a report as read by the owner: an empty `<id>.read` next to it. Marking it again changes nothing.
pub fn mark_read(root: &Path, session: &str, id: &str) -> io::Result<()> {
    let dir = session_dir(root, session)?;
    let id = checked_id(id)?;
    write_synced(&dir.join(format!("{id}{READ}")), b"", false)?;
    sync_dir(&dir);
    Ok(())
}

/// Removes a report, its read mark and the copies of its pictures (the mark first: no mark is left without its report;
/// the pictures last, read from the report). Missing files are not an error.
pub fn remove_report(root: &Path, session: &str, id: &str) -> io::Result<()> {
    let dir = session_dir(root, session)?;
    let id = checked_id(id)?;
    let path = dir.join(format!("{id}.json"));
    // Only the copies in the store's own picture folder are the report's; a path it kept points at the owner's file.
    let images = dir.join(IMAGES);
    let copies: Vec<PathBuf> = fs::read(&path).ok().and_then(|bytes| parse_input(&bytes).ok()).map_or_else(Vec::new, |input| {
        input.sections.into_iter().flat_map(|s| s.images).map(PathBuf::from).filter(|p| p.parent() == Some(images.as_path())).collect()
    });
    ignore_missing(fs::remove_file(dir.join(format!("{id}{READ}"))))?;
    ignore_missing(fs::remove_file(&path))?;
    for copy in copies { ignore_missing(fs::remove_file(copy))?; }
    if let Err(e) = fs::remove_dir(&images) {
        if !matches!(e.kind(), io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotFound) { return Err(e); }
    }
    // The session's last report gone, its folder goes too (a closed tab left it on disk with nothing to show it); one that
    // still holds anything (another report, a report being written) stays.
    match fs::remove_dir(&dir) {
        Err(e) if !matches!(e.kind(), io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotFound) => Err(e),
        _ => Ok(()),
    }
}

/// Watches the root for session folders and each session folder for its report files, and says which session
/// changed. Read marks and dotfiles (temp files) are not changes.
pub struct ReportWatch<'l, D> { _watch: FolderWatch<'l, D> }

impl<'l, D: 'l> ReportWatch<'l, D> {
    /// `root` must exist; it is not created here.
    pub fn new(handle: &LoopHandle<'l, D>, root: &Path, on_change: impl FnMut(ReportChange) + 'l) -> io::Result<Self> {
        Ok(Self { _watch: FolderWatch::new(handle, root, is_report, on_change)? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;
    use calloop::EventLoop;
    use std::{cell::RefCell, rc::Rc, time::{Duration, Instant, UNIX_EPOCH}};

    fn text(heading: &str, text: &str) -> Section {
        Section { heading: heading.into(), open: false, text: Some(text.into()), list: Vec::new(), table: None, images: Vec::new() }
    }
    fn input() -> Input { Input { title: "Night run".into(), summary: None, sections: vec![text("What", "done")], origin: None } }
    fn at(millis: u64) -> SystemTime { UNIX_EPOCH + Duration::from_millis(millis) }
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }
    fn ids(reports: &[Report]) -> Vec<&str> { reports.iter().map(|r| r.id.as_str()).collect() }

    fn reads() -> usize { READS.with(std::cell::Cell::get) }

    /// A change reads only the files that changed: the folder is listed, a file with the stamp it had is not read again.
    /// An origin written into a report is read back, and a report without one (written before origins) still reads.
    #[test]
    fn a_second_read_of_a_session_reads_only_its_new_and_changed_files() {
        let dir = TestDir::new("report-scan", "store");
        let root = dir.join("report");
        let ids: Vec<String> = (0..3).map(|i| write_report(&root, "s1", &input(), at(1_000 + i)).unwrap()).collect();
        let mut scan = Scanner::new(root.clone());
        let before = reads();
        assert_eq!(scan.session("s1").0.len(), 3);
        assert_eq!(reads() - before, 3, "the first read reads each file");
        let before = reads();
        mark_read(&root, "s1", &ids[0]).unwrap();
        let (reports, _) = scan.session("s1");
        assert_eq!((reads() - before, reports[0].read), (0, true), "nothing changed but a mark: no file is read, the mark is seen");
        let origin = Origin { session: "s1".into(), conversation: Some("c-1".into()), project: Some("/w/p".into()), checked: true, rule: ORIGIN_RULE };
        write_origin(&root, "s1", &ids[1], origin.clone()).unwrap();
        write_report(&root, "s1", &input(), at(2_000)).unwrap();
        let before = reads();
        let (reports, _) = scan.session("s1");
        assert_eq!(reads() - before, 2, "the report with its origin written and the new one");
        assert_eq!((reports.len(), reports[1].input.origin.as_ref()), (4, Some(&origin)));
        assert_eq!(reports[0].input.origin, None, "a report without an origin reads as before");
        remove_report(&root, "s1", &ids[2]).unwrap();
        assert_eq!(scan.session("s1").0.len(), 3, "a removed one is gone from the next read");
    }

    /// The window's start with 200 reports: the worker reads them all on its own thread and gives them to the loop as
    /// events; the loop's thread reads no file.
    #[test]
    fn the_worker_reads_200_reports_off_the_loop_thread() {
        let dir = TestDir::new("report-worker", "store");
        let root = dir.join("report");
        for i in 0..200u64 { write_report(&root, &format!("s{}", i % 10), &input(), at(1_000 + i)).unwrap(); }
        let mut lp: EventLoop<()> = EventLoop::try_new().unwrap();
        let got: Rc<RefCell<Vec<Read>>> = Rc::default();
        let sink = got.clone();
        let worker = Worker::spawn(&lp.handle(), root.clone(), move |read| sink.borrow_mut().push(read)).unwrap();
        let before = reads();
        worker.send(Job::Start);
        let until = Instant::now() + Duration::from_secs(20);
        while got.borrow().len() < 10 && Instant::now() < until { lp.dispatch(Some(Duration::from_millis(50)), &mut ()).unwrap(); }
        let got = got.borrow();
        assert_eq!(got.len(), 10, "one read per session");
        assert!(got.iter().all(|r| r.start && r.reports.len() == 20));
        assert_eq!(reads() - before, 0, "the loop's thread read no report");
    }

    #[test]
    fn parse_good_and_minimal_input() {
        let full = br#"{"title": "Panel", "extra": 1, "summary": "All of it", "sections": [
            {"heading": "Steps", "open": true, "text": "Did this", "list": ["a", "b"], "x": null,
             "table": {"head": ["k", "v"], "rows": [["1", "2"], ["3", "4"]]}, "images": ["/tmp/shot.png"]},
            {"heading": "Loose table", "table": {"rows": [["1"], ["2", "3"]]}}]}"#;
        let parsed = parse_input(full).unwrap();
        assert_eq!(parsed.title, "Panel");
        assert_eq!(parsed.summary.as_deref(), Some("All of it"));
        assert_eq!(parsed.sections[0], Section { heading: "Steps".into(), open: true, text: Some("Did this".into()),
            list: vec!["a".into(), "b".into()],
            table: Some(Table { head: vec!["k".into(), "v".into()], rows: vec![vec!["1".into(), "2".into()], vec!["3".into(), "4".into()]] }),
            images: vec!["/tmp/shot.png".into()] });
        assert_eq!(parsed.sections[1].table.as_ref().unwrap().rows.len(), 2, "rows of unequal length without a head");
        assert_eq!(parse_input(br#"{"title": "Only"}"#).unwrap(), Input { title: "Only".into(), summary: None, sections: Vec::new(), origin: None });
        let bytes = serde_json::to_vec(&parsed).unwrap();
        assert_eq!(parse_input(&bytes).unwrap(), parsed, "what is written is read back");
    }

    #[test]
    fn parse_errors_name_their_place() {
        let err = |s: &str| parse_input(s.as_bytes()).unwrap_err();
        assert!(err("{nope").starts_with("not valid JSON: "), "{}", err("{nope"));
        assert!(err("[1]").starts_with("not a JSON object"));
        assert_eq!(err("{}"), "\"title\": missing");
        assert!(err(r#"{"title": 3}"#).starts_with("\"title\": invalid type"));
        assert_eq!(err(r#"{"title": "  "}"#), "\"title\": empty");
        assert_eq!(err(r#"{"title": "a\nb"}"#), "\"title\": a line break in it (the title is one line)");
        assert!(err(r#"{"title": "t", "summary": 1}"#).starts_with("\"summary\": invalid type"));
        assert!(err(r#"{"title": "t", "sections": 3}"#).starts_with("\"sections\": invalid type"));
        let one = |s: &str| err(&format!(r#"{{"title": "t", "sections": [{{"heading": "ok", "text": "x"}}, {s}]}}"#));
        assert_eq!(one(r#"{"text": "x"}"#), "section 2: missing field `heading`");
        assert_eq!(one(r#"{"heading": 5}"#), "section 2: invalid type: integer `5`, expected a string");
        assert_eq!(one(r#"{"heading": " ", "text": "x"}"#), "section 2: \"heading\" is empty");
        assert_eq!(one(r#"{"heading": "h", "list": ["a", " "]}"#), "section 2, list item 2: empty");
        assert_eq!(one(r#"{"heading": "h", "table": {"head": ["a", "b"], "rows": [["1", "2"], ["3"]]}}"#),
            "section 2, table: row 2 has 1 cells, the head has 2");
        assert_eq!(one(r#"{"heading": "h", "images": ["/a.png", "b.png"]}"#), "section 2, image 2: not an absolute path");
        assert_eq!(one(r#"{"heading": "h"}"#), "section 2: nothing in it");
        assert_eq!(one(r#"{"heading": "h", "text": " ", "table": {}}"#), "section 2: nothing in it");
    }

    #[test]
    fn the_root() {
        let env = |pairs: &'static [(&'static str, &'static str)]| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| OsString::from(v));
        assert_eq!(report_root(&env(&[("XDG_STATE_HOME", "/s"), ("HOME", "/h")])).unwrap(), PathBuf::from("/s/rustam/report"));
        assert_eq!(report_root(&env(&[("HOME", "/h")])).unwrap(), PathBuf::from("/h/.local/state/rustam/report"));
        assert!(report_root(&env(&[])).is_err());
    }

    #[test]
    fn two_reports_of_one_millisecond_take_the_next_number() {
        let root = TestDir::new("report", "write");
        let first = write_report(&root, "s1", &input(), at(1_700_000_000_123)).unwrap();
        let second = write_report(&root, "s1", &input(), at(1_700_000_000_123)).unwrap();
        assert_eq!((first.as_str(), second.as_str()), ("1700000000123-000", "1700000000123-001"), "the same title twice is two reports");
        assert_eq!(names(&root.join("s1")), ["1700000000123-000.json", "1700000000123-001.json"], "no temp file left");
        let early = write_report(&root, "s1", &input(), at(5)).unwrap();
        let (reports, log) = read_reports(&root, "s1");
        assert!(log.is_empty(), "{log:?}");
        assert_eq!(ids(&reports), [early.as_str(), &first, &second], "sorted by time");
        assert_eq!(reports[0], Report { session: "s1".into(), id: early, input: input(), read: false });
        assert_eq!(write_report(&root, "../x", &input(), at(1)).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn a_broken_report_is_skipped_and_named_and_marks_and_dotfiles_are_not_reports() {
        let root = TestDir::new("report", "broken");
        write_report(&root, "s1", &input(), at(1)).unwrap();
        write_report(&root, "s1", &input(), at(3)).unwrap();
        let dir = root.join("s1");
        fs::write(dir.join("0000000000002-000.json"), b"{\"title\": \"\"}").unwrap();
        fs::write(dir.join("0000000000001-000.read"), b"").unwrap();
        fs::write(dir.join("0000000000009-000.read"), b"").unwrap();
        fs::write(dir.join(".0000000000004-000.tmp"), b"x").unwrap();
        fs::write(dir.join("0000000000005-000.tmp"), b"x").unwrap();
        fs::write(dir.join(".hidden.json"), b"x").unwrap();
        let (reports, log) = read_reports(&root, "s1");
        assert_eq!(ids(&reports), ["0000000000001-000", "0000000000003-000"]);
        assert_eq!(log, [format!("{}: \"title\": empty", dir.join("0000000000002-000.json").display())]);
        assert_eq!(read_reports(&root, "missing"), (Vec::new(), Vec::new()));
        assert_eq!(read_reports(&root, "../s1"), (Vec::new(), Vec::new()));
        fs::create_dir(root.join("bad name")).unwrap();
        fs::write(root.join("file"), b"x").unwrap();
        assert_eq!(sessions(&root), ["s1"]);
    }

    #[test]
    fn marking_read_and_removing() {
        let root = TestDir::new("report", "read");
        let id = write_report(&root, "s1", &input(), at(1)).unwrap();
        let other = write_report(&root, "s1", &input(), at(2)).unwrap();
        mark_read(&root, "s1", &id).unwrap();
        mark_read(&root, "s1", &id).unwrap();
        let (reports, _) = read_reports(&root, "s1");
        assert_eq!(reports.iter().map(|r| r.read).collect::<Vec<_>>(), [true, false]);
        assert_eq!(names(&root.join("s1")), [format!("{id}.json"), format!("{id}.read"), format!("{other}.json")], "one mark, no temp file");
        assert_eq!(fs::read(root.join("s1").join(format!("{id}.read"))).unwrap(), b"");
        assert_eq!(mark_read(&root, "s1", "../x").unwrap_err().kind(), io::ErrorKind::InvalidInput);
        remove_report(&root, "s1", &id).unwrap();
        assert_eq!(names(&root.join("s1")), [format!("{other}.json")], "the report and its mark are gone");
        remove_report(&root, "s1", &id).unwrap();
        remove_report(&root, "gone", &id).unwrap();
        assert_eq!(remove_report(&root, "../x", &id).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        remove_report(&root, "s1", &other).unwrap();
        assert!(!root.join("s1").exists(), "the last report gone, its folder goes with it");
        write_report(&root, "s1", &input(), at(3)).unwrap();
        fs::create_dir(root.join("x")).unwrap();
        remove_session(&root, "s1").unwrap();
        assert!(!root.join("s1").exists() && root.join("x").exists());
        remove_session(&root, "s1").unwrap();
    }

    /// RU-114 (5): the store keeps the newest reports of all sessions; a new one beyond the limit takes the oldest away,
    /// with its mark, whichever session it was in.
    #[test]
    fn a_new_report_beyond_the_limit_takes_the_place_of_the_oldest() {
        let root = TestDir::new("report", "keep");
        let first = write_report_keeping(&root, "s1", &input(), at(1), 3).unwrap();
        mark_read(&root, "s1", &first).unwrap();
        let second = write_report_keeping(&root, "s2", &input(), at(2), 3).unwrap();
        let third = write_report_keeping(&root, "s1", &input(), at(3), 3).unwrap();
        assert_eq!(read_reports(&root, "s1").0.len() + read_reports(&root, "s2").0.len(), 3, "up to the limit all stay");
        let fourth = write_report_keeping(&root, "s2", &input(), at(4), 3).unwrap();
        assert_eq!(ids(&read_reports(&root, "s1").0), [third.as_str()], "the oldest went, with its mark");
        assert_eq!(names(&root.join("s1")), [format!("{third}.json")]);
        assert_eq!(ids(&read_reports(&root, "s2").0), [second.as_str(), fourth.as_str()]);
        // A report written with a clock behind the others stays: it is the one that came.
        let late = write_report_keeping(&root, "s3", &input(), at(0), 3).unwrap();
        assert_eq!(ids(&read_reports(&root, "s3").0), [late.as_str()]);
        assert_eq!(ids(&read_reports(&root, "s2").0), [fourth.as_str()], "the oldest of the others went");
        assert_eq!(ids(&read_reports(&root, "s1").0), [third.as_str()]);
    }
    /// RU-114 (5): a report's pictures are copied into the store when it is written, so it shows them after the files it
    /// named are gone; removing the report removes the copies. A picture missing at the time keeps its path.
    #[test]
    fn a_reports_pictures_are_kept_in_the_store_and_go_with_it() {
        let root = TestDir::new("report", "images");
        let outside = TestDir::new("report", "shots");
        let shot = outside.join("shot one.png");
        fs::write(&shot, b"\x89PNG-bytes").unwrap();
        let missing = outside.join("gone.png").to_string_lossy().into_owned();
        let mut with = input();
        with.sections[0].images = vec![shot.to_string_lossy().into_owned(), missing.clone()];
        let id = write_report(&root, "s1", &with, at(5)).unwrap();
        fs::remove_file(&shot).unwrap();
        let (reports, bad) = read_reports(&root, "s1");
        assert!(bad.is_empty(), "{bad:?}");
        let images = &reports[0].input.sections[0].images;
        let copy = PathBuf::from(&images[0]);
        assert_eq!(copy.parent(), Some(root.join("s1").join("images").as_path()), "the copy is in the store");
        assert!(copy.file_name().unwrap().to_str().unwrap().ends_with("shot one.png"), "and keeps the file's name");
        assert_eq!(fs::read(&copy).unwrap(), b"\x89PNG-bytes", "the original gone, the copy shows");
        assert_eq!(images[1], missing, "a picture missing when written keeps its path");
        assert_eq!(names(&root.join("s1")), [format!("{id}.json"), "images".to_owned()], "the folder of copies is not a report");
        remove_report(&root, "s1", &id).unwrap();
        assert!(!copy.exists() && !root.join("s1").exists(), "the copies and the folders went with the report");
    }

    fn with_pictures(paths: &[&Path]) -> Input {
        let mut with = input();
        with.sections[0].images = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        with
    }
    fn copies_of(root: &Path, session: &str) -> Vec<String> {
        let dir = root.join(session).join("images");
        if dir.exists() { names(&dir) } else { Vec::new() }
    }

    /// The picture copies of the whole store stay within the byte limit: the oldest go first, whichever session they are
    /// in, their reports stay, and the copies of the report just written stay even when they alone are over the limit.
    #[test]
    fn the_picture_copies_of_the_store_stay_within_the_byte_limit() {
        let root = TestDir::new("report", "images-keep");
        let outside = TestDir::new("report", "images-keep-shots");
        let (a, b, c, big) = (outside.join("a.png"), outside.join("b.png"), outside.join("c.png"), outside.join("big.png"));
        for shot in [&a, &b, &c] { fs::write(shot, [7u8; 40]).unwrap(); }
        fs::write(&big, [9u8; 150]).unwrap();
        let first = write_report_limited(&root, "s1", &with_pictures(&[&a]), at(1_000), KEEP, 100).unwrap();
        let second = write_report_limited(&root, "s2", &with_pictures(&[&b]), at(2_000), KEEP, 100).unwrap();
        assert_eq!((copies_of(&root, "s1").len(), copies_of(&root, "s2").len()), (1, 1), "80 bytes: both stay");
        write_report_limited(&root, "s3", &with_pictures(&[&c]), at(3_000), KEEP, 100).unwrap();
        assert_eq!(copies_of(&root, "s1"), Vec::<String>::new(), "120 bytes: the oldest copy went, with its empty folder");
        assert!(!root.join("s1").join("images").exists());
        assert_eq!((copies_of(&root, "s2").len(), copies_of(&root, "s3").len()), (1, 1), "the newer ones stay");
        assert_eq!(ids(&read_reports(&root, "s1").0), [first.as_str()], "the older report itself stays");
        let kept = &read_reports(&root, "s2").0[0].input.sections[0].images[0];
        assert!(Path::new(kept).exists(), "a report whose copy stayed shows it: {kept}");
        let bigger = write_report_limited(&root, "s4", &with_pictures(&[&big]), at(4_000), KEEP, 100).unwrap();
        assert_eq!(copies_of(&root, "s4").len(), 1, "the new report's own copy stays though it alone is over the limit");
        assert_eq!((copies_of(&root, "s2"), copies_of(&root, "s3")), (Vec::new(), Vec::new()), "and everything older goes");
        assert_eq!(ids(&read_reports(&root, "s2").0), [second.as_str()]);
        assert_eq!(ids(&read_reports(&root, "s4").0), [bigger.as_str()]);
    }

    /// One picture named twice in a report is copied once; both mentions name the copy. Another file with the same
    /// bytes is another file.
    #[test]
    fn one_picture_named_twice_in_a_report_is_copied_once() {
        let root = TestDir::new("report", "images-twice");
        let outside = TestDir::new("report", "images-twice-shots");
        let (shot, link, twin) = (outside.join("shot.png"), outside.join("link.png"), outside.join("twin.png"));
        fs::write(&shot, b"same").unwrap();
        fs::write(&twin, b"same").unwrap();
        fs::hard_link(&shot, &link).unwrap();
        let mut with = with_pictures(&[&shot, &shot, &twin]);
        with.sections.push(text("More", "again"));
        with.sections[1].images = vec![shot.to_string_lossy().into_owned(), link.to_string_lossy().into_owned()];
        write_report(&root, "s1", &with, at(5)).unwrap();
        let (reports, bad) = read_reports(&root, "s1");
        assert!(bad.is_empty(), "{bad:?}");
        let (one, two) = (&reports[0].input.sections[0].images, &reports[0].input.sections[1].images);
        assert_eq!((&one[0], &one[1]), (&one[1], &one[0]), "both mentions in a section name one copy");
        assert_eq!((&one[0], &one[0]), (&two[0], &two[1]), "so do the ones in another section, the hard link too");
        assert_ne!(one[0], one[2], "a file of the same bytes is another file");
        assert_eq!(copies_of(&root, "s1").len(), 2, "two files, two copies");
    }

    type Seen = Rc<RefCell<Vec<ReportChange>>>;
    fn until(loop_: &mut EventLoop<()>, done: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() { return false; }
            loop_.dispatch(Some(left), &mut ()).unwrap();
        }
        true
    }
    fn has(seen: &Seen, change: &ReportChange) -> bool { seen.borrow().contains(change) }
    fn session(name: &str) -> ReportChange { ReportChange::Session(name.into()) }

    #[test]
    fn the_watch_names_the_session_of_a_report_and_ignores_marks_and_dotfiles() {
        let root = TestDir::new("report", "watch");
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let seen: Seen = Rc::new(RefCell::new(Vec::new()));
        let events = seen.clone();
        let _watch = ReportWatch::new(&loop_.handle(), &root, move |change| events.borrow_mut().push(change)).unwrap();
        let id = write_report(&root, "s1", &input(), at(1)).unwrap();
        assert!(until(&mut loop_, || has(&seen, &session("s1"))), "a report in a new session folder is announced");
        seen.borrow_mut().clear();
        write_report(&root, "s1", &input(), at(2)).unwrap();
        assert!(until(&mut loop_, || has(&seen, &session("s1"))), "a report in a known session folder is announced");
        seen.borrow_mut().clear();
        mark_read(&root, "s1", &id).unwrap();
        fs::write(root.join("s1/.note.json"), b"x").unwrap();
        // The marker: one queue keeps its order, so whatever the mark and the dotfile gave has been read once it comes.
        write_report(&root, "m", &input(), at(3)).unwrap();
        assert!(until(&mut loop_, || has(&seen, &session("m"))), "the marker came");
        assert!(!has(&seen, &session("s1")), "a read mark and a dotfile are not changes: {:?}", seen.borrow());
        seen.borrow_mut().clear();
        remove_session(&root, "s1").unwrap();
        assert!(until(&mut loop_, || has(&seen, &session("s1"))), "a removed session is announced");
        assert!(ReportWatch::new(&loop_.handle(), &root.join("none"), |_| {}).is_err(), "the root must exist");
    }
}
