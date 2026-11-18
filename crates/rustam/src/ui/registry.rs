//! The one owner of the project registry in the window.
//!
//! Who owns what:
//! - the right to write and the right to delete: `Gate`, made once at start from `rustam_data::write::access` and
//!   `write::delete_access` (`Ui::live_data`); the sample data has no right. Without the right every writer is dimmed
//!   and says the one reason this gate holds;
//! - the registry open for writing: one instance, `Gate.open`, held in `Ui.registry` and opened at the first write.
//!   Every writer of the window goes through it: the overview page (pin, archive, title, summary, a generated
//!   summary), the menus (pin, archive, the name and the deletion of a conversation), the reordering of the pinned
//!   projects and the dialog of a new project. Two open instances would be two copies of one file, each written whole
//!   from memory: the second writer would erase what the first one added;
//! - whether that instance is as current as the file: `rustam_data::write::Registry`, which reads the store again
//!   before a call when another writer (a second window, the old hub on a copy) changed the file since.
//!
//! What the window shows is not taken from here: a write changes the file, the window's watch brings the new model.
use std::io;
use std::path::{Path, PathBuf};
use rustam_data::load::Paths;
use rustam_data::store::BgSession;
use rustam_data::write::{self, Access, Registry};
use super::Ui;
use crate::app::Cx;

/// Why deleting is off when only writing is on.
const NO_DELETE: &str = "Deleting is available after the old hub is replaced";

/// The calls of the registry the window makes.
pub trait Sink {
    fn set_pinned(&mut self, project: &Path, value: bool) -> io::Result<()>;
    fn set_archived(&mut self, project: &Path, value: bool) -> io::Result<()>;
    fn set_title(&mut self, project: &Path, value: Option<String>) -> io::Result<()>;
    fn set_summary(&mut self, project: &Path, value: String) -> io::Result<()>;
    /// Put the pinned project at `to_index` among the shown pinned projects.
    fn move_pinned(&mut self, project: &Path, to_index: usize) -> io::Result<()>;
    fn set_session_name(&mut self, id: &str, name: String) -> io::Result<()>;
    /// Move the transcript of the conversation `id` to the hub's trash; the registry itself re-checks the right. `bg`: the
    /// background jobs alive now, as the window knows them (the store refuses a conversation one of them holds).
    fn delete_session(&mut self, id: &str, closed: bool, bg: &[BgSession]) -> io::Result<PathBuf>;
    /// Why the project may not be deleted now (the store's rule), or `None`; `bg` as for `delete_session`.
    fn project_delete_blocker(&mut self, project: &Path, bg: &[BgSession]) -> Option<String>;
    /// Delete the project: its folder to the system Trash, its conversations to the hub's trash, its record from the
    /// registry; the registry itself re-checks the right. The number of conversations moved.
    fn delete_project(&mut self, project: &Path, bg: &[BgSession]) -> io::Result<usize>;
    /// Move the conversation `id` to the project folder `target` (a copy stays in the hub's trash); `bg_ids`: the
    /// conversations background agents hold. The registry itself re-checks the right (the right to delete). The new
    /// transcript's path.
    fn move_session(&mut self, id: &str, target: &Path, bg_ids: &[String]) -> io::Result<PathBuf>;
    /// A summary Claude generated arrives while the field shows `shown`: the store decides by its own rule
    /// (`apply_generated_summary`) whether it replaces the summary or goes in front of the owner's text (`true`).
    fn apply_generated_summary(&mut self, project: &Path, shown: &str, generated: &str) -> io::Result<bool>;
    /// A summary of the batch "Generate missing summaries": it replaces the summary, its source is "claude" (the
    /// store's `set_claude_summary`, as the old hub's batch).
    fn set_claude_summary(&mut self, project: &Path, value: String) -> io::Result<()>;
    /// The projects with no summary of their own, by the store's rule (`missing_summaries`).
    fn missing_summaries(&mut self) -> io::Result<Vec<PathBuf>>;
    /// Why a folder at this path could not be a project (`None`: it can); asked before the dialog makes the folder.
    fn registration_blocker(&mut self, path: &Path) -> Option<String>;
    /// Add the folder (made or existing) to the registry.
    fn register_project(&mut self, path: &Path) -> io::Result<()>;
    /// The project's badge (`icon:…`, `emoji:…`, `file:…`), or none: the initials.
    fn set_icon(&mut self, project: &Path, icon: Option<String>) -> io::Result<()>;
    /// Register the folder, or mark it opened when it is listed (the store's `touch_opened`): the home folder at start.
    fn touch_opened(&mut self, project: &Path) -> io::Result<()>;
}
impl Sink for Registry {
    fn touch_opened(&mut self, project: &Path) -> io::Result<()> { Registry::touch_opened(self, project) }
    fn set_pinned(&mut self, project: &Path, value: bool) -> io::Result<()> { Registry::set_pinned(self, project, value) }
    fn set_archived(&mut self, project: &Path, value: bool) -> io::Result<()> { Registry::set_archived(self, project, value) }
    fn set_title(&mut self, project: &Path, value: Option<String>) -> io::Result<()> { Registry::set_title(self, project, value) }
    fn set_summary(&mut self, project: &Path, value: String) -> io::Result<()> { Registry::set_summary(self, project, value) }
    fn move_pinned(&mut self, project: &Path, to_index: usize) -> io::Result<()> { Registry::move_pinned(self, project, to_index) }
    fn set_session_name(&mut self, id: &str, name: String) -> io::Result<()> { Registry::set_session_name(self, id, name) }
    fn delete_session(&mut self, id: &str, closed: bool, bg: &[BgSession]) -> io::Result<PathBuf> { Registry::delete_session(self, id, closed, bg) }
    fn project_delete_blocker(&mut self, project: &Path, bg: &[BgSession]) -> Option<String> { Registry::project_delete_blocker(self, project, bg) }
    fn delete_project(&mut self, project: &Path, bg: &[BgSession]) -> io::Result<usize> { Registry::delete_project(self, project, bg) }
    fn move_session(&mut self, id: &str, target: &Path, bg_ids: &[String]) -> io::Result<PathBuf> { Registry::move_session(self, id, target, bg_ids) }
    fn apply_generated_summary(&mut self, project: &Path, shown: &str, generated: &str) -> io::Result<bool> { Registry::apply_generated_summary(self, project, shown, generated) }
    fn set_claude_summary(&mut self, project: &Path, value: String) -> io::Result<()> { Registry::set_claude_summary(self, project, value) }
    fn missing_summaries(&mut self) -> io::Result<Vec<PathBuf>> { Ok(Registry::missing_summaries(self)) }
    fn registration_blocker(&mut self, path: &Path) -> Option<String> { Registry::registration_blocker(self, path) }
    fn register_project(&mut self, path: &Path) -> io::Result<()> { Registry::register_project(self, path) }
    fn set_icon(&mut self, project: &Path, icon: Option<String>) -> io::Result<()> { Registry::set_icon(self, project, icon) }
}

/// Opens the registry for writing; called at the first write (again after an opening that failed).
pub type Opener = Box<dyn FnMut() -> Result<Box<dyn Sink>, String>>;

/// The right to write to the registry and the registry once it is open.
/// `icons`: the folder the chosen badge pictures are copied to (`icons` of the settings folder, the old hub's
/// `~/.config/claude-hub/icons`); known only with the right to write, so a picture is never copied into the real
/// settings folder without it.
pub struct Gate { off: Option<String>, delete_off: Option<String>, opener: Opener, open: Option<Box<dyn Sink>>, icons: Option<PathBuf> }
impl Default for Gate {
    fn default() -> Self { Self::off("sample data") }
}
impl Gate {
    /// No right to write (and none to delete): `phrase` says why.
    pub fn off(phrase: &str) -> Self {
        let phrase = phrase.to_owned();
        Self { off: Some(phrase.clone()), delete_off: Some(phrase.clone()), opener: Box::new(move || Err(phrase.clone())), open: None, icons: None }
    }
    /// The right to write is given; `opener` opens the registry when the first write comes. Deleting is a separate
    /// right (`write::delete_access`): it stays off here until `with_delete` or `real` gives it.
    pub fn granted(opener: Opener) -> Self { Self { off: None, delete_off: Some(NO_DELETE.to_owned()), opener, open: None, icons: None } }
    /// The right to delete too, as a test gives it.
    #[cfg(test)]
    pub fn with_delete(mut self) -> Self { self.delete_off = None; self }
    /// The folder of the badge pictures, with the right to write (`real` gives it; a test gives its own folder).
    pub fn with_icons(mut self, dir: PathBuf) -> Self { if self.off.is_none() { self.icons = Some(dir); } self }
    /// Where a chosen badge picture is copied; `None` without the right to write.
    pub fn icons_dir(&self) -> Option<&Path> { self.icons.as_deref().filter(|_| self.off.is_none()) }
    /// The right for the settings folder of `paths`, asked once (this window does not own the old hub's name yet).
    pub fn real(paths: Paths) -> Self {
        let delete = write::delete_access(&paths, false);
        match write::access(&paths, false) {
            Access::Denied(phrase) => Self::off(phrase),
            access @ Access::Granted(_) => {
                let icons = paths.config.join("icons");
                let mut gate = Self::granted(Box::new(move || Registry::open(&paths, &access).map(|r| Box::new(r) as Box<dyn Sink>))).with_icons(icons);
                gate.delete_off = match delete { Access::Granted(_) => None, Access::Denied(phrase) => Some(phrase.to_owned()) };
                gate
            }
        }
    }
    /// Why deleting a conversation is off, or `None` when it is allowed.
    pub fn why_delete_off(&self) -> Option<&str> { self.delete_off.as_deref() }
    /// Why writing is off, or `None` when it is allowed.
    pub fn why_off(&self) -> Option<&str> { self.off.as_deref() }
    /// The open registry, opened now when it is not yet.
    pub(super) fn sink(&mut self) -> Result<&mut dyn Sink, String> {
        if self.open.is_none() { self.open = Some((self.opener)()?); }
        match self.open.as_deref_mut() { Some(sink) => Ok(sink), None => Err("the registry is not open".to_owned()) }
    }
}

impl Ui {
    /// Whether the registry may be written (the controls are dimmed when it may not).
    pub(super) fn registry_writable(&self) -> bool { self.registry.why_off().is_none() }
    /// A call of the registry; an error is shown as a message "Could not save the {what}: …".
    pub(super) fn registry_write(&mut self, what: &str, cx: &mut Cx, call: impl FnOnce(&mut dyn Sink) -> io::Result<()>) -> bool {
        self.registry_call(&format!("Could not save the {what}"), cx, call)
    }
    /// A call of the registry; an error is shown as a message "{failure}: …".
    pub(super) fn registry_call(&mut self, failure: &str, cx: &mut Cx, call: impl FnOnce(&mut dyn Sink) -> io::Result<()>) -> bool {
        let result = match self.registry.sink() { Ok(sink) => call(sink).map_err(|e| e.to_string()), Err(e) => Err(e) };
        match result {
            Ok(()) => true,
            Err(why) => { self.toast_error(format!("{failure}: {why}"), cx); false }
        }
    }
    /// At the first model, as the old hub at start (`window.rs:103-105, 536-538`): the home folder is made a project
    /// when the registry lacks it (only with the right to write; the old hub did it on every start), and without a
    /// project of the last run (`restored`) the home project is the one selected. Listed already, it is selected now;
    /// just registered, it is selected when the model that holds it comes from the watch (`new_project.want`, the
    /// same wait the dialog of a new project uses), unless the owner has picked another project by then.
    pub(super) fn start_home(&mut self, home: &Path, restored: bool, cx: &mut Cx) {
        let listed = self.model.projects.iter().find(|p| p.dir == home).map(|p| p.id);
        if listed.is_none() && (!self.registry_writable() || !self.registry_call("Could not register the home folder", cx, |sink| sink.touch_opened(home))) { return; }
        if restored { return; }
        match listed {
            Some(id) => { self.state.selected_project = id; self.state.tree.scroll.remove(&super::view::SESSION_SCROLL); }
            None => self.new_project.want = Some(super::new_project::Want { dir: home.to_path_buf(), from: self.state.selected_project }),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;
    use super::*;
    use super::super::dialog::Dialog;
    use super::super::foreign::tests::{Rig, rig};
    use super::super::menu::item_key;
    use super::super::model::{ProjectRow, Status};
    use super::super::overview::off_key;
    use super::super::{ScriptAction, parse_script};
    use rustam_data::store::registry;

    fn run(r: &mut Rig, line: &str) { for a in parse_script(line).unwrap() { r.ui.run_script(a, &mut r.cx); } }
    fn denied(r: &Rig) -> Option<String> { match r.ui.dialog.as_ref() { Some(Dialog::NewProject(f)) => f.denied.clone(), other => panic!("no form: {other:?}") } }

    #[test]
    fn without_the_right_every_writer_is_dimmed_by_the_one_owner_with_its_one_reason() {
        let mut r = rig("g1-off");
        r.ui.registry = Gate::off("the one reason");
        r.ui.rebuild(&mut r.cx);
        assert!(r.ui.laid.get(off_key()).is_some(), "the overview page says why");
        assert!(!r.ui.reorder_lane().draggable, "the pinned rows are not dragged");
        run(&mut r, "menu project 0");
        assert!(r.ui.laid.get(item_key(0)).is_some_and(|i| i.behave.disabled), "the menu's Pin is dimmed");
        run(&mut r, "menu-close;new-project");
        assert_eq!(denied(&r).as_deref(), Some("the one reason"), "the dialog says the owner's reason");
        assert_eq!((r.ui.registry.why_off(), r.ui.registry.why_delete_off()), (Some("the one reason"), Some("the one reason")));
        // The right given to the owner is given to every writer at once.
        run(&mut r, "dialog-key esc");
        r.ui.registry = Gate::granted(Box::new(|| Err("not opened in this test".into())));
        r.ui.rebuild(&mut r.cx);
        assert!(r.ui.laid.get(off_key()).is_none() && r.ui.reorder_lane().draggable);
        run(&mut r, "new-project");
        assert_eq!(denied(&r), None);
    }

    // ---- the real registry of the old hub's store, on a copy of the folders ----
    /// Set (to the copy's root) only in the child process `in_copy` starts.
    const COPY: &str = "RUSTAM_TEST_REGISTRY_COPY";

    /// Runs the test `name` of this module again, in a child process whose settings, cache, data and Claude folders
    /// are copies under a folder of the test: `Registry::open` takes its folders from the environment, and the
    /// environment of this process is not changed.
    fn in_copy(name: &str) {
        let root = std::env::temp_dir().join(format!("rustam-g1-{}-{name}", std::process::id()));
        for dir in ["cfg/claude-hub", "cache", "data", "claude/projects", "work"] { fs::create_dir_all(root.join(dir)).unwrap(); }
        // No roots: the store lists only what its registry holds (nothing of the real home is looked at).
        fs::write(root.join("cfg/claude-hub/config.toml"), "roots = []\n").unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .args([format!("ui::registry::tests::{name}").as_str(), "--exact", "--ignored", "--nocapture", "--test-threads=1"])
            .env(COPY, &root).env("XDG_CONFIG_HOME", root.join("cfg")).env("XDG_CACHE_HOME", root.join("cache"))
            .env("XDG_DATA_HOME", root.join("data")).env("CLAUDE_HUB_CLAUDE_DIR", root.join("claude"))
            .output().unwrap();
        let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success() && stdout.contains("1 passed"), "{name} in the copy:\n{stdout}\n{stderr}");
    }
    /// In the child: the copy's folders, the right to write there, and two projects `b`, `c` registered by a registry of
    /// their own; a window that shows them with `b` selected and the one owner made as at start (`Gate::real`).
    fn copy_window(name: &str) -> Option<(Rig, Paths, PathBuf)> {
        let root = PathBuf::from(std::env::var_os(COPY)?);
        let paths = Paths::from_env();
        assert!(paths.config.starts_with(&root) && paths.cache.starts_with(&root) && paths.claude.starts_with(&root), "only the copy is written");
        let work = root.join("work").canonicalize().unwrap();
        for p in ["b", "c"] { fs::create_dir_all(work.join(p)).unwrap(); }
        let access = write::access(&paths, false);
        let mut seed = Registry::open(&paths, &access).expect("the copy may be written");
        for p in ["b", "c"] { seed.register_project(&work.join(p)).unwrap(); }
        drop(seed);
        let mut r = rig(name);
        let row = |id: u64, name: &str| ProjectRow { id, name: name.into(), path: name.into(), dir: work.join(name), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: None };
        let mut model = r.ui.model.clone();
        model.projects = vec![row(1, "b"), row(2, "c")];
        model.sessions.clear();
        model.background.clear();
        r.ui.apply_model(model, &mut r.cx);
        r.ui.registry = Gate::real(paths.clone());
        assert!(r.ui.registry_writable());
        r.ui.state.selected_project = 1;
        r.ui.state.selected_session = None;
        r.ui.rebuild(&mut r.cx);
        Some((r, paths, work))
    }
    fn record(paths: &Paths, project: &Path) -> Option<registry::Record> { registry::load(&paths.config.join("projects.json")).projects.get(project).cloned() }
    fn no_error(r: &Rig) { assert!(r.ui.toasts.current().is_none_or(|(_, error)| !error), "{:?}", r.ui.toasts.current()); }

    #[test]
    fn a_made_project_a_title_and_a_pin_all_stay_in_the_file() { in_copy("made_title_pin_in_the_copy"); }
    #[test]
    #[ignore = "run by a_made_project_a_title_and_a_pin_all_stay_in_the_file in a child process with copied folders"]
    fn made_title_pin_in_the_copy() {
        let Some((mut r, paths, work)) = copy_window("g1-made") else { return };
        // The owner's registry is open before the dialog writes (a first title of `b`).
        r.ui.run_script(ScriptAction::OverviewTitle("B one".into()), &mut r.cx);
        no_error(&r);
        run(&mut r, &format!("new-project;dialog-field 0 {};dialog-field 1 d;dialog-key enter", work.display()));
        assert!(r.ui.dialog.is_none(), "Create passed");
        no_error(&r);
        r.ui.state.selected_project = 1;
        r.ui.rebuild(&mut r.cx);
        r.ui.run_script(ScriptAction::OverviewTitle("B two".into()), &mut r.cx);
        run(&mut r, "menu project 1;menu-item 0");
        no_error(&r);
        assert!(record(&paths, &work.join("d")).is_some(), "the made project is in the file");
        assert_eq!(record(&paths, &work.join("b")).and_then(|r| r.title).as_deref(), Some("B two"));
        assert!(record(&paths, &work.join("c")).is_some_and(|r| r.pinned), "the pin from the menu");
    }

    #[test]
    fn a_write_from_outside_between_two_writes_of_the_window_stays() { in_copy("outside_write_in_the_copy"); }
    #[test]
    #[ignore = "run by a_write_from_outside_between_two_writes_of_the_window_stays in a child process with copied folders"]
    fn outside_write_in_the_copy() {
        let Some((mut r, paths, work)) = copy_window("g1-outside") else { return };
        r.ui.run_script(ScriptAction::OverviewTitle("B one".into()), &mut r.cx);
        // Another writer of the same file (a second window, the old hub on a copy) pins `c` and registers `e`.
        fs::create_dir_all(work.join("e")).unwrap();
        let mut other = Registry::open(&paths, &write::access(&paths, false)).unwrap();
        other.set_pinned(&work.join("c"), true).unwrap();
        other.register_project(&work.join("e")).unwrap();
        drop(other);
        r.ui.run_script(ScriptAction::OverviewTitle("B two".into()), &mut r.cx);
        no_error(&r);
        assert_eq!(record(&paths, &work.join("b")).and_then(|r| r.title).as_deref(), Some("B two"));
        assert!(record(&paths, &work.join("c")).is_some_and(|r| r.pinned), "the outside pin is not erased");
        assert!(record(&paths, &work.join("e")).is_some(), "the outside project is not erased");
    }
}
