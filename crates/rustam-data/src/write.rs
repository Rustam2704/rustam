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

const DENIED_REAL: &str = "Реестр проектов сейчас ведёт старый хаб: изменения из этого окна выключены, пока оно не заменит его.";
const DENIED_NO_HOME: &str = "Не удалось определить настоящий каталог настроек старого хаба: изменения реестра выключены.";
const DENIED_ENV: &str = "Каталог настроек процесса не тот, на который выдано право: изменения реестра выключены.";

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

pub struct Registry {
    store: store::Store,
    /// The folders the registry was opened for, kept for the deletion's own check.
    paths: Paths,
    owns_hub_name: bool,
}

impl Registry {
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
        Ok(Registry { store: store::Store::load(), paths: paths.clone(), owns_hub_name: matches!(access, Access::Granted(Why::Owner)) })
    }

    /// The right to delete is checked again at the call, before anything is looked up or touched. The trash folder
    /// (taken from the environment by the store) must not be the real one either.
    fn delete_guard(&self) -> io::Result<()> {
        delete_guard_for(&self.paths, self.owns_hub_name, &store::sessions_fs::trash_root())
    }
    /// Move the transcript of the conversation `session` (Claude Code's id) to the hub's trash and drop its name.
    /// `closed`: the hub itself just closed the session. Refused, with nothing touched, unless `delete_access`
    /// grants it for the folders this registry was opened for.
    pub fn delete_session(&mut self, session: &str, closed: bool) -> io::Result<PathBuf> {
        self.delete_guard()?;
        let found = self.store.projects().iter().flat_map(|p| p.sessions.iter()).find(|s| s.id == session).cloned();
        let Some(found) = found else { return Err(io::Error::new(io::ErrorKind::NotFound, "the conversation is not in the list")) };
        self.store.delete_session(&found, closed)
    }

    pub fn set_pinned(&mut self, project: &Path, value: bool) -> io::Result<()> {
        self.store.set_pinned(project, value)
    }
    pub fn move_pinned(&mut self, project: &Path, to_index: usize) -> io::Result<()> {
        self.store.move_pinned(project, to_index)
    }
    pub fn set_archived(&mut self, project: &Path, value: bool) -> io::Result<()> {
        self.store.set_archived(project, value)
    }
    pub fn set_title(&mut self, project: &Path, value: Option<String>) -> io::Result<()> {
        self.store.set_title(project, value)
    }
    pub fn set_icon(&mut self, project: &Path, icon: Option<String>) -> io::Result<()> {
        self.store.set_project_icon(project, icon)
    }
    pub fn set_summary(&mut self, project: &Path, value: String) -> io::Result<()> {
        self.store.set_summary(project, value)
    }
    /// A summary Claude generated, while the summary field shows `shown`: the store's rule (text the owner typed is
    /// never replaced, the generated text goes in front of it). True when it went in front of the owner's text.
    pub fn apply_generated_summary(&mut self, project: &Path, shown: &str, generated: &str) -> io::Result<bool> {
        self.store.apply_generated_summary(project, shown, generated)
    }
    pub fn register_project(&mut self, project: &Path) -> io::Result<()> {
        self.store.register_project(project)
    }
    /// Why a folder at this path could not be a project (`None`: it can): asked before the folder is created.
    pub fn registration_blocker(&self, project: &Path) -> Option<String> {
        self.store.registration_blocker(project)
    }
    pub fn touch_opened(&mut self, project: &Path) -> io::Result<()> {
        self.store.touch_opened(project)
    }
    pub fn set_session_name(&mut self, id: &str, name: String) -> io::Result<()> {
        self.store.set_session_name(id, name)
    }
    pub fn record_started_name(&mut self, cwd: &Path, name: &str) -> io::Result<()> {
        self.store.record_started_name(cwd, name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
