use super::{registry::Registry, types::{Project, SessionMeta, Source}};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{collections::{BTreeMap, HashSet}, fs, path::{Path, PathBuf}, time::SystemTime};
use crate::load::Places;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub roots: Vec<PathBuf>,
    pub depth: usize,
    pub exclude: Vec<String>,
    pub claude_bin: String,
    pub font: String,
    pub scrollback_lines: i64,
    /// `true` keeps Claude Code's alt-screen ("fullscreen") renderer; `false` (default) runs the classic renderer
    /// so the terminal scrollbar and VTE scrollback work.
    pub claude_fullscreen: bool,
    /// What "Generate summary" asks `claude -p` in the project's folder (the window's settings, "Prompts").
    pub prompt_summary: String,
    /// What "Continue in new session…" puts into the new session's input box; `{name}`, `{id}` and `{transcript}`
    /// stand for the conversation's hub name, its id and its transcript (the window's settings, "Prompts").
    pub prompt_continue: String,
    /// The memory one rustam session may use before it is slowed down, and all sessions together, in GB (the window's
    /// settings, "Memory"). Absent or zero or less: the machine's default (half and 80 % of the RAM).
    pub session_memory_gb: f64,
    pub sessions_memory_gb: f64,
    /// The program that opens a file at a line when it is Ctrl+clicked as `path:line`, as a template such as
    /// `subl {path}:{line}` or `kate -l {line} {path}`. Empty: the desktop's default editor is used when rustam knows its
    /// line syntax, else the first known editor found on the PATH, else the file opens without the line.
    pub open_at_line: String,
    /// The language of the window: `en`, `ru` or `uk` (the window's settings, "Language"). Absent or empty: English.
    pub language: String,
    /// The style the window is drawn in: the folder `styles/<id>` of the settings folder (the window's settings, "Style").
    /// Absent, empty or `default`: the built-in look. A name with no folder is the built-in look too, and the file is kept.
    pub style: String,
    /// Why config.toml was not used (it does not parse or cannot be read): everything above is then the built-in
    /// default, and the window says so once instead of quietly running with other roots.
    #[serde(skip)]
    pub load_error: Option<String>,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            // No built-in roots: the projects are what `roots` of config.toml names, the registry and the transcripts.
            roots: Vec::new(),
            depth: 1,
            exclude: vec!["google-gen".into(), "claude-hub/app/target".into()],
            claude_bin: "claude".into(),
            font: "monospace 11".into(),
            scrollback_lines: 10_000,
            claude_fullscreen: false,
            prompt_summary: super::summary::PROMPT.into(),
            prompt_continue: CONTINUE_PROMPT.into(),
            session_memory_gb: 0.0,
            sessions_memory_gb: 0.0,
            open_at_line: String::new(),
            language: String::new(),
            style: String::new(),
            load_error: None,
        }
    }
}
/// The original's text of "Continue in new session…" (`sessions.rs:697`), the default of `prompt_continue`.
pub const CONTINUE_PROMPT: &str = "Continue from session \"{name}\" (id {id}, transcript {transcript}). Read its last messages before acting. Task: ";
/// The prompts of the window's settings into `config.toml` at `path`: only their two keys change, the rest of the file
/// (the owner's keys, comments, order) stays as written. A file that does not parse is not touched.
pub fn save_prompts(path: &Path, summary: &str, continue_new: &str) -> Result<(), String> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{} cannot be read: {e}", path.display())),
    };
    let mut doc = raw.parse::<toml_edit::DocumentMut>().map_err(|e| format!("{} does not parse: {}", path.display(), e.message()))?;
    doc["prompt_summary"] = toml_edit::value(summary);
    doc["prompt_continue"] = toml_edit::value(continue_new);
    super::atomic_write(path, doc.to_string().as_bytes()).map_err(|e| format!("{} cannot be written: {e}", path.display()))
}
/// The memory limits of the window's settings into `config.toml` at `path`, in GB: only their two keys change (a value of
/// zero or less is the machine's default: its key is removed), the rest of the file stays as written. A file that does
/// not parse is not touched.
pub fn save_memory(path: &Path, session_gb: f64, all_gb: f64) -> Result<(), String> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{} cannot be read: {e}", path.display())),
    };
    let mut doc = raw.parse::<toml_edit::DocumentMut>().map_err(|e| format!("{} does not parse: {}", path.display(), e.message()))?;
    for (key, gb) in [("session_memory_gb", session_gb), ("sessions_memory_gb", all_gb)] {
        if gb.is_finite() && gb > 0.0 { doc[key] = toml_edit::value(gb); } else { doc.remove(key); }
    }
    super::atomic_write(path, doc.to_string().as_bytes()).map_err(|e| format!("{} cannot be written: {e}", path.display()))
}
/// The window's language (`en`, `ru`, `uk`) into `config.toml` at `path`: only its key changes, the rest of the file stays as
/// written. A file that does not parse is not touched.
pub fn save_language(path: &Path, code: &str) -> Result<(), String> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{} cannot be read: {e}", path.display())),
    };
    let mut doc = raw.parse::<toml_edit::DocumentMut>().map_err(|e| format!("{} does not parse: {}", path.display(), e.message()))?;
    doc["language"] = toml_edit::value(code);
    super::atomic_write(path, doc.to_string().as_bytes()).map_err(|e| format!("{} cannot be written: {e}", path.display()))
}
/// The window's style (`default` or the id of a folder under `styles/`) into `config.toml` at `path`: only its key changes,
/// the rest of the file stays as written. A file that does not parse is not touched.
pub fn save_style(path: &Path, id: &str) -> Result<(), String> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{} cannot be read: {e}", path.display())),
    };
    let mut doc = raw.parse::<toml_edit::DocumentMut>().map_err(|e| format!("{} does not parse: {}", path.display(), e.message()))?;
    doc["style"] = toml_edit::value(id);
    super::atomic_write(path, doc.to_string().as_bytes()).map_err(|e| format!("{} cannot be written: {e}", path.display()))
}
pub fn load_config(path: &Path, home: Option<&Path>) -> Config {
    match fs::read_to_string(path) {
        Ok(raw) => match toml::from_str::<Config>(&raw) {
            Ok(c) => c.tidy(home),
            Err(e) => {
                eprintln!("Failed to parse config {}: {e}", path.display());
                // the place of the mistake is counted from the error's position in the text (toml's `message()` is
                // the bare sentence, without it)
                let place = e.span().and_then(|span| raw.get(..span.start)).map(|before| format!("line {}, column {}: ",
                    before.matches('\n').count() + 1, before.rsplit('\n').next().unwrap_or_default().chars().count() + 1)).unwrap_or_default();
                Config { load_error: Some(format!("{} is not used — built-in defaults apply: {place}{}", path.display(), e.message())), ..Config::default() }
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let config = Config::default();
            if let Ok(raw) = toml::to_string_pretty(&config) { let _ = super::atomic_write(path, raw.as_bytes()); }
            config
        }
        Err(e) => {
            eprintln!("Failed to read config {}: {e}", path.display());
            Config { load_error: Some(format!("{} cannot be read — built-in defaults apply: {e}", path.display())), ..Config::default() }
        }
    }
}
impl Config {
    /// Path values as the owner writes them, made what the rest compares: "~" and "~/…" are the home folder (in
    /// `roots` and in `exclude`), and an empty `exclude` entry — it would match every folder — is no entry.
    fn tidy(mut self, home: Option<&Path>) -> Self {
        let expand = |path: &Path| match (path.strip_prefix("~"), &home) {
            (Ok(rest), Some(home)) if rest.as_os_str().is_empty() => home.to_path_buf(),
            (Ok(rest), Some(home)) => home.join(rest),
            _ => path.to_path_buf(),
        };
        self.roots = self.roots.iter().map(|root| expand(root)).collect();
        self.exclude = self.exclude.iter().map(|entry| entry.trim()).filter(|entry| !entry.is_empty())
            .map(|entry| expand(Path::new(entry)).to_string_lossy().into_owned()).collect();
        self
    }
}
fn normalize(path: &Path) -> PathBuf { fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()) }
/// The `exclude` rule of config.toml, for every way a folder can become a project (root walk, a transcript, a
/// registry record): the folder or a folder above it is named like an `exclude` entry, or its last folders are the
/// entry's ("hub/app/target"); a full path names that one folder. Whole folder names are compared, never letters:
/// "old" does not hide "bold". What lies inside an excluded folder is excluded with it — the root walk never
/// descends there either.
pub fn excluded(path: &Path, config: &Config) -> bool {
    path.ancestors().any(|dir| config.exclude.iter().any(|entry| !entry.is_empty() && dir.ends_with(entry)))
}
fn root_dirs(config: &Config) -> Vec<PathBuf> {
    let roots: HashSet<PathBuf> = config.roots.iter().map(|p| normalize(p)).collect();
    let mut result = Vec::new();
    for root in &config.roots {
        let mut frontier = vec![normalize(root)];
        for _ in 0..config.depth {
            let mut next = Vec::new();
            for parent in frontier {
                if let Ok(entries) = fs::read_dir(&parent) { for entry in entries.flatten() {
                    let path = entry.path();
                    if !path.is_dir() || excluded(&path, config) { continue; }
                    let path = normalize(&path);
                    if !roots.contains(&path) { result.push(path.clone()); }
                    next.push(path);
                } }
            }
            frontier = next;
        }
    }
    result
}
fn newest_work_resume(path: &Path) -> Option<PathBuf> {
    let mut files: Vec<_> = fs::read_dir(path.join("work")).ok()?.flatten()
        .map(|e| e.path().join("RESUME.md")).filter(|p| p.is_file()).collect();
    files.sort_by(|a, b| {
        let a_name = a.parent().and_then(|p| p.file_name());
        let b_name = b.parent().and_then(|p| p.file_name());
        b_name.cmp(&a_name).then_with(|| mtime(b).cmp(&mtime(a)))
    });
    files.into_iter().next()
}
fn key_files(path: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if let Ok(entries) = fs::read_dir(path) { for entry in entries.flatten() {
        let p = entry.path(); if !p.is_file() { continue; }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("README") || name == "CLAUDE.md" || name == "RESUME.md" || name == "NEXT.md" || name.starts_with("HUMAN") && name.ends_with(".md") { files.push(p); }
    } }
    if let Some(p) = newest_work_resume(path) { files.push(p); }
    files.sort_by_key(|a| std::cmp::Reverse(mtime(a)));
    files
}
fn mtime(path: &Path) -> Option<SystemTime> { fs::metadata(path).ok()?.modified().ok() }
fn plain_paragraph(raw: &str) -> Option<String> {
    let mut paragraph = String::new();
    for line in raw.lines() {
        let s = line.trim();
        if s.is_empty() { if !paragraph.is_empty() { break; } continue; }
        if s.starts_with('#') || s.starts_with("![") || s.starts_with("[![") || s.starts_with('<')
            || (s.starts_with('[') && s.contains("](") && s.ends_with(')')) {
            if !paragraph.is_empty() { break; }
            continue;
        }
        if !paragraph.is_empty() { paragraph.push(' '); }
        paragraph.push_str(s);
    }
    (!paragraph.is_empty()).then(|| paragraph.chars().take(240).collect())
}
const MAX_SCAN_BYTES: u64 = 64 * 1024;

fn read_capped(path: &Path, max_bytes: u64) -> Option<String> {
    use std::io::Read;
    let file = fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(max_bytes).read_to_end(&mut buf).ok()?;
    match std::str::from_utf8(&buf) {
        Ok(s) => Some(s.to_string()),
        Err(e) if e.valid_up_to() > 0 => {
            Some(std::str::from_utf8(&buf[..e.valid_up_to()]).unwrap().to_string())
        }
        Err(_) => None,
    }
}

fn seed(path: &Path) -> String {
    let read = |name: &str| read_capped(&path.join(name), MAX_SCAN_BYTES);
    if let Some(readme) = read("README.md") {
        if let Some(text) = plain_paragraph(&readme) { return text; }
        if let Some(heading) = readme.lines().map(str::trim).find_map(|line| line.strip_prefix("# ").filter(|s| !s.trim().is_empty())) {
            return heading.trim().chars().take(240).collect();
        }
    }
    for name in ["CLAUDE.md", "RESUME.md", "NEXT.md"] {
        if let Some(text) = read(name).and_then(|raw| plain_paragraph(&raw)) { return text; }
    }
    if let Some(raw) = newest_work_resume(path).and_then(|file| read_capped(&file, MAX_SCAN_BYTES)) {
        if let Some(goal) = raw.lines().map(str::trim).find(|line| line.starts_with("Goal:") && line.len() > 5) {
            return goal.chars().take(240).collect();
        }
        if let Some(text) = plain_paragraph(&raw) { return text; }
    }
    String::new()
}
/// Directories whose sub-folders are scratch space, never projects by themselves.
pub fn temp_roots(places: &Places) -> &[PathBuf] { &places.temp_roots }
pub fn discover(config: &Config, sessions: Vec<SessionMeta>, registry: &Registry, places: &Places) -> Vec<Project> {
    discover_with_live(config, sessions, &[], registry, places)
}
/// A session running now: its folder and when it started (a Claude Code record, a session of rustam).
pub type LiveFolder = (PathBuf, DateTime<Utc>);
/// `discover`, with the sessions that run now. A running session makes its folder a project as a transcript does (outside
/// temp dirs, unless hidden or deleted) — it may not have written a line yet, or it is no Claude Code at all — and its
/// start counts as activity, as the old hub's `recency` ("a claude that runs there now"): a new project with a live
/// session is at the top of Recent at once.
pub fn discover_with_live(config: &Config, sessions: Vec<SessionMeta>, live: &[LiveFolder], registry: &Registry, places: &Places) -> Vec<Project> {
    let mut map: BTreeMap<PathBuf, Source> = BTreeMap::new();
    for path in root_dirs(config) { map.insert(path, Source::Roots); }
    // A session alone makes a project only outside temp/cache dirs: delegates' throwaway `claude` runs in a scratchpad
    // or /tmp must not appear as projects (owner 03.11). Roots and registered (opened/created) projects still count.
    let temp = temp_roots(places);
    for s in &sessions {
        if s.cwd.as_os_str().is_empty() { continue; }
        let path = normalize(&s.cwd);
        if temp.iter().any(|t| path.starts_with(t)) { continue; }
        map.entry(path).or_insert(Source::Transcript);
    }
    let live: Vec<(PathBuf, DateTime<Utc>)> = live.iter().filter(|(cwd, _)| !cwd.as_os_str().is_empty()).map(|(cwd, at)| (normalize(cwd), *at)).collect();
    for (path, _) in &live {
        if temp.iter().any(|t| path.starts_with(t)) { continue; }
        map.entry(path.clone()).or_insert(Source::Transcript);
    }
    for path in registry.projects.keys() { map.entry(normalize(path)).or_insert(Source::Registry); }
    // hidden in config.toml means hidden (owner 12.11), also when claude was run there or the hub once opened it
    map.retain(|path, _| !excluded(path, config));
    if !registry.deleted_projects.is_empty() {
        let deleted: HashSet<PathBuf> = registry.deleted_projects.iter().map(|p| normalize(p)).collect();
        map.retain(|path, _| !deleted.contains(path));
    }
    let mut grouped: BTreeMap<PathBuf, Vec<SessionMeta>> = BTreeMap::new();
    for s in sessions { grouped.entry(normalize(&s.cwd)).or_default().push(s); }
    let mut projects = Vec::new();
    for (path, source) in map {
        let key = key_files(&path);
        let mut sess = grouped.remove(&path).unwrap_or_default();
        sess.sort_by_key(|a| std::cmp::Reverse(a.last_activity));
        let last_activity: Option<DateTime<Utc>> = key.iter().filter_map(|f| mtime(f)).map(DateTime::<Utc>::from)
            .chain(sess.iter().map(|s| s.last_activity)).chain(live.iter().filter(|(cwd, _)| *cwd == path).map(|(_, at)| *at)).max();
        let record = registry.projects.get(&path);
        let summary = match record { Some(r) if !r.summary_source.is_empty() && r.summary_source != "seed" => r.summary.clone(), _ => seed(&path) };
        let name = if places.home.as_deref() == Some(path.as_path()) { "Home".into() }
            else { path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string()) };
        projects.push(Project { path, name, source, summary, title: record.and_then(|r| r.title.clone()), icon: record.and_then(|r| r.icon.clone()),
            tags: record.map(|r| r.tags.clone()).unwrap_or_default(), pinned: record.is_some_and(|r| r.pinned), pin_order: record.and_then(|r| r.pin_order),
            archived: record.is_some_and(|r| r.archived), last_activity, last_opened: record.and_then(|r| r.last_opened),
            key_files: key, sessions: sess });
    }
    projects.sort_by(project_order);
    projects
}
/// Pinned projects first; among them the manual `pin_order` (ranked before unranked), then — also for every project
/// without a rank — newest activity, then name, so the order is always deterministic. A project with no activity yet
/// (no files, no conversations: just made) counts the moment it was opened or created, as the old hub's `recency`: it
/// is at the top of Recent at once, not at the end of All.
pub fn project_order(a: &Project, b: &Project) -> std::cmp::Ordering {
    let rank = |p: &Project| if p.pinned { p.pin_order.map_or((1, 0), |r| (0, r)) } else { (2, 0) };
    let recency = |p: &Project| p.last_activity.or(p.last_opened);
    b.pinned.cmp(&a.pinned).then_with(|| rank(a).cmp(&rank(b)))
        .then_with(|| recency(b).cmp(&recency(a))).then_with(|| a.name.cmp(&b.name))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn seed_uses_newest_work_resume_when_root_docs_missing() {
        let root = crate::test_dir::TestDir::new("projects", "seed-newest-resume");
        let older = root.join("work/2026-01-01-old/RESUME.md");
        let newer = root.join("work/2026-10-29-new/RESUME.md");
        fs::create_dir_all(older.parent().unwrap()).unwrap();
        fs::create_dir_all(newer.parent().unwrap()).unwrap();
        fs::write(&older, "Old state.").unwrap();
        fs::write(&newer, "# Resume\n\nCurrent state and next step.").unwrap();
        assert_eq!(seed(&root), "Current state and next step.");
        assert!(key_files(&root).contains(&newer));
    }
    #[test]
    fn seed_fallbacks() {
        let root = crate::test_dir::TestDir::new("projects", "seed-fallbacks");
        type FileFixture<'a> = (&'a str, &'a str);
        type TestCase<'a> = (&'a str, &'a [FileFixture<'a>], &'a str);
        let cases: &[TestCase] = &[
            ("work-resume", &[("work/2026-10-29-test/RESUME.md", "# RESUME — test\n\nGoal: Current work\n")], "Goal: Current work"),
            ("next", &[("NEXT.md", "Next step.")], "Next step."),
            ("root-resume", &[("RESUME.md", "Root resume.")], "Root resume."),
            ("claude", &[("CLAUDE.md", "Claude guidance.")], "Claude guidance."),
            ("readme-paragraph", &[("README.md", "# README heading\n\n[![badge](url)](url)\n![image](url)\n<div>ignored</div>\n\nREADME paragraph.")], "README paragraph."),
            ("readme-h1", &[("README.md", "# Heading only\n")], "Heading only"),
        ];
        for (name, files, expected) in cases {
            let fixture = root.join(name);
            for (file, content) in *files {
                let path = fixture.join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, content).unwrap();
            }
            assert_eq!(seed(&fixture), *expected, "fixture: {name}");
        }
    }
    #[test]
    fn discover_skips_deleted_projects() {
        let root = crate::test_dir::TestDir::new("projects", "discover-deleted");
        let keep = root.join("keep"); let gone = root.join("gone");
        fs::create_dir_all(&keep).unwrap(); fs::create_dir_all(&gone).unwrap();
        let config = Config { roots: vec![root.to_path_buf()], depth: 1, exclude: vec![], ..Config::default() };
        let mut registry = Registry::default();
        registry.projects.insert(gone.clone(), Default::default());
        let names = |r: &Registry| discover(&config, vec![], r, &Places::under(&root)).into_iter().map(|p| p.name).collect::<Vec<_>>();
        let mut before = names(&registry); before.sort();
        assert_eq!(before, vec!["gone".to_string(), "keep".to_string()]);
        registry.deleted_projects.insert(normalize(&gone));
        registry.projects.remove(&gone);
        assert_eq!(names(&registry), vec!["keep".to_string()]);
        // a session whose cwd is the deleted folder does not bring it back
        let stamp = Utc::now();
        let session = SessionMeta { id: "s".into(), path: "/tmp/s.jsonl".into(), cwd: gone.clone(), title: String::new(), name: String::new(), renamed_at: None, first_prompt: String::new(),
            last_text: String::new(), last_activity: stamp, started: stamp, git_branch: None, msg_count: 1, bytes: 1, is_delegate: false, headless: false };
        assert_eq!(discover(&config, vec![session], &registry, &Places::under(&root)).len(), 1);
    }
    /// A project just made (registered, nothing in it yet) and a folder where a session runs now (no transcript yet, not
    /// registered) are listed first among the unpinned — the top of Recent — before a project worked in an hour ago.
    #[test]
    fn a_project_just_made_and_a_folder_with_a_running_session_lead_the_unpinned() {
        let root = crate::test_dir::TestDir::new("projects", "discover-fresh");
        let (old, made, running) = (root.join("old"), root.join("made"), root.join("running"));
        for dir in [&old, &made, &running] { fs::create_dir_all(dir).unwrap(); }
        let config = Config { roots: vec![], ..Config::default() };
        let now = Utc::now();
        let mut registry = Registry::default();
        registry.projects.insert(normalize(&made), super::super::registry::Record { last_opened: Some(now), ..Default::default() });
        let hour_ago = now - chrono::Duration::hours(1);
        let session = SessionMeta { id: "s".into(), path: "/tmp/s.jsonl".into(), cwd: old.clone(), title: String::new(), name: String::new(), renamed_at: None, first_prompt: String::new(),
            last_text: String::new(), last_activity: hour_ago, started: hour_ago, git_branch: None, msg_count: 1, bytes: 1, is_delegate: false, headless: false };
        let live = [(running.clone(), now - chrono::Duration::minutes(1))];
        let names: Vec<String> = discover_with_live(&config, vec![session], &live, &registry, &Places::under(&root)).into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["made", "running", "old"], "the made project and the running folder lead; the old one follows");
    }
    #[test]
    fn excluded_folders_stay_hidden_whatever_names_them() {
        let config = Config { roots: vec![], exclude: vec!["hidden-x".into(), "hub/app/target".into()], ..Config::default() };
        let stamp = Utc::now();
        let session = |cwd: &str| SessionMeta { id: cwd.into(), path: "/nonexistent/s.jsonl".into(), cwd: cwd.into(), title: String::new(), name: String::new(), renamed_at: None, first_prompt: String::new(),
            last_text: String::new(), last_activity: stamp, started: stamp, git_branch: None, msg_count: 1, bytes: 1, is_delegate: false, headless: false };
        let mut registry = Registry::default();
        for path in ["/nonexistent-hub/opened", "/nonexistent-hub/hidden-x", "/nonexistent-hub/hub/app/target"] { registry.projects.insert(path.into(), Default::default()); }
        let sessions = vec![session("/nonexistent-hub/work"), session("/nonexistent-hub/hidden-x"), session("/nonexistent-hub/hidden-x/inner"), session("/nonexistent-hub/hub/app/target/debug")];
        let mut shown: Vec<String> = discover(&config, sessions, &registry, &Places::under(Path::new("/tmp/test-discover"))).into_iter().map(|p| p.path.display().to_string()).collect();
        shown.sort();
        assert_eq!(shown, ["/nonexistent-hub/opened", "/nonexistent-hub/work"]);
    }
    #[test]
    fn exclude_compares_folder_names_not_letters() {
        let config = Config { exclude: vec!["old".into(), "hub/app/target".into(), "/srv/exact".into(), "tail/".into()], ..Config::default() };
        for hidden in ["/a/old", "/a/old/inner", "/x/hub/app/target", "/x/hub/app/target/debug", "/srv/exact", "/srv/exact/in", "/a/tail"] {
            assert!(excluded(Path::new(hidden), &config), "{hidden}");
        }
        for shown in ["/a/bold", "/a/bold/inner", "/a/older", "/x/subhub/app/target", "/other/srv/exact", "/a/detail"] {
            assert!(!excluded(Path::new(shown), &config), "{shown}");
        }
    }
    #[test]
    fn config_paths_with_a_tilde_are_the_home_folder_and_an_empty_exclude_is_dropped() {
        let dir = crate::test_dir::TestDir::new("projects", "config-tilde");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        fs::write(&path, "roots = [\"~/work\", \"~\", \"/srv/x\"]\nexclude = [\"\", \" \", \"~/old\", \"target\"]\n").unwrap();
        let home = dir.join("home");
        let config = load_config(&path, Some(&home));
        assert_eq!(config.roots, [home.join("work"), home.clone(), PathBuf::from("/srv/x")]);
        assert_eq!(config.exclude, [home.join("old").to_string_lossy().into_owned(), "target".to_owned()]);
        assert!(excluded(&home.join("old/inner"), &config) && !excluded(&home.join("bold"), &config));
        fs::write(&path, "depth = 1\nroots = 5\n").unwrap();
        let problem = load_config(&path, Some(&home)).load_error.unwrap();
        assert!(problem.contains("line 2, column 9: "), "{problem}");
    }
    /// A config written before the prompts existed loads with the built-in prompts; saving them changes only their keys
    /// and keeps the owner's lines and comments; a config that does not parse is left as it is.
    #[test]
    fn prompts_default_without_their_keys_and_saving_keeps_the_rest_of_the_file() {
        let dir = crate::test_dir::TestDir::new("projects", "config-prompts");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let old = "# mine\nroots = [\"/srv/x\"]\nfont = \"Iosevka 12\"\n";
        fs::write(&path, old).unwrap();
        let config = load_config(&path, None);
        assert!(config.load_error.is_none());
        assert_eq!((config.prompt_summary.as_str(), config.prompt_continue.as_str()), (super::super::summary::PROMPT, CONTINUE_PROMPT));
        save_prompts(&path, "Say \"what\".\nTwo lines", "Go on from {name}").unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.starts_with(old), "the owner's lines stay first and unchanged: {raw}");
        let config = load_config(&path, None);
        assert_eq!((config.prompt_summary.as_str(), config.prompt_continue.as_str(), config.font.as_str()), ("Say \"what\".\nTwo lines", "Go on from {name}", "Iosevka 12"));
        fs::write(&path, "roots = [").unwrap();
        assert!(save_prompts(&path, "a", "b").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "roots = [");
    }
    /// The language key: absent it is empty (English); saving changes only it and keeps the owner's lines.
    #[test]
    fn language_key_defaults_to_empty_and_saving_keeps_the_rest_of_the_file() {
        let dir = crate::test_dir::TestDir::new("projects", "config-language");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let old = "# mine\nfont = \"Iosevka 12\"\n";
        fs::write(&path, old).unwrap();
        assert_eq!(load_config(&path, None).language, "");
        save_language(&path, "uk").unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.starts_with(old), "the owner's lines stay first and unchanged: {raw}");
        let config = load_config(&path, None);
        assert_eq!((config.language.as_str(), config.font.as_str()), ("uk", "Iosevka 12"));
        fs::write(&path, "roots = [").unwrap();
        assert!(save_language(&path, "ru").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "roots = [");
    }
    /// The style key: absent it is empty (the built-in look); saving changes only it and keeps the owner's lines.
    #[test]
    fn style_key_defaults_to_empty_and_saving_keeps_the_rest_of_the_file() {
        let dir = crate::test_dir::TestDir::new("projects", "config-style");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let old = "# mine\nfont = \"Iosevka 12\"\n";
        fs::write(&path, old).unwrap();
        assert_eq!(load_config(&path, None).style, "");
        save_style(&path, "rose").unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.starts_with(old), "the owner's lines stay first and unchanged: {raw}");
        let config = load_config(&path, None);
        assert_eq!((config.style.as_str(), config.font.as_str()), ("rose", "Iosevka 12"));
        fs::write(&path, "roots = [").unwrap();
        assert!(save_style(&path, "default").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "roots = [");
    }
    /// The memory keys: absent they are zero (the machine's default); saving changes only them and keeps the owner's
    /// lines; a value of zero removes its key; a config that does not parse is left as it is.
    #[test]
    fn memory_keys_default_to_zero_and_saving_keeps_the_rest_of_the_file() {
        let dir = crate::test_dir::TestDir::new("projects", "config-memory");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let old = "# mine\nfont = \"Iosevka 12\"\n";
        fs::write(&path, old).unwrap();
        let config = load_config(&path, None);
        assert_eq!((config.session_memory_gb, config.sessions_memory_gb), (0.0, 0.0));
        save_memory(&path, 12.5, 20.0).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.starts_with(old), "the owner's lines stay first and unchanged: {raw}");
        let config = load_config(&path, None);
        assert_eq!((config.session_memory_gb, config.sessions_memory_gb, config.font.as_str()), (12.5, 20.0, "Iosevka 12"));
        save_memory(&path, 0.0, 24.0).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("session_memory_gb") && raw.contains("sessions_memory_gb = 24.0"), "{raw}");
        fs::write(&path, "roots = [").unwrap();
        assert!(save_memory(&path, 1.0, 2.0).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "roots = [");
    }
    #[test]
    fn corrupt_config_toml_untouched() {
        let dir = crate::test_dir::TestDir::new("projects", "corrupt-config");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let bad_content = "roots = [invalid toml";
        fs::write(&path, bad_content).unwrap();
        let config = load_config(&path, None);
        assert_eq!(config.claude_bin, "claude");
        assert_eq!(fs::read_to_string(&path).unwrap(), bad_content);
    }
    #[test]
    fn seed_caps_large_files_at_64kib() {
        let dir = crate::test_dir::TestDir::new("projects", "seed-cap");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("README.md");
        let header = "# Huge README\n\nShort first paragraph.\n\n";
        let mut large = header.to_string();
        large.push_str(&"x".repeat(100 * 1024));
        fs::write(&path, &large).unwrap();
        assert_eq!(seed(&dir), "Short first paragraph.");
        let read = read_capped(&path, MAX_SCAN_BYTES).unwrap();
        assert_eq!(read.len(), 64 * 1024);
    }
}

#[cfg(test)]
mod config_tests {
    use super::*;
    #[test]
    fn a_config_that_does_not_parse_says_so_and_names_the_place() {
        let dir = crate::test_dir::TestDir::new("projects", "config-error");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        fs::write(&path, "depth = 2\nroots = [oops\n").unwrap();
        let config = load_config(&path, None);
        let problem = config.load_error.expect("the problem is kept for the window");
        assert!(problem.contains("config.toml") && problem.contains("built-in defaults"), "{problem}");
        assert_eq!(config.depth, Config::default().depth, "nothing of a broken file is used");
        fs::write(&path, "depth = 2\n").unwrap();
        let config = load_config(&path, None);
        assert_eq!((config.depth, config.load_error), (2, None));
    }
    #[test]
    fn the_open_at_line_template_loads_and_an_old_config_without_it_loads_too() {
        let dir = crate::test_dir::TestDir::new("projects", "config-open-at-line");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        fs::write(&path, "depth = 2\nopen_at_line = \"subl {path}:{line}\"\n").unwrap();
        let config = load_config(&path, None);
        assert_eq!((config.open_at_line.as_str(), config.depth, config.load_error), ("subl {path}:{line}", 2, None));
        fs::write(&path, "depth = 3\n").unwrap();
        let config = load_config(&path, None);
        assert_eq!((config.open_at_line.as_str(), config.depth, config.load_error), ("", 3, None));
    }
}
