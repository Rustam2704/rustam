//! Read the hub's project list without modifying its configuration directory.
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
    let (registry, registry_unreadable) = match fs::read(&registry_path) {
        Ok(bytes) => match serde_json::from_slice::<registry::Registry>(&bytes) {
            Ok(_) => (registry::load(&registry_path), None),
            Err(error) => (registry::Registry::default(), Some(error.to_string())),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (registry::Registry::default(), None),
        Err(error) => (registry::Registry::default(), Some(error.to_string())),
    };
    let (mut sessions, _) = index::scan(&paths.claude.join("projects"), &paths.cache.join("index.json"));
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

    fn sandbox() -> Paths {
        let id = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("rustam-load-{}-{id}", std::process::id()));
        let paths = Paths { config: root.join("config"), cache: root.join("cache"), claude: root.join("claude") };
        fs::create_dir_all(&paths.config).unwrap();
        fs::create_dir_all(&paths.claude).unwrap();
        paths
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
        let paths = sandbox();
        fs::write(paths.config.join("projects.json"), b"{bad json").unwrap();
        fs::write(paths.config.join("untouched.txt"), b"sentinel").unwrap();
        let before = snapshot(&paths.config);
        let loaded = load_readonly(&paths);
        assert!(loaded.registry_unreadable.is_some());
        assert_eq!(snapshot(&paths.config), before);
        assert!(!paths.config.join("PROJECTS.md").exists());
    }

    #[test]
    fn absent_registry_and_catalog_remain_absent() {
        let paths = sandbox();
        let before = snapshot(&paths.config);
        let loaded = load_readonly(&paths);
        assert!(loaded.registry_unreadable.is_none());
        assert_eq!(snapshot(&paths.config), before);
        assert!(!paths.config.join("projects.json").exists());
        assert!(!paths.config.join("PROJECTS.md").exists());
    }
}
