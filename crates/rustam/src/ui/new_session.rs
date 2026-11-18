//! The dialog of a new session ("+", "New session" of the overview page, Ctrl+Shift+N): the folder, the name and the
//! program (Claude Code or Codex) are chosen before anything starts. Taken from the old hub's `new_session.rs`: the two
//! fields, the default name that follows the folder until the owner has touched it, `~` in the folder, the checks of the
//! name and of the folder, "name already running in this folder", "Choose…" of the folder (the system's folder chooser,
//! `picker.rs`). Added here: the program switch.
//!
//! Who owns what:
//! - the form (the texts, the focus, the program, the error under the fields): `Form`, held by `Dialog::Form` in `Ui.dialog`;
//! - the default names: `Form::default_name`, counted from a snapshot of the projects and of the launch counters taken when
//!   the dialog opened (the dialog has no way to ask the window);
//! - the checks that need the window (the state file, the live sessions, the model) and the start itself: `Ui::submit_new_session`,
//!   which keeps the dialog open with the error when a check fails and closes it when the start is asked for;
//! - the start: `launch.rs` (`begin_program`); the dialog adds nothing to it. The quick path without a dialog stays: the script's
//!   `new-session` is `Ui::launch`.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use rustam_edit::Editor;
use super::Ui;
use super::dialog::{Dialog, Geom};
use crate::app::Cx;

/// The program the new session runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Program { Claude, Codex }

/// One line of the form: its caption, its text and where the caret is (measured when the window is rebuilt).
#[derive(Clone, Debug)]
pub struct Field { pub label: &'static str, pub editor: Editor, pub geom: Geom }
impl Field {
    fn new(label: &'static str, text: &str) -> Self {
        let mut editor = Editor::new();
        editor.set_text(text);
        Field { label, editor, geom: Geom::default() }
    }
}

/// `focus`: 0 the folder, 1 the name, 2 the program, 3 Cancel, 4 Start, `dialog::FOCUS_CHOOSE` "Choose…" of the folder.
#[derive(Clone, Debug)]
pub struct Form {
    pub fields: [Field; 2],
    pub program: Program,
    pub error: Option<String>,
    pub focus: usize,
    /// The folder chooser is open for the folder field: the number of its request (see `picker.rs`).
    pub choosing: Option<u64>,
    /// The name the form itself wrote last: while the name field still holds it, a new folder brings a new name.
    last_auto: String,
    /// The texts at the last `sync`: what an edit is told from.
    seen: [String; 2],
    projects: Vec<(PathBuf, String)>,
    counters: BTreeMap<String, u32>,
}

/// `~` and `~/…` are the home folder (blanks around a typed path are never part of it).
pub fn expand(raw: &str) -> PathBuf {
    let raw = raw.trim();
    match raw.strip_prefix('~') {
        Some(rest) => std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from).join(rest.trim_start_matches('/')),
        None => PathBuf::from(raw),
    }
}

impl Form {
    pub fn new(folder: String, projects: Vec<(PathBuf, String)>, counters: BTreeMap<String, u32>) -> Self {
        let mut form = Form { fields: [Field::new("Folder", &folder), Field::new("Name", "")], program: Program::Claude, error: None, focus: 1, choosing: None, last_auto: String::new(), seen: [folder.clone(), String::new()], projects, counters };
        let name = form.default_name(&folder);
        form.fields[1].editor.set_text(&name);
        form.fields[1].editor.select_all();
        form.seen[1].clone_from(&name);
        form.last_auto = name;
        form
    }
    pub fn text(&self, k: usize) -> String { self.fields[k].editor.text() }
    /// The project (or the folder's own name) the launch names of this folder are counted under.
    pub fn base_name(&self, dir: &Path) -> String {
        self.projects.iter().filter(|(p, _)| dir.starts_with(p)).max_by_key(|(p, _)| p.as_os_str().len()).map(|(_, name)| name.clone())
            .or_else(|| dir.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_else(|| "session".to_owned())
    }
    /// The next name of this folder: `<project>-r<N>`, N one more than the counter of the state file.
    pub fn default_name(&self, folder: &str) -> String {
        let base = self.base_name(&expand(folder));
        format!("{base}-r{}", self.counters.get(&base).copied().unwrap_or(0) + 1)
    }
    /// The name field still holds what the form wrote: the launch takes the next number of the counter.
    pub fn name_is_default(&self) -> bool { self.text(1).trim() == self.last_auto }
    /// After every edit: an edited folder brings its default name (unless the name was touched), any edit clears the error.
    pub fn sync(&mut self) {
        let now = [self.text(0), self.text(1)];
        if now == self.seen { return; }
        self.error = None;
        if now[0] != self.seen[0] && now[1] == self.last_auto {
            let next = self.default_name(&now[0]);
            self.fields[1].editor.set_text(&next);
            self.last_auto.clone_from(&next);
            self.seen = [now[0].clone(), next];
        } else {
            self.seen = now;
        }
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

/// What a start needs once the checks passed.
struct Checked { dir: PathBuf, project_id: u64, base: String, launch_name: Option<String> }

impl Ui {
    /// Open the dialog on the folder of the selected project. True: something changed on screen.
    pub(super) fn open_new_dialog(&mut self, cx: &mut Cx) -> bool {
        let folder = self.selected_dir().map(|d| d.display().to_string()).unwrap_or_default();
        let projects = self.model.projects.iter().filter(|p| !p.dir.as_os_str().is_empty()).map(|p| (p.dir.clone(), p.name.clone())).collect();
        self.open_dialog(Dialog::Form(Box::new(Form::new(folder, projects, self.link.name_counters()))), cx);
        true
    }
    /// The script's `dialog-field N TEXT`.
    pub(super) fn dialog_set_field(&mut self, k: usize, text: &str) -> bool {
        let Some(Dialog::Form(form)) = self.dialog.as_mut().filter(|_| k < 2) else { return false };
        form.set_text(k, text);
        true
    }
    /// The script's `dialog-program codex|claude`.
    pub(super) fn dialog_set_program(&mut self, program: Program) -> bool {
        let Some(Dialog::Form(form)) = self.dialog.as_mut() else { return false };
        form.program = program;
        true
    }
    fn check_new_session(&self, form: &Form) -> Result<Checked, String> {
        let name = form.text(1).trim().to_owned();
        if name.is_empty() { return Err("Name must not be empty".into()); }
        if name.contains(char::is_whitespace) || name.contains('/') { return Err("Name must not contain spaces or '/' (it is used for @mentions)".into()); }
        let typed = expand(&form.text(0));
        // an empty field or a bare name would be a folder relative to wherever the window was started from
        if !typed.is_absolute() { return Err("Folder must be a full path (it may start with ~)".into()); }
        if !typed.is_dir() { return Err("Folder does not exist".into()); }
        let dir = std::fs::canonicalize(&typed).unwrap_or_else(|_| typed.clone());
        if let Some(why) = self.link.cannot_start() { return Err(why.into()); }
        let project = [&dir, &typed].into_iter().find_map(|d| self.model.projects.iter().filter(|p| !p.dir.as_os_str().is_empty() && d.starts_with(&p.dir)).max_by_key(|p| p.dir.as_os_str().len()));
        let mut dirs: Vec<&Path> = vec![dir.as_path(), typed.as_path()];
        dirs.extend(project.map(|p| p.dir.as_path()));
        let live_row = project.is_some_and(|p| self.model.sessions.iter().any(|s| s.project_id == p.id && s.live && s.card.is_none() && s.name == name));
        if live_row || self.link.name_in_use(&dirs, &name) { return Err("A session with this name is already running in this folder".into()); }
        Ok(Checked { project_id: project.map_or(self.state.selected_project, |p| p.id), base: form.base_name(&typed), launch_name: (!form.name_is_default()).then_some(name), dir })
    }
    /// "Start": the checks run here; a failed check stays under the fields, a passed one closes the dialog and starts the session.
    pub(super) fn submit_new_session(&mut self, cx: &mut Cx) {
        let Some(Dialog::Form(form)) = &self.dialog else { return };
        let (program, checked) = (form.program, self.check_new_session(form));
        match checked {
            Err(message) => { if let Some(Dialog::Form(form)) = self.dialog.as_mut() { form.error = Some(message); } }
            Ok(Checked { dir, project_id, base, launch_name }) => {
                self.close_dialog(cx);
                let program = match program { Program::Claude => vec![self.settings.claude_bin.clone()], Program::Codex => vec!["codex".to_owned()] };
                self.begin_program(program, dir, project_id, &base, launch_name, None, None);
            }
        }
        self.rebuild(cx);
    }
}

#[cfg(test)]
mod tests {
    use rustam_tree::Key;
    use super::super::dialog::Dialog;
    use super::super::foreign::tests::{Rig, click, rig};
    use super::super::{ScriptAction, parse_script};
    use super::*;
    use crate::app::Content;
    use crate::wl::input::{InputEvent, Modifiers};

    fn form(r: &Rig) -> &Form { match r.ui.dialog.as_ref() { Some(Dialog::Form(f)) => f, other => panic!("no form: {other:?}") } }
    fn run(r: &mut Rig, line: &str) { for a in parse_script(line).unwrap() { r.ui.run_script(a, &mut r.cx); } }
    fn key(keysym: u32, mods: Modifiers) -> InputEvent {
        let unshifted = if (0x41..=0x5a).contains(&keysym) { keysym + 32 } else { keysym };
        InputEvent::Key { raw: 11, keysym, unshifted, base: unshifted, keypad: false, text: None, mods, pressed: true, repeat: false }
    }
    fn enter(r: &mut Rig) { r.ui.event(key(0xff0d, Modifiers::default()), &mut r.cx); }
    /// A folder next to the project's, so it belongs to no project.
    fn other_folder(r: &Rig, name: &str) -> String { let d = r.dir.parent().unwrap().join(name); std::fs::create_dir_all(&d).unwrap(); d.display().to_string() }

    #[test]
    fn the_dialog_opens_on_the_folder_of_the_project_with_the_next_name_and_the_script_adds_its_actions() {
        let mut r = rig("dlg-open");
        run(&mut r, "new-dialog");
        assert_eq!((form(&r).text(0), form(&r).text(1), form(&r).program), (r.dir.display().to_string(), "p-r1".to_string(), Program::Claude));
        assert!(r.started.borrow().is_empty());
        assert!(matches!(parse_script("new-dialog;dialog-field 1 a b;dialog-program codex;dialog-program claude;new-session").unwrap().as_slice(),
            [ScriptAction::NewDialog, ScriptAction::DialogField(1, t), ScriptAction::DialogProgram(Program::Codex), ScriptAction::DialogProgram(Program::Claude), ScriptAction::NewSession] if t == "a b"));
        assert!(parse_script("dialog-field x y").is_err() && parse_script("dialog-program rust").is_err());
        run(&mut r, "dialog-key esc;new-session");
        assert_eq!(r.started.borrow().len(), 1, "`new-session` is still the quick path without a dialog");
    }
    #[test]
    fn the_plus_button_the_overview_button_and_the_chord_open_it_and_a_terminal_gets_nothing() {
        let mut r = rig("dlg-open2");
        click(&mut r, Key::from_text("new-session"));
        assert!(matches!(r.ui.dialog, Some(Dialog::Form(_))) && r.started.borrow().is_empty());
        run(&mut r, "dialog-key esc");
        assert!(r.ui.dialog.is_none(), "Esc closes it and starts nothing");
        assert!(r.started.borrow().is_empty() && !r.cx.take_quit());
        click(&mut r, Key::from_text("ov-new-session"));
        assert!(matches!(r.ui.dialog, Some(Dialog::Form(_))));
        run(&mut r, "dialog-key esc");
        r.ui.focus_term = true;
        r.ui.event(key(0x6e, Modifiers { ctrl: true, ..Modifiers::default() }), &mut r.cx);
        assert!(matches!(r.ui.dialog, Some(Dialog::Form(_))), "Ctrl+N (as in the old hub) opens it with the focus in the terminal");
        assert!(r.ui.swallowed.contains(&11), "the key was the window's: it does not go on to the terminal");
    }
    #[test]
    fn the_name_follows_the_folder_until_it_is_touched() {
        let mut r = rig("dlg-follow");
        run(&mut r, "new-dialog");
        let (a, b) = (other_folder(&r, "alpha"), other_folder(&r, "beta"));
        run(&mut r, &format!("dialog-field 0 {a}"));
        assert_eq!(form(&r).text(1), "alpha-r1", "a folder that is no project is named after itself");
        run(&mut r, &format!("dialog-field 0 {b}"));
        assert_eq!(form(&r).text(1), "beta-r1", "untouched: it followed the folder again");
        run(&mut r, "dialog-key tab;dialog-key tab");
        assert_eq!(form(&r).focus, 1, "Tab walked from the folder over \"Choose…\" to the name");
        r.ui.event(InputEvent::Key { raw: 12, keysym: 0x7a, unshifted: 0x7a, base: 0x7a, keypad: false, text: Some("z".into()), mods: Modifiers::default(), pressed: true, repeat: false }, &mut r.cx);
        assert_eq!(form(&r).text(1), "beta-r1z", "the typed letter went into the focused name");
        run(&mut r, &format!("dialog-field 0 {a}"));
        assert_eq!(form(&r).text(1), "beta-r1z", "touched: it stays");
    }
    #[test]
    fn a_missing_folder_and_a_taken_name_stay_under_the_fields_and_nothing_starts() {
        let mut r = rig("dlg-errors");
        run(&mut r, "new-dialog;dialog-field 0 /nonexistent/t42-folder");
        enter(&mut r);
        assert_eq!(form(&r).error.as_deref(), Some("Folder does not exist"));
        assert!(r.started.borrow().is_empty());
        run(&mut r, "dialog-field 0 relative/folder");
        enter(&mut r);
        assert_eq!(form(&r).error.as_deref(), Some("Folder must be a full path (it may start with ~)"));
        let p = r.dir.display().to_string();
        run(&mut r, &format!("dialog-field 0 {p};dialog-field 1 s1"));
        assert!(form(&r).error.is_none(), "an edit clears the error");
        enter(&mut r);
        assert_eq!(form(&r).error.as_deref(), Some("A session with this name is already running in this folder"));
        run(&mut r, "dialog-field 1 two words");
        enter(&mut r);
        assert!(form(&r).error.as_deref().is_some_and(|e| e.starts_with("Name must not contain")));
        assert!(r.started.borrow().is_empty() && r.ui.dialog.is_some());
    }
    #[test]
    fn claude_code_starts_as_before_and_codex_without_the_keys_of_claude_code() {
        let mut r = rig("dlg-start");
        run(&mut r, "new-dialog");
        enter(&mut r);
        assert!(r.ui.dialog.is_none());
        {
            let started = r.started.borrow();
            assert_eq!(started.len(), 1);
            assert_eq!(started[0].program, vec!["claude".to_string()]);
            assert_eq!((started[0].launch_name.as_str(), started[0].project_dir.clone()), ("p-r1", r.dir.clone().canonicalize().unwrap()));
        }
        assert_eq!(r.trusted.get(), 1, "Claude Code: the folder is trusted as before");
        let mut r = rig("dlg-codex");
        run(&mut r, "new-dialog;dialog-program codex");
        enter(&mut r);
        let started = r.started.borrow();
        assert_eq!(started.len(), 1);
        assert_eq!(started[0].program, vec!["codex".to_string()]);
        assert!(started[0].plugin_dirs.is_empty() && !started[0].fullscreen && started[0].resume.is_none());
        assert_eq!(started[0].launch_name, "p-r1");
        assert_eq!(r.trusted.get(), 0, "Codex: no trust of Claude Code is written");
    }
    #[test]
    fn a_name_of_the_owner_is_used_as_it_is_and_the_program_row_can_be_clicked() {
        let mut r = rig("dlg-own");
        run(&mut r, "new-dialog;dialog-field 1 mine");
        click(&mut r, Key::from_text("dialog-button").child_number(3));
        assert_eq!(form(&r).program, Program::Codex);
        click(&mut r, Key::from_text("dialog-button").child_number(2));
        assert_eq!(form(&r).program, Program::Claude);
        click(&mut r, Key::from_text("dialog-button").child_number(1));
        assert_eq!(r.started.borrow()[0].launch_name, "mine");
    }
    #[test]
    fn tilde_is_the_home_folder() {
        let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
        assert_eq!(expand("~"), home);
        assert_eq!(expand("  ~/work/x "), home.join("work/x"));
        assert_eq!(expand("/a/b"), PathBuf::from("/a/b"));
    }
}
