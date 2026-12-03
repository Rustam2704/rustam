//! "Choose…" of the dialogs: the system's folder chooser (the desktop portal, `rustam_client::portal`), as the old hub's
//! `gtk::FileDialog::select_folder` of "New session" and "New project".
//!
//! Who owns what:
//! - "the chooser is open for this field": the form itself (`choosing`, the number of the request). While it is set a
//!   second "Choose…" asks nothing; the answer is taken only by the form that still waits for that number, so an answer
//!   that comes after the dialog was closed (or another one opened) is dropped. `choosing` also holds the owner's side
//!   of the request (`Choosing`): the dialog gone, the system's window is closed (`Request.Close`) and the worker ends
//!   with a cancel, so a chooser left open (or a dead portal's endless wait) does not outlive the dialog;
//! - the way to the portal and back: `Picker` — the window's handle for `parent_window` (given by the window when the
//!   compositor exported its surface), the channel the worker thread answers through, the request numbers;
//! - the call itself: `link.hooks.pick` (a worker thread with `portal::choose` by default; replaced in tests).
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use calloop::{LoopHandle, channel};
use rustam_client::portal::{self, Answer, Request};
use super::Ui;
use super::account::pipe;
use super::dialog::Dialog;
use crate::app::Cx;
use crate::i18n::{tr, tr_key, tr_known, trf};
use crate::wl::Win;

/// Where the answer of one request goes: the window's loop, with the request's number; and the worker's side of the
/// request (`portal::Handle`: its owner gone, the chooser closes and the answer is a cancel).
pub struct Reply { id: u64, tx: channel::Sender<(u64, Answer)>, handle: portal::Handle }
impl Reply {
    #[cfg(test)]
    pub fn id(&self) -> u64 { self.id }
    #[cfg(test)]
    pub fn handle(&self) -> &portal::Handle { &self.handle }
    pub fn send(self, answer: Answer) { let _ = self.tx.send((self.id, answer)); }
}
/// Ask the chooser; the answer goes back through `Reply` (from whatever thread).
pub type PickFn = Box<dyn FnMut(Request, Reply)>;

/// The real call: a worker thread waits for the portal's answer as long as the owner chooses, or until the request's
/// owner gives it up (then the system's window is closed and the worker ends).
/// Why a chooser failed, as the worker (English) and the window (translated by `failed`) tell it.
const WORKER_STOPPED: &str = tr_key("the chooser's worker stopped");
const NOT_ATTACHED: &str = tr_key("the window is not attached to its loop");
pub fn portal_pick(request: Request, reply: Reply) {
    std::thread::spawn(move || {
        let answer = std::panic::catch_unwind(|| portal::choose(&request, &reply.handle)).unwrap_or_else(|_| Answer::Failed(WORKER_STOPPED.into()));
        reply.send(answer);
    });
}

/// "The chooser is open for this form": the request's number and its owner's side. The form holds it, so the request
/// lives as long as the form waits: the dialog closed (dropped, replaced) or the answer taken, the owner goes and an
/// open system window is closed with it (`portal::Owner`). `Rc` only because a dialog is `Clone`; nothing clones one
/// outside the tests.
#[derive(Clone)]
pub struct Choosing { pub id: u64, _owner: Rc<portal::Owner> }
#[cfg(test)]
impl Choosing {
    /// A request `id` with no system window behind it: for a test that only needs the form to wait for an answer.
    pub fn waiting(id: u64) -> Self { Self { id, _owner: Rc::new(portal::pair().0) } }
}
impl std::fmt::Debug for Choosing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "Choosing({})", self.id) }
}

#[derive(Default)]
pub struct Picker {
    /// `parent_window` of the requests: empty until the window's surface is exported.
    parent: String,
    next: u64,
    inbox: Rc<RefCell<VecDeque<(u64, Answer)>>>,
    pub(super) tx: Option<channel::Sender<(u64, Answer)>>,
}
impl Picker {
    pub fn attach(&mut self, handle: &LoopHandle<'static, Win>) { self.tx = pipe(handle, self.inbox.clone(), "chooser"); }
    /// The compositor's handle of the window (xdg-foreign): the chooser stands over it.
    pub fn exported(&mut self, handle: &str) { self.parent = portal::wayland_parent(handle); }
}

/// What the form of a dialog says to "Choose…" and to its answer.
trait Chooser {
    fn choosing(&mut self) -> &mut Option<Choosing>;
    fn request(&self) -> Request;
    /// The chosen folder goes into the field (the live checks run); an error goes into the dialog's line.
    fn chosen(&mut self, answer: Answer) -> bool;
}
impl Chooser for super::new_session::Form {
    fn choosing(&mut self) -> &mut Option<Choosing> { &mut self.choosing }
    fn request(&self) -> Request { Request::folder(&tr("Choose the session folder"), portal::start_in(&PathBuf::from(self.text(0)))) }
    fn chosen(&mut self, answer: Answer) -> bool {
        match answer {
            Answer::Chosen(path) => self.put(0, &path.to_string_lossy()),
            Answer::Cancelled => return false,
            // The line under the fields has one writer (`Ui::recheck_new_session`): the failure is the act's outcome.
            Answer::Failed(error) => self.refuse(failed(&error)),
        }
        true
    }
}
impl Chooser for super::new_project::Form {
    fn choosing(&mut self) -> &mut Option<Choosing> { &mut self.choosing }
    fn request(&self) -> Request { Request::folder(&tr("Choose parent folder"), portal::start_in(&super::new_project::target_path(&self.text(0), ""))) }
    fn chosen(&mut self, answer: Answer) -> bool {
        match answer {
            Answer::Chosen(path) => self.put(0, &path.to_string_lossy()),
            Answer::Cancelled => return false,
            Answer::Failed(error) => self.note = Some(super::new_project::Note { text: failed(&error), error: true }),
        }
        true
    }
}
fn failed(error: &str) -> String { trf("Could not open the folder chooser: {0}", &[&tr_known(error)]) }
fn chooser(dialog: Option<&mut Dialog>) -> Option<&mut dyn Chooser> {
    match dialog? {
        Dialog::Form(form) => Some(&mut **form),
        Dialog::NewProject(form) => Some(&mut **form),
        Dialog::Alert { .. } | Dialog::Prompt { .. } | Dialog::Settings(_) => None,
    }
}

impl Ui {
    /// "Choose…" of the open form: the chooser is asked once; until it answers, another press asks nothing.
    pub(super) fn dialog_choose(&mut self, cx: &mut Cx) {
        let tx = self.picker.tx.clone();
        let id = self.picker.next;
        let Some(form) = chooser(self.dialog.as_mut()) else { return };
        if form.choosing().is_some() { return; }
        let Some(tx) = tx else {
            form.chosen(Answer::Failed(NOT_ATTACHED.into()));
            self.rebuild(cx);
            return;
        };
        let request = Request { parent_window: self.picker.parent.clone(), ..form.request() };
        let (owner, handle) = portal::pair();
        *form.choosing() = Some(Choosing { id, _owner: Rc::new(owner) });
        self.picker.next += 1;
        (self.link.hooks.pick)(request, Reply { id, tx, handle });
    }
    /// Ask the chooser `request` over this window (the icon chooser's "Image file…"); the request's number and its
    /// owner's side (the asker holds it: dropped, the request is closed), or `None` when the window is not attached to
    /// its loop (no answer could come).
    pub(super) fn pick_ask(&mut self, request: Request) -> Option<(u64, portal::Owner)> {
        let tx = self.picker.tx.clone()?;
        let id = self.picker.next;
        self.picker.next += 1;
        let (owner, handle) = portal::pair();
        (self.link.hooks.pick)(Request { parent_window: self.picker.parent.clone(), ..request }, Reply { id, tx, handle });
        Some((id, owner))
    }
    /// The answer to request `id`: taken by the form (or the icon chooser) that waits for it, dropped otherwise.
    pub(super) fn picked(&mut self, id: u64, answer: Answer, cx: &mut Cx) {
        if self.icon_picker.waits_for(id) { return self.icon_answer(answer, cx); }
        let Some(form) = chooser(self.dialog.as_mut()) else { return };
        if form.choosing().as_ref().map(|c| c.id) != Some(id) { return; }
        *form.choosing() = None;
        if form.chosen(answer) { self.rebuild(cx); }
    }
    /// The answers the worker threads sent since the last wake-up.
    pub(super) fn take_picks(&mut self, cx: &mut Cx) {
        loop {
            let Some((id, answer)) = self.picker.inbox.borrow_mut().pop_front() else { return };
            self.picked(id, answer, cx);
        }
    }
    /// The script's `dialog-choose PATH`: as if the chooser of the open form answered PATH (a request it waits for is
    /// answered by it).
    pub(super) fn dialog_choose_answer(&mut self, path: PathBuf) -> bool {
        let Some(form) = chooser(self.dialog.as_mut()) else { return false };
        *form.choosing() = None;
        form.chosen(Answer::Chosen(path))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use calloop::channel;
    use rustam_client::portal::{Answer, Handle, Request};
    use rustam_tree::Key;
    use super::super::dialog::{Dialog, FOCUS_CHOOSE, button_key};
    use super::super::foreign::tests::{Rig, click, rig};
    use super::super::{ScriptAction, parse_script};
    use crate::app::Content;

    type Asked = Rc<RefCell<Vec<(Request, u64, Handle)>>>;
    /// The chooser replaced by a record of what it was asked; the channel stands for the window's loop.
    fn chooser(r: &mut Rig) -> (Asked, channel::Channel<(u64, Answer)>) {
        let (tx, rx) = channel::channel();
        r.ui.picker.tx = Some(tx);
        let asked = Asked::default();
        let log = asked.clone();
        r.ui.link.hooks.pick = Box::new(move |request, reply| log.borrow_mut().push((request, reply.id(), reply.handle().clone())));
        (asked, rx)
    }
    fn choosing(f: &Option<super::Choosing>) -> Option<u64> { f.as_ref().map(|c| c.id) }
    #[test]
    fn the_dialog_closed_or_replaced_while_the_chooser_is_open_gives_its_request_up() {
        let mut r = rig("pick-close");
        let (asked, _loop) = chooser(&mut r);
        run(&mut r, "new-dialog");
        click(&mut r, button_key(4));
        let handle = |asked: &Asked, k: usize| asked.borrow()[k].2.clone();
        assert!(!handle(&asked, 0).is_closed(), "open while the form waits");
        run(&mut r, "dialog-key esc");
        assert!(handle(&asked, 0).is_closed(), "Esc closed the dialog: the request is given up (the worker closes the chooser)");
        // A form replaced by another dialog gives its request up too; an answered one has nothing open.
        run(&mut r, "new-project");
        click(&mut r, button_key(3));
        assert!(!handle(&asked, 1).is_closed());
        run(&mut r, "new-dialog");
        assert!(handle(&asked, 1).is_closed(), "the new dialog took the old one's place");
        click(&mut r, button_key(4));
        r.ui.picked(last(&asked).1, Answer::Cancelled, &mut r.cx);
        assert!(handle(&asked, 2).is_closed() && r.ui.dialog.is_some(), "the answer was taken: the request is over, the dialog stays");
    }
    fn run(r: &mut Rig, line: &str) { for a in parse_script(line).unwrap() { r.ui.run_script(a, &mut r.cx); } }
    fn session(r: &Rig) -> &super::super::new_session::Form { match r.ui.dialog.as_ref() { Some(Dialog::Form(f)) => f, other => panic!("no form: {other:?}") } }
    fn project(r: &Rig) -> &super::super::new_project::Form { match r.ui.dialog.as_ref() { Some(Dialog::NewProject(f)) => f, other => panic!("no form: {other:?}") } }
    fn folder(r: &Rig, name: &str) -> PathBuf { let d = r.dir.parent().unwrap().join(name); std::fs::create_dir_all(&d).unwrap(); d }
    fn last(asked: &Asked) -> (Request, u64) { asked.borrow().last().map(|(r, id, _)| (r.clone(), *id)).expect("the chooser was asked") }

    #[test]
    fn choose_of_a_new_session_asks_for_the_folder_and_the_answer_goes_through_the_live_check() {
        let mut r = rig("pick-session");
        let (asked, _loop) = chooser(&mut r);
        r.ui.exported("h-7");
        run(&mut r, "new-dialog");
        click(&mut r, button_key(4));
        let (request, id) = last(&asked);
        assert_eq!((request.title.as_str(), request.folder, request.current_folder.as_deref(), request.parent_window.as_str()),
            ("Choose the session folder", true, Some(r.dir.as_path()), "wayland:h-7"), "the title and the start folder of the old hub, over this window");
        assert_eq!(choosing(&session(&r).choosing), Some(id));
        let alpha = folder(&r, "alpha");
        r.ui.picked(id, Answer::Chosen(alpha.clone()), &mut r.cx);
        assert_eq!((session(&r).text(0), session(&r).text(1)), (alpha.display().to_string(), "alpha-1".to_string()), "the path is in the field and the name followed it");
        assert_eq!(choosing(&session(&r).choosing), None);
        assert_eq!(session(&r).focus, FOCUS_CHOOSE, "the keyboard stays on the button that was pressed");
        click(&mut r, button_key(1));
        assert_eq!(r.started.borrow()[0].project_dir, alpha.canonicalize().unwrap(), "Start takes the chosen folder");
    }
    #[test]
    fn choose_of_a_new_project_asks_for_the_parent_and_the_answer_goes_through_the_live_check() {
        let mut r = rig("pick-project");
        let (asked, _loop) = chooser(&mut r);
        r.ui.settings.first_root = Some(r.dir.clone());
        let parent = folder(&r, "parent");
        std::fs::create_dir_all(parent.join("there")).unwrap();
        run(&mut r, "new-project;dialog-field 1 there");
        assert_eq!(project(&r).create_label(), "Create");
        click(&mut r, button_key(3));
        let (request, id) = last(&asked);
        assert_eq!((request.title.as_str(), request.folder, request.current_folder.as_deref()), ("Choose parent folder", true, Some(r.dir.as_path())));
        assert_eq!(request.parent_window, "", "the surface was not exported: no parent");
        r.ui.picked(id, Answer::Chosen(parent.clone()), &mut r.cx);
        let f = project(&r);
        assert_eq!((f.text(0), f.create_label(), f.preview.clone()), (parent.display().to_string(), "Register existing folder", format!("Will create {}", parent.join("there").display())));
        assert_eq!(f.note.as_ref().map(|n| (n.text.as_str(), n.error)), Some(("Folder already exists", false)));
    }
    #[test]
    fn a_refusal_changes_nothing_and_an_error_is_shown_in_the_dialog() {
        let mut r = rig("pick-no");
        let (asked, _loop) = chooser(&mut r);
        run(&mut r, "new-dialog");
        let before = (session(&r).text(0), session(&r).text(1));
        click(&mut r, button_key(4));
        r.ui.picked(last(&asked).1, Answer::Cancelled, &mut r.cx);
        assert_eq!(((session(&r).text(0), session(&r).text(1)), session(&r).error.clone(), choosing(&session(&r).choosing)), (before, None, None));
        click(&mut r, button_key(4));
        r.ui.picked(last(&asked).1, Answer::Failed("no portal".into()), &mut r.cx);
        assert_eq!(session(&r).error.as_deref(), Some("Could not open the folder chooser: no portal"));
        assert!(r.ui.laid.get(Key::from_text("dialog").child_text("error")).is_some(), "the line is drawn");
        run(&mut r, "dialog-key esc;new-project");
        let text = project(&r).text(0);
        click(&mut r, button_key(3));
        r.ui.picked(last(&asked).1, Answer::Cancelled, &mut r.cx);
        assert_eq!((project(&r).text(0), project(&r).note.clone()), (text, None));
        click(&mut r, button_key(3));
        r.ui.picked(last(&asked).1, Answer::Failed("no portal".into()), &mut r.cx);
        assert_eq!(project(&r).note.as_ref().map(|n| (n.text.as_str(), n.error)), Some(("Could not open the folder chooser: no portal", true)));
    }
    #[test]
    fn a_second_press_asks_nothing_and_a_late_answer_is_dropped() {
        let mut r = rig("pick-late");
        let (asked, _loop) = chooser(&mut r);
        run(&mut r, "new-dialog");
        click(&mut r, button_key(4));
        click(&mut r, button_key(4));
        run(&mut r, "dialog-key enter");
        assert_eq!(asked.borrow().len(), 1, "the chooser is open: a second press and Enter on the button ask nothing");
        assert!(r.started.borrow().is_empty());
        let old = last(&asked).1;
        run(&mut r, "dialog-key esc");
        r.ui.picked(old, Answer::Chosen(PathBuf::from("/tmp")), &mut r.cx);
        assert!(r.ui.dialog.is_none(), "closed: the answer opens nothing");
        run(&mut r, "new-dialog");
        let shown = session(&r).text(0);
        r.ui.picked(old, Answer::Chosen(PathBuf::from("/tmp")), &mut r.cx);
        assert_eq!(session(&r).text(0), shown, "a new dialog does not take the answer to the old one");
        click(&mut r, button_key(4));
        assert_eq!(asked.borrow().len(), 2, "the new dialog asks again");
        assert_ne!(last(&asked).1, old);
    }
    #[test]
    fn tab_walks_to_choose_after_the_folder_and_enter_or_space_press_it() {
        let mut r = rig("pick-keys");
        let (asked, _loop) = chooser(&mut r);
        run(&mut r, "new-dialog;dialog-key tab");
        assert_eq!(session(&r).focus, 2, "from the name on to the program");
        let line = format!("dialog-field 0 {};dialog-key tab", r.dir.display());
        run(&mut r, &line);
        assert_eq!(session(&r).focus, FOCUS_CHOOSE, "the folder, then its button");
        run(&mut r, "dialog-key enter");
        assert_eq!(asked.borrow().len(), 1);
        r.ui.picked(last(&asked).1, Answer::Cancelled, &mut r.cx);
        run(&mut r, "dialog-key tab");
        assert_eq!(session(&r).focus, 1, "then the name");
        run(&mut r, "dialog-key esc;new-project;dialog-field 0 /tmp;dialog-key tab");
        assert_eq!(project(&r).focus, FOCUS_CHOOSE);
        run(&mut r, "dialog-key space");
        assert_eq!(asked.borrow().len(), 2);
        assert_eq!(last(&asked).0.current_folder.as_deref(), Some(Path::new("/tmp")));
    }
    #[test]
    fn without_the_loop_the_dialog_says_so_and_the_script_answers_for_the_chooser() {
        let mut r = rig("pick-script");
        run(&mut r, "new-dialog");
        click(&mut r, button_key(4));
        assert_eq!(session(&r).error.as_deref(), Some("Could not open the folder chooser: the window is not attached to its loop"));
        assert_eq!(choosing(&session(&r).choosing), None, "nothing waits for an answer that cannot come");
        let beta = folder(&r, "beta");
        run(&mut r, &format!("dialog-choose {}", beta.display()));
        assert_eq!((session(&r).text(0), session(&r).text(1), session(&r).error.clone()), (beta.display().to_string(), "beta-1".to_string(), None));
        assert!(matches!(parse_script("dialog-choose /a b").unwrap().as_slice(), [ScriptAction::DialogChoose(p)] if p == Path::new("/a b")));
        assert!(parse_script("dialog-choose").is_err());
    }
}
