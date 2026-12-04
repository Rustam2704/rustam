//! The dialog of a new session ("+", "New session" of the overview page, Ctrl+Shift+N): the folder, the name and the
//! program (Claude Code or Codex) are chosen before anything starts. Taken from the old hub's `new_session.rs`: the two
//! fields, the default name that follows the folder until the owner has touched it, `~` in the folder, the checks of the
//! name and of the folder, "name already running in this folder", "Choose…" of the folder (the system's folder chooser,
//! `picker.rs`), a folder that is not there: Start reads "Create folder and start" and makes it. Added here: the program
//! switch, and the checks run on every edit (the old hub ran them at Start), so the line under the fields says at once
//! what Start would say.
//!
//! Who owns what:
//! - the form (the texts, the focus, the program, the error under the fields): `Form`, held by `Dialog::Form` in `Ui.dialog`;
//! - the default names: `Form::default_name`, by the one rule of the names of new sessions (`store::next_session_name`:
//!   `<folder>-<N>`), counted from a snapshot of the registry's counters and of the names running now, taken when the
//!   dialog opened (`Ui::naming`; the dialog has no way to ask the window);
//! - what the file system says of the folder (there or not, its canonical path — and with it the caption of Start):
//!   `Form::folder`, asked by `Form::sync` only when the folder's text changed (never for a letter of the name, never by
//!   a rebuild) and asked again at Start;
//! - the line under the fields: written by one writer, `Ui::recheck_new_session`, at every rebuild (the one path of the
//!   checks: whatever changed the texts, the model or the launches, the line is the checks' of now; the checks read
//!   memory only). Start's own outcome (a folder that could not be made, a folder gone since the edit) is
//!   `Form::refused`, kept until the next edit and shown by the same writer;
//! - the checks themselves: `Ui::check_new_session`, run by the line's writer and again at Start by
//!   `Ui::submit_new_session`, which makes a missing folder, keeps the dialog open with the error when a check fails and
//!   closes it when the start is asked for;
//! - the start: `launch.rs` (`begin_program`); the dialog adds nothing to it. The quick path without a dialog stays: the script's
//!   `new-session` is `Ui::launch`.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use rustam_edit::Editor;
use super::Ui;
use super::dialog::Dialog;
use crate::app::Cx;
use crate::i18n::{tr, tr_key, trf};

/// The program the new session runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Program { Claude, Codex }

/// One line of the form: its caption and its text (the editor also keeps the scroll its text is drawn with, `dialog_ime`).
#[derive(Clone, Debug)]
/// `placeholder`: the grey text the field shows while it is empty (the old hub's `set_placeholder_text`).
pub struct Field { pub label: &'static str, pub placeholder: &'static str, pub editor: Editor }
impl Field {
    pub(super) fn new(label: &'static str, placeholder: &'static str, text: &str) -> Self {
        let mut editor = Editor::new();
        editor.set_text(text);
        Field { label, placeholder, editor }
    }
}
/// The line under the fields of a new session (the old hub's `hint`, `new_session.rs:61`).
pub const HINT: &str = tr_key("The session starts in the folder; the name is passed as `claude --name` and is used to @-mention this session from other sessions.");

/// `focus`: 0 the folder, 1 the name, 2 the program, 3 Cancel, 4 Start, `dialog::FOCUS_CHOOSE` "Choose…" of the folder.
#[derive(Clone, Debug)]
pub struct Form {
    pub fields: [Field; 2],
    pub program: Program,
    pub error: Option<String>,
    pub focus: usize,
    /// The folder chooser is open for the folder field: the number of its request and its owner's side (see `picker.rs`).
    pub choosing: Option<super::picker::Choosing>,
    /// The name the form itself wrote last: while the name field still holds it, a new folder brings a new name.
    last_auto: String,
    /// The texts at the last `sync`: what an edit is told from.
    seen: [String; 2],
    /// The registry's counters of names by canonical folder, and the (canonical folder, name) pairs running now.
    counters: BTreeMap<PathBuf, u64>,
    running: Vec<(PathBuf, String)>,
    /// The folder is not there: Start reads "Create folder and start" and makes this folder (the old hub's `armed`).
    armed: Option<PathBuf>,
    /// What the file system said of the folder's text (`Folder::look`).
    folder: Folder,
    /// Start's outcome for the texts of now: the line it left, until the next edit (`Ui::submit_new_session`).
    refused: Option<String>,
    /// A field was edited since the dialog opened: from then on the line under the fields says what the checks say. Until
    /// then only Start's outcome is shown, as the old hub's error label stayed hidden until its Start (`new_session.rs:72`).
    touched: bool,
    /// "Continue in new session…": the conversation (Claude Code's id) whose text the started session's input box gets
    /// once it is up; the text is made at Start, as the original's `open_session_with_reference` makes it.
    pub continues: Option<String>,
}

/// The old hub's texts of the checks.
const NOT_THERE: &str = tr_key("Folder does not exist");
const NAME_RUNNING: &str = tr_key("A session with this name is already running in this folder");

/// `~` and `~/…` are the home folder (blanks around a typed path are never part of it).
pub fn expand(raw: &str) -> PathBuf {
    let raw = raw.trim();
    match raw.strip_prefix('~') {
        Some(rest) => std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from).join(rest.trim_start_matches('/')),
        None => PathBuf::from(raw),
    }
}

/// What the file system says of one text of the folder field: the folder as typed (`~` expanded), whether it is a
/// folder, and its canonical path (the typed one when it is not there or cannot be resolved).
#[derive(Clone, Debug, Default)]
struct Folder { text: String, typed: PathBuf, there: bool, dir: PathBuf }
impl Folder {
    /// The one place the form asks the file system about the folder.
    fn look(text: &str) -> Self {
        let typed = expand(text);
        let there = typed.is_dir();
        let dir = if there { std::fs::canonicalize(&typed).unwrap_or_else(|_| typed.clone()) } else { typed.clone() };
        Folder { text: text.to_owned(), typed, there, dir }
    }
}

impl Form {
    pub fn new(folder: String, (counters, running): (BTreeMap<PathBuf, u64>, Vec<(PathBuf, String)>)) -> Self {
        let mut form = Form { fields: [Field::new(tr_key("Folder"), "/path/to/project", &folder), Field::new(tr_key("Name"), tr_key("session name (for @mentions)"), "")], program: Program::Claude, error: None, focus: 1, choosing: None, last_auto: String::new(), seen: [folder.clone(), String::new()], counters, running, armed: None, folder: Folder::default(), refused: None, touched: false, continues: None };
        let name = form.default_name(&folder);
        form.fields[1].editor.set_text(&name);
        form.fields[1].editor.select_all();
        form.seen[1].clone_from(&name);
        form.last_auto = name;
        form.folder = Folder::look(&folder);
        form.arm();
        form
    }
    /// The caption of Start: a folder that is not there is made by it.
    pub fn start_label(&self) -> &'static str { if self.armed.is_some() { tr_key("Create folder and start") } else { tr_key("Start") } }
    /// The rules the form checks by itself, in the old hub's order (the name, then the folder as a full path); passed:
    /// the folder as typed, `~` expanded.
    fn own_check(&self) -> Result<PathBuf, String> {
        let name = self.text(1);
        let name = name.trim();
        if name.is_empty() { return Err(tr("Name must not be empty").into_owned()); }
        if name.contains(char::is_whitespace) || name.contains('/') { return Err(tr("Name must not contain spaces or '/' (it is used for @mentions)").into_owned()); }
        let typed = expand(&self.text(0));
        // an empty field or a bare name would be a folder relative to wherever the window was started from
        if !typed.is_absolute() { return Err(tr("Folder must be a full path (it may start with ~)").into_owned()); }
        Ok(typed)
    }
    /// The caption of Start after an edit, as the old hub's folder `connect_changed` set it: a folder that is not there
    /// is armed (Start makes it).
    fn arm(&mut self) { self.armed = (!self.folder.there).then(|| self.folder.typed.clone()); }
    /// The folder is asked about once more (Start: it may have come or gone since the edit).
    fn look_again(&mut self) { self.folder = Folder::look(&self.text(0)); }
    /// An act on these texts failed (Start, "Choose…"): its line stays until the next edit (`Form::refused`).
    pub(super) fn refuse(&mut self, line: String) { self.refused = Some(line); }
    /// The owner has edited a field of the form (the folder it opened with is not his text).
    pub fn typed(&self) -> bool { self.touched }
    /// The one writer of the line under the fields (`Ui::recheck_new_session`): Start's outcome for these texts, else
    /// what the checks say now once a field was edited (`touched`): a form just opened shows nothing.
    fn show_line(&mut self, line: Option<String>) { self.error = self.refused.clone().or(line.filter(|_| self.touched)); }
    pub fn text(&self, k: usize) -> String { self.fields[k].editor.text() }
    /// The next name of this folder: `<folder>-<N>`, N one more than the registry's counter of the folder, past the names
    /// running in it (`store::next_session_name`).
    pub fn default_name(&self, folder: &str) -> String {
        // No folder, no name: the rule would give "-1" (the stem of nothing).
        if folder.trim().is_empty() { return String::new(); }
        rustam_data::store::next_session_name(&expand(folder), &self.counters, |cwd, name| self.running.iter().any(|(d, n)| d == cwd && n == name))
    }
    /// The name field still holds what the form wrote: the launch counts it as a name of the rule (the window names it
    /// again at the start).
    pub fn name_is_default(&self) -> bool { self.text(1).trim() == self.last_auto }
    /// After every edit: an edited folder brings its default name (unless the name was touched) and is asked about (the
    /// file system is not asked for a letter of the name), Start's outcome goes; the line follows at the rebuild.
    pub fn sync(&mut self) {
        let now = [self.text(0), self.text(1)];
        if now == self.seen { return; }
        self.touched = true;
        if now[0] != self.seen[0] && now[1] == self.last_auto {
            let next = self.default_name(&now[0]);
            self.fields[1].editor.set_text(&next);
            self.last_auto.clone_from(&next);
            self.seen = [now[0].clone(), next];
        } else {
            self.seen = now;
        }
        if self.folder.text != self.seen[0] { self.folder = Folder::look(&self.seen[0]); }
        self.refused = None;
        self.arm();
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
struct Checked { dir: PathBuf, project_id: u64, launch_name: Option<String> }
/// What the checks found: the start can go, the folder is not there (Start makes it), or the line to show.
enum Found { Ready(Checked), Missing(PathBuf), Bad(String) }

impl Ui {
    /// Open the dialog on the folder of the selected project. True: something changed on screen.
    pub(super) fn open_new_dialog(&mut self, cx: &mut Cx) -> bool {
        let folder = self.selected_dir().map(|d| d.display().to_string()).unwrap_or_default();
        self.open_new_dialog_at(folder, None, cx)
    }
    /// Open the dialog on `folder`; `continues`: the conversation whose text the started session's input box gets
    /// ("Continue in new session…").
    pub(super) fn open_new_dialog_at(&mut self, folder: String, continues: Option<String>, cx: &mut Cx) -> bool {
        let mut form = Form::new(folder, self.naming());
        form.continues = continues;
        self.open_dialog(Dialog::Form(Box::new(form)), cx);
        true
    }
    /// The script's `dialog-field N TEXT`.
    pub(super) fn dialog_set_field(&mut self, k: usize, text: &str) -> bool {
        let Some(Dialog::Form(form)) = self.dialog.as_mut().filter(|_| k < 2) else { return false };
        form.set_text(k, text);
        true
    }
    /// The one path of the checks and the one writer of the line under the fields, run by `Ui::rebuild` before the
    /// dialog is drawn: whatever changed the texts (an edit, "Choose…") or what the checks read (a new model, a launch
    /// that ended), the line says what Start would say. Memory only: the folder's facts are the form's (`Form::folder`).
    pub(super) fn recheck_new_session(&mut self) {
        let Some(Dialog::Form(form)) = &self.dialog else { return };
        let line = self.line_of(form);
        if let Some(Dialog::Form(form)) = self.dialog.as_mut() { form.show_line(line); }
    }
    /// The line under the fields for what the form holds now.
    fn line_of(&self, form: &Form) -> Option<String> {
        match self.check_new_session(form) { Found::Ready(_) => None, Found::Missing(_) => Some(tr(NOT_THERE).into_owned()), Found::Bad(text) => Some(text) }
    }
    /// The script's `dialog-program codex|claude`.
    pub(super) fn dialog_set_program(&mut self, program: Program) -> bool {
        let Some(Dialog::Form(form)) = self.dialog.as_mut() else { return false };
        form.program = program;
        true
    }
    /// Every check of the dialog, in the old hub's order (rustam's own "nothing can start here" before the name's).
    fn check_new_session(&self, form: &Form) -> Found {
        let typed = match form.own_check() { Ok(typed) => typed, Err(text) => return Found::Bad(text) };
        if !form.folder.there { return Found::Missing(typed); }
        let name = form.text(1).trim().to_owned();
        let dir = form.folder.dir.clone();
        if let Some(why) = self.link.cannot_start() { return Found::Bad(why.into()); }
        let project = [&dir, &typed].into_iter().find_map(|d| self.model.projects.iter().filter(|p| !p.dir.as_os_str().is_empty() && d.starts_with(&p.dir)).max_by_key(|p| p.dir.as_os_str().len()));
        let mut dirs: Vec<&Path> = vec![dir.as_path(), typed.as_path()];
        dirs.extend(project.map(|p| p.dir.as_path()));
        let live_row = project.is_some_and(|p| self.model.sessions.iter().any(|s| s.project_id == p.id && s.live && s.card.is_none() && s.name == name));
        if live_row || self.link.name_in_use(&dirs, &name) { return Found::Bad(tr(NAME_RUNNING).into_owned()); }
        Found::Ready(Checked { project_id: project.map_or(self.state.selected_project, |p| p.id), launch_name: (!form.name_is_default()).then_some(name), dir })
    }
    /// The folder of Start is not there. As in the old hub: the folder the caption "Create folder and start" was shown
    /// for is made; another one (it went away after the last edit) is only shown and armed — the next Start makes it.
    /// Nothing is made while no session can start. `Err`: the line to show.
    fn make_folder(&mut self, missing: PathBuf) -> Result<(), String> {
        if let Some(why) = self.link.cannot_start() { return Err(why.into()); }
        let Some(Dialog::Form(form)) = self.dialog.as_mut() else { return Err(String::new()) };
        if form.armed.as_ref() != Some(&missing) {
            form.armed = Some(missing);
            return Err(tr(NOT_THERE).into_owned());
        }
        std::fs::create_dir_all(&missing).map_err(|e| trf("Could not create folder: {0}", &[&e]))?;
        form.armed = None;
        Ok(())
    }
    /// "Start": the checks run here; a failed check stays under the fields, a passed one closes the dialog and starts the
    /// session. A folder that is not there is made first (`make_folder`).
    pub(super) fn submit_new_session(&mut self, cx: &mut Cx) {
        let Some(Dialog::Form(form)) = self.dialog.as_mut() else { return };
        form.look_again();
        let Some(Dialog::Form(form)) = &self.dialog else { return };
        let (program, continues, mut found) = (form.program, form.continues.clone(), self.check_new_session(form));
        if let Found::Missing(missing) = found {
            found = match self.make_folder(missing) {
                Err(text) => Found::Bad(text),
                Ok(()) => {
                    if let Some(Dialog::Form(form)) = self.dialog.as_mut() { form.look_again(); }
                    match &self.dialog { Some(Dialog::Form(form)) => self.check_new_session(form), _ => return }
                }
            };
        }
        // Start's outcome stays until the next edit; the line under the fields shows it at the rebuild below.
        match found {
            Found::Missing(_) => { if let Some(Dialog::Form(form)) = self.dialog.as_mut() { form.refused = Some(tr(NOT_THERE).into_owned()); } }
            Found::Bad(message) => { if let Some(Dialog::Form(form)) = self.dialog.as_mut() { form.refused = Some(message); } }
            Found::Ready(Checked { dir, project_id, launch_name }) => {
                self.close_dialog(cx);
                let program = match program { Program::Claude => vec![self.settings.claude_bin.clone()], Program::Codex => vec!["codex".to_owned()] };
                if self.begin_program(program, dir, project_id, launch_name, None, None, cx) && let Some(conversation) = continues { self.continue_at_start(&conversation, cx); }
                // a window of sessions still running waited for this form (`close_all.rs`)
                self.held_due(cx);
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
        assert_eq!((form(&r).text(0), form(&r).text(1), form(&r).program), (r.dir.display().to_string(), "p-1".to_string(), Program::Claude));
        assert!(r.started.borrow().is_empty());
        assert!(matches!(parse_script("new-dialog;dialog-field 1 a b;dialog-program codex;dialog-program claude;new-session").unwrap().as_slice(),
            [ScriptAction::NewDialog, ScriptAction::DialogField(1, t), ScriptAction::DialogProgram(Program::Codex), ScriptAction::DialogProgram(Program::Claude), ScriptAction::NewSession] if t == "a b"));
        assert!(parse_script("dialog-field x y").is_err() && parse_script("dialog-program rust").is_err());
        run(&mut r, "dialog-key esc;new-session");
        assert_eq!(r.started.borrow().len(), 1, "`new-session` is still the quick path without a dialog");
    }
    /// As the old hub's hidden error label: a form just opened says nothing under its fields, even with an empty name; Start
    /// shows the check's line, and so does an edit that leaves the name empty.
    #[test]
    fn the_line_under_the_fields_comes_after_start_or_an_edit_not_on_open() {
        let mut r = rig("dlg-quiet");
        r.ui.open_new_dialog_at(String::new(), None, &mut r.cx);
        assert_eq!((form(&r).text(1).as_str(), form(&r).error.as_deref()), ("", None), "opened with an empty name: no line");
        enter(&mut r);
        assert_eq!(form(&r).error.as_deref(), Some("Name must not be empty"), "Start shows it");
        assert!(r.started.borrow().is_empty());
        run(&mut r, "dialog-key esc;new-dialog");
        assert_eq!((form(&r).text(1).as_str(), form(&r).error.as_deref()), ("p-1", None));
        r.ui.event(key(0xff08, Modifiers::default()), &mut r.cx); // the name is selected whole: Backspace empties it
        assert_eq!((form(&r).text(1).as_str(), form(&r).error.as_deref()), ("", Some("Name must not be empty")), "the edit shows it");
    }
    /// The dialog's default name passes over the names it is given as taken, a saved conversation's among them.
    #[test]
    fn the_default_name_is_not_one_a_saved_conversation_carries() {
        let dir = std::env::temp_dir().join("rustam-k8-form-names").join("p");
        let counters: BTreeMap<PathBuf, u64> = [(dir.clone(), 1)].into();
        let taken = vec![(dir.clone(), "p-2".to_string()), (dir.clone(), "p-3".to_string())];
        let folder = dir.display().to_string();
        assert_eq!(Form::new(folder.clone(), (counters.clone(), taken)).default_name(&folder), "p-4");
        assert_eq!(Form::new(folder.clone(), (counters, Vec::new())).default_name(&folder), "p-2");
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
        r.ui.give_keys(crate::ui::Holder::Terminal);
        r.ui.event(key(0x6e, Modifiers { ctrl: true, ..Modifiers::default() }), &mut r.cx);
        assert!(matches!(r.ui.dialog, Some(Dialog::Form(_))), "Ctrl+N (as in the old hub) opens it with the focus in the terminal");
        assert!(r.ui.swallowed.contains(&11), "the key was the window's: it does not go on to the terminal");
    }
    #[test]
    fn an_empty_folder_has_an_empty_default_name() {
        let mut r = rig("dlg-empty-name");
        run(&mut r, "new-dialog;dialog-field 0 ");
        assert_eq!(form(&r).text(0), "");
        assert_eq!(form(&r).text(1), "", "no folder: no name (not \"-1\")");
    }
    #[test]
    fn the_name_follows_the_folder_until_it_is_touched() {
        let mut r = rig("dlg-follow");
        run(&mut r, "new-dialog");
        let (a, b) = (other_folder(&r, "alpha"), other_folder(&r, "beta"));
        run(&mut r, &format!("dialog-field 0 {a}"));
        assert_eq!(form(&r).text(1), "alpha-1", "a folder that is no project is named after itself");
        run(&mut r, &format!("dialog-field 0 {b}"));
        assert_eq!(form(&r).text(1), "beta-1", "untouched: it followed the folder again");
        run(&mut r, "dialog-key tab;dialog-key tab");
        assert_eq!(form(&r).focus, 1, "Tab walked from the folder over \"Choose…\" to the name");
        r.ui.event(InputEvent::Key { raw: 12, keysym: 0x7a, unshifted: 0x7a, base: 0x7a, keypad: false, text: Some("z".into()), mods: Modifiers::default(), pressed: true, repeat: false }, &mut r.cx);
        assert_eq!(form(&r).text(1), "beta-1z", "the typed letter went into the focused name");
        run(&mut r, &format!("dialog-field 0 {a}"));
        assert_eq!(form(&r).text(1), "beta-1z", "touched: it stays");
    }
    fn line(r: &Rig) -> Option<String> { form(r).error.clone() }
    /// The caption of Start as it is drawn.
    fn start_caption(r: &Rig) -> String {
        fn find(node: &rustam_tree::Node, key: Key) -> Option<&rustam_tree::Node> { if node.key == key { Some(node) } else { node.children.iter().find_map(|c| find(c, key)) } }
        let label = find(&r.ui.root, Key::from_text("dialog-button").child_number(1).child_text("label")).expect("Start is drawn");
        match &label.kind { rustam_tree::Kind::Leaf(rustam_tree::Leaf::Text(spec)) => spec.spans.iter().map(|s| s.text.as_str()).collect(), _ => String::new() }
    }

    #[test]
    fn every_check_says_its_text_while_typing_and_nothing_starts() {
        let mut r = rig("dlg-errors");
        run(&mut r, "new-dialog");
        assert_eq!((line(&r), start_caption(&r).as_str()), (None, "Start"), "the project's own folder: nothing to say");
        let p = r.dir.display().to_string();
        let missing = r.dir.parent().unwrap().join("t42-folder");
        for (folder, name, text) in [
            (p.as_str(), "", "Name must not be empty"),
            (p.as_str(), "two words", "Name must not contain spaces or '/' (it is used for @mentions)"),
            (p.as_str(), "a/b", "Name must not contain spaces or '/' (it is used for @mentions)"),
            ("relative/folder", "ok", "Folder must be a full path (it may start with ~)"),
            (missing.to_str().unwrap(), "ok", "Folder does not exist"),
            (p.as_str(), "s1", "A session with this name is already running in this folder"),
        ] {
            run(&mut r, &format!("dialog-field 0 {folder};dialog-field 1 {name}"));
            assert_eq!(line(&r).as_deref(), Some(text), "{folder} / {name}");
        }
        // A typed letter runs them too: "s1" becomes "s12", which runs nowhere.
        r.ui.event(InputEvent::Key { raw: 12, keysym: 0x32, unshifted: 0x32, base: 0x32, keypad: false, text: Some("2".into()), mods: Modifiers::default(), pressed: true, repeat: false }, &mut r.cx);
        assert_eq!((form(&r).text(1).as_str(), line(&r)), ("s12", None));
        assert!(r.started.borrow().is_empty() && r.ui.dialog.is_some() && !missing.exists());
    }
    /// The window's checks follow the texts whatever changed them: the folder "Choose…" gives, where the name already
    /// runs, shows the warning at once (not at the next edit).
    #[test]
    fn a_folder_from_choose_where_the_name_runs_is_warned_at_once() {
        let mut r = rig("dlg-choose-check");
        let alpha = other_folder(&r, "alpha");
        run(&mut r, &format!("new-dialog;dialog-field 0 {alpha};dialog-field 1 s1"));
        assert_eq!(line(&r), None, "\"s1\" runs in no session of this folder");
        if let Some(Dialog::Form(form)) = r.ui.dialog.as_mut() { form.choosing = Some(crate::ui::picker::Choosing::waiting(7)); }
        r.ui.picked(7, rustam_client::portal::Answer::Chosen(r.dir.clone()), &mut r.cx);
        assert_eq!((form(&r).text(0), form(&r).text(1)), (r.dir.display().to_string(), "s1".to_string()));
        assert_eq!(line(&r).as_deref(), Some(NAME_RUNNING), "the chosen folder runs \"s1\": said without another edit");
        enter(&mut r);
        assert!(r.started.borrow().is_empty() && r.ui.dialog.is_some());
    }
    /// The line has one path and one writer, the window's checks at the rebuild: it follows a new model without another
    /// edit (a session of this name came up in the folder meanwhile), and an edit alone writes nothing.
    #[test]
    fn the_line_follows_a_new_model_without_an_edit_and_only_the_rebuild_writes_it() {
        let mut r = rig("dlg-one-path");
        run(&mut r, "new-dialog;dialog-field 1 late");
        assert_eq!(line(&r), None, "\"late\" runs nowhere yet");
        let mut next = r.ui.model.clone();
        let mut late = next.sessions.iter().find(|s| s.live && s.card.is_none()).expect("a live row").clone();
        (late.id, late.name) = (77, "late".into());
        next.sessions.push(late);
        assert!(r.ui.apply_model(next, &mut r.cx));
        assert_eq!(line(&r).as_deref(), Some(NAME_RUNNING), "the new model is checked without an edit");
        if let Some(Dialog::Form(form)) = r.ui.dialog.as_mut() { form.put(1, "two words"); }
        assert_eq!(line(&r).as_deref(), Some(NAME_RUNNING), "the form's edit alone does not write the line");
        r.ui.rebuild(&mut r.cx);
        assert_eq!(line(&r).as_deref(), Some("Name must not contain spaces or '/' (it is used for @mentions)"));
    }
    /// The file system is asked about the folder when the folder's text changes: not for a letter of the name, not by a
    /// rebuild (Start asks again: `cancel_makes_nothing_and_a_folder_gone_after_the_edit_is_armed_first`).
    #[test]
    fn the_folder_is_looked_at_when_its_text_changes_not_per_letter_of_the_name() {
        let mut r = rig("dlg-look");
        let went = other_folder(&r, "went");
        run(&mut r, &format!("new-dialog;dialog-field 0 {went}"));
        std::fs::remove_dir(&went).unwrap();
        run(&mut r, "dialog-field 1 n1;dialog-field 1 n2");
        r.ui.rebuild(&mut r.cx);
        assert_eq!((line(&r), start_caption(&r).as_str()), (None, "Start"), "the name's letters and the rebuilds left the disk alone");
        run(&mut r, &format!("dialog-field 0 {went}/"));
        assert_eq!((line(&r).as_deref(), start_caption(&r).as_str()), (Some(NOT_THERE), "Create folder and start"), "a new text of the folder is looked at");
    }
    #[test]
    fn a_missing_folder_changes_start_and_start_makes_it_and_starts_there() {
        let mut r = rig("dlg-make");
        let made = r.dir.parent().unwrap().join("fresh/deep");
        run(&mut r, &format!("new-dialog;dialog-field 0 {}", made.display()));
        assert_eq!((start_caption(&r).as_str(), line(&r).as_deref()), ("Create folder and start", Some("Folder does not exist")));
        assert!(!made.exists(), "typing makes nothing");
        let own = format!("dialog-field 0 {}", r.dir.display());
        run(&mut r, &own);
        assert_eq!(start_caption(&r), "Start", "an existing folder: Start again");
        run(&mut r, &format!("dialog-field 0 {}", made.display()));
        enter(&mut r);
        assert!(made.is_dir(), "the folder was made");
        assert!(r.ui.dialog.is_none());
        let started = r.started.borrow();
        assert_eq!((started.len(), started[0].project_dir.clone(), started[0].launch_name.as_str()), (1, made.canonicalize().unwrap(), "deep-1"));
    }
    #[test]
    fn cancel_makes_nothing_and_a_folder_gone_after_the_edit_is_armed_first() {
        let mut r = rig("dlg-nomake");
        let gone = r.dir.parent().unwrap().join("gone");
        run(&mut r, &format!("new-dialog;dialog-field 0 {};dialog-key esc", gone.display()));
        assert!(r.ui.dialog.is_none() && !gone.exists() && r.started.borrow().is_empty(), "Esc made nothing");
        run(&mut r, &format!("new-dialog;dialog-field 0 {}", gone.display()));
        click(&mut r, Key::from_text("dialog-button").child_number(0));
        assert!(r.ui.dialog.is_none() && !gone.exists() && r.started.borrow().is_empty(), "Cancel made nothing");
        // The folder was there at the edit and went away before Start: the first Start only says so, the second makes it.
        let went = other_folder(&r, "went");
        run(&mut r, &format!("new-dialog;dialog-field 0 {went}"));
        assert_eq!(start_caption(&r), "Start");
        std::fs::remove_dir(&went).unwrap();
        enter(&mut r);
        assert_eq!((line(&r).as_deref(), start_caption(&r).as_str()), (Some("Folder does not exist"), "Create folder and start"));
        assert!(!Path::new(&went).exists() && r.started.borrow().is_empty());
        enter(&mut r);
        assert!(Path::new(&went).is_dir() && r.started.borrow().len() == 1);
    }
    #[test]
    fn a_folder_that_cannot_be_made_says_why_and_nothing_starts() {
        let mut r = rig("dlg-cannot");
        let file = r.dir.parent().unwrap().join("a-file");
        std::fs::write(&file, "x").unwrap();
        run(&mut r, &format!("new-dialog;dialog-field 0 {}", file.join("sub").display()));
        enter(&mut r);
        assert!(line(&r).is_some_and(|l| l.starts_with("Could not create folder: ")), "{:?}", line(&r));
        assert!(r.started.borrow().is_empty() && r.ui.dialog.is_some());
        run(&mut r, "dialog-key tab");
        assert!(line(&r).is_some_and(|l| l.starts_with("Could not create folder: ")), "the error stays until the next edit");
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
            assert_eq!((started[0].launch_name.as_str(), started[0].project_dir.clone()), ("p-1", r.dir.clone().canonicalize().unwrap()));
        }
        assert_eq!(r.trusted.load(std::sync::atomic::Ordering::Relaxed), 1, "Claude Code: the folder is trusted as before");
        let mut r = rig("dlg-codex");
        run(&mut r, "new-dialog;dialog-program codex");
        enter(&mut r);
        let started = r.started.borrow();
        assert_eq!(started.len(), 1);
        assert_eq!(started[0].program, vec!["codex".to_string()]);
        assert!(started[0].plugin_dirs.is_empty() && !started[0].fullscreen && started[0].resume.is_none());
        assert_eq!(started[0].launch_name, "p-1");
        assert_eq!(r.trusted.load(std::sync::atomic::Ordering::Relaxed), 0, "Codex: no trust of Claude Code is written");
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
