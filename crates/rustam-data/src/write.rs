//! Writing to the project registry: the right to write and thin calls to the store.
//!
//! The registry (pinned, archived, title, icon, summary, session names, pin order) is kept by the `store` module. The
//! real folders of rustam (settings, `~/.claude`, the trash, the home folder) belong to the main window: the process
//! started without `--instance`, which holds `dev.rustam.Hub` on the bus (a second one hands its commands over and
//! exits before its window). A window with `--instance NAME` is a test window and writes nothing of the real folders.
//! Any window may write a set of folders that are all copies. A set that mixes real folders and copies is refused to
//! everyone. Every write goes through the store's own functions; no file format is made here.
use std::{
    ffi::CStr,
    fs, io,
    path::{Path, PathBuf},
};

use crate::{load::{Paths, Places}, store};

/// Why the right to write was given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// Every folder of the action is a copy, not a real one.
    Copy,
    /// Every folder of the action is a real one, and this process is the main window.
    Owner,
}

/// May this process write to the registry that lies in `paths.config`?
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Granted(Why),
    /// The phrase for the owner: why writing is off.
    Denied(&'static str),
}

/// The refusal of every right to a test window on the real folders.
pub const TEST_WINDOW: &str = "This is a test window (--instance): the main rustam window owns the project list.";
const DENIED_NO_HOME: &str = "Could not find the home folder: changes to the project list are off.";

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

/// The real folders of rustam, from the home folder the password database names (`real_home`).
struct Real { config: PathBuf, claude: PathBuf, trash: PathBuf, home: PathBuf }
fn real_folders() -> Option<Real> {
    let home = real_home()?;
    Some(Real {
        config: home.join(".config").join("rustam"),
        claude: home.join(".claude"),
        trash: home.join(".local").join("share").join("rustam").join("trash"),
        home,
    })
}

/// The real settings folder of rustam: `<home from passwd>/.config/rustam`.
pub fn real_config_dir() -> Option<PathBuf> {
    real_folders().map(|real| real.config)
}

fn same_folder(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    norm(a) == norm(b)
}

/// The one rule of every right: `folders` are the folders an action touches, each beside the real one it stands for
/// (compared after `canonicalize`, so a link or a `..` to a real folder is the real folder). All real: the main window's
/// (`Why::Owner`), a test window is refused with `TEST_WINDOW`. All copies: any window's (`Why::Copy`). A mix of real
/// folders and copies: refused with `mixed`, whoever asks. Nothing is opened here.
fn rule(main_window: bool, folders: &[(&Path, &Path)], mixed: &'static str) -> Result<Why, &'static str> {
    let real = folders.iter().filter(|(given, real)| same_folder(given, real)).count();
    if real == folders.len() {
        if main_window { Ok(Why::Owner) } else { Err(TEST_WINDOW) }
    } else if real == 0 {
        Ok(Why::Copy)
    } else {
        Err(mixed)
    }
}

/// A refusal of the rule as the error of a call.
fn refused(phrase: &'static str) -> io::Error { io::Error::new(io::ErrorKind::PermissionDenied, phrase) }

/// The right to write to the registry in `paths.config`: the real folder is the main window's (`main_window`), a test
/// window is refused; any other folder is a copy. Nothing is opened for writing here.
pub fn access(paths: &Paths, main_window: bool) -> Access {
    let Some(real) = real_folders() else { return Access::Denied(DENIED_NO_HOME) };
    match rule(main_window, &[(&*paths.config, &*real.config)], TEST_WINDOW) {
        Ok(why) => Access::Granted(why),
        Err(phrase) => Access::Denied(phrase),
    }
}

const DELETE_MIXED: &str = "Deleting is off: this window's folders mix the real ones and copies";

/// May this process move a conversation's transcript from Claude Code's folder to the hub's trash? By `rule` over the
/// settings folder and `paths.claude` (the real `<home from passwd>/.claude`): both real in the main window, or both
/// copies. The trash is checked at the call (`delete_guard_for`). Nothing is opened for writing here.
pub fn delete_access(paths: &Paths, main_window: bool) -> Access {
    let Some(real) = real_folders() else { return Access::Denied(DENIED_NO_HOME) };
    match rule(main_window, &[(&*paths.config, &*real.config), (&*paths.claude, &*real.claude)], DELETE_MIXED) {
        Ok(why) => Access::Granted(why),
        Err(phrase) => Access::Denied(phrase),
    }
}

/// `rule` over the folders a deletion, a move or an emptying touches: the settings, Claude's folder and the hub's
/// trash `trash`.
fn trash_rule(paths: &Paths, main_window: bool, trash: &Path, mixed: &'static str) -> Result<Why, &'static str> {
    let Some(real) = real_folders() else { return Err(DENIED_NO_HOME) };
    rule(main_window, &[(&*paths.config, &*real.config), (&*paths.claude, &*real.claude), (trash, &*real.trash)], mixed)
}

/// The whole rule of deleting a conversation, with every folder given: the settings, Claude's folder and the hub's
/// trash `trash` all real in the main window, or all copies. Takes nothing from the process environment, so it is
/// checked without changing it.
fn delete_guard_for(paths: &Paths, main_window: bool, trash: &Path) -> io::Result<()> {
    trash_rule(paths, main_window, trash, DELETE_MIXED).map(|_| ()).map_err(refused)
}

/// The whole rule of deleting a project, with every folder given: the folders of deleting a conversation and the home
/// folder of the process (`home`, where the store lets a project folder lie; the project's folder goes to the system
/// Trash), all real in the main window, or all copies (a copy of the settings may still list the owner's real folders,
/// so a copy of the settings with the real home is refused). Takes nothing from the process environment.
fn project_delete_guard_for(paths: &Paths, main_window: bool, trash: &Path, home: Option<&Path>) -> io::Result<()> {
    let (Some(real), Some(home)) = (real_folders(), home) else { return Err(refused(DENIED_NO_HOME)) };
    let folders = [(&*paths.config, &*real.config), (&*paths.claude, &*real.claude), (trash, &*real.trash), (home, &*real.home)];
    rule(main_window, &folders, DELETE_MIXED).map(|_| ()).map_err(refused)
}

const MOVE_MIXED: &str = "Moving is off: this window's folders mix the real ones and copies";

/// The whole rule of moving a conversation to another project: the folders of deleting one (`delete_guard_for`),
/// because the move leaves a copy in the hub's trash and changes Claude Code's folder; a mix is refused with its own
/// phrase.
fn move_guard_for(paths: &Paths, main_window: bool, trash: &Path) -> io::Result<()> {
    trash_rule(paths, main_window, trash, MOVE_MIXED).map(|_| ()).map_err(refused)
}

const EMPTY_MIXED: &str = "Emptying is off: this window's folders mix the real ones and copies";

/// The whole rule of emptying the hub's trash, with every folder given: the settings, Claude's folder and the trash
/// all real in the main window, or all copies. Takes nothing from the process environment, so it is checked without
/// changing it. Nothing is opened for writing here.
fn empty_guard_for(paths: &Paths, main_window: bool, trash: &Path) -> io::Result<()> {
    trash_rule(paths, main_window, trash, EMPTY_MIXED).map(|_| ()).map_err(refused)
}

/// May this process empty the trash that lies in `trash_root`, beside the folders of `paths`? The rule of
/// `empty_guard_for`. Nothing is opened for writing here.
pub fn empty_trash_access(paths: &Paths, main_window: bool, trash_root: &Path) -> Access {
    match trash_rule(paths, main_window, trash_root, EMPTY_MIXED) {
        Ok(why) => Access::Granted(why),
        Err(phrase) => Access::Denied(phrase),
    }
}

/// Run `empty` only when `empty_guard_for` allows it; a refusal touches nothing.
fn empty_trash_guarded(paths: &Paths, main_window: bool, trash: &Path, empty: impl FnOnce() -> io::Result<store::sessions_fs::TrashUsage>) -> io::Result<store::sessions_fs::TrashUsage> {
    empty_guard_for(paths, main_window, trash)?;
    empty()
}

/// Empty the hub's trash for good: remove the entries it held when the call began. The list is taken whole under the
/// settings folder's writers' lock (a deletion or a move cannot be half-way into the trash then); each listed entry is
/// removed under that lock again, one at a time, so a deletion in the window waits for one entry, not for the whole
/// emptying. An entry made after the list (a deletion of the owner's right after "Empty…") is not in it and stays: its
/// original is deleted on the strength of that copy. `released` runs each time the lock is free: after the list and
/// after each removal (a test makes its entry there).
fn empty_trash_listed(config: &Path, trash: &Path, mut released: impl FnMut()) -> io::Result<store::sessions_fs::TrashUsage> {
    let listed = {
        // No settings folder yet: no window has written anything of rustam here, so there is no trash to empty (every
        // writer takes this very lock and would be refused the same way).
        let _lock = match settings_lock(config) {
            Ok(lock) => lock,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(store::sessions_fs::TrashUsage::default()),
            Err(error) => return Err(error),
        };
        store::sessions_fs::trash_snapshot(trash)?
    };
    released();
    let mut removed = store::sessions_fs::TrashUsage::default();
    for entry in listed {
        {
            let _lock = settings_lock(config)?;
            let one = store::sessions_fs::remove_entry(&entry)?;
            removed.entries += one.entries;
            removed.bytes += one.bytes;
        }
        released();
    }
    Ok(removed)
}

/// Empty the hub's trash for good (`empty_trash_listed`). The right is checked again here, at the call, for the very
/// folder the store empties (`trash_root`, from `places`) beside the window's folders, before anything is touched.
pub fn empty_trash(places: &Places, main_window: bool) -> io::Result<store::sessions_fs::TrashUsage> {
    let trash = store::sessions_fs::trash_root(places);
    empty_trash_guarded(&places.paths, main_window, &trash, || empty_trash_listed(&places.paths.config, &trash, || {}))
}

/// Restore a kept transcript under this window's Claude projects folder, with the same access rule as emptying.
pub fn restore_from_trash(places: &Places, main_window: bool, entry: &crate::restore::TrashEntry) -> io::Result<crate::restore::Restored> {
    let trash = store::sessions_fs::trash_root(places);
    empty_guard_for(&places.paths, main_window, &trash)?;
    if entry.folder.parent() != Some(trash.as_path()) { return Err(io::Error::other("The trash entry is outside this window's trash folder")); }
    crate::restore::restore_in(entry, &places.paths.claude.join("projects"))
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
pub(crate) fn settings_lock(config: &Path) -> io::Result<std::os::fd::OwnedFd> {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    let folder: std::os::fd::OwnedFd = fs::OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC).open(config)?.into();
    loop {
        // SAFETY: `folder` is an open descriptor owned here.
        if unsafe { libc::flock(folder.as_raw_fd(), libc::LOCK_EX) } == 0 { return Ok(folder); }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted { return Err(error); }
    }
}

/// What `Registry::set_aside_unreadable` did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Aside {
    /// The registry file did not parse; it now lies at this path (`projects.json.bad-<unix-seconds>`, beside it) and
    /// there is no registry file: the next reading starts with an empty registry, as on a first start.
    Moved(PathBuf),
    /// The registry file parses, or is not there: nothing was done.
    NothingToDo,
}

/// The name of the set-aside file: the way `rustam-state` names a state file it keeps (`<name>.bad-<unix-seconds>`).
fn bad_name(file: &Path, tail: &str) -> PathBuf {
    let mut name = file.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".bad-{tail}"));
    file.with_file_name(name)
}

/// `Registry::set_aside_unreadable` for the settings folder `config`, with the right to write given as `access`. The
/// file is linked to its new name (which fails when the name is taken, so an older set-aside file is never replaced; a
/// taken name makes the next one `.bad-<seconds>-<n>`) and then unlinked from the old one; the folder is synced.
fn set_aside_in(config: &Path, access: Access, secs: u64) -> io::Result<Aside> {
    if let Access::Denied(phrase) = access { return Err(refused(phrase)); }
    let _lock = settings_lock(config)?;
    let file = config.join("projects.json");
    if store::registry::load(&file).load_error.is_none() { return Ok(Aside::NothingToDo); }
    let mut bad = bad_name(&file, &secs.to_string());
    for n in 1.. {
        match fs::hard_link(&file, &bad) {
            Ok(()) => break,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => bad = bad_name(&file, &format!("{secs}-{n}")),
            Err(e) => return Err(e),
        }
    }
    fs::remove_file(&file)?;
    crate::trash::sync_dir(config)?;
    Ok(Aside::Moved(bad))
}

pub struct Registry {
    store: store::Store,
    /// The folders the registry was opened for, kept for the deletion's own check.
    places: Places,
    /// The registry was opened as the main window's (`Why::Owner`): the rule of deleting is asked with it.
    main_window: bool,
    /// The settings files as the store read them or as its own last write left them. The store writes the WHOLE
    /// registry from its copy in memory, so a copy older than the file would erase what another writer (a second
    /// window on a copy) put there: every call first compares the files with this and reads the store
    /// again when they differ.
    read: [Option<Stamp>; 2],
}

impl Registry {
    /// The store as the files are now: read again when somebody else changed them since this registry last read or
    /// wrote them. Asked at every call, not on a timer: a stat per call, a new load only after a change of another
    /// writer.
    fn current(&mut self) {
        if settings_stamps(&self.places.paths.config) != self.read { self.reload(); }
    }
    /// Read the store again: the whole transcript scan (`Store::load`). Heavy: the window calls it on a worker
    /// (`ui/registry.rs`), when `behind` says the copy is older than the files or than the window's list.
    pub fn reload(&mut self) { self.reload_with(store::Store::load) }
    /// `reload` with the reading as a parameter. The stamps are taken BEFORE the files are read: the read takes
    /// seconds (every transcript), and a write of another window that falls into it must show as a difference at the
    /// next call — stamps taken after it would call a copy read before that write current, and the next write of this
    /// registry would put the old registry over the other window's change.
    fn reload_with(&mut self, load: impl FnOnce(&Places) -> store::Store) {
        let read = settings_stamps(&self.places.paths.config);
        self.store = load(&self.places);
        self.read = read;
        self.date_names();
    }
    /// The names of an older registry take their time once (`Store::date_untimed_names`), written as every write of the
    /// registry is: under the lock, and only on a copy as new as the files. When another writer changed them since the
    /// copy was read, nothing is written now: the next call reads the store again (`current`) and dates that copy.
    fn date_names(&mut self) {
        let config = self.places.paths.config.clone();
        let Ok(_lock) = settings_lock(&config) else { return };
        if settings_stamps(&config) != self.read { return; }
        self.store.date_untimed_names();
        self.read = settings_stamps(&config);
    }
    /// The copy is older than what it is about to be asked of: another writer changed the settings files since this
    /// copy read or wrote them, or `listed` (the projects of the window's own load, with their conversations) holds a
    /// project or a conversation the copy does not list. Two stats and a walk of the lists; nothing is read or written.
    /// When it says no, the calls of this registry find the files and the list as they are without reading the store
    /// again on their own (`current`, `write_project`).
    pub fn behind(&self, listed: &[store::Project]) -> bool {
        if settings_stamps(&self.places.paths.config) != self.read { return true; }
        let projects: std::collections::HashSet<&Path> = self.store.projects().iter().map(|p| p.path.as_path()).collect();
        let sessions: std::collections::HashSet<&str> = self.store.projects().iter().flat_map(|p| p.sessions.iter().map(|s| s.id.as_str())).collect();
        listed.iter().any(|p| !projects.contains(p.path.as_path()) || p.sessions.iter().any(|s| !sessions.contains(s.id.as_str())))
    }
    /// A call of the store on the current copy; what the call wrote is the copy's from now on. The comparison, the call
    /// and the new stamps are one step for every writer of this folder (`settings_lock`): a write of another window
    /// cannot fall between them, so neither is lost and the stamps are those of this call's own write.
    fn write<T>(&mut self, call: impl FnOnce(&mut store::Store) -> io::Result<T>) -> io::Result<T> {
        self.locked(true, call)
    }
    /// `write` for a call that changes no registry record: the transcripts of conversations (`delete_session`,
    /// `move_session`). It takes the same lock and reads the same fresh copy, but a registry that cannot be read does
    /// not stop it: the transcript does not depend on the registry, and the registry is written by such a call only
    /// where the store itself checks that it may be (the name dropped by `Store::delete_session`).
    fn write_files<T>(&mut self, call: impl FnOnce(&mut store::Store) -> io::Result<T>) -> io::Result<T> {
        self.locked(false, call)
    }
    fn locked<T>(&mut self, registry_needed: bool, call: impl FnOnce(&mut store::Store) -> io::Result<T>) -> io::Result<T> {
        let _lock = settings_lock(&self.places.paths.config)?;
        self.current();
        if registry_needed { self.store.writable()?; }
        let result = call(&mut self.store);
        self.read = settings_stamps(&self.places.paths.config);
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
    /// Open the registry for the folders supplied by the caller. The access rule is checked before loading.
    pub fn open(places: &Places, access: &Access) -> Result<Registry, String> {
        match access {
            Access::Denied(phrase) => return Err((*phrase).to_owned()),
            Access::Granted(_) => {}
        }
        // Taken before the load, as in `reload_with`. A missing `config.toml` that the load itself writes is then a
        // difference too, and costs one more reading at the first call.
        let read = settings_stamps(&places.paths.config);
        let store = store::Store::load(places);
        let mut registry = Registry { store, places: places.clone(), main_window: matches!(access, Access::Granted(Why::Owner)), read };
        registry.date_names();
        Ok(registry)
    }

    /// The right to delete is checked again at the call, before anything is looked up or touched, with the trash folder
    /// the store takes from this registry's places.
    fn delete_guard(&self) -> io::Result<()> {
        delete_guard_for(&self.places.paths, self.main_window, &store::sessions_fs::trash_root(&self.places))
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
        self.write_files(|store| {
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
    /// looked up or touched: the rule of deleting, with the home folder of the process among the folders.
    pub fn delete_project(&mut self, project: &Path, bg: &[store::BgSession]) -> io::Result<usize> {
        project_delete_guard_for(&self.places.paths, self.main_window,&store::sessions_fs::trash_root(&self.places), self.places.home.as_deref())?;
        self.current();
        if !self.knows(project) { self.reload(); }
        let user_data = self.places.user_data.clone();
        self.write(|store| {
            store.bg = bg.to_vec();
            store.delete_project(project, |folder| crate::trash::trash(folder, user_data.as_deref()).map(|_| ())
                .map_err(|e| io::Error::other(format!("Could not move {} to the Trash: {e}", folder.display()))))
        })
    }
    /// Move the conversation `session` (Claude Code's id) to the project folder `target`: the store's own
    /// `move_to_with_bg` (a copy goes to the hub's trash first; the lines whose `cwd` is the old project get the new one;
    /// the conversation's folder goes along). `bg_ids`: the conversations background agents hold now, as the window
    /// knows them (the store loaded here has no list of its own). Refused by the store with its texts: the same project
    /// ("Choose another project"), a conversation that runs or that a background agent holds ("Close the session
    /// first"). The right is the right to delete, checked again here before anything is looked up or touched. The
    /// lookup, the move and the new reading of the store are one step for every writer of the settings folder
    /// (`write`, as in `delete_session`): a deletion or a registry write of another window cannot fall between them.
    pub fn move_session(&mut self, session: &str, target: &Path, bg_ids: &[String]) -> io::Result<PathBuf> {
        move_guard_for(&self.places.paths, self.main_window,&store::sessions_fs::trash_root(&self.places))?;
        // A conversation the copy does not list may be newer than the copy (see `write_project`).
        self.current();
        if !self.store.projects().iter().any(|p| p.sessions.iter().any(|s| s.id == session)) { self.reload(); }
        let places = self.places.clone();
        self.write_files(|store| {
            let found = store.projects().iter().flat_map(|p| p.sessions.iter()).find(|s| s.id == session).cloned();
            let Some(found) = found else { return Err(io::Error::new(io::ErrorKind::NotFound, "the conversation is not in the list")) };
            let moved = store::sessions_fs::move_to_with_bg(&places, &found, target, bg_ids);
            // The copy lists the conversations by their folders: after a move (a half-done one too) it is read again,
            // so the next call finds the conversation where it is now. `write` takes the stamps after this.
            *store = store::Store::load(&places);
            moved
        })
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
    /// A new folder of projects holding `projects`; its id.
    pub fn create_folder(&mut self, name: &str, projects: &[PathBuf]) -> io::Result<u64> {
        match projects.first() {
            Some(first) => self.write_project(first, |store| store.create_folder(name, projects)),
            None => self.write(|store| store.create_folder(name, projects)),
        }
    }
    pub fn rename_folder(&mut self, id: u64, name: &str) -> io::Result<()> {
        self.write(|store| store.rename_folder(id, name))
    }
    pub fn delete_folder(&mut self, id: u64) -> io::Result<()> {
        self.write(|store| store.delete_folder(id))
    }
    pub fn move_tab(&mut self, tab: Option<u64>, to_index: usize) -> io::Result<()> {
        self.write(|store| store.move_tab(tab, to_index))
    }
    pub fn set_in_folder(&mut self, id: u64, projects: &[PathBuf], value: bool) -> io::Result<()> {
        match projects.first() {
            Some(first) => self.write_project(first, |store| store.set_in_folder(id, projects, value)),
            None => Ok(()),
        }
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
    /// The owner's way out of a registry that cannot be read: its file is kept beside, as `projects.json.bad-<unix
    /// seconds>`, and the registry starts empty (pins, titles, badges and conversation names begin again; the
    /// conversations themselves are not touched). Done only with the right to write (`access`, the same as every
    /// other change) and under the writers' lock, and only when the file still does not parse: a file that was
    /// repaired meanwhile, or is gone, is left alone (`Aside::NothingToDo`). Afterwards the store is read again, so
    /// the registry is writable at once.
    pub fn set_aside_unreadable(&mut self) -> io::Result<Aside> {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let aside = set_aside_in(&self.places.paths.config, access(&self.places.paths, self.main_window), secs)?;
        if matches!(aside, Aside::Moved(_)) || self.store.writable().is_err() { self.reload(); }
        Ok(aside)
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

    fn temp(name: &str) -> crate::test_dir::TestDir { crate::test_dir::TestDir::new("t39", name) }

    /// Another window writes the registry while this one is reading the store again (the reading takes seconds): the
    /// copy read before that write must not pass for current, or the next write of this registry erases the other's.
    #[test]
    fn a_change_made_while_the_store_was_being_read_is_not_written_over() {
        let root = temp("read-race");
        let places = Places::under(&root);
        fs::create_dir_all(&places.paths.config).unwrap();
        fs::write(places.paths.config.join("config.toml"), "roots = []\nexclude = []\n").unwrap();
        let project = |name: &str| { let dir = root.join("work").join(name); fs::create_dir_all(&dir).unwrap(); fs::canonicalize(dir).unwrap() };
        let (a, b) = (project("a"), project("b"));
        let granted = access(&places.paths, false);
        let mut mine = Registry::open(&places, &granted).unwrap();
        mine.register_project(&a).unwrap();
        mine.register_project(&b).unwrap();
        mine.reload_with(|places| {
            let read_before = store::Store::load(places);
            let mut other = Registry::open(places, &granted).unwrap();
            other.set_title(&b, Some("theirs".into())).unwrap();
            read_before
        });
        mine.set_title(&a, Some("mine".into())).unwrap();
        let on_disk = store::registry::load(&places.paths.config.join("projects.json"));
        assert_eq!(on_disk.projects[&a].title.as_deref(), Some("mine"));
        assert_eq!(on_disk.projects[&b].title.as_deref(), Some("theirs"), "the other window's change is still there");
    }
    /// p-crit3 B4: the names of an older registry are dated as every write is: a change another window made while this
    /// registry read the store (seconds: every transcript) is kept, and the names are dated on the copy read after it.
    #[test]
    fn dating_the_names_of_an_older_registry_keeps_a_change_made_during_the_read() {
        let root = temp("date-race");
        let places = Places::under(&root);
        fs::create_dir_all(&places.paths.config).unwrap();
        fs::write(places.paths.config.join("config.toml"), "roots = []\nexclude = []\n").unwrap();
        let file = places.paths.config.join("projects.json");
        let b = { let dir = root.join("work").join("b"); fs::create_dir_all(&dir).unwrap(); fs::canonicalize(dir).unwrap() };
        let granted = access(&places.paths, false);
        Registry::open(&places, &granted).unwrap().register_project(&b).unwrap();
        // An older registry: a name without its time.
        let mut older = store::registry::load(&file);
        older.session_names.insert("s-1".into(), "Mine".into());
        older.session_named_at.clear();
        store::registry::save(&file, &older).unwrap();
        let mut mine = Registry::open(&places, &granted).unwrap();
        assert!(store::registry::load(&file).session_named_at.contains_key("s-1"), "opened on the file as it is: dated");
        store::registry::save(&file, &older).unwrap();
        mine.reload_with(|places| {
            let read_before = store::Store::load(places);
            let mut other = Registry::open(places, &granted).unwrap();
            other.set_title(&b, Some("theirs".into())).unwrap();
            // (`other` dated the names as it opened: undone, so this registry's dating is what is seen.)
            let mut undated = store::registry::load(&places.paths.config.join("projects.json"));
            undated.session_named_at.clear();
            store::registry::save(&places.paths.config.join("projects.json"), &undated).unwrap();
            read_before
        });
        let on_disk = store::registry::load(&file);
        assert_eq!(on_disk.projects[&b].title.as_deref(), Some("theirs"), "the other window's change is kept");
        assert!(on_disk.session_named_at.is_empty(), "a copy older than the file dates nothing");
        mine.set_title(&b, Some("mine".into())).unwrap();
        let on_disk = store::registry::load(&file);
        assert!(on_disk.session_named_at.contains_key("s-1") && on_disk.projects[&b].title.as_deref() == Some("mine"), "the next call reads the file again and dates it");
    }
    /// Setting the file aside needs the right to write, and never replaces a file that an earlier set-aside kept.
    #[test]
    fn setting_the_registry_aside_needs_the_right_and_does_not_replace_a_kept_file() {
        let root = temp("aside");
        let config = root.join("config/rustam");
        fs::create_dir_all(&config).unwrap();
        let file = config.join("projects.json");
        fs::write(&file, b"{ garbage").unwrap();
        let error = set_aside_in(&config, Access::Denied(TEST_WINDOW), 7).expect_err("refused");
        assert_eq!((error.kind(), error.to_string().as_str()), (io::ErrorKind::PermissionDenied, TEST_WINDOW));
        assert_eq!(fs::read(&file).unwrap(), b"{ garbage", "a refusal touches nothing");
        // The name of this second is taken by an earlier file: it stays as it is, the new one gets the next name.
        fs::write(config.join("projects.json.bad-7"), b"older").unwrap();
        let Aside::Moved(kept) = set_aside_in(&config, Access::Granted(Why::Copy), 7).unwrap() else { panic!("set aside") };
        assert_eq!(kept, config.join("projects.json.bad-7-1"));
        assert_eq!(fs::read(config.join("projects.json.bad-7")).unwrap(), b"older");
        assert_eq!(fs::read(&kept).unwrap(), b"{ garbage");
        assert!(!file.exists());
    }
    fn real_paths() -> Paths {
        let home = real_home().expect("a home folder");
        Paths { config: home.join(".config").join("rustam"), cache: home.join(".cache").join("rustam"), claude: home.join(".claude") }
    }

    fn real_trash() -> PathBuf { real_home().expect("a home folder").join(".local").join("share").join("rustam").join("trash") }
    fn copies_in(root: &Path) -> Paths { Paths { config: root.join("config/rustam"), cache: root.join("cache/rustam"), claude: root.join("claude") } }
    /// The error of a refused call: denied, with `phrase`.
    fn said(result: io::Result<()>, phrase: &str) {
        let error = result.expect_err("refused");
        assert_eq!((error.kind(), error.to_string().as_str()), (io::ErrorKind::PermissionDenied, phrase));
    }

    #[test]
    fn delete_access_needs_both_folders_real_in_the_main_window_or_both_copies() {
        let real = real_paths();
        let copy = temp("access");
        let copies = Paths { config: copy.join("config"), cache: copy.join("cache"), claude: copy.join("claude") };
        // Both real: the main window's; a test window is refused with its phrase.
        assert_eq!(delete_access(&real, true), Access::Granted(Why::Owner));
        assert_eq!(delete_access(&real, false), Access::Denied(TEST_WINDOW));
        for main_window in [false, true] {
            // A copy of the settings beside the real `~/.claude`: no, in any window.
            let mixed = Paths { claude: real.claude.clone(), ..copies.clone() };
            assert_eq!(delete_access(&mixed, main_window), Access::Denied(DELETE_MIXED));
            // The real settings beside a copy of the Claude folder: no.
            let other = Paths { config: real.config.clone(), ..copies.clone() };
            assert_eq!(delete_access(&other, main_window), Access::Denied(DELETE_MIXED));
            // Both copies: yes, in any window.
            assert_eq!(delete_access(&copies, main_window), Access::Granted(Why::Copy));
        }
        // The real `~/.claude` under another spelling (a link to it) is still the real one: beside a copy of the
        // settings it is a mix.
        let link = copy.join("claude-link");
        let _ = std::os::unix::fs::symlink(&real.claude, &link);
        let linked = Paths { claude: link.clone(), ..copies.clone() };
        if link.exists() { assert_eq!(delete_access(&linked, true), Access::Denied(DELETE_MIXED)); }
    }

    /// The guard is the first line of `Registry::delete_session`. It is checked here with every folder given, and the
    /// process environment is left alone: the store's own tests run in this same test binary and read it (a version of
    /// this test that set the environment made them fail now and then, 18.11). Nothing of the real folders is opened.
    #[test]
    fn the_delete_guard_allows_all_real_in_the_main_window_or_all_copies_and_refuses_a_mix() {
        let root = temp("delete");
        let (real, real_trash) = (real_paths(), real_trash());
        let copy_trash = root.join("data/rustam/trash");
        let copies = copies_in(&root);
        for main_window in [false, true] {
            for (paths, trash) in [
                (real.clone(), &copy_trash),
                (Paths { claude: real.claude.clone(), ..copies.clone() }, &copy_trash),
                (Paths { config: real.config.clone(), ..copies.clone() }, &copy_trash),
                (copies.clone(), &real_trash),
                (Paths { claude: copies.claude.clone(), ..real.clone() }, &real_trash),
            ] {
                said(delete_guard_for(&paths, main_window, trash), DELETE_MIXED);
            }
            assert!(delete_guard_for(&copies, main_window, &copy_trash).is_ok(), "copies of all three: allowed in any window");
        }
        assert!(delete_guard_for(&real, true, &real_trash).is_ok(), "all three real: the main window's");
        said(delete_guard_for(&real, false, &real_trash), TEST_WINDOW);
        assert!(!copy_trash.exists(), "the guard makes no trash");
    }

    /// The first line of `Registry::delete_project`: the rule of deleting, with the home folder among the folders.
    #[test]
    fn the_project_delete_guard_also_counts_the_home_folder() {
        let root = temp("project");
        let (real, real_trash) = (real_paths(), real_trash());
        let home = real_home().expect("a home folder");
        let copy_trash = root.join("data/rustam/trash");
        let copies = copies_in(&root);
        for main_window in [false, true] {
            for (paths, trash, home) in [
                (&copies, &copy_trash, home.clone()),
                (&copies, &copy_trash, home.join(".")),
                (&real, &copy_trash, root.to_path_buf()),
                (&real, &real_trash, root.to_path_buf()),
            ] {
                said(project_delete_guard_for(paths, main_window, trash, Some(&home)), DELETE_MIXED);
            }
            said(project_delete_guard_for(&copies, main_window, &copy_trash, None), DENIED_NO_HOME);
            assert!(project_delete_guard_for(&copies, main_window, &copy_trash, Some(root.as_path())).is_ok(), "copies and a copied home: allowed");
        }
        assert!(project_delete_guard_for(&real, true, &real_trash, Some(&home)).is_ok(), "all real: the main window's");
        said(project_delete_guard_for(&real, false, &real_trash, Some(&home)), TEST_WINDOW);
    }

    /// The first line of `Registry::move_session`: the rule of deleting, with the move's own phrase for a mix.
    #[test]
    fn the_move_guard_is_the_delete_rule_with_its_own_phrase() {
        let root = temp("move");
        let (real, real_trash) = (real_paths(), real_trash());
        let copy_trash = root.join("data/rustam/trash");
        let copies = copies_in(&root);
        for main_window in [false, true] {
            said(move_guard_for(&real, main_window, &copy_trash), MOVE_MIXED);
            said(move_guard_for(&Paths { claude: real.claude.clone(), ..copies.clone() }, main_window, &copy_trash), MOVE_MIXED);
            said(move_guard_for(&copies, main_window, &real_trash), MOVE_MIXED);
            assert!(move_guard_for(&copies, main_window, &copy_trash).is_ok());
        }
        assert!(move_guard_for(&real, true, &real_trash).is_ok(), "all real: the main window's");
        said(move_guard_for(&real, false, &real_trash), TEST_WINDOW);
    }

    /// Is the writers' lock of `config` free? Asked as a writer asks: another thread takes it WITH waiting (and lets it
    /// go at once), and the test says it is free when that thread got it. A try without waiting would see a lock that a
    /// neighbouring test's `fork` still holds for the moments before its `exec` (a child holds a copy of every
    /// descriptor until then) and fail for a reason that is none of this test's. A lock that stays held fails the test
    /// after a long wait, as a hang.
    fn lock_is_free(config: &Path) -> bool {
        let (tx, rx) = std::sync::mpsc::channel();
        let config = config.to_path_buf();
        std::thread::spawn(move || { let _ = tx.send(settings_lock(&config).is_ok()); });
        rx.recv_timeout(std::time::Duration::from_secs(120)).expect("the test hangs: the writers' lock was not given in 120 s")
    }

    /// The writers' lock must not follow a child process into its `exec` (a helper of the window, such as a summary's
    /// `claude -p`, would hold it for its whole life): its descriptor is close-on-exec.
    #[test]
    fn the_writers_lock_is_close_on_exec() {
        use std::os::fd::AsRawFd;
        let root = temp("lock-cloexec");
        let lock = settings_lock(&root).unwrap();
        // SAFETY: `lock` is an open descriptor owned here.
        let flags = unsafe { libc::fcntl(lock.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0 && flags & libc::FD_CLOEXEC != 0, "the descriptor of the lock is not close-on-exec ({flags})");
    }

    /// No settings folder yet: there is no trash of this window to empty, and asking is no error (and makes nothing).
    #[test]
    fn emptying_the_trash_before_the_settings_folder_exists_is_an_empty_result() {
        let root = temp("empty-no-config");
        let (config, trash) = (root.join("config"), root.join("trash"));
        let removed = empty_trash_listed(&config, &trash, || panic!("nothing was listed")).unwrap();
        assert_eq!((removed.entries, removed.bytes), (0, 0));
        assert!(!config.exists() && !trash.exists(), "nothing is made");
        // A settings folder that is there but cannot be locked is still an error.
        fs::write(&config, "a file").unwrap();
        assert!(empty_trash_listed(&config, &trash, || {}).is_err());
    }

    /// The folder is synced by the crate's one rule (`trash::sync_dir`), after the file has gone from its old name.
    #[test]
    fn setting_the_registry_aside_syncs_the_folder_by_the_crates_rule() {
        let root = temp("aside-sync");
        let config = root.join("config");
        fs::create_dir_all(&config).unwrap();
        fs::write(config.join("projects.json"), b"{ garbage").unwrap();
        crate::trash::SYNCED.with(|s| s.borrow_mut().clear());
        assert!(matches!(set_aside_in(&config, Access::Granted(Why::Copy), 9).unwrap(), Aside::Moved(_)));
        let synced = crate::trash::SYNCED.with(|s| s.borrow().clone());
        assert_eq!(synced, vec![config.clone()]);
    }

    /// "Empty…" removes the entries the trash held when it began: a copy a deletion puts there while it runs is the
    /// only one of a conversation whose original is then deleted, and stays. The lock is free between the entries, so
    /// the window's deletion waits for one entry only.
    #[test]
    fn emptying_the_trash_keeps_an_entry_made_after_the_list_and_frees_the_lock_between_entries() {
        let root = temp("empty-listed");
        let (config, trash) = (root.join("config"), root.join("trash"));
        fs::create_dir_all(&config).unwrap();
        for name in ["old-1", "old-2", ".incoming-1-0"] {
            fs::create_dir_all(trash.join(name)).unwrap();
            fs::write(trash.join(name).join("t.jsonl"), "12345").unwrap();
        }
        let ours = format!(".incoming-{}-0", std::process::id());
        fs::create_dir_all(trash.join(&ours)).unwrap();
        let mut calls = 0;
        let removed = empty_trash_listed(&config, &trash, || {
            assert!(lock_is_free(&config), "the lock is free between the entries (call {calls})");
            if calls == 0 {
                fs::create_dir_all(trash.join("new")).unwrap();
                fs::write(trash.join("new").join("t.jsonl"), "x").unwrap();
            }
            calls += 1;
        })
        .unwrap();
        assert!(trash.join("new").join("t.jsonl").exists(), "the entry made after the list stays");
        let mut left: Vec<String> = fs::read_dir(&trash).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, [ours, "new".to_owned()], "the old entries and a dead leftover are gone; a folder of ours is not touched");
        assert_eq!((removed.entries, removed.bytes, calls), (3, 15, 4));
        assert!(lock_is_free(&config), "and free at the end");
    }

    #[test]
    fn emptying_the_trash_is_the_main_windows_on_the_real_folders_and_anyones_on_copies() {
        let root = temp("empty");
        let (real, real_trash) = (real_paths(), real_trash());
        let copy_trash = root.join("data/rustam/trash");
        let copies = copies_in(&root);
        assert_eq!(empty_trash_access(&real, true, &real_trash), Access::Granted(Why::Owner));
        assert_eq!(empty_trash_access(&real, false, &real_trash), Access::Denied(TEST_WINDOW));
        for main_window in [false, true] {
            assert_eq!(empty_trash_access(&copies, main_window, &real_trash), Access::Denied(EMPTY_MIXED), "copies beside the real trash");
            assert_eq!(empty_trash_access(&real, main_window, &copy_trash), Access::Denied(EMPTY_MIXED), "the real folders beside a copied trash");
            assert_eq!(empty_trash_access(&copies, main_window, &copy_trash), Access::Granted(Why::Copy));
        }
        // The real trash under another spelling (with `..`) is still the real one.
        let spelled = real_trash.join("..").join("trash");
        if real_trash.exists() { assert_eq!(empty_trash_access(&copies, true, &spelled), Access::Denied(EMPTY_MIXED)); }
        // A refused call returns the error and does not run the emptying; a file of the copy stays.
        let kept = root.join("kept.txt");
        fs::write(&kept, "x").unwrap();
        let ran = std::cell::Cell::new(false);
        for (paths, main_window, phrase) in [(&copies, true, EMPTY_MIXED), (&real, false, TEST_WINDOW)] {
            let error = empty_trash_guarded(paths, main_window, &real_trash, || { ran.set(true); let _ = fs::remove_file(&kept); Ok(store::sessions_fs::TrashUsage::default()) }).expect_err("refused");
            assert_eq!((error.kind(), error.to_string().as_str()), (io::ErrorKind::PermissionDenied, phrase));
        }
        assert!(!ran.get() && kept.exists(), "a refusal touches nothing");
        // Allowed: the emptying runs and its answer comes back (a stand-in emptying: nothing real is touched).
        let done = empty_trash_guarded(&copies, false, &copy_trash, || { ran.set(true); Ok(store::sessions_fs::TrashUsage { entries: 2, bytes: 5 }) }).unwrap();
        assert!(ran.get() && done.entries == 2 && done.bytes == 5);
        ran.set(false);
        assert!(empty_trash_guarded(&real, true, &real_trash, || { ran.set(true); Ok(store::sessions_fs::TrashUsage::default()) }).is_ok() && ran.get(), "the main window on the real folders");
    }
}
