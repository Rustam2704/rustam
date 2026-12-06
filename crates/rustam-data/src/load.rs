//! Read the hub's project list. Nothing of the configuration directory is written; the cache of the transcript index
//! (`cache/index.json`) is written only when the caller has the right to write (`load(paths, true)`).
use std::{fs, path::{Path, PathBuf}};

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
            claude: std::env::var_os("RUSTAM_CLAUDE_DIR").map(PathBuf::from)
                .unwrap_or_else(|| dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")).join(".claude")),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Places {
    pub paths: Paths,
    /// Rustam's data folder, containing trash and plugins.
    pub data: PathBuf,
    pub home: Option<PathBuf>,
    pub claude_json: PathBuf,
    pub user_cache: Option<PathBuf>,
    pub user_data: Option<PathBuf>,
    pub standard: Vec<PathBuf>,
    pub temp_roots: Vec<PathBuf>,
}

/// Where Claude Code's account file is: `RUSTAM_CLAUDE_JSON` when it is set; else the file beside Claude's folder
/// (`RUSTAM_CLAUDE_DIR`'s parent: a rig that moves only the folder gets its own file, not the owner's); else
/// `~/.claude.json`. The three values are given, so the rule is checked without touching the process environment.
fn claude_json_path(json: Option<PathBuf>, claude_dir: Option<&Path>, home: Option<&Path>) -> PathBuf {
    if let Some(json) = json { return json; }
    if let Some(dir) = claude_dir { return dir.with_file_name(".claude.json"); }
    home.unwrap_or(Path::new(".")).join(".claude.json")
}

impl Places {
    pub fn from_env() -> Self {
        let paths = Paths::from_env();
        let home = dirs::home_dir();
        let user_cache = dirs::cache_dir();
        let user_data = dirs::data_dir();
        let norm = |p: PathBuf| fs::canonicalize(&p).unwrap_or(p);
        let standard = [user_cache.clone(), dirs::config_dir(), user_data.clone(), dirs::data_local_dir(),
            dirs::download_dir(), dirs::desktop_dir(), dirs::document_dir(), dirs::picture_dir(),
            dirs::video_dir(), dirs::audio_dir(), dirs::public_dir(), dirs::template_dir()]
            .into_iter().flatten().collect();
        let mut temp_roots = vec![std::env::temp_dir(), PathBuf::from("/tmp"), PathBuf::from("/var/tmp")];
        if let Some(cache) = &user_cache { temp_roots.push(cache.clone()); }
        Self {
            paths,
            data: user_data.clone().unwrap_or_else(|| PathBuf::from(".")).join("rustam"),
            claude_json: claude_json_path(std::env::var_os("RUSTAM_CLAUDE_JSON").map(PathBuf::from),
                std::env::var_os("RUSTAM_CLAUDE_DIR").map(PathBuf::from).as_deref(), home.as_deref()),
            home, user_cache, user_data, standard,
            temp_roots: temp_roots.into_iter().map(norm).collect(),
        }
    }

    pub fn under(root: &Path) -> Self {
        Self {
            paths: Paths { config: root.join("config/rustam"), cache: root.join("cache/rustam"), claude: root.join("claude") },
            data: root.join("data/rustam"), home: Some(root.join("home")), claude_json: root.join("claude.json"),
            user_cache: Some(root.join("cache")), user_data: Some(root.join("data")),
            standard: Vec::new(), temp_roots: Vec::new(),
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
    /// could not be read.
    pub session_names: std::collections::BTreeMap<String, String>,
    /// When the hub gave each of `session_names` (the registry's `session_named_at`, milliseconds since the epoch).
    pub session_named_at: std::collections::BTreeMap<String, i64>,
    /// The owner's folders of projects (the registry's `folders`), in the order of their tabs.
    pub folders: Vec<store::Folder>,
    /// The place of the tab "All" among the folders' tabs (the registry's `all_at`, never past the folders).
    pub all_at: usize,
    /// The number of registry writes of this process when the load began, before it read the registry
    /// (`registry::writes`, as `Scanned::overtaken`): a name this process wrote at a later number is not in this load.
    pub registry_writes: u64,
    /// The counters of the names of new sessions (the registry's `session_counter` of each record), by the record's
    /// canonical folder: what the next name is counted from (`store::next_session_name`). Empty with `session_names`.
    pub session_counters: std::collections::BTreeMap<PathBuf, u64>,
    /// The (canonical folder, name) pairs of the saved conversations (`store::saved_names`), made here, in the load's
    /// own thread, so that the window never asks the file system for the canonical folders of its conversations.
    pub saved_names: Vec<(PathBuf, String)>,
    /// The conversations whose transcript this load read with the folder it was held in (a record with `cwd`): the
    /// list has them, or never will (a `-p` run, a folder the list keeps out). A live session not among them has no
    /// transcript the list could take yet: its file is waited for (`watch::Watch::await_transcripts`). Of every
    /// transcript, not only of the sessions this load saw live: a record written after it read them is the window's
    /// to match (`World::awaited`).
    pub read: std::collections::HashSet<String>,
}

/// The project list of `paths`. `write_cache`: the index cache `paths.cache/index.json` is brought up to date with
/// the transcripts read (the window passes it when `write::access` gave it the right to write); without it the cache
/// is only read. The settings folder is never written here.
pub fn load(paths: &Paths, write_cache: bool) -> Loaded { load_with(paths, write_cache, &[]) }
/// `load`, with the folders of the sessions the caller runs (the window's rustam sessions): they make projects as the
/// running Claude Code sessions of the records do (`projects::discover_with_live`).
pub fn load_with(paths: &Paths, write_cache: bool, running: &[projects::LiveFolder]) -> Loaded {
    let config_path = paths.config.join("config.toml");
    // load_config initializes a missing file. Use the same in-memory default in that case.
    let places = Places { paths: paths.clone(), ..Places::from_env() };
    let config = if config_path.exists() { projects::load_config(&config_path, places.home.as_deref()) } else { projects::Config::default() };
    let registry_path = paths.config.join("projects.json");
    let registry_writes = store::registry::writes();
    // The bytes read once are the registry: both the current form and the older map of projects are accepted.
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
    let read = sessions.iter().filter(|s| !s.cwd.as_os_str().is_empty()).map(|s| s.id.clone()).collect();
    sessions.retain(|s| !s.headless);
    let live = store::read_live(&paths.claude.join("sessions"));
    let folders: Vec<projects::LiveFolder> = live.iter().map(|s| (s.cwd.clone(), s.started_at)).chain(running.iter().cloned()).collect();
    let projects = projects::discover_with_live(&config, sessions, &folders, &registry, &places);
    let session_counters = registry.projects.iter().map(|(path, record)| (path.clone(), record.session_counter)).collect();
    let saved_names = store::saved_names(&projects, &registry.session_names);
    let all_at = registry.all_at.min(registry.folders.len());
    Loaded { config, projects, live, registry_unreadable, session_names: registry.session_names, session_named_at: registry.session_named_at, folders: registry.folders, all_at, registry_writes, session_counters, saved_names, read }
}

/// The folder of the input-redo plugin when it is already in the hub's data folder (`store::mods::input_redo` writes
/// it; this only looks, for a window without the right to write: a test window never writes into the data folder).
pub fn existing_input_redo(data: &Path) -> Option<PathBuf> {
    let dir = data.join("mods").join("input-redo");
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
        fs::write(paths.config.join("config.toml"), "roots = []\nexclude = []\n").unwrap();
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

    /// The conversations whose transcript the load read with its folder are named (`Loaded::read`). A session whose
    /// file holds no record with a folder yet, and one with no file, are not: their files are still waited for.
    #[test]
    fn a_load_names_the_conversations_whose_transcript_it_read() {
        let (paths, _dir) = sandbox();
        let project = one_transcript(&paths);
        fs::write(project.join("head.jsonl"), b"{\"type\":\"custom-title\",\"customTitle\":\"n\",\"sessionId\":\"head\"}\n").unwrap();
        let sessions = paths.claude.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let pid = std::process::id();
        for (n, id) in ["0b1c", "head", "none"].iter().enumerate() {
            fs::write(sessions.join(format!("{n}.json")), format!(r#"{{"pid":{pid},"sessionId":"{id}","cwd":"/w/alpha","status":"busy"}}"#)).unwrap();
        }
        let loaded = load(&paths, false);
        assert_eq!(loaded.live.len(), 3);
        assert_eq!(loaded.read, std::collections::HashSet::from(["0b1c".to_string()]));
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

    /// The names the saved conversations hold come with the load, each under the canonical folder of its conversation
    /// (a conversation whose `cwd` is a link to the folder is listed under the folder).
    #[test]
    fn a_load_brings_the_names_of_the_saved_conversations_by_their_canonical_folders() {
        let (paths, dir) = sandbox();
        let real = dir.join("real");
        fs::create_dir_all(&real).unwrap();
        let link = dir.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        fs::create_dir_all(&paths.cache).unwrap();
        let project = paths.claude.join("projects").join("-w-alpha");
        fs::create_dir_all(&project).unwrap();
        let line = format!(r#"{{"type":"user","sessionId":"0b1c","cwd":{:?},"timestamp":"2026-11-19T10:00:00.000Z","message":{{"role":"user","content":"hello"}}}}"#, link.display().to_string());
        fs::write(project.join("0b1c.jsonl"), format!("{line}\n")).unwrap();
        // Registered, so that the folder is a project whatever the temp roots of this machine are.
        let registry = format!(r#"{{"projects":{{{:?}:{{}}}},"session_names":{{"0b1c":"real-3"}}}}"#, link.display().to_string());
        fs::write(paths.config.join("projects.json"), registry).unwrap();
        let loaded = load(&paths, false);
        let canonical = fs::canonicalize(&real).unwrap();
        assert!(loaded.saved_names.iter().any(|(d, n)| *d == canonical && n == "real-3"), "{:?}", loaded.saved_names);
        assert!(loaded.saved_names.iter().all(|(d, _)| *d != link), "not under the link: {:?}", loaded.saved_names);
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
    fn the_account_file_is_the_one_named_else_beside_claudes_folder_else_in_home() {
        let (json, dir, home) = (Some(PathBuf::from("/rig/account.json")), Some(Path::new("/rig/claude")), Some(Path::new("/home/o")));
        assert_eq!(claude_json_path(json.clone(), dir, home), Path::new("/rig/account.json"), "the file named wins");
        assert_eq!(claude_json_path(None, dir, home), Path::new("/rig/.claude.json"), "only the folder moved: the file beside it");
        assert_eq!(claude_json_path(None, Some(Path::new("/rig/claude/")), None), Path::new("/rig/.claude.json"), "a trailing slash");
        assert_eq!(claude_json_path(None, None, home), Path::new("/home/o/.claude.json"));
        assert_eq!(claude_json_path(None, None, None), Path::new("./.claude.json"));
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
