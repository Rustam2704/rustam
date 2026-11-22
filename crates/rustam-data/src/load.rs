//! Read the hub's project list. Nothing of the configuration directory is written; the cache of the transcript index
//! (`cache/index.json`) is written only when the caller has the right to write (`load(paths, true)`).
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
            config: dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("rustam"),
            cache: dirs::cache_dir().unwrap_or_else(|| PathBuf::from(".")).join("rustam"),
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
    /// The counters of the names of new sessions (the registry's `session_counter` of each record), by the record's
    /// canonical folder: what the next name is counted from (`store::next_session_name`). Empty with `session_names`.
    pub session_counters: std::collections::BTreeMap<PathBuf, u64>,
}

/// The project list of `paths`. `write_cache`: the index cache `paths.cache/index.json` is brought up to date with
/// the transcripts read (the window passes it when `write::access` gave it the right to write); without it the cache
/// is only read. The settings folder is never written here.
pub fn load(paths: &Paths, write_cache: bool) -> Loaded {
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
    let transcripts: Vec<PathBuf> = fs::read_dir(paths.claude.join("projects")).into_iter().flatten().flatten()
        .map(|entry| entry.path()).filter(|path| path.is_dir()).collect();
    let (mut sessions, _) = index::scan_project_dirs(&transcripts, &paths.cache.join("index.json"), write_cache);
    sessions.retain(|s| !s.headless);
    let projects = projects::discover(&config, sessions, &registry);
    let live = store::read_live(&paths.claude.join("sessions"));
    let session_counters = registry.projects.iter().map(|(path, record)| (path.clone(), record.session_counter)).collect();
    Loaded { config, projects, live, registry_unreadable, session_names: registry.session_names, session_counters }
}

/// The folder of the input-redo plugin when it is already in the hub's data folder (`store::mods::input_redo` writes
/// it; this only looks, for a window without the right to write: a test window never writes into the data folder).
pub fn existing_input_redo() -> Option<PathBuf> {
    let dir = dirs::data_dir()?.join("rustam").join("mods").join("input-redo");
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
        let loaded = load(&paths, true);
        assert!(loaded.registry_unreadable.is_some());
        assert_eq!(snapshot(&paths.config), before);
        assert!(!paths.config.join("PROJECTS.md").exists());
    }

    /// One transcript in Claude's folder of the sandbox; the folder it lies in.
    fn one_transcript(paths: &Paths) -> PathBuf {
        fs::create_dir_all(&paths.cache).unwrap();
        let project = paths.claude.join("projects").join("-w-alpha");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("0b1c.jsonl"), br#"{"type":"user","sessionId":"0b1c","cwd":"/w/alpha","timestamp":"2026-11-19T10:00:00.000Z","message":{"role":"user","content":"hello"}}
"#).unwrap();
        fs::write(paths.config.join("projects.json"), br#"{"projects":{}}"#).unwrap();
        project
    }

    /// A transcript the index cache does not have: without the right to write it is listed, and the cache is not
    /// written (no `index.json` appears), the settings folder is not touched. Then the same with every folder read-only.
    #[test]
    fn a_load_without_the_right_writes_nothing_not_even_the_index_cache() {
        use std::os::unix::fs::PermissionsExt;
        let (paths, _dir) = sandbox();
        let project = one_transcript(&paths);
        let before = (snapshot(&paths.config), snapshot(&paths.cache));
        let loaded = load(&paths, false);
        assert!(loaded.registry_unreadable.is_none());
        assert_eq!((snapshot(&paths.config), snapshot(&paths.cache)), before, "nothing written");
        assert!(!paths.cache.join("index.json").exists(), "the index cache is not written");
        for dir in [&paths.config, &paths.cache, &project] { fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap(); }
        let again = load(&paths, false);
        assert!(again.registry_unreadable.is_none(), "a read-only folder loads as well");
        assert_eq!(again.projects.len(), loaded.projects.len());
        for dir in [&paths.config, &paths.cache, &project] { fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap(); }
    }

    /// With the right to write, the same load brings the index cache up to date (`index.json` appears and holds the
    /// transcript); the settings folder is still not touched.
    #[test]
    fn a_load_with_the_right_writes_the_index_cache_and_nothing_else() {
        let (paths, _dir) = sandbox();
        one_transcript(&paths);
        let settings = snapshot(&paths.config);
        let loaded = load(&paths, true);
        assert!(loaded.registry_unreadable.is_none());
        assert_eq!(snapshot(&paths.config), settings, "the settings folder is not written");
        let cache = fs::read_to_string(paths.cache.join("index.json")).expect("the index cache is written");
        assert!(cache.contains("0b1c"), "the cache holds the transcript read: {cache}");
    }

    /// The registry in the older form (a map of projects, no `projects` key) is read from the bytes read once.
    #[test]
    fn an_older_registry_is_read_from_the_bytes_read_once() {
        let (paths, _dir) = sandbox();
        fs::write(paths.config.join("projects.json"), br#"{"/w/alpha":{"title":"Alpha"}}"#).unwrap();
        let before = snapshot(&paths.config);
        let loaded = load(&paths, true);
        assert!(loaded.registry_unreadable.is_none(), "the older form is not unreadable");
        assert_eq!(snapshot(&paths.config), before, "not set aside as corrupt");
    }

    #[test]
    fn absent_registry_and_catalog_remain_absent() {
        let (paths, _dir) = sandbox();
        let before = snapshot(&paths.config);
        let loaded = load(&paths, true);
        assert!(loaded.registry_unreadable.is_none());
        assert_eq!(snapshot(&paths.config), before);
        assert!(!paths.config.join("projects.json").exists());
        assert!(!paths.config.join("PROJECTS.md").exists());
    }
}
