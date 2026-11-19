//! Read the hub's project list without writing anything: not its configuration directory, not its cache.
use std::{fs, path::PathBuf};

use crate::store::{self, registry, projects, index, LiveSession, Project};

#[derive(Clone, Debug)]
pub struct Paths {
    pub config: PathBuf,
    pub cache: PathBuf,
    pub claude: PathBuf,
}

impl Paths {
    pub fn from_env() -> Self {
        Self {
            config: dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("claude-hub"),
            cache: dirs::cache_dir().unwrap_or_else(|| PathBuf::from(".")).join("claude-hub"),
            claude: store::claude_dir(),
        }
    }
}

pub struct Loaded {
    /// The hub's `config.toml` as it was read with this load (the built-in default when there is no file).
    pub config: projects::Config,
    pub projects: Vec<Project>,
    pub live: Vec<LiveSession>,
    pub registry_unreadable: Option<String>,
    /// The hub's names of conversations (the registry's `session_names`), by Claude Code's id; empty when the registry
    /// could not be read (it is not read twice: `registry::load` sets a broken file aside, which is a write).
    pub session_names: std::collections::BTreeMap<String, String>,
}

pub fn load_readonly(paths: &Paths) -> Loaded {
    let config_path = paths.config.join("config.toml");
    // load_config initializes a missing file. Use the same in-memory default in that case.
    let config = if config_path.exists() { projects::load_config(&config_path) } else { projects::Config::default() };
    let registry_path = paths.config.join("projects.json");
    // The bytes read once are the registry (a second read could meet another writer's half and set the file aside as
    // corrupt): both forms the store reads, the current one and the older map of projects.
    let (registry, registry_unreadable) = match fs::read(&registry_path) {
        Ok(bytes) => match serde_json::from_slice::<registry::Registry>(&bytes) {
            Ok(registry) => (registry, None),
            Err(error) => match serde_json::from_slice::<std::collections::BTreeMap<PathBuf, registry::Record>>(&bytes) {
                Ok(projects) => (registry::Registry { projects, ..registry::Registry::default() }, None),
                Err(_) => (registry::Registry::default(), Some(error.to_string())),
            },
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (registry::Registry::default(), None),
        Err(error) => (registry::Registry::default(), Some(error.to_string())),
    };
    // The old hub's index cache is read, never written (`write_cache = false`): the hub that owns it keeps it.
    let transcripts: Vec<PathBuf> = fs::read_dir(paths.claude.join("projects")).into_iter().flatten().flatten()
        .map(|entry| entry.path()).filter(|path| path.is_dir()).collect();
    let (mut sessions, _) = index::scan_project_dirs(&transcripts, &paths.cache.join("index.json"), false);
    sessions.retain(|s| !s.headless);
    let projects = projects::discover(&config, sessions, &registry);
    let live = store::read_live(&paths.claude.join("sessions"));
    Loaded { config, projects, live, registry_unreadable, session_names: registry.session_names }
}

/// The folder of the input-redo plugin when it is already in the hub's data folder (`store::mods::input_redo` writes
/// it; this only looks, so a window that runs beside the old hub never writes into the hub's data folder).
pub fn existing_input_redo() -> Option<PathBuf> {
    let dir = dirs::data_dir()?.join("claude-hub").join("mods").join("input-redo");
    dir.join(".claude-plugin").join("plugin.json").is_file().then_some(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, time::{SystemTime, UNIX_EPOCH}};

    fn sandbox() -> (Paths, crate::test_dir::TestDir) {
        let id = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = crate::test_dir::TestDir::new("load", &id.to_string());
        let paths = Paths { config: root.join("config"), cache: root.join("cache"), claude: root.join("claude") };
        fs::create_dir_all(&paths.config).unwrap();
        fs::create_dir_all(&paths.claude).unwrap();
        (paths, root)
    }

    fn snapshot(dir: &std::path::Path) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() { files.extend(snapshot(&path)); }
            else { files.insert(path.clone(), fs::read(path).unwrap()); }
        }
        files
    }

    #[test]
    fn malformed_registry_is_reported_without_touching_config() {
        let (paths, _dir) = sandbox();
        fs::write(paths.config.join("projects.json"), b"{bad json").unwrap();
        fs::write(paths.config.join("untouched.txt"), b"sentinel").unwrap();
        let before = snapshot(&paths.config);
        let loaded = load_readonly(&paths);
        assert!(loaded.registry_unreadable.is_some());
        assert_eq!(snapshot(&paths.config), before);
        assert!(!paths.config.join("PROJECTS.md").exists());
    }

    /// A transcript the old hub's index cache does not have: it is listed, and the cache is not written (no `index.json`
    /// appears), the settings folder is not touched. Then the same with every folder read-only.
    #[test]
    fn a_load_writes_nothing_not_even_the_index_cache() {
        use std::os::unix::fs::PermissionsExt;
        let (paths, _dir) = sandbox();
        fs::create_dir_all(&paths.cache).unwrap();
        let project = paths.claude.join("projects").join("-w-alpha");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("0b1c.jsonl"), br#"{"type":"user","sessionId":"0b1c","cwd":"/w/alpha","timestamp":"2026-11-19T10:00:00.000Z","message":{"role":"user","content":"hello"}}
"#).unwrap();
        fs::write(paths.config.join("projects.json"), br#"{"projects":{}}"#).unwrap();
        let before = (snapshot(&paths.config), snapshot(&paths.cache));
        let loaded = load_readonly(&paths);
        assert!(loaded.registry_unreadable.is_none());
        assert_eq!((snapshot(&paths.config), snapshot(&paths.cache)), before, "nothing written");
        assert!(!paths.cache.join("index.json").exists(), "the index cache is not written");
        for dir in [&paths.config, &paths.cache, &project] { fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap(); }
        let again = load_readonly(&paths);
        assert!(again.registry_unreadable.is_none(), "a read-only folder loads as well");
        assert_eq!(again.projects.len(), loaded.projects.len());
        for dir in [&paths.config, &paths.cache, &project] { fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap(); }
    }

    /// The registry in the older form (a map of projects, no `projects` key) is read from the bytes read once.
    #[test]
    fn an_older_registry_is_read_from_the_bytes_read_once() {
        let (paths, _dir) = sandbox();
        fs::write(paths.config.join("projects.json"), br#"{"/w/alpha":{"title":"Alpha"}}"#).unwrap();
        let before = snapshot(&paths.config);
        let loaded = load_readonly(&paths);
        assert!(loaded.registry_unreadable.is_none(), "the older form is not unreadable");
        assert_eq!(snapshot(&paths.config), before, "not set aside as corrupt");
    }

    #[test]
    fn absent_registry_and_catalog_remain_absent() {
        let (paths, _dir) = sandbox();
        let before = snapshot(&paths.config);
        let loaded = load_readonly(&paths);
        assert!(loaded.registry_unreadable.is_none());
        assert_eq!(snapshot(&paths.config), before);
        assert!(!paths.config.join("projects.json").exists());
        assert!(!paths.config.join("PROJECTS.md").exists());
    }
}
