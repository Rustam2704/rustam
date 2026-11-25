//! The dialog of a new project ("+" over the project list, Ctrl+Shift+N, "New project here…" of a project's menu): a folder
//! is made (or an existing one taken) and added to the registry. Taken from the old hub's `new_project.rs` and the caller
//! in its `window.rs`: the parent folder (the first root of the config or the home folder; the project's own folder for
//! "New project here…"), the folder name, the preview "Will create …", "Start a session", the live checks with their
//! texts, "Register existing folder", the checks again at Create, then the folder, the registration, the project shown
//! and, when asked, a session started in it. "Choose…" next to the parent field opens the system's folder chooser
//! (`picker.rs`).
//!
//! Who owns what:
//! - the form (the texts, the focus, the flag, the line under the fields): `Form`, held by `Dialog::NewProject` in
//!   `Ui.dialog`. The live checks run on every edit (`Form::sync`, called by the dialog after an edit), never on a timer;
//! - the right to write and the registry open for writing: the window's one owner, `Ui.registry` (`registry.rs`); Create
//!   writes through it like every other writer, so a project it adds is in the one copy the next write saves. Without
//!   the right Create is dimmed and the dialog says the owner's reason;
//! - Create itself: `Ui::submit_new_project` — a failed step stays in the dialog's line, a passed one closes it;
//! - the selection of the new project: `NewProject.want`, resolved by the first model that holds the folder
//!   (`Ui::resolve_new_project`, called from `apply_model`): the registry's file changes, the window's watch brings
//!   the new model, the project is chosen.
use std::path::{Path, PathBuf};
use super::Ui;
use super::dialog::Dialog;
use super::new_session::Field;
use crate::app::Cx;

/// `focus` of the form: the parent folder, the name, "Start a session", Cancel, Create.
pub const FOCUS_CHECK: usize = 2;
pub const FOCUS_CANCEL: usize = 3;

pub fn validate_name(name: &str) -> Result<(), &'static str> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Enter a folder name");
    }
    if name == "." || name == ".." || name.contains(['/', '\0']) {
        return Err("Name must be a single folder name");
    }
    Ok(())
}

/// The home folder (`/` when it is not known).
pub fn home() -> PathBuf { std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from) }

/// The folder the dialog makes. "~" and "~/…" are the home folder; "~name" is an ordinary (relative) name, not somebody's
/// home under ours.
pub fn target_path(parent: &str, name: &str) -> PathBuf {
    let parent = parent.trim();
    let parent = match parent.strip_prefix('~').filter(|rest| rest.is_empty() || rest.starts_with('/')) {
        Some(rest) => home().join(rest.trim_start_matches('/')),
        None => PathBuf::from(parent),
    };
    parent.join(name.trim())
}

/// The project the dialog made, chosen when a model holds it; `from`: the project selected at Create (another choice of
/// the owner in between drops the wish).
pub struct Want { pub dir: PathBuf, pub from: u64 }

#[derive(Default)]
pub struct NewProject { pub want: Option<Want> }

/// The line under the fields: an error (red) or a remark ("Folder already exists" of an existing folder).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note { pub text: String, pub error: bool }

#[derive(Clone, Debug)]
pub struct Form {
    pub fields: [Field; 2],
    pub start_session: bool,
    pub focus: usize,
    /// "Will create {path}".
    pub preview: String,
    pub note: Option<Note>,
    /// The folder is there already: Create registers it.
    pub exists: bool,
    /// Why Create is off (no right to write).
    pub denied: Option<String>,
    /// The folder chooser is open for the parent field: the number of its request and its owner's side (see `picker.rs`).
    pub choosing: Option<super::picker::Choosing>,
    /// The texts at the last check.
    seen: [String; 2],
    /// The text of the parent field the file system was last asked about, and whether that folder is there.
    parent_there: Option<(String, bool)>,
}

fn field(label: &'static str, placeholder: &'static str, text: &str) -> Field { Field::new(label, placeholder, text) }

impl Form {
    pub fn new(parent: &Path, denied: Option<String>) -> Self {
        let parent = parent.display().to_string();
        let mut form = Form { fields: [field("Parent folder", "/path/to/parent", &parent), field("Folder name", "project-folder", "")], start_session: true, focus: 1, preview: String::new(), note: None, exists: false, denied, choosing: None, seen: [parent, String::new()], parent_there: None };
        form.check();
        form
    }
    pub fn text(&self, k: usize) -> String { self.fields[k].editor.text() }
    pub fn create_label(&self) -> &'static str { if self.exists { "Register existing folder" } else { "Create" } }
    /// The live checks of the original, in its order (an untouched name is not an error yet: Create reports it).
    fn check(&mut self) {
        let (parent, name) = (self.text(0), self.text(1));
        let target = target_path(&parent, &name);
        self.preview = format!("Will create {}", target.display());
        self.exists = false;
        let note = |text: &str, error: bool| Some(Note { text: text.to_owned(), error });
        // The file system: the parent once per text of the parent field, the target (it changes with every letter of
        // the name) by one look.
        if self.parent_there.as_ref().is_none_or(|(text, _)| *text != parent) {
            self.parent_there = Some((parent.clone(), target_path(&parent, "").is_dir()));
        }
        let parent_there = self.parent_there.as_ref().is_some_and(|(_, there)| *there);
        self.note = if name.trim().is_empty() {
            None
        } else if let Err(message) = validate_name(&name) {
            note(message, true)
        } else if !parent_there {
            note("Parent folder does not exist", true)
        } else {
            match std::fs::metadata(&target) {
                Ok(meta) if meta.is_dir() => { self.exists = true; note("Folder already exists", false) }
                Ok(_) => note("Folder already exists", true),
                Err(_) => None,
            }
        };
    }
    /// After every edit: the checks run again (and an error of Create goes).
    pub fn sync(&mut self) {
        let now = [self.text(0), self.text(1)];
        if now == self.seen { return; }
        self.seen = now;
        self.check();
    }
    pub fn set_text(&mut self, k: usize, text: &str) {
        self.put(k, text);
        self.focus = k;
    }
    /// Field `k` takes `text` as if it was typed (the checks run), the keyboard stays where it is.
    pub fn put(&mut self, k: usize, text: &str) {
        self.fields[k].editor.set_text(text.split(['\r', '\n']).next().unwrap_or(""));
        self.sync();
    }
}

impl Ui {
    /// Open the dialog. `parent`: the project's folder ("New project here…"); otherwise the first root of the config or
    /// the home folder. True: something changed on screen.
    pub(super) fn open_new_project(&mut self, parent: Option<PathBuf>, cx: &mut Cx) -> bool {
        let parent = parent.or_else(|| self.settings.first_root.clone()).unwrap_or_else(home);
        let form = Form::new(&parent, self.registry.why_off().map(str::to_owned));
        self.open_dialog(Dialog::NewProject(Box::new(form)), cx);
        true
    }
    /// "New project here…" of the project `id` (the script's `new-project-here N` too).
    pub(super) fn open_new_project_here(&mut self, id: u64, cx: &mut Cx) -> bool {
        let Some(dir) = self.project_dir(id) else { return false };
        self.open_new_project(Some(dir), cx)
    }
    /// The script's `dialog-field N TEXT` on this dialog.
    pub(super) fn project_set_field(&mut self, k: usize, text: &str) -> bool {
        let Some(Dialog::NewProject(form)) = self.dialog.as_mut().filter(|_| k < 2) else { return false };
        form.set_text(k, text);
        true
    }
    /// The checks of Create, then the folder and the registration; the made folder (canonical) or where its failure is said.
    fn create_project(&mut self, parent: &str, name: &str) -> Result<PathBuf, Failed> {
        validate_name(name).map_err(|e| Failed::Check(e.into()))?;
        let target = target_path(parent, name);
        if !target.parent().is_some_and(Path::is_dir) { return Err(Failed::Check("Parent folder does not exist".into())); }
        let registry = self.registry.sink().map_err(|e| Failed::Check(format!("Could not register project: {e}")))?;
        if let Some(reason) = registry.registration_blocker(&target) { return Err(Failed::Check(format!("Cannot be a project: {reason}"))); }
        if target.exists() && !target.is_dir() { return Err(Failed::Check("Folder already exists".into())); }
        std::fs::create_dir_all(&target).map_err(|e| Failed::Folder(format!("Could not create folder: {e}")))?;
        let path = std::fs::canonicalize(&target).unwrap_or(target);
        registry.register_project(&path).map_err(|e| Failed::Register(format!("Could not register project: {e}")))?;
        Ok(path)
    }
    /// Create (the button, Enter in a field): a failed check stays in the dialog as its line, a folder that could not be
    /// made is a toast over the dialog that stays, a failed registration a toast after it closed (the old hub's
    /// `new_project.rs:204-206` and `window.rs:241-243`); a passed one closes it, the project is chosen and, with "Start a
    /// session", a session starts in it the way "+" of the session column starts one.
    pub(super) fn submit_new_project(&mut self, cx: &mut Cx) {
        let Some(Dialog::NewProject(form)) = &self.dialog else { return };
        if form.denied.is_some() { return; }
        let (parent, name, start) = (form.text(0), form.text(1), form.start_session);
        match self.create_project(&parent, &name) {
            Err(Failed::Check(text)) => if let Some(Dialog::NewProject(form)) = self.dialog.as_mut() { form.note = Some(Note { text, error: true }); },
            Err(Failed::Folder(text)) => self.toast_error(text, cx),
            Err(Failed::Register(text)) => {
                self.close_dialog(cx);
                self.toast_error(text, cx);
            }
            Ok(dir) => {
                self.close_dialog(cx);
                self.new_project.want = Some(Want { dir: dir.clone(), from: self.state.selected_project });
                self.resolve_new_project(cx);
                if start {
                    // The id the project gets in the model (`data::path_id` of the registry's canonical path).
                    let id = self.model.projects.iter().find(|p| p.dir == dir).map_or_else(|| super::data::stable_id(&dir.display().to_string()), |p| p.id);
                    self.begin(dir, id, None, None, None, cx);
                }
            }
        }
        self.rebuild(cx);
    }
    /// The project the dialog made is chosen as soon as the model holds it (unless the owner chose another one since).
    pub(super) fn resolve_new_project(&mut self, cx: &mut Cx) {
        let Some(want) = &self.new_project.want else { return };
        if self.state.selected_project != want.from { self.new_project.want = None; return; }
        let Some(id) = self.model.projects.iter().find(|p| p.dir == want.dir).map(|p| p.id) else { return };
        self.new_project.want = None;
        if self.select_project(id, cx) { self.persist_project(); }
    }
}

/// Where a failed Create is said: a check as the dialog's line, the folder not made and the registration that failed
/// as toasts (`submit_new_project`).
enum Failed { Check(String), Folder(String), Register(String) }

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use rustam_tree::Key;
    use super::super::dialog::{Dialog, button_key};
    use super::super::foreign::tests::{Rig, click, rig};
    use super::super::model::{ProjectRow, Status};
    use super::super::{ScriptAction, parse_script};
    use super::super::registry::{Gate, Sink};
    use super::*;
    use std::io;
    use crate::app::Content;
    use crate::wl::input::{InputEvent, Modifiers};

    /// The registry's copy: the registered folders, and the folders it refuses (the other calls are not this dialog's).
    #[derive(Clone, Default)]
    struct Copy { registered: Rc<RefCell<Vec<PathBuf>>>, refused: Rc<RefCell<Vec<PathBuf>>>, broken: Rc<RefCell<bool>> }
    impl Sink for Copy {
        fn set_pinned(&mut self, _: &Path, _: bool) -> io::Result<()> { Ok(()) }
        fn set_archived(&mut self, _: &Path, _: bool) -> io::Result<()> { Ok(()) }
        fn set_title(&mut self, _: &Path, _: Option<String>) -> io::Result<()> { Ok(()) }
        fn set_summary(&mut self, _: &Path, _: String) -> io::Result<()> { Ok(()) }
        fn move_pinned(&mut self, _: &Path, _: usize) -> io::Result<()> { Ok(()) }
        fn set_session_name(&mut self, _: &str, _: String) -> io::Result<()> { Ok(()) }
        fn delete_session(&mut self, _: &str, _: bool, _: &[rustam_data::store::BgSession]) -> io::Result<PathBuf> { Ok(PathBuf::new()) }
        fn project_delete_blocker(&mut self, _: &Path, _: &[rustam_data::store::BgSession]) -> Option<String> { None }
        fn delete_project(&mut self, _: &Path, _: &[rustam_data::store::BgSession]) -> io::Result<usize> { Ok(0) }
        fn move_session(&mut self, _: &str, _: &Path, _: &[String]) -> io::Result<PathBuf> { Ok(PathBuf::new()) }
        fn apply_generated_summary(&mut self, _: &Path, _: &str, _: &str) -> io::Result<bool> { Ok(false) }
        fn set_claude_summary(&mut self, _: &Path, _: String) -> io::Result<()> { Ok(()) }
        fn missing_summaries(&mut self) -> io::Result<Vec<PathBuf>> { Ok(Vec::new()) }
        fn registration_blocker(&mut self, path: &Path) -> Option<String> { self.refused.borrow().iter().any(|r| path.starts_with(r)).then(|| "this folder is hidden by `exclude` in config.toml".into()) }
        fn register_project(&mut self, path: &Path) -> io::Result<()> {
            if *self.broken.borrow() { return Err(io::Error::other("disk full")); }
            self.registered.borrow_mut().push(path.to_path_buf());
            Ok(())
        }
        fn set_icon(&mut self, _: &Path, _: Option<String>) -> io::Result<()> { Ok(()) }
        fn touch_opened(&mut self, path: &Path) -> io::Result<()> { self.registered.borrow_mut().push(path.to_path_buf()); Ok(()) }
    }
    fn granted(r: &mut Rig) -> Copy {
        let copy = Copy::default();
        let c = copy.clone();
        r.ui.registry = Gate::granted(Box::new(move || Ok(Box::new(c.clone()) as Box<dyn Sink>)));
        copy
    }
    fn form(r: &Rig) -> &Form { match r.ui.dialog.as_ref() { Some(Dialog::NewProject(f)) => f, other => panic!("no form: {other:?}") } }
    fn run(r: &mut Rig, line: &str) { for a in parse_script(line).unwrap() { r.ui.run_script(a, &mut r.cx); } }
    fn key(keysym: u32, mods: Modifiers) -> InputEvent {
        let unshifted = if (0x41..=0x5a).contains(&keysym) { keysym + 32 } else { keysym };
        InputEvent::Key { raw: 21, keysym, unshifted, base: unshifted, keypad: false, text: None, mods, pressed: true, repeat: false }
    }
    fn note(r: &Rig) -> Option<(String, bool)> { form(r).note.as_ref().map(|n| (n.text.clone(), n.error)) }
    /// A parent folder of its own in the test's folder, the project's folder beside it.
    fn parent(r: &Rig) -> PathBuf { let d = r.dir.parent().unwrap().join("parent"); std::fs::create_dir_all(&d).unwrap(); d }

    fn home_row(dir: &Path) -> ProjectRow {
        ProjectRow { id: 77, name: "home".into(), path: "~".into(), dir: dir.to_path_buf(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: None }
    }

    #[test]
    fn at_start_the_home_folder_is_registered_and_selected_as_the_old_hub_does() {
        let mut r = rig("np-home");
        let home = r.dir.parent().unwrap().join("home");
        let first = r.ui.state.selected_project;
        // Without the right nothing is written and nothing selected: home is not a project yet.
        r.ui.start_home(&home, false, &mut r.cx);
        assert_eq!((r.ui.state.selected_project, r.ui.new_project.want.is_none()), (first, true));
        // With it the folder is registered; the selection waits for the model that holds it.
        let copy = granted(&mut r);
        r.ui.start_home(&home, false, &mut r.cx);
        assert_eq!(*copy.registered.borrow(), vec![home.clone()]);
        assert_eq!(r.ui.state.selected_project, first, "not selected before the model holds it");
        let mut model = r.ui.model.clone();
        model.projects.push(home_row(&home));
        r.ui.apply_model(model, &mut r.cx);
        assert_eq!(r.ui.state.selected_project, 77, "the home project, once listed");
        // Listed already: not written again, selected at once; a project of the last run keeps its place.
        r.ui.state.selected_project = first;
        r.ui.start_home(&home, true, &mut r.cx);
        assert_eq!((r.ui.state.selected_project, copy.registered.borrow().len()), (first, 1));
        r.ui.start_home(&home, false, &mut r.cx);
        assert_eq!((r.ui.state.selected_project, copy.registered.borrow().len()), (77, 1));
    }

    /// The parent folder is asked about when the parent's text changes, not for every letter of the name (Create asks
    /// again: `create_project`).
    #[test]
    fn the_parent_is_looked_at_once_per_text_not_per_letter_of_the_name() {
        let r = rig("np-look");
        let gone = r.dir.parent().unwrap().join("gone-parent");
        std::fs::create_dir_all(&gone).unwrap();
        let mut form = Form::new(&gone, None);
        form.put(1, "a");
        assert_eq!(form.note, None);
        std::fs::remove_dir(&gone).unwrap();
        form.put(1, "ab");
        assert_eq!(form.note, None, "a letter of the name did not ask about the parent again");
        form.put(0, &format!("{}/", gone.display()));
        assert_eq!(form.note.map(|n| (n.text, n.error)), Some(("Parent folder does not exist".to_owned(), true)), "a new text of the parent is looked at");
    }
    #[test]
    fn every_check_says_its_own_text_and_an_existing_folder_is_registered() {
        let mut r = rig("np-checks");
        let copy = granted(&mut r);
        let p = parent(&r);
        std::fs::create_dir_all(p.join("there")).unwrap();
        std::fs::write(p.join("file"), "x").unwrap();
        run(&mut r, &format!("new-project;dialog-field 0 {}", p.display()));
        assert_eq!((note(&r), form(&r).create_label()), (None, "Create"), "an untouched name is no error yet");
        for (name, text, error) in [("a/b", "Name must be a single folder name", true), ("..", "Name must be a single folder name", true), (".", "Name must be a single folder name", true),
            ("there", "Folder already exists", false), ("file", "Folder already exists", true)] {
            run(&mut r, &format!("dialog-field 1 {name}"));
            assert_eq!(note(&r), Some((text.to_string(), error)), "{name}");
        }
        run(&mut r, "dialog-field 1 there");
        assert_eq!(form(&r).create_label(), "Register existing folder");
        assert_eq!(form(&r).preview, format!("Will create {}", p.join("there").display()));
        run(&mut r, "dialog-field 1 fresh");
        assert_eq!((note(&r), form(&r).create_label()), (None, "Create"));
        run(&mut r, "dialog-field 0 /nonexistent/t-np");
        assert_eq!(note(&r), Some(("Parent folder does not exist".to_string(), true)));
        // At Create: the empty name, the refused folder.
        run(&mut r, &format!("dialog-field 0 {};dialog-field 1  ;dialog-key enter", p.display()));
        assert_eq!(note(&r), Some(("Enter a folder name".to_string(), true)));
        copy.refused.borrow_mut().push(p.join("hidden"));
        run(&mut r, "dialog-field 1 hidden;dialog-key enter");
        assert_eq!(note(&r), Some(("Cannot be a project: this folder is hidden by `exclude` in config.toml".to_string(), true)));
        run(&mut r, "dialog-field 1 file;dialog-key enter");
        assert_eq!(note(&r), Some(("Folder already exists".to_string(), true)));
        assert!(copy.registered.borrow().is_empty() && !p.join("hidden").exists() && r.ui.dialog.is_some());
        // The existing folder is registered as it is.
        run(&mut r, "dialog-field 1 there;dialog-key enter");
        assert_eq!(*copy.registered.borrow(), vec![p.join("there").canonicalize().unwrap()]);
        assert!(r.ui.dialog.is_none());
    }
    #[test]
    fn create_makes_the_folder_registers_it_chooses_it_and_starts_a_session_when_asked() {
        let mut r = rig("np-create");
        let copy = granted(&mut r);
        let p = parent(&r);
        run(&mut r, &format!("new-project;dialog-field 0 {};dialog-field 1 made;dialog-key enter", p.display()));
        let made = p.join("made").canonicalize().expect("the folder was made");
        assert_eq!(*copy.registered.borrow(), vec![made.clone()]);
        assert!(r.ui.dialog.is_none());
        {
            let started = r.started.borrow();
            assert_eq!(started.len(), 1, "\"Start a session\" is on by default");
            assert_eq!((started[0].project_dir.clone(), started[0].launch_name.as_str()), (made.clone(), "made-1"));
        }
        // The watch brings the model with the project: it is chosen.
        let mut model = r.ui.model.clone();
        model.projects.push(ProjectRow { id: 77, name: "made".into(), path: "/made".into(), dir: made.clone(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: None });
        r.ui.apply_model(model, &mut r.cx);
        assert_eq!((r.ui.state.selected_project, r.ui.state.selected_session), (77, None));
        // Without the flag: no session.
        let mut r = rig("np-nostart");
        let copy = granted(&mut r);
        let p = parent(&r);
        run(&mut r, &format!("new-project;dialog-field 0 {};dialog-field 1 quiet;dialog-key tab;dialog-key space", p.display()));
        assert!(!form(&r).start_session, "Space on the flag turned it off");
        // Enter on the flag neither turns it over nor creates the project: the dialog stays as it is (the old hub's rule).
        run(&mut r, "dialog-key enter");
        assert!(!form(&r).start_session && !p.join("quiet").exists(), "Enter on the flag does nothing");
        click(&mut r, button_key(2));
        assert!(form(&r).start_session, "a click turns it back on");
        click(&mut r, button_key(2));
        click(&mut r, button_key(1));
        assert!(p.join("quiet").is_dir() && copy.registered.borrow().len() == 1);
        assert!(r.started.borrow().is_empty() && r.ui.dialog.is_none());
    }
    /// The old hub says a folder it could not make in a toast over the dialog that stays, and a registration that failed in
    /// a toast after the dialog closed — not as the dialog's line.
    #[test]
    fn a_folder_not_made_and_a_failed_registration_are_toasts_as_in_the_old_hub() {
        use std::os::unix::fs::PermissionsExt;
        let mut r = rig("np-fail");
        let copy = granted(&mut r);
        let p = parent(&r);
        let shut = p.join("shut");
        std::fs::create_dir_all(&shut).unwrap();
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o555)).unwrap();
        run(&mut r, &format!("new-project;dialog-field 0 {};dialog-field 1 inner;dialog-key enter", shut.display()));
        let made = shut.join("inner").exists();
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o755)).unwrap();
        if made { eprintln!("skipped: a read-only folder is writable here"); return; }
        let toast = r.ui.toasts.current().map(|(t, e)| (t.to_owned(), e));
        assert!(toast.as_ref().is_some_and(|(t, e)| t.starts_with("Could not create folder: ") && *e), "{toast:?}");
        assert_eq!((note(&r), copy.registered.borrow().len()), (None, 0), "no line in the dialog, nothing registered");
        assert!(r.ui.dialog.is_some(), "the dialog stays");
        let mut r = rig("np-fail-register");
        let copy = granted(&mut r);
        let p = parent(&r);
        *copy.broken.borrow_mut() = true;
        run(&mut r, &format!("new-project;dialog-field 0 {};dialog-field 1 made;dialog-key enter", p.display()));
        assert!(p.join("made").is_dir() && r.ui.dialog.is_none(), "the folder was made, the dialog closed");
        assert_eq!(r.ui.toasts.current(), Some(("Could not register project: disk full", true)));
        assert!(r.started.borrow().is_empty(), "no session in a project that is not registered");
    }
    #[test]
    fn without_the_right_create_is_dimmed_and_nothing_is_made() {
        let mut r = rig("np-denied");
        r.ui.registry = Gate::off("no right here");
        let p = parent(&r);
        run(&mut r, &format!("new-project;dialog-field 0 {};dialog-field 1 nope", p.display()));
        assert_eq!(form(&r).denied.as_deref(), Some("no right here"));
        assert!(r.ui.laid.get(Key::from_text("dialog").child_text("denied")).is_some(), "the reason is shown");
        assert!(r.ui.laid.get(button_key(1)).is_some_and(|b| b.behave.disabled), "Create is dimmed");
        click(&mut r, button_key(1));
        run(&mut r, "dialog-field 1 nope;dialog-key enter");
        assert!(!p.join("nope").exists() && r.ui.dialog.is_some() && r.started.borrow().is_empty());
    }
    #[test]
    fn the_button_the_chord_and_the_menu_open_it_and_esc_and_cancel_leave_nothing() {
        let mut r = rig("np-open");
        let copy = granted(&mut r);
        r.ui.settings.first_root = Some(PathBuf::from("/srv/roots"));
        click(&mut r, Key::from_text("new-project"));
        assert_eq!((form(&r).text(0), form(&r).text(1), form(&r).focus), ("/srv/roots".to_string(), String::new(), 1), "the first root; the name has the keyboard");
        run(&mut r, "dialog-field 1 gone;dialog-key esc");
        assert!(r.ui.dialog.is_none() && !r.cx.take_quit());
        r.ui.settings.first_root = None;
        run(&mut r, "new-project");
        assert_eq!(PathBuf::from(form(&r).text(0)), home(), "no root: the home folder");
        click(&mut r, button_key(0));
        assert!(r.ui.dialog.is_none(), "Cancel closes it");
        r.ui.focus_term = true;
        r.ui.event(key(0x4e, Modifiers { ctrl: true, shift: true, ..Modifiers::default() }), &mut r.cx);
        assert!(matches!(r.ui.dialog, Some(Dialog::NewProject(_))), "Ctrl+Shift+N opens it with the focus in the terminal");
        assert!(r.ui.swallowed.contains(&21), "the key was the window's: it does not go on to the terminal");
        run(&mut r, "dialog-key esc;menu project 0;menu-item 3");
        assert_eq!(form(&r).text(0), r.dir.display().to_string(), "New project here…: the project's folder");
        run(&mut r, "dialog-key esc;new-project-here 0");
        assert_eq!(form(&r).text(0), r.dir.display().to_string());
        run(&mut r, "dialog-key esc");
        assert!(copy.registered.borrow().is_empty() && r.started.borrow().is_empty() && !r.dir.parent().unwrap().join("gone").exists());
        assert!(matches!(parse_script("new-project;new-project-here 2;dialog-key space").unwrap().as_slice(), [ScriptAction::NewProject, ScriptAction::NewProjectHere(2), ScriptAction::DialogKey(0x20)]));
        assert!(parse_script("new-project-here x").is_err());
    }
    #[test]
    fn names_and_the_tilde_as_in_the_old_hub() {
        assert_eq!(validate_name(""), Err("Enter a folder name"));
        assert_eq!(validate_name("child/path"), Err("Name must be a single folder name"));
        assert_eq!(validate_name("a\0b"), Err("Name must be a single folder name"));
        assert_eq!(validate_name("good-project"), Ok(()));
        assert_eq!(target_path("~/work", "project"), home().join("work/project"));
        assert_eq!(target_path(" ~ ", " project "), home().join("project"));
        assert_eq!(target_path("~alice/work", "project"), PathBuf::from("~alice/work/project"));
    }
}
