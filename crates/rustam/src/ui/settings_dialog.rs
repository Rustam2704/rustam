//! The window of settings (the item "Settings…" of the account menu): the group "Trash" of the old hub — the row
//! "Deleted and moved sessions" with a count under it and the button "Empty…", which asks "Empty the hub trash?"
//! ("{n} copies ({size}) are removed for good.", Cancel / Empty) before anything is removed; the result is a toast drawn
//! over the page ("Trash emptied: {size} freed" / "Could not empty the trash: {err}"), the page stays and counts again.
//!
//! Who owns what:
//! - which page is open, what it shows (counting, the count, the failure, emptying), the question and which button has
//!   the focus: the page `Page`, held by `Dialog::Settings` in `Ui.dialog` (so the dialog's modality, keys and Esc are
//!   the dialog's). `Ui.dialog` holds one dialog, not a stack: the question is the page's own state (`Page.asking`) and
//!   is drawn over the page, which stays seen and dimmed under it (`question_branch`), until it is answered; Cancel
//!   and Esc give the page back as it was.
//!   Whether the count is being made is the page's state `Counting`, nobody else's;
//! - the right to empty and the one worker: `Trash` (the field `Ui.trash`). The right is given once, when the window
//!   starts to read real data (`go_live`), by `write::empty_trash_access` (the real folders are the main window's,
//!   copies are any window's); the emptying itself checks it again against the same folders (`write::empty_trash`). A worker is one thread that ends with its job (a count, or the emptying), one at a time;
//!   the result comes to the loop through a channel and is taken in `Ui::wake`. Counting happens when the page opens
//!   and after an emptying: on no timer;
//! - the sample window (`--sample`) counts nothing: the page says "sample data" and "Empty" is dimmed.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use calloop::{LoopHandle, channel};
use rustam_data::store::sessions_fs;
use rustam_data::write::{self, Access};
use rustam_tree::{Key, Kind, Leaf, Node};
use crate::wl::Win;
use super::account::pipe;
use super::dialog::{Dialog, DialogAct, Reaction, dialog_key};
use super::widgets::{MUTED, TEXT, fill, text};

const COUNT_FAILED: &str = "Could not count the trash";
const WORKER_STOPPED: &str = "the worker stopped";
const NO_FOLDERS: &str = "the window's folders are not known";

/// What a worker does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job { Count, Empty }
/// How many copies and bytes the trash holds (or held, for an emptying) and where it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sizes { pub entries: usize, pub bytes: u64, pub root: PathBuf }
/// What a worker found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Done { Counted(Result<Sizes, String>), Emptied(Result<Sizes, String>) }

/// Bytes as the old hub shows them: B / KB / MB / GB / TB, one decimal above bytes.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 { return format!("{bytes} B"); }
    let (mut value, mut unit) = (bytes as f64, 0);
    while value >= 1024.0 && unit < UNITS.len() - 1 { value /= 1024.0; unit += 1; }
    format!("{value:.1} {}", UNITS[unit])
}

fn sizes(places: &rustam_data::load::Places, usage: sessions_fs::TrashUsage) -> Sizes { Sizes { entries: usage.entries, bytes: usage.bytes, root: sessions_fs::trash_root(places) } }
fn count_now(places: &rustam_data::load::Places) -> Done {
    Done::Counted(std::panic::catch_unwind(|| sizes(places, sessions_fs::trash_usage(places))).map_err(|_| COUNT_FAILED.to_owned()))
}
fn empty_now(folders: &Folders) -> Done {
    Done::Emptied(match std::panic::catch_unwind(|| write::empty_trash(&folders.0, folders.1)) {
        Ok(Ok(removed)) => Ok(sizes(&folders.0, removed)),
        Ok(Err(error)) => Err(error.to_string()),
        Err(_) => Err(WORKER_STOPPED.to_owned()),
    })
}

/// The folders of the window the emptying is checked against again, and whether it is the main window.
type Folders = (std::sync::Arc<rustam_data::load::Places>, bool);

/// The right to empty and the one worker of the trash.
#[derive(Default)]
pub struct Trash {
    /// The window reads the real hub data (not the `--sample` one).
    live: bool,
    /// The window's folders, given with `go_live`: the emptying checks its right again against them.
    folders: Option<Folders>,
    /// Why emptying is off (a test window on the real folders, a mix of real folders and copies), or `None` when it
    /// is allowed.
    denied: Option<&'static str>,
    /// A worker is running; `again`: a count was asked for meanwhile (the running one may be out of date).
    busy: bool,
    again: bool,
    inbox: Rc<RefCell<VecDeque<Done>>>,
    tx: Option<channel::Sender<Done>>,
    /// The jobs started, for the tests (the worker is not started without a loop).
    #[cfg(test)]
    pub asked: Vec<Job>,
    /// The test plays a window whose channel did not come up: a job fails at once, as it does outside the tests.
    /// Otherwise a test without a loop answers the job by hand.
    #[cfg(test)]
    pub no_loop: bool,
}
impl Trash {
    /// The window reads real data from `paths`: counting is on, and the rule of emptying (`write::empty_trash_access`,
    /// with the store's trash) says whether emptying is allowed to this window (`main_window`).
    pub fn go_live(&mut self, places: std::sync::Arc<rustam_data::load::Places>, main_window: bool) {
        let access = write::empty_trash_access(&places.paths, main_window, &sessions_fs::trash_root(&places));
        self.go_live_as(&access);
        self.folders = Some((places, main_window));
    }
    /// Counting is on, and `access` says whether emptying is allowed (a test gives it directly).
    fn go_live_as(&mut self, access: &Access) {
        self.live = true;
        self.denied = match access { Access::Granted(_) => None, Access::Denied(phrase) => Some(phrase) };
    }
    pub fn attach(&mut self, handle: &LoopHandle<'static, Win>) { self.tx = pipe(handle, self.inbox.clone(), "trash"); }
    /// The job goes to a worker, and the trash is busy only once it is on its way. Without the channel no answer could
    /// ever come: the job's failure is its answer, in the same inbox (the window takes it right after asking,
    /// `Ui::take_trash`).
    fn start(&mut self, job: Job) {
        #[cfg(test)]
        self.asked.push(job);
        let Some(tx) = self.tx.clone() else {
            #[cfg(test)]
            if !self.no_loop { self.busy = true; return; }
            let failed = super::usage::NO_LOOP.to_owned();
            self.inbox.borrow_mut().push_back(match job { Job::Count => Done::Counted(Err(failed)), Job::Empty => Done::Emptied(Err(failed)) });
            return;
        };
        self.busy = true;
        let folders = self.folders.clone();
        std::thread::spawn(move || { let _ = tx.send(match (job, folders) {
            (Job::Count, Some(folders)) => count_now(&folders.0),
            (Job::Empty, Some(folders)) => empty_now(&folders),
            // Not live on real folders (`go_live_as` alone): there are no folders to count in.
            (Job::Count, None) => Done::Counted(Err(NO_FOLDERS.to_owned())),
            // Not live on real folders (`go_live_as` alone): the emptying has no folders to be checked against.
            (Job::Empty, None) => Done::Emptied(Err(NO_FOLDERS.to_owned())),
        }); });
    }
    /// Ask for a job; one worker at a time. A count asked for while a worker runs is made right after it (the running
    /// one is not shown). True when the job will run.
    pub fn ask(&mut self, job: Job) -> bool {
        if !self.live { return false; }
        if self.busy {
            if job == Job::Count { self.again = true; }
            return job == Job::Count;
        }
        self.start(job);
        true
    }
    /// The next finished job that is to be shown.
    pub fn pop(&mut self) -> Option<Done> {
        loop {
            let done = self.inbox.borrow_mut().pop_front()?;
            self.busy = false;
            if std::mem::take(&mut self.again) && matches!(done, Done::Counted(_)) { self.start(Job::Count); continue; }
            return Some(done);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State { Sample, Counting, Count(Sizes), Failed(String), Emptying }

/// The open window of settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub state: State,
    /// 0 "Empty…", 1 "Close" (what Enter presses); while the question is asked: 0 Cancel, 1 Empty.
    pub focus: usize,
    denied: Option<&'static str>,
    /// "Empty the hub trash?" is asked, about the count it shows.
    pub asking: Option<Sizes>,
}
impl Page {
    pub fn open(trash: &Trash) -> Self {
        Self { state: if trash.live { State::Counting } else { State::Sample }, focus: 1, denied: trash.denied, asking: None }
    }
    /// "Empty…" works: emptying is allowed and the trash holds something that was counted.
    pub fn can_empty(&self) -> bool { self.denied.is_none() && matches!(&self.state, State::Count(s) if s.entries > 0) }
    /// Enter, or a click on the focused button. "Empty…" and the question's Empty are the window's (`Ui::empty_trash_now`).
    pub fn activate(&mut self) -> Reaction {
        match (self.asking.is_some(), self.focus) {
            (true, 0) => Reaction::Stay(self.cancel_question()),
            (true, _) => Reaction::Run(DialogAct::EmptyTrash, None),
            (false, 0) if self.can_empty() => Reaction::Run(DialogAct::EmptyTrash, None),
            (false, 0) => Reaction::Stay(false),
            (false, _) => Reaction::Close,
        }
    }
    /// Cancel of the question (its button, Esc): back to the page, "Empty…" focused. True when a question was asked.
    pub fn cancel_question(&mut self) -> bool {
        if self.asking.take().is_none() { return false; }
        self.focus = 0;
        true
    }
    pub fn caption(&self) -> String {
        match &self.state {
            State::Sample => "sample data".to_owned(),
            State::Counting => "Counting…".to_owned(),
            State::Emptying => "Emptying…".to_owned(),
            State::Count(s) => format!("{} copies · {} · {}", s.entries, human_size(s.bytes), s.root.display()),
            State::Failed(text) => text.clone(),
        }
    }
}

fn wrapped(key: Key, value: &str, size: f32) -> Node {
    let mut n = text(key, value, MUTED, size, false);
    if let Kind::Leaf(Leaf::Text(spec)) = &mut n.kind { spec.wrap = true; }
    n.size.w = fill();
    n
}
/// The lines above the buttons: the title, the group, the row and what is under it.
pub fn content(page: &Page) -> Vec<Node> {
    let key = dialog_key();
    let mut out = vec![
        text(key.child_text("title"), "Settings", TEXT, 16.0, false),
        text(key.child_text("group"), "Trash", MUTED, 12.0, false),
        text(key.child_text("row"), "Deleted and moved sessions", TEXT, 13.0, false),
        wrapped(key.child_text("caption"), &page.caption(), 12.0),
    ];
    if let (Some(phrase), false) = (page.denied, page.state == State::Sample) { out.push(wrapped(key.child_text("denied"), phrase, 12.0)); }
    out
}
/// The question asked by "Empty…" over the page (the old hub's `AlertDialog` over its Settings dialog).
pub fn question_key() -> Key { Key::from_text("settings-question") }
/// The buttons of the question: 0 Cancel, 1 Empty.
pub fn question_button_key(k: usize) -> Key { question_key().child_text("button").child_number(k as u64) }
pub fn question_button(key: Key) -> Option<usize> { (0..2).find(|k| question_button_key(*k) == key) }
/// The question as a modal branch of its own over the page: the page stays drawn under it, dimmed by it, and takes no
/// pointer while it is asked. `None` when the dialog is not a page that asks.
pub fn question_branch(dialog: &Dialog, viewport: rustam_tree::SizePx, scale120: u32) -> Option<Node> {
    let Dialog::Settings(page) = dialog else { return None };
    let sizes = page.asking.as_ref()?;
    let key = question_key();
    let mut col = super::dialog::card(key, super::dialog::WIDTH);
    let mut body = text(key.child_text("body"), format!("{} copies ({}) are removed for good.", sizes.entries, human_size(sizes.bytes)), TEXT, 13.0, false);
    if let Kind::Leaf(Leaf::Text(spec)) = &mut body.kind { spec.wrap = true; }
    body.size.w = fill();
    col.children.push(text(key.child_text("title"), "Empty the hub trash?", TEXT, 16.0, false));
    col.children.push(body);
    let buttons = vec![
        super::dialog::button_with(question_button_key(0), "Cancel", false, page.focus == 0),
        super::dialog::button_with(question_button_key(1), "Empty", true, page.focus == 1),
    ];
    Some(super::dialog::finish(col, key, buttons, super::dialog::WIDTH, viewport, scale120))
}

impl super::Ui {
    /// "Settings…": the page opens (the menus close) and the trash is counted.
    pub(super) fn open_settings(&mut self, cx: &mut crate::app::Cx) {
        self.close_chrome();
        self.open_dialog(Dialog::Settings(Box::new(Page::open(&self.trash))), cx);
        self.trash.ask(Job::Count);
        // A job that could not start has answered already.
        self.take_trash(cx);
    }
    /// "Empty…" of the page (or the script's `settings-empty`) asks "Empty the hub trash?" about the count shown; Empty of
    /// the question starts the emptying. Only a page that may empty does either; the right is checked again by the
    /// emptying itself (`write::empty_trash`).
    pub(super) fn empty_trash_now(&mut self, cx: &mut crate::app::Cx) {
        let Some(Dialog::Settings(page)) = self.dialog.as_mut() else { return };
        if !page.can_empty() { return; }
        if page.asking.is_none() {
            let State::Count(sizes) = &page.state else { return };
            page.asking = Some(sizes.clone());
            page.focus = 0; // Cancel: a stray Enter never empties
        } else {
            if !self.trash.ask(Job::Empty) { return; }
            page.asking = None;
            page.focus = 1;
            page.state = State::Emptying;
        }
        self.rebuild(cx);
        self.take_trash(cx);
    }
    /// The script's `settings-count N BYTES`: as if the count of the open page came back with `N` copies of `BYTES`
    /// (the way to see the question on the sample window, which counts nothing). It only fills the page: an emptying is
    /// still asked of `Trash`, which the sample window refuses.
    pub(super) fn script_trash_count(&mut self, entries: usize, bytes: u64, cx: &mut crate::app::Cx) {
        if !matches!(self.dialog, Some(Dialog::Settings(_))) { return; }
        self.trash_done(Done::Counted(Ok(Sizes { entries, bytes, root: sessions_fs::trash_root(&self.places) })), cx);
    }
    /// What the workers finished, taken in `wake`.
    pub(super) fn take_trash(&mut self, cx: &mut crate::app::Cx) {
        while let Some(done) = self.trash.pop() { self.trash_done(done, cx); }
    }
    fn trash_done(&mut self, done: Done, cx: &mut crate::app::Cx) {
        match done {
            Done::Counted(result) => {
                let Some(Dialog::Settings(page)) = self.dialog.as_mut() else { return };
                page.state = match result { Ok(found) => State::Count(found), Err(text) => State::Failed(text) };
                self.rebuild(cx);
            }
            Done::Emptied(result) => {
                match result {
                    Ok(removed) => self.toast(format!("Trash emptied: {} freed", human_size(removed.bytes)), cx),
                    Err(error) => self.toast_error(format!("Could not empty the trash: {error}"), cx),
                }
                // Whatever came of it, what is left is counted again.
                let Some(Dialog::Settings(page)) = self.dialog.as_mut() else { return };
                page.state = State::Counting;
                self.trash.ask(Job::Count);
                self.rebuild(cx);
                self.take_trash(cx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::app::Content;
    use super::*;
    use std::sync::Arc;
    use crate::app::{Cx, Size};
    use crate::ui::dialog::button_key;
    use crate::ui::model::Model;
    use crate::ui::{Ui, UiStats, account, parse_script};
    use crate::wl::input::InputEvent;

    fn rig(access: Option<Access>) -> (Ui, Cx) {
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        if let Some(access) = access { ui.trash.go_live_as(&access); }
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        (ui, cx)
    }
    fn click(ui: &mut Ui, cx: &mut Cx, key: Key) {
        let b = ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} is not laid out")).rect;
        let (x, y) = (f64::from(b.x + b.w / 2), f64::from(b.y + b.h / 2));
        ui.event(InputEvent::PointerMove { x, y }, cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, cx);
    }
    fn texts(node: &Node, out: &mut Vec<String>) {
        if let Kind::Leaf(Leaf::Text(spec)) = &node.kind { out.push(spec.spans.iter().map(|s| s.text.as_str()).collect()); }
        for child in &node.children { texts(child, out); }
    }
    fn has(ui: &Ui, wanted: &str) -> bool { let mut all = Vec::new(); texts(&ui.root, &mut all); all.iter().any(|t| t == wanted) }
    fn open_from_menu(ui: &mut Ui, cx: &mut Cx) {
        click(ui, cx, account::bar_key());
        click(ui, cx, account::item_key(0));
    }
    fn found(entries: usize, bytes: u64) -> Sizes { Sizes { entries, bytes, root: PathBuf::from("/x/trash") } }
    fn feed(ui: &mut Ui, cx: &mut Cx, done: Done) { ui.trash.inbox.borrow_mut().push_back(done); ui.take_trash(cx); }
    fn granted() -> Option<Access> { Some(Access::Granted(write::Why::Copy)) }
    /// A test window on the real folders (nothing of them is opened: the rule only compares the folders).
    fn denied() -> Option<Access> {
        let home = write::real_home().expect("a home folder");
        let real = rustam_data::load::Paths { config: home.join(".config/rustam"), cache: home.join(".cache/rustam"), claude: home.join(".claude") };
        Some(write::empty_trash_access(&real, false, &home.join(".local/share/rustam/trash")))
    }

    #[test]
    fn the_item_opens_the_page_which_counts_and_the_count_changes_the_caption() {
        let (mut ui, mut cx) = rig(granted());
        open_from_menu(&mut ui, &mut cx);
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.state == State::Counting) && !ui.account.open);
        for line in ["Settings", "Trash", "Deleted and moved sessions", "Counting…", "Empty…", "Close"] { assert!(has(&ui, line), "{line}"); }
        assert_eq!(ui.trash.asked, vec![Job::Count], "one count, asked when the page opened");
        feed(&mut ui, &mut cx, Done::Counted(Ok(found(3, 1536))));
        assert!(has(&ui, "3 copies · 1.5 KB · /x/trash") && !has(&ui, "Counting…"));
        feed(&mut ui, &mut cx, Done::Counted(Err("Could not count the trash".into())));
        assert!(has(&ui, "Could not count the trash"));
        feed(&mut ui, &mut cx, Done::Counted(Err("boom".into())));
        assert!(has(&ui, "boom"), "the text of the failure is shown");
        assert_eq!((human_size(0), human_size(1023), human_size(1024), human_size(3 << 30)), ("0 B".into(), "1023 B".into(), "1.0 KB".into(), "3.0 GB".into()));
    }
    /// Without the channel into the loop no worker's answer could ever come: the trash, the usage readings and the
    /// account fail at once with the reason, and nothing stays busy ("Counting…", "Refreshing…" for good).
    #[test]
    fn a_job_without_the_channel_fails_at_once_and_nothing_stays_busy() {
        let no_loop = crate::ui::usage::NO_LOOP;
        let (mut ui, mut cx) = rig(granted());
        ui.trash.no_loop = true;
        ui.open_settings(&mut cx);
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.state == State::Failed(no_loop.into())) && has(&ui, no_loop), "the page says why at once");
        ui.script_trash_count(2, 10, &mut cx);
        ui.empty_trash_now(&mut cx);
        ui.empty_trash_now(&mut cx);
        assert_eq!(ui.toasts.current(), Some((format!("Could not empty the trash: {no_loop}").as_str(), true)));
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.state == State::Failed(no_loop.into())), "counted again: failed again, not \"Counting…\"");
        assert_eq!(ui.trash.asked, vec![Job::Count, Job::Empty, Job::Count]);
        ui.usage.go_live(ui.places().clone());
        ui.usage.no_loop = true;
        ui.run_script(crate::ui::ScriptAction::UsageOpen, &mut cx);
        assert!(!has(&ui, "Refreshing…"), "the readings failed at once");
        assert!(ui.usage.refresh() && ui.usage.refresh(), "\"Refresh\" is never closed by a reading that cannot answer");
        ui.account.asked = false;
        ui.account.no_loop = true;
        let places = ui.places().clone();
        assert_eq!(ui.account.ask(&places), Some(no_loop));
        assert!(!ui.account.asked, "not asked: the window says why instead");
    }
    #[test]
    fn a_count_is_made_one_at_a_time_and_the_one_that_ran_over_a_newer_ask_is_not_shown() {
        let (mut ui, mut cx) = rig(granted());
        ui.open_settings(&mut cx);
        assert!(ui.trash.ask(Job::Count), "queued");
        assert_eq!(ui.trash.asked, vec![Job::Count], "no second worker while one runs");
        feed(&mut ui, &mut cx, Done::Counted(Ok(found(9, 9))));
        assert_eq!(ui.trash.asked, vec![Job::Count, Job::Count], "the queued one started when the first ended");
        assert!(has(&ui, "Counting…"), "the old count was not shown");
        feed(&mut ui, &mut cx, Done::Counted(Ok(found(1, 10))));
        assert!(has(&ui, "1 copies · 10 B · /x/trash"));
    }
    #[test]
    fn empty_is_dimmed_and_calls_nothing_while_it_is_denied() {
        let (mut ui, mut cx) = rig(denied());
        ui.open_settings(&mut cx);
        feed(&mut ui, &mut cx, Done::Counted(Ok(found(2, 100))));
        assert!(has(&ui, write::TEST_WINDOW), "the page says it is a test window");
        click(&mut ui, &mut cx, button_key(0));
        ui.run_script(parse_script("settings-empty").unwrap().remove(0), &mut cx);
        assert_eq!(ui.trash.asked, vec![Job::Count], "nothing was asked");
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.state == State::Count(found(2, 100))) && !ui.toasts.is_shown());
        // Enter on the dimmed button does nothing as well.
        if let Some(Dialog::Settings(p)) = ui.dialog.as_mut() { p.focus = 0; }
        ui.event(InputEvent::Key { raw: 7, keysym: 0xff0d, unshifted: 0xff0d, base: 0xff0d, keypad: false, text: None, mods: Default::default(), pressed: true, repeat: false }, &mut cx);
        assert!(ui.dialog.is_some() && ui.trash.asked == vec![Job::Count]);
    }
    #[test]
    fn empty_with_the_right_calls_the_emptying_and_then_counts_again() {
        let (mut ui, mut cx) = rig(granted());
        ui.run_script(parse_script("settings-open").unwrap().remove(0), &mut cx);
        // Nothing to empty yet (still counting), then an empty trash: dimmed.
        click(&mut ui, &mut cx, button_key(0));
        assert_eq!(ui.trash.asked, vec![Job::Count]);
        feed(&mut ui, &mut cx, Done::Counted(Ok(found(0, 0))));
        click(&mut ui, &mut cx, button_key(0));
        assert_eq!(ui.trash.asked, vec![Job::Count], "an empty trash has nothing to empty");
        ui.open_settings(&mut cx);
        feed(&mut ui, &mut cx, Done::Counted(Ok(found(2, 2048))));
        click(&mut ui, &mut cx, button_key(0));
        assert!(has(&ui, "Empty the hub trash?") && has(&ui, "2 copies (2.0 KB) are removed for good."), "Empty… asks first");
        click(&mut ui, &mut cx, question_button_key(1));
        assert_eq!(ui.trash.asked, vec![Job::Count, Job::Count, Job::Empty]);
        assert!(has(&ui, "Emptying…") && ui.dialog.is_some());
        feed(&mut ui, &mut cx, Done::Emptied(Ok(found(2, 2048))));
        assert_eq!(ui.toasts.current(), Some(("Trash emptied: 2.0 KB freed", false)));
        assert_eq!(ui.trash.asked.last(), Some(&Job::Count), "a new count follows");
        assert!(has(&ui, "Counting…") && matches!(ui.dialog, Some(Dialog::Settings(_))), "the page stays open and counts again");
        feed(&mut ui, &mut cx, Done::Counted(Ok(found(0, 0))));
        feed(&mut ui, &mut cx, Done::Counted(Ok(found(1, 1))));
        ui.run_script(parse_script("settings-empty").unwrap().remove(0), &mut cx);
        assert!(has(&ui, "1 copies (1 B) are removed for good."), "the script's word is the button: it asks");
        ui.event(InputEvent::Key { raw: 7, keysym: 0xff09, unshifted: 0xff09, base: 0xff09, keypad: false, text: None, mods: Default::default(), pressed: true, repeat: false }, &mut cx);
        ui.event(InputEvent::Key { raw: 8, keysym: 0xff0d, unshifted: 0xff0d, base: 0xff0d, keypad: false, text: None, mods: Default::default(), pressed: true, repeat: false }, &mut cx);
        assert_eq!(ui.trash.asked.last(), Some(&Job::Empty), "Tab to Empty, Enter");
        feed(&mut ui, &mut cx, Done::Emptied(Err("nope".into())));
        assert!(ui.toasts.is_shown() && has(&ui, "Counting…"));
    }
    #[test]
    fn the_question_cancel_and_esc_touch_nothing_and_the_toast_is_over_the_page() {
        let (mut ui, mut cx) = rig(granted());
        ui.open_settings(&mut cx);
        feed(&mut ui, &mut cx, Done::Counted(Ok(found(3, 3 << 20))));
        click(&mut ui, &mut cx, button_key(0));
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.focus == 0 && p.asking == Some(found(3, 3 << 20))), "Cancel has the focus");
        for line in ["Empty the hub trash?", "3 copies (3.0 MB) are removed for good.", "Cancel", "Empty"] { assert!(has(&ui, line), "{line}"); }
        // The question is a modal branch over the page: the page stays drawn under it, both dim what is under them, and
        // the page's own buttons take no click while it is asked.
        let at = |key: Key| ui.root.children.iter().position(|n| n.key == key);
        assert!(at(dialog_key()).is_some() && at(question_key()) > at(dialog_key()), "the question is over the page");
        assert!(has(&ui, "Deleted and moved sessions") && has(&ui, "3 copies · 3.0 MB · /x/trash"), "the page is seen under the question");
        assert!(ui.laid.get(question_key()).unwrap().dim.is_some() && ui.laid.get(dialog_key()).unwrap().dim.is_some());
        click(&mut ui, &mut cx, button_key(1));
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.asking.is_some()), "Close under the question did nothing");
        // Enter on Cancel, then a click on Cancel, then Esc: each gives the page back and asks nothing.
        ui.event(InputEvent::Key { raw: 7, keysym: 0xff0d, unshifted: 0xff0d, base: 0xff0d, keypad: false, text: None, mods: Default::default(), pressed: true, repeat: false }, &mut cx);
        assert!(has(&ui, "3 copies · 3.0 MB · /x/trash") && !has(&ui, "Empty the hub trash?") && ui.laid.get(question_key()).is_none());
        click(&mut ui, &mut cx, button_key(0));
        click(&mut ui, &mut cx, question_button_key(0));
        assert!(has(&ui, "Empty…") && !has(&ui, "Empty the hub trash?"));
        click(&mut ui, &mut cx, button_key(0));
        ui.event(InputEvent::Key { raw: 9, keysym: 0xff1b, unshifted: 0xff1b, base: 0xff1b, keypad: false, text: None, mods: Default::default(), pressed: true, repeat: false }, &mut cx);
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.asking.is_none()), "Esc answered the question, the page stays");
        assert_eq!(ui.trash.asked, vec![Job::Count], "nothing was emptied");
        // The result is said over the page, and goes by its time; the page stays.
        click(&mut ui, &mut cx, button_key(0));
        click(&mut ui, &mut cx, question_button_key(1));
        feed(&mut ui, &mut cx, Done::Emptied(Ok(found(3, 3 << 20))));
        assert_eq!(ui.toasts.current(), Some(("Trash emptied: 3.0 MB freed", false)));
        let toast = ui.root.children.iter().position(|n| n.key == super::super::toast::toast_key());
        let page = ui.root.children.iter().position(|n| n.key == dialog_key());
        assert!(toast.is_some() && toast > page, "the toast is drawn over the page: {toast:?} {page:?}");
        let due = ui.toasts.due().unwrap();
        crate::app::Content::timer(&mut ui, due, &mut cx);
        assert!(!ui.toasts.is_shown() && matches!(ui.dialog, Some(Dialog::Settings(_))), "the toast went by its time, the page stays");
        // A toast over the page takes the pointer as anywhere else: a click closes it, the page stays.
        ui.toast("Trash emptied: 1 B freed", &mut cx);
        click(&mut ui, &mut cx, super::super::toast::toast_key());
        assert!(!ui.toasts.is_shown() && matches!(ui.dialog, Some(Dialog::Settings(_))), "the click closed the toast over the page");
    }
    #[test]
    fn esc_closes_the_page_and_a_closed_page_takes_a_late_count_without_opening() {
        let (mut ui, mut cx) = rig(granted());
        ui.open_settings(&mut cx);
        ui.event(InputEvent::Key { raw: 7, keysym: 0xff1b, unshifted: 0xff1b, base: 0xff1b, keypad: false, text: None, mods: Default::default(), pressed: true, repeat: false }, &mut cx);
        assert!(ui.dialog.is_none() && !has(&ui, "Deleted and moved sessions"));
        feed(&mut ui, &mut cx, Done::Counted(Ok(found(1, 1))));
        assert!(ui.dialog.is_none());
    }
    #[test]
    fn the_sample_window_counts_nothing_and_empty_is_dimmed() {
        let (mut ui, mut cx) = rig(None);
        open_from_menu(&mut ui, &mut cx);
        assert!(has(&ui, "sample data") && !has(&ui, "Counting…"));
        assert!(ui.trash.asked.is_empty());
        click(&mut ui, &mut cx, button_key(0));
        assert!(ui.trash.asked.is_empty() && !ui.trash.ask(Job::Count) && !ui.toasts.is_shown());
        // The script's count fills the page so the question can be seen; its Empty still empties nothing here.
        for step in parse_script("settings-count 4 5120;settings-empty").unwrap() { ui.run_script(step, &mut cx); }
        assert!(has(&ui, "Empty the hub trash?") && has(&ui, "4 copies (5.0 KB) are removed for good."));
        click(&mut ui, &mut cx, question_button_key(1));
        assert!(ui.trash.asked.is_empty() && matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.asking.is_some()), "the sample window empties nothing");
        assert!(parse_script("settings-count 4").is_err() && parse_script("settings-count x 1").is_err());
        click(&mut ui, &mut cx, question_button_key(0));
        click(&mut ui, &mut cx, button_key(1));
        assert!(ui.dialog.is_none());
    }
}
