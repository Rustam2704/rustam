//! Writing to the project registry: the right to write and thin calls to the old hub's store.
//!
//! The registry (pinned, archived, title, icon, summary, session names, pin order) belongs to the old hub's `store`
//! module. Until the old hub is replaced, rustam may write only to a copy of the settings folder, or when this process
//! owns the old hub's bus name. Every write goes through the store's own functions; no file format is made here.
use std::{
    ffi::CStr,
    fs, io,
    path::{Path, PathBuf},
};

use crate::{load::Paths, store};

/// Why the right to write was given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// The settings folder is not the real one but a copy.
    Copy,
    /// This process owns the old hub's name on the bus.
    Owner,
}

/// May this process write to the registry that lies in `paths.config`?
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Granted(Why),
    /// The phrase for the owner: why writing is off.
    Denied(&'static str),
}

const DENIED_REAL: &str = "The old hub owns the project registry: changes from this window are off until it replaces the hub.";
const DENIED_NO_HOME: &str = "Could not find the old hub's real settings folder: registry changes are off.";
const DENIED_ENV: &str = "This process's settings folder is not the one the right was granted for: registry changes are off.";

/// The real home folder: the one the password database names. The environment is not used: a run on a copy
/// replaces `XDG_CONFIG_HOME` (and `HOME`) on purpose.
pub fn real_home() -> Option<PathBuf> {
    // SAFETY: `getpwuid_r` fills `pwd` and `buf`; the home string is copied out before `buf` goes away.
    let home = unsafe {
        let mut pwd: libc::passwd = std::mem::zeroed();
        let mut buf = vec![0 as libc::c_char; 16 * 1024];
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        let code = libc::getpwuid_r(libc::getuid(), &mut pwd, buf.as_mut_ptr(), buf.len(), &mut found);
        if code != 0 || found.is_null() || pwd.pw_dir.is_null() {
            return None;
        }
        CStr::from_ptr(pwd.pw_dir).to_string_lossy().into_owned()
    };
    if home.is_empty() {
        return None;
    }
    Some(PathBuf::from(home))
}

/// The real settings folder of the old hub: `<home from passwd>/.config/claude-hub`.
pub fn real_config_dir() -> Option<PathBuf> {
    real_home().map(|home| home.join(".config").join("claude-hub"))
}

fn same_folder(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    norm(a) == norm(b)
}

/// The right to write to the registry in `paths.config`. The real folder needs `owns_hub_name`; any other folder is a
/// copy. Nothing is opened for writing here.
pub fn access(paths: &Paths, owns_hub_name: bool) -> Access {
    let Some(real) = real_config_dir() else { return Access::Denied(DENIED_NO_HOME) };
    if !same_folder(&paths.config, &real) {
        Access::Granted(Why::Copy)
    } else if owns_hub_name {
        Access::Granted(Why::Owner)
    } else {
        Access::Denied(DENIED_REAL)
    }
}

const DELETE_DENIED: &str = "Deleting is available after the old hub is replaced";

/// May this process move a conversation's transcript from Claude Code's folder to the hub's trash? Only when BOTH
/// folders are not the real ones: the settings folder is a copy (`Why::Copy`) AND `paths.claude`, after
/// `canonicalize`, is not the real `<home from passwd>/.claude`. A copy of the settings beside the real
/// `~/.claude` is denied, and so is the real settings folder, whoever owns the hub's name (`owns_hub_name`).
/// Nothing is opened for writing here.
pub fn delete_access(paths: &Paths, owns_hub_name: bool) -> Access {
    let Some(home) = real_home() else { return Access::Denied(DENIED_NO_HOME) };
    match access(paths, owns_hub_name) {
        Access::Granted(Why::Copy) if !same_folder(&paths.claude, &home.join(".claude")) => Access::Granted(Why::Copy),
        Access::Granted(_) | Access::Denied(_) => Access::Denied(DELETE_DENIED),
    }
}

/// A registry open for writing. Made only with a granted `Access`.
/// The whole rule of deleting a conversation, with every folder given: the settings and Claude's folder must be
/// copies (`delete_access`) and the hub's trash `trash` must not be the real one. Takes nothing from the process
/// environment, so it is checked without changing it.
fn delete_guard_for(paths: &Paths, owns_hub_name: bool, trash: &Path) -> io::Result<()> {
    if !matches!(delete_access(paths, owns_hub_name), Access::Granted(_)) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, DELETE_DENIED));
    }
    let real_trash = real_home().map(|home| home.join(".local").join("share").join("claude-hub").join("trash"));
    if real_trash.is_none_or(|real| same_folder(trash, &real)) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, DELETE_DENIED));
    }
    Ok(())
}

/// The whole rule of deleting a project, with every folder given: the right to delete a conversation
/// (`delete_guard_for`), and the home folder of the process (`home`, where the store lets a project folder lie) must not
/// be the real home: the project's folder goes to the system Trash, and a copy of the settings may still list the
/// owner's real folders. Takes nothing from the process environment.
fn project_delete_guard_for(paths: &Paths, owns_hub_name: bool, trash: &Path, home: Option<&Path>) -> io::Result<()> {
    delete_guard_for(paths, owns_hub_name, trash)?;
    match (home, real_home()) {
        (Some(home), Some(real)) if !same_folder(home, &real) => Ok(()),
        _ => Err(io::Error::new(io::ErrorKind::PermissionDenied, DELETE_DENIED)),
    }
}

const MOVE_DENIED: &str = "Moving is available after the old hub is replaced";

/// The whole rule of moving a conversation to another project: the right to delete (`delete_guard_for`), because the
/// move leaves a copy in the hub's trash and changes Claude Code's folder; refused with its own phrase.
fn move_guard_for(paths: &Paths, owns_hub_name: bool, trash: &Path) -> io::Result<()> {
    delete_guard_for(paths, owns_hub_name, trash).map_err(|_| io::Error::new(io::ErrorKind::PermissionDenied, MOVE_DENIED))
}

const EMPTY_DENIED: &str = "Emptying is available after the old hub is replaced";

/// The whole rule of emptying the hub's trash, with the folder given: it must not be the real one,
/// `<home from passwd>/.local/share/claude-hub/trash` after `canonicalize` (so a run on a copy of the data folder is
/// allowed, a run on the real data folder is not, whoever owns the hub's name). Takes nothing from the process
/// environment, so it is checked without changing it. Nothing is opened for writing here.
fn empty_guard_for(trash: &Path) -> io::Result<()> {
    let real_trash = real_home().map(|home| home.join(".local").join("share").join("claude-hub").join("trash"));
    if real_trash.is_none_or(|real| same_folder(trash, &real)) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, EMPTY_DENIED));
    }
    Ok(())
}

/// May this process empty the trash that lies in `trash_root`? Only when it is not the real hub trash.
/// Nothing is opened for writing here.
pub fn empty_trash_access(trash_root: &Path) -> Access {
    match empty_guard_for(trash_root) {
        Ok(()) => Access::Granted(Why::Copy),
        Err(_) => Access::Denied(EMPTY_DENIED),
    }
}

/// Run `empty` only when `empty_guard_for(trash)` allows it; a refusal touches nothing.
fn empty_trash_guarded(trash: &Path, empty: impl FnOnce() -> io::Result<store::sessions_fs::TrashUsage>) -> io::Result<store::sessions_fs::TrashUsage> {
    empty_guard_for(trash)?;
    empty()
}

/// Empty the hub's trash for good. The right is checked again here, at the call, for the very folder the store
/// empties (`trash_root`, from the environment by the store), before anything is touched.
pub fn empty_trash() -> io::Result<store::sessions_fs::TrashUsage> {
    empty_trash_guarded(&store::sessions_fs::trash_root(), store::sessions_fs::empty_trash)
}

/// One settings file as the store last saw it: which file (device and inode: an atomic save is a new inode), its
/// length and its times. `None`: the file was not there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp { dev: u64, ino: u64, len: u64, mtime: (i64, i64), ctime: (i64, i64) }
fn stamp_of(path: &Path) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::metadata(path).ok()?;
    Some(Stamp { dev: m.dev(), ino: m.ino(), len: m.len(), mtime: (m.mtime(), m.mtime_nsec()), ctime: (m.ctime(), m.ctime_nsec()) })
}
/// The files of the settings folder the store is made from: the registry (`projects.json`) and `config.toml`.
fn settings_stamps(config: &Path) -> [Option<Stamp>; 2] { [stamp_of(&config.join("projects.json")), stamp_of(&config.join("config.toml"))] }
/// The writers' lock of the settings folder: `flock` on the folder itself (no file is made for it), held until the
/// descriptor is dropped. Every rustam process that writes the registry takes it around its write; a process that dies
/// lets it go with its descriptors.
fn settings_lock(config: &Path) -> io::Result<std::os::fd::OwnedFd> {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    let folder: std::os::fd::OwnedFd = fs::OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC).open(config)?.into();
    loop {
        // SAFETY: `folder` is an open descriptor owned here.
        if unsafe { libc::flock(folder.as_raw_fd(), libc::LOCK_EX) } == 0 { return Ok(folder); }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted { return Err(error); }
    }
}

pub struct Registry {
    store: store::Store,
    /// The folders the registry was opened for, kept for the deletion's own check.
    paths: Paths,
    owns_hub_name: bool,
    /// The settings files as the store read them or as its own last write left them. The store writes the WHOLE
    /// registry from its copy in memory, so a copy older than the file would erase what another writer (a second
    /// window, the old hub on a copy) put there: every call first compares the files with this and reads the store
    /// again when they differ.
    read: [Option<Stamp>; 2],
}

impl Registry {
    /// The store as the files are now: read again when somebody else changed them since this registry last read or
    /// wrote them. Asked at every call, not on a timer: a stat per call, a new load only after a change of another
    /// writer.
    fn current(&mut self) {
        if settings_stamps(&self.paths.config) != self.read { self.reload(); }
    }
    /// Read the store again: the whole transcript scan (`Store::load`). Heavy: the window calls it on a worker
    /// (`ui/registry.rs`), when `behind` says the copy is older than the files or than the window's list.
    pub fn reload(&mut self) {
        self.store = store::Store::load();
        self.read = settings_stamps(&self.paths.config);
    }
    /// The copy is older than what it is about to be asked of: another writer changed the settings files since this
    /// copy read or wrote them, or `listed` (the projects of the window's own load, with their conversations) holds a
    /// project or a conversation the copy does not list. Two stats and a walk of the lists; nothing is read or written.
    /// When it says no, the calls of this registry find the files and the list as they are without reading the store
    /// again on their own (`current`, `write_project`).
    pub fn behind(&self, listed: &[store::Project]) -> bool {
        if settings_stamps(&self.paths.config) != self.read { return true; }
        let projects: std::collections::HashSet<&Path> = self.store.projects().iter().map(|p| p.path.as_path()).collect();
        let sessions: std::collections::HashSet<&str> = self.store.projects().iter().flat_map(|p| p.sessions.iter().map(|s| s.id.as_str())).collect();
        listed.iter().any(|p| !projects.contains(p.path.as_path()) || p.sessions.iter().any(|s| !sessions.contains(s.id.as_str())))
    }
    /// A call of the store on the current copy; what the call wrote is the copy's from now on. The comparison, the call
    /// and the new stamps are one step for every writer of this folder (`settings_lock`): a write of another window
    /// cannot fall between them, so neither is lost and the stamps are those of this call's own write.
    fn write<T>(&mut self, call: impl FnOnce(&mut store::Store) -> io::Result<T>) -> io::Result<T> {
        let _lock = settings_lock(&self.paths.config)?;
        self.current();
        let result = call(&mut self.store);
        self.read = settings_stamps(&self.paths.config);
        result
    }
    /// The copy lists `project` (found as the store finds it: by the canonical path).
    fn knows(&self, project: &Path) -> bool {
        let path = fs::canonicalize(project).unwrap_or_else(|_| project.to_path_buf());
        self.store.projects().iter().any(|p| p.path == path)
    }
    /// `write` of a call about `project`. A project is also made by what changes no settings file — a new conversation
    /// in a new folder, a new folder under a root — so `current` cannot see it; the copy not finding the project is the
    /// event that tells the copy is older than the folders: the store is read again, once, and the call goes to it.
    fn write_project<T>(&mut self, project: &Path, call: impl FnOnce(&mut store::Store) -> io::Result<T>) -> io::Result<T> {
        self.current();
        if !self.knows(project) { self.reload(); }
        self.write(call)
    }
    /// `Store::load` takes its folders from the process environment (`dirs::config_dir`, `dirs::cache_dir`,
    /// `CLAUDE_HUB_CLAUDE_DIR`), not from an argument; they must be the folders of `paths`. The environment is not
    /// changed here. Loading writes in the config folder (`config.toml` when missing, `projects.json` when missing,
    /// `PROJECTS.md`, a renamed corrupt file) and in the cache folder (`index.json`): harmless on a copy, and on the
    /// real folder done by the owner of the hub.
    pub fn open(paths: &Paths, access: &Access) -> Result<Registry, String> {
        match access {
            Access::Denied(phrase) => return Err((*phrase).to_owned()),
            Access::Granted(_) => {}
        }
        let seen = Paths::from_env();
        if !same_folder(&seen.config, &paths.config) || !same_folder(&seen.cache, &paths.cache) || !same_folder(&seen.claude, &paths.claude) {
            return Err(DENIED_ENV.to_owned());
        }
        let store = store::Store::load();
        // Taken after the load: a missing `projects.json` or `config.toml` is written by it.
        let read = settings_stamps(&paths.config);
        Ok(Registry { store, paths: paths.clone(), owns_hub_name: matches!(access, Access::Granted(Why::Owner)), read })
    }

    /// The right to delete is checked again at the call, before anything is looked up or touched. The trash folder
    /// (taken from the environment by the store) must not be the real one either.
    fn delete_guard(&self) -> io::Result<()> {
        delete_guard_for(&self.paths, self.owns_hub_name, &store::sessions_fs::trash_root())
    }
    /// Move the transcript of the conversation `session` (Claude Code's id) to the hub's trash and drop its name.
    /// `closed`: the hub itself just closed the session. `bg`: the background jobs alive now, as the window knows them
    /// (the store loaded here has no list of its own): the store refuses a conversation one of them holds. Refused, with
    /// nothing touched, unless `delete_access` grants it for the folders this registry was opened for.
    pub fn delete_session(&mut self, session: &str, closed: bool, bg: &[store::BgSession]) -> io::Result<PathBuf> {
        self.delete_guard()?;
        // A conversation the copy does not list may be newer than the copy (see `write_project`).
        self.current();
        if !self.store.projects().iter().any(|p| p.sessions.iter().any(|s| s.id == session)) { self.reload(); }
        self.write(|store| {
            store.bg = bg.to_vec();
            let found = store.projects().iter().flat_map(|p| p.sessions.iter()).find(|s| s.id == session).cloned();
            let Some(found) = found else { return Err(io::Error::new(io::ErrorKind::NotFound, "the conversation is not in the list")) };
            store.delete_session(&found, closed)
        })
    }
    /// Why the project `project` may not be deleted now (the store's `project_delete_blocker`: home, roots, standard
    /// and temporary folders, a running claude or background agent, other projects inside), or `None`. `bg`: the
    /// background jobs alive now, as the window knows them.
    pub fn project_delete_blocker(&mut self, project: &Path, bg: &[store::BgSession]) -> Option<String> {
        self.current();
        if !self.knows(project) { self.reload(); }
        self.store.bg = bg.to_vec();
        self.store.project_delete_blocker(project)
    }
    /// Delete the project `project` by the store's own `delete_project`: every conversation is checked first, the
    /// folder goes to the system Trash (`trash::trash`, recoverable), the conversations to the hub's trash, and the
    /// project leaves the registry. A delete that stops at a conversation leaves the project with what is left; the same
    /// call again finishes it. The number of conversations moved. The right is checked again here, before anything is
    /// looked up or touched: the right to delete, and a home folder that is not the real one.
    pub fn delete_project(&mut self, project: &Path, bg: &[store::BgSession]) -> io::Result<usize> {
        project_delete_guard_for(&self.paths, self.owns_hub_name, &store::sessions_fs::trash_root(), dirs::home_dir().as_deref())?;
        self.current();
        if !self.knows(project) { self.reload(); }
        self.write(|store| {
            store.bg = bg.to_vec();
            store.delete_project(project, |folder| crate::trash::trash(folder).map(|_| ())
                .map_err(|e| io::Error::other(format!("Could not move {} to the Trash: {e}", folder.display()))))
        })
    }
    /// Move the conversation `session` (Claude Code's id) to the project folder `target`: the store's own
    /// `move_to_with_bg` (a copy goes to the hub's trash first; the lines whose `cwd` is the old project get the new one;
    /// the conversation's folder goes along). `bg_ids`: the conversations background agents hold now, as the window
    /// knows them (the store loaded here has no list of its own). Refused by the store with its texts: the same project
    /// ("Choose another project"), a conversation that runs or that a background agent holds ("Close the session
    /// first"). The right is the right to delete, checked again here before anything is looked up or touched.
    pub fn move_session(&mut self, session: &str, target: &Path, bg_ids: &[String]) -> io::Result<PathBuf> {
        move_guard_for(&self.paths, self.owns_hub_name, &store::sessions_fs::trash_root())?;
        self.current();
        if !self.store.projects().iter().any(|p| p.sessions.iter().any(|s| s.id == session)) { self.reload(); }
        let found = self.store.projects().iter().flat_map(|p| p.sessions.iter()).find(|s| s.id == session).cloned();
        let Some(found) = found else { return Err(io::Error::new(io::ErrorKind::NotFound, "the conversation is not in the list")) };
        let moved = store::sessions_fs::move_to_with_bg(&found, target, bg_ids);
        // The copy lists the conversations by their folders: after a move (a half-done one too) it is read again, so
        // the next call finds the conversation where it is now.
        self.reload();
        moved
    }

    pub fn set_pinned(&mut self, project: &Path, value: bool) -> io::Result<()> {
        self.write_project(project, |store| store.set_pinned(project, value))
    }
    pub fn move_pinned(&mut self, project: &Path, to_index: usize) -> io::Result<()> {
        self.write_project(project, |store| store.move_pinned(project, to_index))
    }
    pub fn set_archived(&mut self, project: &Path, value: bool) -> io::Result<()> {
        self.write_project(project, |store| store.set_archived(project, value))
    }
    pub fn set_title(&mut self, project: &Path, value: Option<String>) -> io::Result<()> {
        self.write_project(project, |store| store.set_title(project, value))
    }
    pub fn set_icon(&mut self, project: &Path, icon: Option<String>) -> io::Result<()> {
        self.write_project(project, |store| store.set_project_icon(project, icon))
    }
    pub fn set_summary(&mut self, project: &Path, value: String) -> io::Result<()> {
        self.write_project(project, |store| store.set_summary(project, value))
    }
    /// A summary Claude generated, while the summary field shows `shown`: the store's rule (text the owner typed is
    /// never replaced, the generated text goes in front of it). True when it went in front of the owner's text.
    pub fn apply_generated_summary(&mut self, project: &Path, shown: &str, generated: &str) -> io::Result<bool> {
        self.write_project(project, |store| store.apply_generated_summary(project, shown, generated))
    }
    /// A summary Claude generated for the batch of "Generate missing summaries": the store's `set_claude_summary`, as
    /// the old hub's batch writes it (the text replaces the summary, its source is "claude").
    pub fn set_claude_summary(&mut self, project: &Path, value: String) -> io::Result<()> {
        self.write_project(project, |store| store.set_claude_summary(project, value))
    }
    /// The projects with no summary of their own (empty, or the seed), by the store's rule, as the files are now.
    pub fn missing_summaries(&mut self) -> Vec<PathBuf> {
        self.current();
        self.store.missing_summaries()
    }
    pub fn register_project(&mut self, project: &Path) -> io::Result<()> {
        self.write(|store| store.register_project(project))
    }
    /// Why a folder at this path could not be a project (`None`: it can): asked before the folder is created, of the
    /// store as the files are now.
    pub fn registration_blocker(&mut self, project: &Path) -> Option<String> {
        self.current();
        self.store.registration_blocker(project)
    }
    pub fn touch_opened(&mut self, project: &Path) -> io::Result<()> {
        self.write_project(project, |store| store.touch_opened(project))
    }
    pub fn set_session_name(&mut self, id: &str, name: String) -> io::Result<()> {
        self.write(|store| store.set_session_name(id, name))
    }
    pub fn record_started_name(&mut self, cwd: &Path, name: &str) -> io::Result<()> {
        self.write(|store| store.record_started_name(cwd, name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The window sends the open registry to a worker to read it again and gets it back (`ui/registry.rs`).
    #[test]
    fn the_registry_can_go_to_a_worker() {
        fn send<T: Send + 'static>() {}
        send::<Registry>();
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rustam-t39-{}-{name}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }
    fn real_paths() -> Paths {
        let home = real_home().expect("a home folder");
        Paths { config: home.join(".config").join("claude-hub"), cache: home.join(".cache").join("claude-hub"), claude: home.join(".claude") }
    }

    #[test]
    fn delete_access_needs_both_folders_to_be_copies() {
        let real = real_paths();
        let copy = temp("access");
        let copies = Paths { config: copy.join("config"), cache: copy.join("cache"), claude: copy.join("claude") };
        // Both real: no, whoever owns the hub's name.
        assert!(matches!(delete_access(&real, false), Access::Denied(_)));
        assert!(matches!(delete_access(&real, true), Access::Denied(_)));
        // A copy of the settings beside the real `~/.claude`: no.
        let mixed = Paths { claude: real.claude.clone(), ..copies.clone() };
        assert_eq!(delete_access(&mixed, false), Access::Denied(DELETE_DENIED));
        // The real settings beside a copy of the Claude folder: no.
        let other = Paths { config: real.config.clone(), ..copies.clone() };
        assert!(matches!(delete_access(&other, false), Access::Denied(_)));
        // The real `~/.claude` under another spelling (a link to it) is still the real one.
        let link = copy.join("claude-link");
        let _ = std::os::unix::fs::symlink(&real.claude, &link);
        let linked = Paths { claude: link.clone(), ..copies.clone() };
        if link.exists() { assert!(matches!(delete_access(&linked, false), Access::Denied(_))); }
        // Both copies: yes.
        assert_eq!(delete_access(&copies, false), Access::Granted(Why::Copy));
    }

    /// The guard is the first line of `Registry::delete_session`. It is checked here with every folder given, and the
    /// process environment is left alone: the old hub's own store tests run in this same test binary and read it
    /// (a version of this test that set the environment made them fail now and then, 18.11).
    #[test]
    fn the_delete_guard_refuses_real_folders_and_the_real_trash() {
        let root = temp("delete");
        let real = real_paths();
        let home = real_home().expect("a home folder");
        let real_trash = home.join(".local").join("share").join("claude-hub").join("trash");
        let copy_trash = root.join("data/claude-hub/trash");
        let copies = Paths { config: root.join("config/claude-hub"), cache: root.join("cache/claude-hub"), claude: root.join("claude") };
        let refused = [
            delete_guard_for(&real, false, &copy_trash),
            delete_guard_for(&real, true, &copy_trash),
            delete_guard_for(&Paths { claude: real.claude.clone(), ..copies.clone() }, false, &copy_trash),
            delete_guard_for(&Paths { config: real.config.clone(), ..copies.clone() }, false, &copy_trash),
            delete_guard_for(&copies, false, &real_trash),
        ];
        for result in refused {
            let error = result.expect_err("a refused delete is an error");
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(error.to_string(), DELETE_DENIED);
        }
        assert!(delete_guard_for(&copies, false, &copy_trash).is_ok(), "copies of all three: allowed");
        assert!(!copy_trash.exists(), "the guard makes no trash");
    }

    /// The first line of `Registry::delete_project`: the right to delete, and a home folder that is a copy.
    #[test]
    fn the_project_delete_guard_also_needs_a_home_that_is_not_the_real_one() {
        let root = temp("project");
        let real = real_paths();
        let home = real_home().expect("a home folder");
        let copy_trash = root.join("data/claude-hub/trash");
        let copies = Paths { config: root.join("config/claude-hub"), cache: root.join("cache/claude-hub"), claude: root.join("claude") };
        for result in [
            project_delete_guard_for(&copies, false, &copy_trash, Some(&home)),
            project_delete_guard_for(&copies, false, &copy_trash, Some(&home.join("."))),
            project_delete_guard_for(&copies, false, &copy_trash, None),
            project_delete_guard_for(&real, true, &copy_trash, Some(&root)),
        ] {
            let error = result.expect_err("refused");
            assert_eq!((error.kind(), error.to_string().as_str()), (io::ErrorKind::PermissionDenied, DELETE_DENIED));
        }
        assert!(project_delete_guard_for(&copies, false, &copy_trash, Some(&root)).is_ok(), "copies and a copied home: allowed");
    }

    /// The first line of `Registry::move_session`: the right to delete, with the move's own phrase.
    #[test]
    fn the_move_guard_is_the_delete_right_with_its_own_phrase() {
        let root = temp("move");
        let real = real_paths();
        let home = real_home().expect("a home folder");
        let real_trash = home.join(".local").join("share").join("claude-hub").join("trash");
        let copy_trash = root.join("data/claude-hub/trash");
        let copies = Paths { config: root.join("config/claude-hub"), cache: root.join("cache/claude-hub"), claude: root.join("claude") };
        for result in [
            move_guard_for(&real, true, &copy_trash),
            move_guard_for(&Paths { claude: real.claude.clone(), ..copies.clone() }, false, &copy_trash),
            move_guard_for(&copies, false, &real_trash),
        ] {
            let error = result.expect_err("refused");
            assert_eq!((error.kind(), error.to_string().as_str()), (io::ErrorKind::PermissionDenied, MOVE_DENIED));
        }
        assert!(move_guard_for(&copies, false, &copy_trash).is_ok());
    }

    #[test]
    fn emptying_the_trash_is_refused_for_the_real_one_and_allowed_for_a_copy() {
        let root = temp("empty");
        let home = real_home().expect("a home folder");
        let real_trash = home.join(".local").join("share").join("claude-hub").join("trash");
        let copy_trash = root.join("data/claude-hub/trash");
        assert_eq!(empty_trash_access(&real_trash), Access::Denied(EMPTY_DENIED));
        assert!(matches!(empty_trash_access(&copy_trash), Access::Granted(_)));
        // The real trash under another spelling (with `..`) is still the real one.
        let spelled = real_trash.join("..").join("trash");
        if real_trash.exists() { assert_eq!(empty_trash_access(&spelled), Access::Denied(EMPTY_DENIED)); }
        // A refused call returns the error and does not run the emptying; a file of the copy stays.
        let kept = root.join("kept.txt");
        fs::write(&kept, "x").unwrap();
        let ran = std::cell::Cell::new(false);
        let error = empty_trash_guarded(&real_trash, || { ran.set(true); let _ = fs::remove_file(&kept); Ok(store::sessions_fs::TrashUsage::default()) }).expect_err("refused");
        assert_eq!((error.kind(), error.to_string().as_str()), (io::ErrorKind::PermissionDenied, EMPTY_DENIED));
        assert!(!ran.get() && kept.exists(), "a refusal touches nothing");
        // Allowed: the emptying runs and its answer comes back.
        let done = empty_trash_guarded(&copy_trash, || { ran.set(true); Ok(store::sessions_fs::TrashUsage { entries: 2, bytes: 5 }) }).unwrap();
        assert!(ran.get() && done.entries == 2 && done.bytes == 5);
    }
}
