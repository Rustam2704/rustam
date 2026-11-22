pub mod account;
pub mod index;
pub mod mods;
pub mod transcript;
pub mod projects;
pub mod registry;
pub mod sessions_fs;
pub mod subagents;
pub mod summary;
pub mod types;
mod timestamp;
pub mod trust;
pub mod usage;

pub use projects::Config;
pub use types::{BgSession, Hit, LiveSession, Project, SessionMeta, Source};

use chrono::Utc;
use std::{collections::BTreeMap, fs, io::{self, Write}, path::{Path, PathBuf}, process::Command, time::{Duration, Instant}};

pub fn atomic_write(path: &Path, data: &[u8]) -> io::Result<()> {
    // a file the owner keeps elsewhere and links here (dotfiles) is written where it really is: renaming over the
    // link would leave a plain file here and the old text there
    let real;
    let path = if path.is_symlink() { real = fs::canonicalize(path)?; real.as_path() } else { path };
    let parent = path.parent().ok_or_else(|| io::Error::other("no parent"))?;
    fs::create_dir_all(parent)?;
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = parent.join(format!(".{}.{}.{seq}.tmp", path.file_name().unwrap_or_default().to_string_lossy(), std::process::id()));
    let mode = fs::metadata(path).ok().map(|m| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            m.permissions().mode()
        }
        #[cfg(not(unix))]
        { 0 }
    });
    let result = (|| -> io::Result<()> {
        let mut options = fs::OpenOptions::new();
        // created, never opened: whatever stands under the temporary name (a file left by a crash, a link) is
        // removed and not written through
        let _ = fs::remove_file(&tmp);
        options.write(true).create_new(true);
        // an existing file keeps its mode; a new one is the owner's alone (registry, state and catalog hold paths,
        // names and prompts)
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(mode.unwrap_or(0o600));
        }
        let mut file = options.open(&tmp)?;
        #[cfg(unix)]
        if let Some(m) = mode {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(m));
        }
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();
    if result.is_err() { let _ = fs::remove_file(&tmp); }
    result
}
/// Set a file that cannot be parsed aside under a `.corrupt-<time>` name. `Err`: it is still where it was — the
/// caller must then not write its own version over it.
pub fn quarantine_corrupt(path: &Path) -> io::Result<()> {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let mut corrupt_path = path.with_file_name(format!("{name}.corrupt-{stamp}"));
    let mut n = 1;
    while corrupt_path.exists() {
        corrupt_path = path.with_file_name(format!("{name}.corrupt-{stamp}-{n}"));
        n += 1;
    }
    eprintln!("Corrupt or unreadable file {}, renaming to {}", path.display(), corrupt_path.display());
    fs::rename(path, &corrupt_path).inspect_err(|e| eprintln!("Could not rename {}: {e}", path.display()))
}
fn config_dir() -> PathBuf { dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("rustam") }
fn data_dir() -> PathBuf { dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("rustam") }
fn cache_dir() -> PathBuf { dirs::cache_dir().unwrap_or_else(|| PathBuf::from(".")).join("rustam") }
pub fn claude_dir() -> PathBuf { std::env::var_os("RUSTAM_CLAUDE_DIR").map(PathBuf::from)
    .unwrap_or_else(|| dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")).join(".claude")) }

/// Ready list data, handed from the worker thread to the main thread.
pub struct Scanned {
    config: Config,
    registry: registry::Registry,
    /// projects.json did not exist when it was read: `assemble` writes the first one.
    registry_missing: bool,
    projects: Vec<Project>,
    /// `sessions_fs::changes()` when the scan began.
    began_at_change: u64,
    /// `registry::writes()` when the scan began.
    began_at_registry_write: u64,
}
impl Scanned {
    fn build(sessions: impl FnOnce() -> Vec<SessionMeta>) -> Self {
        let began_at_change = sessions_fs::changes();
        let began_at_registry_write = registry::writes();
        let config_dir = config_dir();
        let config = projects::load_config(&config_dir.join("config.toml"));
        let registry_path = config_dir.join("projects.json");
        let registry_missing = !registry_path.exists();
        // Session names are not checked against the scan: a transcript folder that could not be read for one scan
        // says nothing about the names. A name goes when the hub deletes its session (`delete_session`).
        let registry = registry::load(&registry_path);
        let projects = projects::discover(&config, sessions(), &registry);
        if let Err(error) = registry::export_catalog(&config_dir.join("PROJECTS.md"), &projects) { eprintln!("export catalog: {error}"); }
        Self { config, registry, registry_missing, projects, began_at_change, began_at_registry_write }
    }
    /// A scan result made by hand (tests): these sessions, the config and the registry of the config folder, as of now.
    pub fn of(sessions: Vec<SessionMeta>) -> Self { Self::build(|| sessions) }
    /// A scan that read nothing, as of now: for a test of `overtaken` alone (`of` reads and writes the config folder).
    #[cfg(test)]
    pub(crate) fn empty() -> Self {
        Self { config: Config::default(), registry: registry::Registry::default(), registry_missing: false, projects: Vec::new(),
            began_at_change: sessions_fs::changes(), began_at_registry_write: registry::writes() }
    }
    /// The hub moved or deleted a transcript, or wrote the registry (pinned, renamed, registered a project…), after
    /// this scan began: it must not replace a store that already knows.
    pub fn overtaken(&self) -> bool { self.began_at_change != sessions_fs::changes() || self.began_at_registry_write != registry::writes() }
}

pub struct Store {
    pub config: Config,
    pub registry: registry::Registry,
    projects: Vec<Project>,
    pub live: Vec<LiveSession>,
    pub bg: Vec<BgSession>,
    registry_path: PathBuf,
    catalog_path: PathBuf,
}
impl Store {
    pub fn load() -> Self { Self::assemble(Self::scan_transcripts()) }
    /// Heavy part (safe on a worker thread): scans transcripts, loads list data, and exports the catalog.
    pub fn scan_transcripts() -> Scanned {
        let start = Instant::now();
        Scanned::build(|| {
            let projects_dir = claude_dir().join("projects");
            let (mut sessions, stats) = index::scan(&projects_dir, &cache_dir().join("index.json"));
            // sessions of agents and scripts (`claude -p`) are no sessions of the owner's: not listed, and their folders
            // are no projects (owner 12.11: "if I need a session to be seen I make it by hand")
            sessions.retain(|s| !s.headless);
            // one line when something was read anew; a scan that found everything unchanged (every minute) says nothing
            if stats.misses > 0 { eprintln!("transcript scan: {:?} ({} cache hits, {} misses)", start.elapsed(), stats.hits, stats.misses); }
            sessions
        })
    }
    /// Light part (main thread): takes the worker's ready data and creates a missing registry once.
    pub fn assemble(scanned: Scanned) -> Self {
        let config_dir = config_dir();
        let registry_path = config_dir.join("projects.json");
        let store = Self { config: scanned.config, registry: scanned.registry, projects: scanned.projects, live: Vec::new(), bg: Vec::new(), registry_path, catalog_path: config_dir.join("PROJECTS.md") };
        if scanned.registry_missing { if let Err(error) = registry::save(&store.registry_path, &store.registry) { eprintln!("save registry: {error}"); } }
        store
    }
    pub fn refresh_live(&mut self) {
        let mut fresh = read_live(&sessions_dir());
        for s in &mut fresh {
            if let Some(old) = self.live.iter().find(|o| o.session_id == s.session_id) { s.agents = old.agents; s.title = old.title.clone(); }
        }
        self.live = fresh;
    }
    /// Takes the result of `read_live_with_tasks` computed on a worker thread.
    pub fn merge_live(&mut self, fresh: Vec<LiveSession>) {
        self.live = fresh;
    }
    pub fn projects(&self) -> &[Project] { &self.projects }
    pub fn search(&self, q: &str) -> Vec<Hit> {
        let q = q.trim().to_lowercase();
        if q.is_empty() { return Vec::new(); }
        let mut hits = Vec::new();
        for p in &self.projects {
            if [p.name.as_str(), p.path.to_str().unwrap_or(""), p.title.as_deref().unwrap_or(""), p.summary.as_str()]
                .into_iter().any(|s| s.to_lowercase().contains(&q)) || p.tags.iter().any(|s| s.to_lowercase().contains(&q)) {
                hits.push(Hit { project_path: p.path.clone(), session_id: None, title: p.title.clone().unwrap_or_else(|| p.name.clone()), preview: p.summary.clone() });
            }
            for s in &p.sessions {
                if s.title.to_lowercase().contains(&q) || s.first_prompt.to_lowercase().contains(&q) {
                    hits.push(Hit { project_path: p.path.clone(), session_id: Some(s.id.clone()), title: s.title.clone(), preview: s.last_text.clone() });
                }
            }
        }
        hits
    }
    /// The gate of every change to the registry (records, names, counters, the deleted list). A registry that could
    /// not be read at start is never written (`registry::save`), so nothing is changed in memory either: the hub would
    /// show a change that the next start does not have.
    fn writable(&self) -> io::Result<()> {
        if self.registry.load_failed { return Err(io::Error::other("projects.json could not be read at startup; registry is read-only")); }
        Ok(())
    }
    fn mutate(&mut self, path: &Path, f: impl FnOnce(&mut registry::Record, &mut Project)) -> io::Result<()> {
        self.writable()?;
        let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let project = self.projects.iter_mut().find(|p| p.path == path).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "project not found"))?;
        let record = self.registry.projects.entry(path).or_default();
        f(record, project);
        self.projects.sort_by(projects::project_order);
        registry::save(&self.registry_path, &self.registry)?;
        self.export_catalog()
    }
    /// Pinned projects (archived ones included) in display order.
    fn pinned_paths(&self, with_archived: bool) -> Vec<PathBuf> {
        let mut pinned: Vec<&Project> = self.projects.iter().filter(|p| p.pinned && (with_archived || !p.archived)).collect();
        pinned.sort_by(|a, b| projects::project_order(a, b));
        pinned.into_iter().map(|p| p.path.clone()).collect()
    }
    /// The Pinned section: pinned, not archived, in the order the owner set (newest activity for unranked ones).
    pub fn pinned_projects(&self) -> Vec<&Project> {
        let mut pinned: Vec<&Project> = self.projects.iter().filter(|p| p.pinned && !p.archived).collect();
        pinned.sort_by(|a, b| projects::project_order(a, b));
        pinned
    }
    /// Give the pinned projects the ranks 0..n in this order (in the registry and in memory); nothing is saved here.
    fn rank_pinned(&mut self, order: &[PathBuf]) {
        for (rank, path) in order.iter().enumerate() {
            let rank = u32::try_from(rank).unwrap_or(u32::MAX);
            self.registry.projects.entry(path.clone()).or_default().pin_order = Some(rank);
            if let Some(p) = self.projects.iter_mut().find(|p| &p.path == path) { p.pin_order = Some(rank); }
        }
    }
    /// A newly pinned project goes to the end of the Pinned list; unpinning drops its rank.
    pub fn set_pinned(&mut self, path: &Path, value: bool) -> io::Result<()> {
        self.writable()?;
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if !self.projects.iter().any(|p| p.path == canonical) { return Err(io::Error::new(io::ErrorKind::NotFound, "project not found")); }
        let mut order = self.pinned_paths(true);
        order.retain(|p| p != &canonical);
        if value { order.push(canonical.clone()); }
        self.rank_pinned(&order);
        self.mutate(path, |r,p| { r.pinned=value; p.pinned=value; if !value { r.pin_order=None; p.pin_order=None; } })
    }
    /// Move a pinned project so that it ends up at `to_index` among the shown (non-archived) pinned projects.
    /// Archived pinned projects keep their place relative to their neighbours.
    pub fn move_pinned(&mut self, path: &Path, to_index: usize) -> io::Result<()> {
        self.writable()?;
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let mut order = self.pinned_paths(true);
        let Some(from) = order.iter().position(|p| p == &canonical) else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "project is not pinned"));
        };
        order.remove(from);
        let shown: Vec<PathBuf> = self.pinned_paths(false).into_iter().filter(|p| p != &canonical).collect();
        let at = match shown.get(to_index) {
            Some(before) => order.iter().position(|p| p == before).unwrap_or(order.len()),
            None => shown.last().and_then(|last| order.iter().position(|p| p == last)).map_or(order.len(), |i| i + 1),
        };
        order.insert(at, canonical);
        self.rank_pinned(&order);
        self.projects.sort_by(projects::project_order);
        registry::save(&self.registry_path, &self.registry)?;
        self.export_catalog()
    }
    pub fn set_archived(&mut self, path: &Path, value: bool) -> io::Result<()> { self.mutate(path, |r,p| { r.archived=value; p.archived=value; }) }
    pub fn set_project_icon(&mut self, path: &Path, icon: Option<String>) -> io::Result<()> {
        self.mutate(path, |r,p| { r.icon=icon.clone(); p.icon=icon; })
    }
    pub fn set_summary(&mut self, path: &Path, value: impl Into<String>) -> io::Result<()> {
        let value = value.into(); self.mutate(path, |r,p| { r.summary=value.clone(); r.summary_source="user".into(); p.summary=value; })
    }
    pub fn set_claude_summary(&mut self, path: &Path, value: impl Into<String>) -> io::Result<()> {
        let value = value.into(); self.mutate(path, |r,p| { r.summary=value.clone(); r.summary_source="claude".into(); p.summary=value; })
    }
    /// A summary Claude generated arrives while the summary field shows `shown`. Text the owner typed is never
    /// replaced (owner 12.11): the generated text goes in front of it. Only what the owner did not type — an earlier
    /// generated summary or the seed, still as stored — gives way to the new text. Returns `true` when the generated
    /// text was put in front of the owner's (the summary is then his: source "user").
    pub fn apply_generated_summary(&mut self, path: &Path, shown: &str, generated: &str) -> io::Result<bool> {
        let stored = self.projects.iter().find(|p| p.path == path).map(|p| p.summary.as_str()).unwrap_or_default();
        let by_owner = self.registry.projects.get(path).is_some_and(|r| r.summary_source == "user");
        let typed = !shown.trim().is_empty() && (by_owner || shown != stored);
        if typed { self.set_summary(path, joined_summary(generated, shown))?; } else { self.set_claude_summary(path, generated)?; }
        Ok(typed)
    }
    pub fn missing_summaries(&self) -> Vec<PathBuf> {
        self.projects.iter().filter(|p| p.summary.trim().is_empty()
            || self.registry.projects.get(&p.path).is_none_or(|r| r.summary_source == "seed"))
            .map(|p| p.path.clone()).collect()
    }
    pub fn set_title(&mut self, path: &Path, value: Option<String>) -> io::Result<()> {
        self.mutate(path, |r,p| { r.title=value.clone(); p.title=value; })
    }
    /// Why the folder `path` cannot become a project (`None`: it can). `path` may not exist yet — the New-project
    /// dialog asks before it creates the folder, so a refusal leaves nothing on disk.
    pub fn registration_blocker(&self, path: &Path) -> Option<String> {
        if let Err(error) = self.writable() { return Some(error.to_string()); }
        // the same rule as the project list (`projects::discover`): a registered folder that the next reload hides
        // again would be a project for a minute
        projects::excluded(&canonical_of_existing_part(path), &self.config).then(|| "this folder is hidden by `exclude` in config.toml".into())
    }
    pub fn register_project(&mut self, path: &Path) -> io::Result<()> {
        let path = fs::canonicalize(path)?;
        if let Some(reason) = self.registration_blocker(&path) { return Err(io::Error::other(reason)); }
        // opening or creating a project on purpose brings a deleted one back
        self.registry.deleted_projects.remove(&path);
        if !self.projects.iter().any(|p| p.path == path) {
            let name = path.file_name().map(|v| v.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            self.projects.push(Project {
                path: path.clone(), name, source: Source::Registry, summary: String::new(),
                title: None, icon: None, tags: Vec::new(), pinned: false, pin_order: None, archived: false,
                last_activity: None, last_opened: None, key_files: Vec::new(), sessions: Vec::new(),
            });
        }
        let now = Utc::now();
        self.mutate(&path, |r,p| { r.last_opened=Some(now); p.last_opened=Some(now); })
    }
    pub fn touch_opened(&mut self, path: &Path) -> io::Result<()> {
        let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let now = Utc::now();
        if let Some(p) = self.projects.iter_mut().find(|p| p.path == path) {
            if let Some(last) = p.last_opened {
                let diff = (now - last).num_seconds();
                if (0..60).contains(&diff) {
                    p.last_opened = Some(now);
                    if let Some(r) = self.registry.projects.get_mut(&path) {
                        r.last_opened = Some(now);
                    }
                    return Ok(());
                }
            }
        }
        if let Some(p) = self.projects.iter().position(|p| p.path == path) {
            self.writable()?;
            self.projects[p].last_opened = Some(now);
            self.registry.projects.entry(path).or_default().last_opened = Some(now);
            return registry::save(&self.registry_path, &self.registry);
        }
        self.register_project(&path)
    }
    /// Why `path` must not be deleted from the hub (`None` = allowed). The home directory and the config roots are
    /// never deleted; a project with a running claude (any terminal) or a running background agent is refused;
    /// the folder (which is always moved to the system Trash) must also hold no other project and not be an ancestor of
    /// home or of a root.
    pub fn project_delete_blocker(&self, path: &Path) -> Option<String> {
        let norm = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let path = norm(path);
        let home = dirs::home_dir().map(|h| norm(&h));
        if home.as_deref() == Some(path.as_path()) { return Some("The home directory project cannot be deleted".into()); }
        // Only an ordinary folder inside home can go to the Trash: never /tmp, system dirs, temp/cache roots, a dot-dir
        // right in home (~/.cache, ~/.config, ~/.local …) or a standard XDG folder (owner 03.11: /tmp showed a Delete button).
        let Some(home_dir) = home.as_ref() else { return Some("No home directory; deleting is disabled".into()) };
        if !path.starts_with(home_dir) { return Some("Only folders inside your home directory can be deleted".into()); }
        if path.parent() == Some(home_dir.as_path()) && path.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')) {
            return Some("This is a hidden settings folder in your home directory; it cannot be deleted".into());
        }
        let standard = [dirs::cache_dir(), dirs::config_dir(), dirs::data_dir(), dirs::data_local_dir(), dirs::download_dir(),
            dirs::desktop_dir(), dirs::document_dir(), dirs::picture_dir(), dirs::video_dir(), dirs::audio_dir(), dirs::public_dir(), dirs::template_dir()];
        if standard.into_iter().flatten().map(|d| norm(&d)).any(|d| d.starts_with(&path)) {
            return Some("This is (or contains) a standard folder of your home directory; it cannot be deleted".into());
        }
        if projects::temp_roots().iter().any(|t| path.starts_with(t)) { return Some("Temporary folders are not deleted as projects".into()); }
        let roots: Vec<PathBuf> = self.config.roots.iter().map(|r| norm(r)).collect();
        if roots.contains(&path) { return Some("This is a project root from config.toml; it cannot be deleted".into()); }
        // in the folder or anywhere under it: the whole folder goes to the Trash
        if self.live.iter().any(|l| norm(&l.cwd).starts_with(&path)) { return Some(RUNNING_IN_PROJECT.into()); }
        if self.bg.iter().any(|b| b.alive() && norm(&b.cwd).starts_with(&path)) {
            return Some("A background agent runs in this project. Close its sessions first".into());
        }
        if home.as_ref().is_some_and(|h| h.starts_with(&path)) || roots.iter().any(|r| r.starts_with(&path)) {
            return Some("This folder contains the home directory or a config root; it cannot be moved to the Trash".into());
        }
        if self.projects.iter().any(|p| p.path != path && p.path.starts_with(&path)) {
            return Some("Other projects live inside this folder; it cannot be moved to the Trash".into());
        }
        None
    }
    /// Delete a project: all its sessions are validated first (a refusal changes nothing), then `trash_folder` moves the
    /// project folder to the system Trash (called only if the folder still exists; an error aborts with nothing
    /// changed), then every Claude session goes to the hub trash, the registry record is dropped and the path is added
    /// to `registry.deleted_projects`, which `projects::discover` honours (config.toml is not touched).
    /// Returns the number of sessions moved to the hub trash. A session that fails after the folder went stops the
    /// delete there: the project stays listed with the sessions that are left (it is not forgotten while transcripts
    /// remain — they could not be reached from the hub any more), and the same call again finishes it.
    pub fn delete_project(&mut self, path: &Path, trash_folder: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<usize> {
        self.writable()?;
        let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if let Some(reason) = self.project_delete_blocker(&path) { return Err(io::Error::other(reason)); }
        // The last look before the folder moves is at the session records themselves, not at the store's picture of
        // them: that picture is as old as the last event handled, and a claude started in the folder while the
        // question was on screen is in the records at once.
        if read_live(&sessions_dir()).iter().any(|l| fs::canonicalize(&l.cwd).unwrap_or_else(|_| l.cwd.clone()).starts_with(&path))
            || starting_in(&sessions_dir(), &path) {
            return Err(io::Error::other(RUNNING_IN_PROJECT));
        }
        let sessions = self.projects.iter().find(|p| p.path == path)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "project not found"))?.sessions.clone();
        let bg_ids = self.running_bg_ids();
        for s in &sessions {
            sessions_fs::validate(s, &bg_ids).map_err(|e| io::Error::other(format!("Session \"{}\": {e}", s.title)))?;
        }
        if path.exists() { trash_folder(&path)?; }
        for s in &sessions {
            self.delete_session(s, false).map_err(|e| io::Error::other(format!("Session \"{}\": {e}", s.title)))?;
        }
        self.forget_project(&path)?;
        Ok(sessions.len())
    }
    fn forget_project(&mut self, path: &Path) -> io::Result<()> {
        self.registry.projects.retain(|k, _| fs::canonicalize(k).unwrap_or_else(|_| k.clone()) != path);
        self.registry.deleted_projects.insert(path.to_path_buf());
        self.projects.retain(|p| p.path != path);
        registry::save(&self.registry_path, &self.registry)?;
        self.export_catalog()
    }
    pub fn export_catalog(&self) -> io::Result<()> { registry::export_catalog(&self.catalog_path, &self.projects) }
    /// Session ids held by a background job whose process exists (`BgSession::alive`).
    pub fn running_bg_ids(&self) -> Vec<String> {
        self.bg.iter().filter(|b| b.alive()).filter_map(|b| b.session_id.clone()).collect()
    }
    /// Move a session's transcript to the hub trash. Its hub name goes with it: this is the one event that makes a
    /// name stale, so it is the one place a name is removed. `closed`: the hub itself just closed the session (see
    /// `sessions_fs::delete_closed_to_trash`).
    pub fn delete_session(&mut self, session: &SessionMeta, closed: bool) -> io::Result<PathBuf> {
        let bg_ids = self.running_bg_ids();
        let trashed = if closed { sessions_fs::delete_closed_to_trash(session, &bg_ids) } else { sessions_fs::delete_to_trash_with_bg(session, &bg_ids) }?;
        // the list follows at once: a project delete that stops at a later session leaves the store saying exactly
        // what is still on disk, so the page shows it and a second Delete works on the real state
        for project in &mut self.projects { project.sessions.retain(|s| s.path != session.path); }
        if self.writable().is_ok() && self.registry.session_names.remove(&session.id).is_some() {
            // the transcript is in the trash either way; a name that could not be dropped is only a stale line
            if let Err(error) = registry::save(&self.registry_path, &self.registry) { eprintln!("drop session name: {error}"); }
        }
        Ok(trashed)
    }
    pub fn session_name(&self, id: &str) -> Option<&str> { self.registry.session_names.get(id).map(String::as_str) }
    pub fn set_session_name(&mut self, id: &str, name: String) -> io::Result<()> {
        self.writable()?;
        self.registry.session_names.insert(id.to_owned(), name);
        registry::save(&self.registry_path, &self.registry)
    }
    pub fn next_session_name(&self, cwd: &Path) -> String {
        let counters: BTreeMap<PathBuf, u64> = self.registry.projects.iter().map(|(k, r)| (k.clone(), r.session_counter)).collect();
        let saved = saved_names(&self.projects, &self.registry.session_names);
        next_session_name(cwd, &counters, |cwd, name| self.live.iter().any(|s| s.cwd == cwd && s.name.as_deref() == Some(name)) || saved.iter().any(|(d, n)| d == cwd && n == name))
    }
    pub fn record_started_name(&mut self, cwd: &Path, name: &str) -> io::Result<()> {
        self.writable()?;
        let cwd = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        let stem = cwd.file_name().unwrap_or_default().to_string_lossy().into_owned();
        // a started session is counted also for a folder the registry has no record of yet
        let record = self.registry.projects.entry(cwd).or_default();
        let number = name.strip_prefix(&format!("{stem}-")).and_then(|s| s.parse::<u64>().ok())
            .unwrap_or_else(|| record.session_counter.saturating_add(1));
        record.session_counter = record.session_counter.max(number);
        registry::save(&self.registry_path, &self.registry)
    }
}

/// The (canonical folder, name) pairs the saved conversations of `projects` carry: the name the hub keeps for a
/// conversation (`session_names`) and the title Claude Code gave it (a Fork's copy is titled like `p1-2`). The names a
/// new session must not take besides the live ones: `next_session_name` passes them over (its `running` predicate).
pub fn saved_names(projects: &[Project], session_names: &BTreeMap<String, String>) -> Vec<(PathBuf, String)> {
    let mut canonical: BTreeMap<&Path, PathBuf> = BTreeMap::new();
    let mut taken = Vec::new();
    for s in projects.iter().flat_map(|p| p.sessions.iter()) {
        let names = [session_names.get(&s.id).map(String::as_str), Some(s.title.as_str())];
        for name in names.into_iter().flatten().map(str::trim).filter(|n| !n.is_empty()) {
            let dir = canonical.entry(s.cwd.as_path()).or_insert_with(|| fs::canonicalize(&s.cwd).unwrap_or_else(|_| s.cwd.clone())).clone();
            taken.push((dir, name.to_owned()));
        }
    }
    taken
}

/// The name of a new session started in `cwd`, by the old hub's rule (`Store::next_session_name`): `<folder>-<N>`, the
/// folder's own name and N one more than the `session_counter` of its record (`counters`: the registry's records by
/// their canonical paths); a folder without a record starts at 1. A name a live session of this folder already has
/// (`running(canonical folder, name)`) is passed over for the next number. The one place of the rule: the store and
/// the window (its dialog and its start without a dialog) both name sessions here; the counter is moved on by
/// `Store::record_started_name` once a new session has started.
pub fn next_session_name(cwd: &Path, counters: &BTreeMap<PathBuf, u64>, running: impl Fn(&Path, &str) -> bool) -> String {
    // the registry is keyed by canonical paths (`mutate`): the counter is looked up the same way
    let cwd = &fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let stem = cwd.file_name().unwrap_or_default().to_string_lossy();
    let mut number = counters.get(cwd).map_or(1, |c| c.saturating_add(1));
    loop {
        let candidate = format!("{stem}-{number}");
        if !running(cwd, &candidate) { return candidate; }
        number = number.saturating_add(1);
    }
}

/// `path` with its existing part made canonical (symlinks resolved) and the part that does not exist yet kept as
/// written: the path a folder will have once it is created.
fn canonical_of_existing_part(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut existing = path;
    loop {
        if let Ok(real) = fs::canonicalize(existing) { return missing.iter().rev().fold(real, |p, name| p.join(name)); }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => { missing.push(name.to_owned()); existing = parent; }
            _ => return path.to_path_buf(),
        }
    }
}

const RUNNING_IN_PROJECT: &str = "A claude session is running in this project. Close its sessions first";

pub fn sessions_dir() -> PathBuf { claude_dir().join("sessions") }

/// The one read of "what the claude sessions are doing": `read_live` plus, from each session's transcript, the
/// running-tasks flag and the generated title. Parses transcripts (tens of MB on the first call): worker thread only,
/// never the GTK main thread.
pub fn read_live_with_tasks(dir: &Path) -> Vec<LiveSession> {
    let mut live = read_live(dir);
    for s in &mut live {
        let since = s.started_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        s.agents = subagents::has_running_tasks(&s.cwd, &s.session_id, Some(&since));
        s.title = index::ai_title(&subagents::transcript_path(&s.cwd, &s.session_id));
    }
    live
}

/// A claude whose record cannot be read yet (it is being written: the process has just started) and that runs in
/// `folder` or under it. `read_live` does not list such a record; where the process works is asked of the process
/// itself (/proc/<pid>/cwd — the record is named after the pid).
fn starting_in(dir: &Path, folder: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else { return false };
    entries.flatten().map(|entry| entry.path()).filter(|path| path.extension().is_some_and(|e| e == "json")).any(|path| {
        let readable = fs::read(&path).is_ok_and(|bytes| serde_json::from_slice::<LiveSession>(&bytes).is_ok());
        let pid = path.file_stem().and_then(|stem| stem.to_str()).and_then(|stem| stem.parse::<u32>().ok());
        !readable && pid.is_some_and(|pid| crate::sys::proc::alive(pid, None)
            && fs::read_link(format!("/proc/{pid}/cwd")).is_ok_and(|cwd| cwd.starts_with(folder)))
    })
}

pub fn read_live(dir: &Path) -> Vec<LiveSession> {
    let mut result = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) { for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "json") { continue; }
        if let Ok(bytes) = fs::read(path) { if let Ok(s) = serde_json::from_slice::<LiveSession>(&bytes) {
            if crate::sys::proc::alive(s.pid, s.process_start()) { result.push(s); }
        } }
    } }
    result
}
/// `None` = the bytes are not a complete JSON array: callers keep the previous list.
pub fn parse_agents_json(bytes: &[u8]) -> Option<Vec<BgSession>> {
    let values = serde_json::from_slice::<Vec<serde_json::Value>>(bytes).ok()?;
    Some(values.into_iter()
        .filter(|v| v.get("id").is_some())
        .filter_map(|v| serde_json::from_value(v).ok()).collect())
}
const BG_OUTPUT_CAP: usize = 8 * 1024 * 1024;
/// `None` = the listing could not be obtained (spawn failure, non-zero exit, timeout): callers keep the previous list.
pub fn read_bg(bin: &str) -> Option<Vec<BgSession>> {
    let mut command = Command::new(bin);
    command.args(["agents", "--json", "--all"]);
    // a timeout, a failed exit, too much output or a non-JSON answer must not replace the last good list
    let done = crate::sys::proc::run_bounded(command, None, Duration::from_secs(5), BG_OUTPUT_CAP).ok()?;
    if !done.status.success() { return None; }
    parse_agents_json(&done.stdout)
}
pub fn self_check() {
    let mut store = Store::load();
    store.refresh_live();
    let roots = store.projects.iter().filter(|p| p.source == Source::Roots).count();
    let transcript_cwds: std::collections::HashSet<_> = store.projects.iter()
        .filter(|p| !p.sessions.is_empty()).map(|p| &p.path).collect();
    let registry_paths = store.registry.projects.len();
    let mut sessions: Vec<_> = store.projects.iter().flat_map(|p| p.sessions.iter()).collect();
    sessions.sort_by_key(|a| std::cmp::Reverse(a.last_activity));
    println!("projects {} (roots {}, transcript {}, registry {})", store.projects.len(), roots, transcript_cwds.len(), registry_paths);
    println!("sessions {}, live {}, bg {}", sessions.len(), store.live.len(), store.bg.len());
    for s in sessions.into_iter().take(10) { println!("{} | {} | {} | {}", s.last_activity.format("%Y-%m-%d %H:%M"), s.cwd.display(), s.id, s.title); }
}

/// What `apply_generated_summary` puts between the generated text and the owner's.
pub const SUMMARY_GAP: &str = "\n\n";
fn joined_summary(generated: &str, typed: &str) -> String { format!("{}{SUMMARY_GAP}{typed}", generated.trim_end()) }

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    #[test]
    fn agents_json_incomplete_or_invalid_is_none() {
        assert!(parse_agents_json(b"").is_none());
        assert!(parse_agents_json(b"[{\"id\":\"a\",\"state\":\"working\"").is_none(), "truncated array must not read as empty");
        assert!(parse_agents_json(b"Error: not logged in").is_none());
        assert!(parse_agents_json(b"[]").is_some_and(|v| v.is_empty()));
    }
    #[test]
    fn agents_json_pid_and_liveness() {
        let with = parse_agents_json(br#"[{"id":"a","cwd":"/x","startedAt":1700000000000,"pid":1}]"#).unwrap();
        assert_eq!(with[0].pid, Some(1));
        assert!(with[0].alive());
        let without = parse_agents_json(br#"[{"id":"a","cwd":"/x","startedAt":1700000000000}]"#).unwrap();
        assert_eq!(without[0].pid, None);
        assert!(!without[0].alive());
    }
    use chrono::TimeZone;
    pub(crate) static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn registry_write_overtakes_scan() {
        // the counters are the whole process's and the tests run side by side: only what this test does itself is
        // asserted — after its own write the scan IS overtaken
        let dir = std::env::temp_dir().join(format!("hub-scan-registry-{}-{}", std::process::id(), Utc::now().timestamp_nanos_opt().unwrap()));
        let scanned = Scanned::empty();
        registry::save(&dir.join("projects.json"), &registry::Registry::default()).unwrap();
        assert!(scanned.overtaken());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn project_icon_mutation_persists_and_read_only_fails() {
        let dir = std::env::temp_dir().join(format!("hub-icons-{}-{}", std::process::id(), Utc::now().timestamp_nanos_opt().unwrap()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("project"); fs::create_dir_all(&path).unwrap();
        let registry_path = dir.join("projects.json");
        let catalog_path = dir.join("PROJECTS.md");
        let mut registry = registry::Registry::default();
        registry.projects.insert(path.clone(), registry::Record::default());
        let projects = projects::discover(&Config { roots: vec![], ..Config::default() }, vec![], &registry);
        let mut store = Store { config: Config::default(), registry, projects, live: vec![], bg: vec![], registry_path: registry_path.clone(), catalog_path };
        store.set_project_icon(&path, Some("icon:folder-symbolic".into())).unwrap();
        assert_eq!(store.projects()[0].icon.as_deref(), Some("icon:folder-symbolic"));
        assert_eq!(registry::load(&registry_path).projects.get(&path).unwrap().icon.as_deref(), Some("icon:folder-symbolic"));
        store.registry.load_failed = true;
        assert!(store.set_project_icon(&path, None).is_err());
        assert_eq!(store.projects()[0].icon.as_deref(), Some("icon:folder-symbolic"));
        // a registry that is not written is not changed in memory either, whatever the change
        let other = dir.join("other"); fs::create_dir_all(&other).unwrap();
        assert!(store.register_project(&other).is_err() && store.projects().len() == 1);
        assert!(store.set_session_name("some-id", "name".into()).is_err() && store.session_name("some-id").is_none());
        assert!(store.record_started_name(&path, "project-7").is_err() && store.next_session_name(&path) == "project-1");
        assert!(store.registration_blocker(&dir.join("not-yet")).is_some());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn generated_summary_never_replaces_typed_text() {
        let dir = std::env::temp_dir().join(format!("hub-summary-{}-{}", std::process::id(), Utc::now().timestamp_nanos_opt().unwrap()));
        let path = dir.join("project"); fs::create_dir_all(&path).unwrap();
        let mut registry = registry::Registry::default();
        registry.projects.insert(path.clone(), registry::Record::default());
        let projects = projects::discover(&Config { roots: vec![], ..Config::default() }, vec![], &registry);
        let mut store = Store { config: Config::default(), registry, projects, live: vec![], bg: vec![], registry_path: dir.join("projects.json"), catalog_path: dir.join("PROJECTS.md") };
        let source = |s: &Store| s.registry.projects.get(&path).unwrap().summary_source.clone();
        // the field still shows the seed: the generated text takes its place
        let seed = store.projects()[0].summary.clone();
        assert!(!store.apply_generated_summary(&path, &seed, "first\n").unwrap());
        assert_eq!((store.projects()[0].summary.as_str(), source(&store).as_str()), ("first\n", "claude"));
        // an untouched generated summary is replaced by the next one
        assert!(!store.apply_generated_summary(&path, "first\n", "second").unwrap());
        assert_eq!(store.projects()[0].summary, "second");
        // typed during the wait and not saved yet: the generated text goes in front, nothing typed is lost
        assert!(store.apply_generated_summary(&path, "second and my note", "third\n").unwrap());
        assert_eq!((store.projects()[0].summary.as_str(), source(&store).as_str()), ("third\n\nsecond and my note", "user"));
        // a summary the owner wrote (already saved) is kept the same way
        store.set_summary(&path, "mine").unwrap();
        assert!(store.apply_generated_summary(&path, "mine", "fourth").unwrap());
        assert_eq!(store.projects()[0].summary, "fourth\n\nmine");
        // an emptied field has nothing to keep
        assert!(!store.apply_generated_summary(&path, "  ", "fifth").unwrap());
        assert_eq!((store.projects()[0].summary.as_str(), source(&store).as_str()), ("fifth", "claude"));
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn project_delete_that_stops_half_way_shows_what_is_left_and_finishes_on_the_second_try() {
        use std::os::unix::fs::PermissionsExt;
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // deletable folders must live inside home and outside temp dirs: a fake HOME under target/
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("target/hub-halfway-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let vars = ["HOME", "RUSTAM_CLAUDE_DIR", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME"];
        let old: Vec<_> = vars.iter().map(|k| (*k, std::env::var_os(k))).collect();
        for (k, sub) in vars.iter().zip(["", "claude", "config", "data", "cache"]) { unsafe { std::env::set_var(k, dir.join(sub)); } }
        let project = fs::canonicalize({ fs::create_dir_all(dir.join("proj")).unwrap(); dir.join("proj") }).unwrap();
        let transcripts = dir.join("claude/projects").join(sessions_fs::encode(&project)); fs::create_dir_all(&transcripts).unwrap();
        // newest first is the order of the delete: s1, then s2 (which will fail), then s3
        for (id, hour) in [("s1", 3), ("s2", 2), ("s3", 1)] {
            let file = transcripts.join(format!("{id}.jsonl"));
            fs::write(&file, format!("{{\"cwd\":\"{}\",\"type\":\"user\",\"timestamp\":\"2026-10-30T0{hour}:00:00Z\",\"message\":{{\"content\":\"prompt of {id}\"}}}}\n", project.display())).unwrap();
            fs::File::options().write(true).open(&file).unwrap().set_modified(std::time::SystemTime::now() - Duration::from_secs(7200)).unwrap();
        }
        let locked = transcripts.join("s2"); fs::create_dir_all(&locked).unwrap(); fs::write(locked.join("tool.txt"), "x").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap(); // passes validation, cannot be copied to the trash
        let config = Config { roots: vec![], exclude: vec![], ..Config::default() };
        let registry = registry::Registry::default();
        let (sessions, _) = index::scan(&dir.join("claude/projects"), &dir.join("cache/index.json"));
        let projects = projects::discover(&config, sessions, &registry);
        let mut store = Store { config, registry, projects, live: vec![], bg: vec![], registry_path: dir.join("config/rustam/projects.json"), catalog_path: dir.join("config/rustam/PROJECTS.md") };
        fs::create_dir_all(dir.join("config/rustam")).unwrap();
        let listed = |s: &Store| s.projects().iter().find(|p| p.path == project).map(|p| p.sessions.iter().map(|x| x.id.clone()).collect::<Vec<_>>());
        assert_eq!(listed(&store), Some(vec!["s1".to_string(), "s2".into(), "s3".into()]));
        let error = store.delete_project(&project, |folder| fs::remove_dir_all(folder)).unwrap_err().to_string();
        assert!(error.contains("prompt of s2"), "the error names the session: {error}");
        assert!(!project.exists(), "the folder went first");
        assert_eq!(listed(&store), Some(vec!["s2".to_string(), "s3".into()]), "the project stays, with exactly the sessions still on disk");
        assert!(!transcripts.join("s1.jsonl").exists() && transcripts.join("s2.jsonl").exists() && transcripts.join("s3.jsonl").exists());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(store.delete_project(&project, |_| panic!("the folder is already gone")).unwrap(), 2);
        assert_eq!(listed(&store), None);
        assert!(!transcripts.join("s2.jsonl").exists() && !transcripts.join("s3.jsonl").exists());
        for (k, v) in old { match v { Some(v) => unsafe { std::env::set_var(k, v) }, None => unsafe { std::env::remove_var(k) } } }
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn search_finds_project_fields_and_session_prompt() {
        let stamp = Utc.timestamp_opt(0, 0).single().unwrap();
        let project = Project { path: PathBuf::from("/tmp/example"), name: "example".into(), source: Source::Roots,
            summary: "A small planner".into(), title: Some("My Project".into()), icon: None, tags: vec!["schedule".into()],
            pinned: false, pin_order: None, archived: false, last_activity: None, last_opened: None, key_files: vec![],
            sessions: vec![SessionMeta { id: "abc".into(), path: PathBuf::from("/tmp/abc.jsonl"), cwd: PathBuf::from("/tmp/example"),
                title: "Calendar".into(), first_prompt: "Add reminders".into(), last_text: "Done".into(),
                last_activity: stamp, started: stamp, git_branch: None, msg_count: 2, bytes: 100, is_delegate: false, headless: false }] };
        let store = Store { config: Config::default(), registry: registry::Registry::default(), projects: vec![project],
            live: vec![], bg: vec![], registry_path: PathBuf::new(), catalog_path: PathBuf::new() };
        assert_eq!(store.search("SCHEDULE").len(), 1);
        assert_eq!(store.search("reminders")[0].session_id.as_deref(), Some("abc"));
        assert_eq!(store.search("not found").len(), 0);
    }
    #[test]
    fn a_folder_that_cannot_be_a_project_is_refused_before_it_exists() {
        let dir = std::env::temp_dir().join(format!("hub-blocker-{}-{}", std::process::id(), Utc::now().timestamp_nanos_opt().unwrap()));
        fs::create_dir_all(dir.join("hidden-x")).unwrap();
        std::os::unix::fs::symlink(dir.join("hidden-x"), dir.join("link")).unwrap();
        let config = Config { roots: vec![], exclude: vec!["hidden-x".into()], ..Config::default() };
        let store = Store { config, registry: registry::Registry::default(), projects: vec![], live: vec![], bg: vec![],
            registry_path: dir.join("projects.json"), catalog_path: dir.join("PROJECTS.md") };
        assert!(store.registration_blocker(&dir.join("hidden-x/new")).is_some(), "inside an excluded folder");
        assert!(store.registration_blocker(&dir.join("link/new/deeper")).is_some(), "the same folder through a link");
        assert!(store.registration_blocker(&dir.join("fine/new")).is_none());
        assert!(!dir.join("hidden-x/new").exists() && !dir.join("fine").exists(), "asking creates nothing");
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    #[cfg(unix)]
    fn a_linked_file_is_written_where_it_really_is() {
        let dir = std::env::temp_dir().join(format!("hub-test-atomic-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("real")).unwrap();
        let (real, link) = (dir.join("real/state.json"), dir.join("state.json"));
        fs::write(&real, b"old").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        atomic_write(&link, b"new").unwrap();
        assert!(link.is_symlink(), "the link is still a link");
        assert_eq!(fs::read(&real).unwrap(), b"new");
        fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn atomic_write_preserves_mode_and_syncs() {
        let dir = std::env::temp_dir().join(format!("hub-test-atomic-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("test.txt");
        atomic_write(&target, b"hello").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"hello");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o600, "a new file is the owner's alone");
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "no temporary file is left");
            fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
            atomic_write(&target, b"world").unwrap();
            assert_eq!(fs::read(&target).unwrap(), b"world");
            let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = fs::remove_dir_all(dir);
    }

    /// The rule of a new session's name: the record's counter + 1, a name a live session of the folder has is passed
    /// over, a folder without a record starts at 1, and a link to the folder is the folder (its canonical path).
    #[test]
    fn the_next_name_is_the_counter_plus_one_past_the_live_names_by_the_canonical_folder() {
        let root = crate::test_dir::TestDir::new("next-name", &std::process::id().to_string());
        let x = root.join("x");
        fs::create_dir_all(&x).unwrap();
        let x = fs::canonicalize(&x).unwrap();
        let link = root.join("link-to-x");
        std::os::unix::fs::symlink(&x, &link).unwrap();
        let counters: BTreeMap<PathBuf, u64> = [(x.clone(), 7)].into();
        let none = |_: &Path, _: &str| false;
        assert_eq!(next_session_name(&x, &counters, none), "x-8");
        let live = |cwd: &Path, name: &str| cwd == x && name == "x-8";
        assert_eq!(next_session_name(&x, &counters, live), "x-9", "a live x-8 of this folder is passed over");
        assert_eq!(next_session_name(&x, &BTreeMap::new(), none), "x-1", "no record: the first");
        assert_eq!(next_session_name(&link, &counters, live), "x-9", "the link is looked up as the folder it points to");
        let other = root.join("other");
        fs::create_dir_all(&other).unwrap();
        assert_eq!(next_session_name(&other, &counters, |_, n| n == "other-1"), "other-2");
    }

    /// A saved conversation of the folder that already carries a name (the hub's name or Claude Code's title: a Fork's
    /// copy is `x-8`) is passed over like a live one; the same name in another folder does not matter.
    #[test]
    fn the_next_name_passes_over_the_names_of_saved_conversations_of_the_folder() {
        let root = crate::test_dir::TestDir::new("next-name-saved", &std::process::id().to_string());
        let (x, y) = (root.join("x"), root.join("y"));
        fs::create_dir_all(&x).unwrap();
        fs::create_dir_all(&y).unwrap();
        let (x, y) = (fs::canonicalize(&x).unwrap(), fs::canonicalize(&y).unwrap());
        let conversation = |id: &str, cwd: &Path, title: &str| SessionMeta { id: id.into(), path: PathBuf::new(), cwd: cwd.to_path_buf(), title: title.into(), first_prompt: String::new(), last_text: String::new(),
            last_activity: chrono::Utc::now(), started: chrono::Utc::now(), git_branch: None, msg_count: 1, bytes: 1, is_delegate: false, headless: false };
        let project = |dir: &Path, sessions: Vec<SessionMeta>| Project { path: dir.to_path_buf(), name: String::new(), source: Source::Roots, summary: String::new(), title: None, icon: None,
            tags: Vec::new(), pinned: false, pin_order: None, archived: false, last_activity: None, last_opened: None, key_files: Vec::new(), sessions };
        let projects = [project(&x, vec![conversation("t", &x, "x-8"), conversation("h", &x, "something")]), project(&y, vec![conversation("o", &y, "x-9")])];
        let names: BTreeMap<String, String> = [("h".to_string(), "x-9".to_string())].into();
        let counters: BTreeMap<PathBuf, u64> = [(x.clone(), 7)].into();
        let saved = saved_names(&projects, &names);
        assert_eq!(next_session_name(&x, &counters, |cwd, n| saved.iter().any(|(d, s)| d == cwd && s == n)), "x-10", "x-8 is a title and x-9 a hub name of saved conversations of x");
        assert_eq!(next_session_name(&y, &BTreeMap::new(), |cwd, n| saved.iter().any(|(d, s)| d == cwd && s == n)), "y-1", "x-9 saved in y is not a name of y's next session");
        assert_eq!(next_session_name(&x, &counters, |_, _| false), "x-8", "without the saved names the counter's name is the saved x-8");
    }

    #[test]
    fn saturating_counters() {
        let dir = std::env::temp_dir().join(format!("hub-test-sat-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let reg_path = dir.join("projects.json");
        let cwd = PathBuf::from("/tmp/saturate");
        let mut reg = registry::Registry::default();
        reg.projects.insert(cwd.clone(), registry::Record { session_counter: u64::MAX, ..Default::default() });
        let mut store = Store { config: Config::default(), registry: reg, projects: vec![],
            live: vec![], bg: vec![], registry_path: reg_path, catalog_path: dir.join("PROJECTS.md") };
        let name = store.next_session_name(&cwd);
        assert_eq!(name, "saturate-18446744073709551615");
        store.record_started_name(&cwd, &format!("saturate-{}", u64::MAX)).unwrap();
        assert_eq!(store.registry.projects.get(&cwd).unwrap().session_counter, u64::MAX);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn touch_opened_debounces_disk_writes_under_60s() {
        let dir = std::env::temp_dir().join(format!("hub-touch-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let reg_path = dir.join("projects.json");
        let cat_path = dir.join("PROJECTS.md");
        let proj_path = dir.join("p1");
        fs::create_dir_all(&proj_path).unwrap();
        let mut store = Store { config: Config::default(), registry: registry::Registry::default(), projects: vec![],
            live: vec![], bg: vec![], registry_path: reg_path.clone(), catalog_path: cat_path };
        store.touch_opened(&proj_path).unwrap();
        assert!(reg_path.exists());
        let meta1 = fs::metadata(&reg_path).unwrap().modified().unwrap();

        std::thread::sleep(std::time::Duration::from_millis(10));
        store.touch_opened(&proj_path).unwrap();
        let meta2 = fs::metadata(&reg_path).unwrap().modified().unwrap();
        assert_eq!(meta1, meta2);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn register_project_adds_and_persists() {
        let dir = std::env::temp_dir().join(format!("hub-register-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let project_path = dir.join("new-project");
        fs::create_dir_all(&project_path).unwrap();
        let registry_path = dir.join("projects.json");
        let mut config = Config::default();
        config.roots.clear();
        let mut store = Store {
            config: config.clone(), registry: registry::Registry::default(), projects: vec![],
            live: vec![], bg: vec![], registry_path: registry_path.clone(),
            catalog_path: dir.join("PROJECTS.md"),
        };
        store.register_project(&project_path).unwrap();
        assert!(store.projects().iter().any(|p| p.path == project_path && p.source == Source::Registry));
        assert!(fs::read_to_string(&registry_path).unwrap().contains(&project_path.to_string_lossy().to_string()));
        let registry = registry::load(&registry_path);
        assert!(registry.projects.contains_key(&project_path));
        let rediscovered = projects::discover(&config, vec![], &registry);
        assert!(rediscovered.iter().any(|p| p.path == project_path && p.source == Source::Registry));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn deleted_project_stays_gone_after_reload_and_comes_back_when_registered() {
        // deletable folders must live inside home and outside temp dirs: a fake HOME under target/
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("target/hub-forget-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let old_home = std::env::var_os("HOME");
        unsafe { std::env::set_var("HOME", &dir); }
        let project_path = fs::canonicalize({ fs::create_dir_all(dir.join("doomed")).unwrap(); dir.join("doomed") }).unwrap();
        let registry_path = dir.join("projects.json");
        // no `exclude`: the default one hides everything under this crate's target/, where the fake HOME lives
        let config = Config { roots: vec![], exclude: vec![], ..Config::default() };
        let mut store = Store { config: config.clone(), registry: registry::Registry::default(), projects: vec![],
            live: vec![], bg: vec![], registry_path: registry_path.clone(), catalog_path: dir.join("PROJECTS.md") };
        store.register_project(&project_path).unwrap();
        assert!(store.project_delete_blocker(&project_path).is_none());
        let failing = store.delete_project(&project_path, |_| Err(io::Error::other("no trash")));
        assert!(failing.is_err() && store.projects().len() == 1 && project_path.is_dir(), "a failed folder trash changes nothing");
        let asked = std::cell::Cell::new(false);
        assert_eq!(store.delete_project(&project_path, |p| { asked.set(true); assert_eq!(p, project_path); Ok(()) }).unwrap(), 0);
        assert!(asked.get());
        assert!(store.projects().is_empty());
        let reloaded = registry::load(&registry_path);
        assert!(reloaded.projects.is_empty() && reloaded.deleted_projects.contains(&project_path));
        assert!(projects::discover(&config, vec![], &reloaded).is_empty());
        store.register_project(&project_path).unwrap();
        assert!(!store.registry.deleted_projects.contains(&project_path));
        assert_eq!(projects::discover(&config, vec![], &registry::load(&registry_path)).len(), 1);
        // a config root is never deletable
        let rooted = Store { config: Config { roots: vec![project_path.clone()], ..Config::default() }, registry: registry::Registry::default(),
            projects: vec![], live: vec![], bg: vec![], registry_path: PathBuf::new(), catalog_path: PathBuf::new() };
        assert!(rooted.project_delete_blocker(&project_path).is_some());
        // system and temp folders are never deletable (owner 03.11: /tmp offered Delete)
        for p in ["/tmp", "/var/tmp", "/usr"] { assert!(store.project_delete_blocker(Path::new(p)).is_some(), "{p}"); }
        fs::create_dir_all(dir.join(".config")).unwrap();
        assert!(store.project_delete_blocker(&fs::canonicalize(dir.join(".config")).unwrap()).is_some());
        match old_home { Some(h) => unsafe { std::env::set_var("HOME", h) }, None => unsafe { std::env::remove_var("HOME") } }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn session_names_survive_reloads_and_go_with_a_deleted_session() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("hub-names-{}-{}", std::process::id(), Utc::now().timestamp_nanos_opt().unwrap()));
        let claude = dir.join("claude");
        let cwd = dir.join("work"); fs::create_dir_all(&cwd).unwrap();
        let transcripts = claude.join("projects").join(sessions_fs::encode(&cwd)); fs::create_dir_all(&transcripts).unwrap();
        fs::write(transcripts.join("kept-id.jsonl"), format!("{{\"cwd\":\"{}\",\"type\":\"user\",\"timestamp\":\"2026-10-30T00:00:00Z\",\"message\":{{\"content\":\"hello\"}}}}\n", cwd.display())).unwrap();
        let config = dir.join("rustam"); fs::create_dir_all(&config).unwrap();
        let reg_path = config.join("projects.json");
        let mut reg = registry::Registry::default();
        reg.session_names.insert("kept-id".into(), "Mine".into());
        reg.session_names.insert("gone-id".into(), "Its transcript is not on disk".into());
        registry::save(&reg_path, &reg).unwrap();
        let old: Vec<_> = ["RUSTAM_CLAUDE_DIR", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME"].iter().map(|k| (*k, std::env::var_os(k))).collect();
        std::env::set_var("RUSTAM_CLAUDE_DIR", &claude);
        std::env::set_var("XDG_CONFIG_HOME", &dir); std::env::set_var("XDG_DATA_HOME", dir.join("data")); std::env::set_var("XDG_CACHE_HOME", dir.join("cache"));
        // a scan that finds nothing (the transcript folders unreadable, here: not scanned at all) takes no name away
        let empty = Store::assemble(Scanned::of(vec![]));
        assert_eq!(empty.registry.session_names.len(), 2);
        for _ in 0..3 { assert_eq!(Store::load().registry.session_names.len(), 2); }
        assert_eq!(registry::load(&reg_path).session_names.len(), 2);
        // the hub deletes a named session: its name goes in the same call, the other stays
        let mut store = Store::load();
        let session = index::scan(&claude.join("projects"), &dir.join("cache/index.json")).0.into_iter().find(|s| s.id == "kept-id").expect("the transcript is scanned");
        let trashed = store.delete_session(&session, true).unwrap();
        assert!(trashed.join("kept-id.jsonl").exists());
        assert_eq!(store.session_name("kept-id"), None);
        assert_eq!(registry::load(&reg_path).session_names.keys().collect::<Vec<_>>(), ["gone-id"]);
        for (k, v) in old { match v { Some(v) => std::env::set_var(k, v), None => std::env::remove_var(k) } }
        let _ = fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod live {
    /// Not a check: how long the two halves of a store reload take on this machine's real data.
    #[test]
    #[ignore]
    fn live_reload_timing() {
        for _ in 0..3 {
            let t = std::time::Instant::now(); let scanned = super::Store::scan_transcripts(); let scan = t.elapsed();
            let n: usize = scanned.projects.iter().map(|p| p.sessions.len()).sum();
            let t = std::time::Instant::now(); let store = super::Store::assemble(scanned); let assemble = t.elapsed();
            println!("scan {scan:?} ({n} sessions) | assemble {assemble:?} ({} projects)", store.projects().len());
        }
    }
}
