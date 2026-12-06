use super::types::Project;
use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use std::{collections::{BTreeMap, BTreeSet}, fs, io, path::{Path, PathBuf}, sync::atomic::{AtomicU64, Ordering}};

static WRITES: AtomicU64 = AtomicU64::new(0);
/// A scan that read projects.json at another number is older than what the hub wrote.
pub fn writes() -> u64 { WRITES.load(Ordering::Relaxed) }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Record {
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub icon: Option<String>,
    #[serde(default)] pub summary: String,
    #[serde(default)] pub tags: Vec<String>,
    #[serde(default)] pub pinned: bool,
    /// Manual rank among pinned projects; absent in files written before drag-to-reorder existed.
    #[serde(default, skip_serializing_if = "Option::is_none")] pub pin_order: Option<u32>,
    #[serde(default)] pub archived: bool,
    pub last_opened: Option<DateTime<Utc>>,
    #[serde(default = "seed_source")] pub summary_source: String,
    #[serde(default)] pub session_counter: u64,
}
fn seed_source() -> String { "seed".into() }
fn is_zero(n: &u64) -> bool { *n == 0 }
fn is_first(n: &usize) -> bool { *n == 0 }
impl Default for Record {
    fn default() -> Self {
        Self { title: None, icon: None, summary: String::new(), tags: Vec::new(), pinned: false, pin_order: None, archived: false,
            last_opened: None, summary_source: seed_source(), session_counter: 0 }
    }
}
/// A folder of projects the owner made (the tabs over the project list, as the folders of chats in a messenger). A project
/// may lie in several folders; `projects` are the canonical folders of the projects, as `Project::path` has them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    /// Stable: never the place in the list, and never given again after the folder is deleted (`Registry::last_folder_id`).
    pub id: u64,
    pub name: String,
    #[serde(default)] pub projects: Vec<PathBuf>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Registry {
    pub projects: BTreeMap<PathBuf, Record>,
    /// The owner's folders of projects, in the order of their tabs. Absent in files written before folders existed (a
    /// window of that time rewrites the file without them).
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub folders: Vec<Folder>,
    /// The highest id a folder ever had: a deleted folder's id is not given to a new one, so a window that remembers the
    /// folder it showed never lands on another.
    #[serde(default, skip_serializing_if = "is_zero")] pub last_folder_id: u64,
    /// The place of the tab "All" among the tabs: 0 (the first, as before it could move) up to the number of folders (the
    /// last). The owner 6.12: "All" is not the main tab, a folder may stand left of it.
    #[serde(default, skip_serializing_if = "is_first")] pub all_at: usize,
    #[serde(default)] pub session_names: BTreeMap<String, String>,
    /// When the owner gave each name of `session_names` in the hub ("Rename…"), in milliseconds since the epoch, by
    /// Claude Code's id: a running Claude Code's own name goes before the hub's only when the program took it later
    /// (its `nameSince`, `/rename`). A name without a time (an older registry, the old hub's names) has none.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")] pub session_named_at: BTreeMap<String, i64>,
    /// Projects the owner deleted from the hub: `discover` never lists them again (config.toml is owner-edited and untouched).
    #[serde(default)] pub deleted_projects: BTreeSet<PathBuf>,
    /// Why a registry could not be read. Saving is refused so defaults never overwrite it.
    #[serde(skip)] pub load_error: Option<String>,
}

pub fn load(path: &Path) -> Registry {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Registry::default(),
        Err(e) => {
            eprintln!("Cannot read registry {} (keeping the file, registry is read-only now): {e}", path.display());
            return Registry { load_error: Some(e.to_string()), ..Registry::default() };
        }
    };
    if let Ok(value) = serde_json::from_slice::<Registry>(&bytes) { return value; }
    if let Ok(projects) = serde_json::from_slice::<BTreeMap<PathBuf, Record>>(&bytes) {
        return Registry { projects, ..Registry::default() };
    }
    let error = serde_json::from_slice::<Registry>(&bytes).unwrap_err().to_string();
    eprintln!("Cannot parse registry {}: {error}", path.display());
    Registry { load_error: Some(error), ..Registry::default() }
}
pub fn save(path: &Path, registry: &Registry) -> io::Result<()> {
    if let Some(reason) = &registry.load_error { return Err(io::Error::other(format!("projects.json cannot be read ({reason}); nothing is written until the file is fixed or removed"))); }
    WRITES.fetch_add(1, Ordering::Relaxed);
    super::atomic_write(path, &serde_json::to_vec_pretty(registry)?)
}
/// Writes the catalog of projects. The sentence about where projects live (`<home>/ai/claude/<name>` and
/// `<home>/ai/<name>`) takes `home`, the home folder from `HOME`; without it the sentence is left out.
pub fn export_catalog(path: &Path, projects: &[Project], home: Option<&Path>) -> io::Result<()> {
    let mut rows: Vec<&Project> = projects.iter().filter(|p| !p.archived).collect();
    rows.sort_by(|a, b| super::projects::project_order(a, b));
    let mut archived: Vec<&Project> = projects.iter().filter(|p| p.archived).collect();
    archived.sort_by_key(|a| std::cmp::Reverse(a.last_activity));
    let mut out = String::new();
    for p in rows { write_project(&mut out, p); }
    if !archived.is_empty() {
        out.push_str("# Archived\n\n");
        for p in archived { write_project(&mut out, p); }
    }
    out.push_str("## How to work with these projects\n");
    if let Some(home) = home {
        out.push_str(&format!("Projects live under {}/<name> and {}/<name>.\n", home.join("ai/claude").display(), home.join("ai").display()));
    }
    out.push_str("Resume points are in RESUME.md or the newest work/*/RESUME.md.\nResume a session with claude --resume <id> from its project directory.\n");
    // the catalog is rewritten when its content changed; the "Generated" line alone is no change (it made every
    // 60 s reload write and fsync the file)
    let body_of = |text: &str| text.split_once("\n\n").map(|(_, body)| body.to_owned());
    if fs::read_to_string(path).ok().and_then(|old| body_of(&old)).as_deref() == Some(out.as_str()) { return Ok(()); }
    let text = format!("# Projects\nGenerated: {}\n\n{out}", Local::now().format("%Y-%m-%d %H:%M"));
    super::atomic_write(path, text.as_bytes())
}
fn write_project(out: &mut String, p: &Project) {
    out.push_str(&format!("## {}\npath: {}\n{}\nkey files:\n", p.title.as_deref().unwrap_or(&p.name), p.path.display(), p.summary));
    for f in &p.key_files { out.push_str(&format!("- {}{}\n", f.display(), if f.parent().is_some_and(|dir| dir.parent().is_some_and(|parent| parent.file_name().is_some_and(|name| name == "work"))) && f.file_name().is_some_and(|name| name == "RESUME.md") { " (resume point)" } else { "" })); }
    out.push_str("recent sessions:\n");
    let regular: Vec<_> = p.sessions.iter().filter(|s| !s.is_delegate).take(3).collect();
    if regular.is_empty() {
        for s in p.sessions.iter().filter(|s| s.is_delegate).take(1) {
            out.push_str(&format!("- {} — {} ({}) (delegate)\n", s.last_activity.format("%Y-%m-%d"), s.title, s.id));
        }
    } else {
        for s in regular { out.push_str(&format!("- {} — {} ({})\n", s.last_activity.format("%Y-%m-%d"), s.title, s.id)); }
    }
    out.push('\n');
}
pub fn reference_text(p: &Project) -> String {
    let title = p.title.as_deref().unwrap_or(&p.name);
    let mut lines = vec![format!("Project {title} — {}", p.path.display()), p.summary.replace('\n', " "),
        format!("Key files: {}", p.key_files.iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join(", ")),
        "Recent sessions:".into()];
    for s in p.sessions.iter().take(3) { lines.push(format!("{} — {} ({})", s.last_activity.format("%Y-%m-%d"), s.title, s.id)); }
    lines.join("\n")
}
/// The reference of a conversation, for a model: one line naming it (`name`, as the owner sees it: `SessionMeta::shown_name`),
/// its project folder and the file of its transcript. No message text and no date: the model reads the transcript itself.
pub fn session_reference_text(s: &super::types::SessionMeta, name: &str) -> String {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("Claude Code session \"{name}\" — project {}, transcript {}", s.cwd.display(), s.path.display())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::types::{SessionMeta, Source};
    use chrono::TimeZone;
    fn project() -> Project {
        let stamp = Utc.timestamp_opt(0, 0).single().unwrap();
        Project { path: "/tmp/example".into(), name: "example".into(), source: Source::Registry,
            summary: "Example summary".into(), title: Some("Example".into()), icon: None, tags: vec![], pinned: false, pin_order: None,
            archived: false, last_activity: Some(stamp), last_opened: None,
            key_files: vec!["/tmp/example/work/new/RESUME.md".into()],
            sessions: vec![SessionMeta { id: "abc".into(), path: "/tmp/abc.jsonl".into(), cwd: "/tmp/example".into(),
                title: "Latest".into(), name: String::new(), renamed_at: None, first_prompt: String::new(), last_text: "Done".into(), last_activity: stamp,
                started: stamp, git_branch: None, msg_count: 1, bytes: 1, is_delegate: false, headless: false }] }
    }
    #[test]
    fn reference_format() {
        let value = reference_text(&project());
        assert!(value.starts_with("Project Example — /tmp/example\nExample summary\n"));
        assert!(value.contains("/tmp/example/work/new/RESUME.md"));
        assert!(value.contains("Latest (abc)"));
        assert!(value.lines().count() <= 12);
    }
    #[test]
    fn a_session_reference_is_one_short_line_without_the_messages() {
        let mut meta = project().sessions[0].clone();
        meta.last_text = "zebra quartz lantern ".repeat(40);
        meta.title = "Generated title".into();
        let line = session_reference_text(&meta, "Owner\nname  here");
        assert_eq!(line, "Claude Code session \"Owner name here\" — project /tmp/example, transcript /tmp/abc.jsonl");
        assert!(!line.contains("zebra") && !line.contains('\n') && !line.contains("Resume with"));
    }
    #[test]
    fn catalog_work_instructions_and_resume_point() {
        let dir = crate::test_dir::TestDir::new("registry", "catalog-instructions");
        let path = dir.join("PROJECTS.md");
        export_catalog(&path, &[project()], Some(Path::new("/home/someone"))).unwrap();
        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains("/tmp/example/work/new/RESUME.md (resume point)"));
        assert!(content.contains("## How to work with these projects\n"));
        assert!(content.contains("claude --resume <id>"));
        assert!(content.contains("Projects live under /home/someone/ai/claude/<name> and /home/someone/ai/<name>.\n"));
        export_catalog(&path, &[project()], None).unwrap();
        let bare = fs::read_to_string(&path).unwrap();
        assert!(!bare.contains("Projects live under") && bare.contains("Resume points are in RESUME.md"), "without a home the sentence is left out");
    }
    #[test]
    fn catalog_prefers_regular_sessions_and_defaults_to_seed() {
        assert_eq!(Record::default().summary_source, "seed");
        let mut p = project();
        let mut delegate = p.sessions[0].clone();
        delegate.id = "delegate".into();
        delegate.title = "Delegate work".into();
        delegate.is_delegate = true;
        p.sessions.insert(0, delegate);
        let mut output = String::new();
        write_project(&mut output, &p);
        assert!(output.contains("Latest (abc)"));
        assert!(!output.contains("Delegate work"));
        p.sessions.remove(1);
        output.clear();
        write_project(&mut output, &p);
        assert!(output.contains("Delegate work (delegate)"));
    }
    #[test]
    fn plain_map_registry_loads_and_saves_with_names() {
        let dir = crate::test_dir::TestDir::new("registry", "plain-map");
        let path = dir.join("projects.json");
        fs::write(&path, r#"{"/tmp/example":{"title":"Old","summary":"Saved","tags":[],"pinned":false,"archived":false,"last_opened":null}}"#).unwrap();
        let mut registry = load(&path);
        assert_eq!(registry.projects.get(Path::new("/tmp/example")).unwrap().summary, "Saved");
        assert_eq!(registry.projects.get(Path::new("/tmp/example")).unwrap().session_counter, 0);
        registry.session_names.insert("id".into(), "example-1".into());
        save(&path, &registry).unwrap();
        let reloaded = load(&path);
        assert_eq!(reloaded.session_names.get("id").map(String::as_str), Some("example-1"));
        assert_eq!(reloaded.projects.get(Path::new("/tmp/example")).unwrap().summary, "Saved");
    }
    #[test]
    fn corrupt_registry_stays_in_place_and_refuses_writes_until_repaired() {
        let dir = crate::test_dir::TestDir::new("registry", "corrupt-stays");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("projects.json");
        let bad_bytes = b"{\"projects\": {invalid json";
        fs::write(&path, bad_bytes).unwrap();
        let registry = load(&path);
        assert!(registry.projects.is_empty());
        assert_eq!(fs::read(&path).unwrap(), bad_bytes);
        let entries: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(entries, vec![path.clone()]);
        let error = save(&path, &registry).unwrap_err().to_string();
        assert!(error.contains("projects.json cannot be read") && error.contains("nothing is written until the file is fixed or removed"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), bad_bytes);
        fs::write(&path, br#"{"projects":{}}"#).unwrap();
        let repaired = load(&path);
        assert!(repaired.load_error.is_none());
        save(&path, &repaired).unwrap();
    }
}
