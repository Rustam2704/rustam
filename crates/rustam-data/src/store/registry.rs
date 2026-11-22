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
impl Default for Record {
    fn default() -> Self {
        Self { title: None, icon: None, summary: String::new(), tags: Vec::new(), pinned: false, pin_order: None, archived: false,
            last_opened: None, summary_source: seed_source(), session_counter: 0 }
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Registry {
    pub projects: BTreeMap<PathBuf, Record>,
    #[serde(default)] pub session_names: BTreeMap<String, String>,
    /// Projects the owner deleted from the hub: `discover` never lists them again (config.toml is owner-edited and untouched).
    #[serde(default)] pub deleted_projects: BTreeSet<PathBuf>,
    /// Set when the file exists but could not be read (EIO, EMFILE, EACCES): saving is refused so the
    /// defaults never overwrite the real registry.
    #[serde(skip)] pub load_failed: bool,
}

pub fn load(path: &Path) -> Registry {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Registry::default(),
        Err(e) => {
            eprintln!("Cannot read registry {} (keeping the file, registry is read-only now): {e}", path.display());
            return Registry { load_failed: true, ..Registry::default() };
        }
    };
    if let Ok(value) = serde_json::from_slice::<Registry>(&bytes) { return value; }
    if let Ok(projects) = serde_json::from_slice::<BTreeMap<PathBuf, Record>>(&bytes) {
        return Registry { projects, session_names: BTreeMap::new(), deleted_projects: BTreeSet::new(), load_failed: false };
    }
    eprintln!("Cannot parse registry {}", path.display());
    // set aside, the hub starts with an empty registry; if the file could not even be renamed it is still there and
    // must not be written over: read-only, like a file that could not be read
    match super::quarantine_corrupt(path) {
        Ok(()) => Registry::default(),
        Err(_) => Registry { load_failed: true, ..Registry::default() },
    }
}
pub fn save(path: &Path, registry: &Registry) -> io::Result<()> {
    if registry.load_failed { return Err(io::Error::other("projects.json could not be read at startup; not overwriting it")); }
    WRITES.fetch_add(1, Ordering::Relaxed);
    super::atomic_write(path, &serde_json::to_vec_pretty(registry)?)
}
pub fn export_catalog(path: &Path, projects: &[Project]) -> io::Result<()> {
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
    out.push_str("## How to work with these projects\nProjects live under /home/user/ai/claude/<name> and /home/user/ai/<name>.\nResume points are in RESUME.md or the newest work/*/RESUME.md.\nResume a session with claude --resume <id> from its project directory.\n");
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
pub fn session_reference_text(s: &super::types::SessionMeta) -> String {
    let last: String = s.last_text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect();
    format!("Session {} ({}) in {}, last active {}: {}\nResume with: claude --resume {}",
        s.title, s.id, s.cwd.display(), s.last_activity.format("%Y-%m-%d"), last, s.id)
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
                title: "Latest".into(), first_prompt: String::new(), last_text: "Done".into(), last_activity: stamp,
                started: stamp, git_branch: None, msg_count: 1, bytes: 1, is_delegate: false, headless: false }] }
    }
    #[test]
    fn reference_format() {
        let value = reference_text(&project());
        assert!(value.starts_with("Project Example — /tmp/example\nExample summary\n"));
        assert!(value.contains("/tmp/example/work/new/RESUME.md"));
        assert!(value.contains("Latest (abc)"));
        assert!(value.lines().count() <= 12);
        assert!(session_reference_text(&project().sessions[0]).contains("Resume with: claude --resume abc"));
    }
    #[test]
    fn catalog_work_instructions_and_resume_point() {
        let path = std::env::temp_dir().join(format!("hub-catalog-{}.md", std::process::id()));
        export_catalog(&path, &[project()]).unwrap();
        let content = fs::read_to_string(&path).unwrap();
        let _ = fs::remove_file(path);
        assert!(content.contains("/tmp/example/work/new/RESUME.md (resume point)"));
        assert!(content.contains("## How to work with these projects\n"));
        assert!(content.contains("claude --resume <id>"));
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
        let path = std::env::temp_dir().join(format!("hub-registry-{}.json", std::process::id()));
        fs::write(&path, r#"{"/tmp/example":{"title":"Old","summary":"Saved","tags":[],"pinned":false,"archived":false,"last_opened":null}}"#).unwrap();
        let mut registry = load(&path);
        assert_eq!(registry.projects.get(Path::new("/tmp/example")).unwrap().summary, "Saved");
        assert_eq!(registry.projects.get(Path::new("/tmp/example")).unwrap().session_counter, 0);
        registry.session_names.insert("id".into(), "example-1".into());
        save(&path, &registry).unwrap();
        let reloaded = load(&path);
        assert_eq!(reloaded.session_names.get("id").map(String::as_str), Some("example-1"));
        assert_eq!(reloaded.projects.get(Path::new("/tmp/example")).unwrap().summary, "Saved");
        fs::remove_file(path).unwrap();
    }
    #[test]
    fn corrupt_registry_quarantined_and_defaults_loaded() {
        let dir = std::env::temp_dir().join(format!("hub-corrupt-registry-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("projects.json");
        let bad_bytes = b"{\"projects\": {invalid json";
        fs::write(&path, bad_bytes).unwrap();
        let registry = load(&path);
        assert!(registry.projects.is_empty());
        assert!(!path.exists());
        let entries: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(entries.len(), 1);
        let corrupt_file = &entries[0];
        assert!(corrupt_file.file_name().unwrap().to_string_lossy().starts_with("projects.json.corrupt-"));
        assert_eq!(fs::read(corrupt_file).unwrap(), bad_bytes);
        let _ = fs::remove_dir_all(dir);
    }
}
