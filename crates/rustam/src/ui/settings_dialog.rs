//! The window of settings (the item "Settings…" of the account menu): the group "Trash" of the old hub — the row
//! "Deleted and moved sessions" with a count under it and the button "Empty…", which asks "Empty the hub trash?"
//! ("{n} copies ({size}) are removed for good.", Cancel / Empty) before anything is removed; the result is a toast drawn
//! over the page ("Trash emptied: {size} freed" / "Could not empty the trash: {err}"), the page stays and counts again.
//!
//! The page edits a PENDING set (`Pending`, the texts of its fields): the window, `config.toml` and `style.toml` change only on
//! "Apply" (`Ui::apply_settings`); "Close" with something pending asks "Discard the changes?".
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
use rustam_data::restore::{self, TrashEntry, TrashList, Restored};
use rustam_data::store::sessions_fs;
use rustam_data::write::{self, Access};
use rustam_style::Base;
use rustam_tree::{Key, Kind, Leaf, Node};
use crate::wl::Win;
use super::account::pipe;
use super::dialog::{Dialog, DialogAct, Reaction, dialog_key};
use rustam_proto::unit::MemoryLimits;
use crate::i18n::{self, Lang, tr, tr_key, trf};
use super::update::About;
use super::settings::{MEMORY_TITLE, MIN_GB, Prompt, Prompts, Settings, limits_over, memory_note, memory_shown, parse_gb};
use super::widgets::{fill, text};

const COUNT_FAILED: &str = tr_key("Could not count the trash");
const WORKER_STOPPED: &str = tr_key("the worker stopped");
const NO_FOLDERS: &str = tr_key("the window's folders are not known");

/// What a worker does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Job { Count, Empty, List, Restore(TrashEntry) }
/// How many copies and bytes the trash holds (or held, for an emptying) and where it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sizes { pub entries: usize, pub bytes: u64, pub root: PathBuf }
/// What a worker found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Done { Counted(Result<Sizes, String>), Emptied(Result<Sizes, String>), Listed(Result<TrashList, String>), Restored(Result<Restored, String>) }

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
fn list_now(places: &rustam_data::load::Places) -> Done {
    Done::Listed(std::panic::catch_unwind(|| restore::list_in(&sessions_fs::trash_root(places))).map_err(|_| WORKER_STOPPED.to_owned()))
}
fn restore_now(folders: &Folders, entry: &TrashEntry) -> Done {
    Done::Restored(match std::panic::catch_unwind(|| write::restore_from_trash(&folders.0, folders.1, entry)) {
        Ok(Ok(restored)) => Ok(restored), Ok(Err(error)) => Err(error.to_string()), Err(_) => Err(WORKER_STOPPED.to_owned()),
    })
}

/// The folders of the window the emptying is checked against again, and whether it is the main window.
type Folders = (std::sync::Arc<rustam_data::load::Places>, bool);

/// What the memory budget the main window gives the work slice waits for. The settings are the defaults until the first load
/// of `config.toml` is taken, and that load is read on a worker while the sessions' bus opens on its own: whichever comes
/// last gives the slice the budget (`apply_budget`, `config_taken`).
#[derive(Default, Debug, Clone, Copy)]
pub struct BudgetInputs {
    /// The window reads `config.toml` and has not taken its first load that parses yet.
    pub config_due: bool,
    /// The sessions' bus is up (`SessionEvent::UnitsReady` answered with the list).
    pub bus_up: bool,
}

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
        self.asked.push(job.clone());
        let Some(tx) = self.tx.clone() else {
            #[cfg(test)]
            if !self.no_loop { self.busy = true; return; }
            let failed = super::usage::NO_LOOP.to_owned();
            self.inbox.borrow_mut().push_back(match job { Job::Count => Done::Counted(Err(failed)), Job::Empty => Done::Emptied(Err(failed)), Job::List => Done::Listed(Err(failed)), Job::Restore(_) => Done::Restored(Err(failed)) });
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
            (Job::List, Some(folders)) => list_now(&folders.0),
            // Not live on real folders (`go_live_as` alone): there is no trash to list.
            (Job::List, None) => Done::Listed(Err(NO_FOLDERS.to_owned())),
            (Job::Restore(entry), Some(folders)) => restore_now(&folders, &entry),
            (Job::Restore(_), None) => Done::Restored(Err(NO_FOLDERS.to_owned())),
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

/// The focus of the first field of the section "Prompts" (the next one is `FOCUS_FIELD + 1`); their "Reset to
/// default" are the buttons 3 and 4.
pub const FOCUS_FIELD: usize = 10;
const FOCUS_RESET: usize = 3;
/// The focus of "Empty…" and "Restore…" (both in the group "Trash") and of "Close" (the window's bottom row, what Enter
/// presses when nothing else has the focus).
pub const FOCUS_EMPTY: usize = 0;
pub const FOCUS_CLOSE: usize = 1;
pub const FOCUS_RESTORE: usize = 2;
/// The focus of "Go back to rustam …" of the group "About": the button after the last "Reset to default".
pub const FOCUS_BACK: usize = FOCUS_RESET + Prompt::ALL.len();
/// The focus of the first choice of the group "Language" (one button per language, `Lang::ALL`): after "Go back".
pub const FOCUS_LANG: usize = FOCUS_BACK + 1;
/// The focus of "Apply" (the window's bottom row, left of "Close"): the place right after the last language's.
pub const FOCUS_APPLY: usize = FOCUS_LANG + Lang::ALL.len();
const _: () = assert!(FOCUS_APPLY < FOCUS_FIELD);
/// The fields of the section "Prompts": one editor per prompt (`Prompt::ALL`), filled from the settings when the page
/// opens; the settings take their texts when "Apply" is pressed (`Ui::apply_settings`, `Ui::keep_prompts`).
#[derive(Clone, Debug)]
pub struct PromptFields(pub Vec<rustam_edit::Editor>);
impl PartialEq for PromptFields { fn eq(&self, other: &Self) -> bool { self.texts() == other.texts() } }
impl Eq for PromptFields {}
/// The field number of the first memory field: the fields of the page are the prompts (`Prompt::ALL`), then the two of
/// the one of the section "Memory" (the budget), which is drawn above them.
pub const MEMORY_AT: usize = Prompt::ALL.len();
impl PromptFields {
    pub fn new(settings: &Settings) -> Self {
        let prompts = Prompt::ALL.iter().map(|p| settings.prompts.get(*p).to_owned());
        let memory = std::iter::once(memory_shown(&settings.memory));
        Self(prompts.chain(memory).map(|text| { let mut editor = rustam_edit::Editor::new(); editor.set_text(&text); editor }).collect())
    }
    pub fn texts(&self) -> Vec<String> { self.0.iter().map(rustam_edit::Editor::text).collect() }
    /// The prompts' texts, then the memory fields' texts.
    pub fn split(&self) -> (Vec<String>, Vec<String>) { let mut all = self.texts(); let memory = all.split_off(MEMORY_AT); (all, memory) }
}

/// What the page asks over itself: "Empty the hub trash?" about the count it shows, "Go back to rustam …?", or "Discard the
/// changes?" when it is closed with something pending.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask { Empty(Sizes), Back, Discard }

/// What the owner chose on the page that the window has not taken: the page edits this set and "Apply" gives it to the window
/// (`Ui::apply_settings`); nothing else holds any of it. What the memory field and the prompts say is pending when their texts
/// differ from the texts the page opened with (or last applied): see `Page::is_pending`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pending {
    /// The language chosen among the buttons of the group "Language".
    pub language: Option<Lang>,
    /// The style chosen among the buttons of the group "Style" (an id; "" is the built-in look). Choosing a style drops the
    /// colours pending for the one before it.
    pub style: Option<String>,
    /// The base colours set in the palette of the style the page shows: a colour, or `None` for "reset to the style's default".
    /// One entry per colour, the last one set. They belong to the style chosen when they were set: choosing a style drops them.
    pub colours: Vec<(Base, Option<[u8; 3]>)>,
}

/// The open window of settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub state: State,
    /// 0 "Empty…", 1 "Close" (what Enter presses), 2 "Restore…"; while the question is asked: 0 Cancel, 1 Empty.
    pub focus: usize,
    denied: Option<&'static str>,
    /// The question that is asked over the page, when one is.
    pub asking: Option<Ask>,
    pub listing: Option<TrashList>,
    pub list_busy: bool,
    pub selected: Option<usize>,
    pub offset: usize,
    /// The sections "Prompts" and "Memory": the prompts' fields, then the memory fields (`MEMORY_AT`).
    pub prompts: PromptFields,
    /// The memory fields' texts as the page opened: a field the owner did not touch keeps the value in force.
    pub memory_opened: Vec<String>,
    /// The machine's own limits, for the notes under the memory fields.
    machine: MemoryLimits,
    /// The group "About", as it was when the page opened.
    pub about: About,
    /// The language in force, as the page last drew it (the group "Language" fills its choice).
    pub language: Lang,
    /// The group "Style": the styles as the last rebuild saw them (`Ui::sync_style_page`), and the open palette of a base colour.
    pub style: super::settings_style::StyleView,
    pub palette: Option<super::settings_style::Palette>,
    /// What was chosen and not applied yet, and the prompts' texts as the page opened or last applied (`memory_opened` is the
    /// memory field's).
    pub pending: Pending,
    prompts_opened: Vec<String>,
}
impl Page {
    pub fn open(trash: &Trash, settings: &Settings, about: About) -> Self {
        let prompts = PromptFields::new(settings);
        let (prompts_opened, memory_opened) = prompts.split();
        Self { state: if trash.live { State::Counting } else { State::Sample }, focus: FOCUS_CLOSE, denied: trash.denied, asking: None, listing: None, list_busy: false, selected: None, offset: 0, prompts, memory_opened, machine: settings.machine, about, language: settings.language, style: Default::default(), palette: None, pending: Pending::default(), prompts_opened }
    }
    /// The page comes back after the question of "New style…" (`Ui::reopen_settings`): the window's side is read again
    /// (the trash, the group "About", what the page was asking) and what the owner chose stays pending.
    fn reopened(&mut self, trash: &Trash, about: About) {
        self.state = if trash.live { State::Counting } else { State::Sample };
        self.denied = trash.denied;
        self.about = about;
        self.focus = FOCUS_CLOSE;
        (self.asking, self.listing, self.list_busy, self.selected, self.offset, self.palette) = (None, None, false, None, 0, None);
    }
    /// The language the buttons show as chosen: the pending one, else the one in force.
    pub fn language_shown(&self) -> Lang { self.pending.language.unwrap_or(self.language) }
    /// The style the buttons show as chosen: the pending one, else the one in force.
    pub fn style_shown(&self) -> &str { self.pending.style.as_deref().unwrap_or(&self.style.chosen) }
    /// Another style than the one in force is chosen.
    pub fn style_pending(&self) -> bool { self.pending.style.as_deref().is_some_and(|id| id != self.style.chosen) }
    /// The editor of the base colours is the one of the style in force: the colours of a style that is only chosen are not
    /// shown (they are read from its file once it is in force).
    pub fn colours_editable(&self) -> bool { self.style.editable() && !self.style_pending() }
    /// Something was chosen or typed that "Apply" would give to the window.
    pub fn is_pending(&self) -> bool {
        self.pending.language.is_some_and(|lang| lang != self.language) || self.style_pending() || !self.pending.colours.is_empty()
            || self.prompts.texts() != [self.prompts_opened.clone(), self.memory_opened.clone()].concat()
    }
    /// What the memory field says of its text: why it is not a number (and what then stays), or `None`.
    pub fn memory_problem(&self) -> Option<&'static str> {
        parse_gb(&self.prompts.0.get(MEMORY_AT)?.text()).err()
    }
    /// What the memory field says when its number is above the fence: what it will be taken as.
    pub fn memory_over_fence(&self) -> Option<String> {
        super::settings::over_fence(&self.prompts.0.get(MEMORY_AT)?.text(), &self.machine)
    }
    /// The field that has the keyboard, on the page itself (not its question or the restore chooser).
    pub fn field_focus(&self) -> Option<usize> {
        let k = self.focus.checked_sub(FOCUS_FIELD)?;
        (k < self.prompts.0.len() && self.asking.is_none() && self.listing.is_none() && !self.list_busy).then_some(k)
    }
    /// Tab (`back`: Shift+Tab) on the page: the places in the order they are drawn, top to bottom (the group "About",
    /// "Style", "Language", "Trash": "Restore…", "Empty…", then the memory field, each prompt and its "Reset to default"),
    /// then "Apply" and "Close" last; on the question and the chooser it walks their `n` buttons as before.
    pub fn tab(&mut self, back: bool, n: usize) {
        if self.asking.is_some() || self.listing.is_some() || self.list_busy { self.focus = if back { (self.focus + n - 1) % n } else { (self.focus + 1) % n }; return; }
        let mut order = Vec::new();
        // "Go back to rustam …" is the page's first field (the group "About" heads it).
        if self.about.back.is_some() { order.push(FOCUS_BACK); }
        order.extend(self.style.order(self.colours_editable()));
        order.extend(FOCUS_LANG..FOCUS_LANG + Lang::ALL.len());
        order.extend([FOCUS_RESTORE, FOCUS_EMPTY, FOCUS_FIELD + MEMORY_AT]);
        for k in 0..MEMORY_AT { order.extend([FOCUS_FIELD + k, FOCUS_RESET + k]); }
        order.extend([FOCUS_APPLY, FOCUS_CLOSE]);
        let at = order.iter().position(|f| *f == self.focus).unwrap_or(0);
        self.focus = order[if back { (at + order.len() - 1) % order.len() } else { (at + 1) % order.len() }];
    }
    /// "Empty…" works: emptying is allowed and the trash holds something that was counted.
    pub fn can_empty(&self) -> bool { self.denied.is_none() && matches!(&self.state, State::Count(s) if s.entries > 0) }
    pub fn can_restore(&self) -> bool { self.can_empty() }
    /// Enter, or a click on the focused button. "Empty…" and the question's Empty are the window's (`Ui::empty_trash_now`).
    pub fn activate(&mut self) -> Reaction {
        if self.list_busy { return if self.focus == 0 { self.list_busy = false; self.focus = 2; Reaction::Stay(true) } else { Reaction::Stay(false) }; }
        if let Some(list) = &self.listing {
            return match self.focus {
                0 => { self.listing = None; self.selected = None; self.focus = 2; Reaction::Stay(true) },
                1 => if self.selected.is_some() { Reaction::Run(DialogAct::RestoreTrash, None) } else { Reaction::Stay(false) },
                2..=5 => { let index = self.offset + self.focus - 2; if index < list.entries.len() { self.selected = Some(index); Reaction::Stay(true) } else { Reaction::Stay(false) } },
                6 => { self.offset = self.offset.saturating_sub(4); Reaction::Stay(true) },
                7 => { if self.offset + 4 < list.entries.len() { self.offset += 4; } Reaction::Stay(true) },
                _ => Reaction::Stay(false),
            };
        }
        match (self.asking.is_some(), self.focus) {
            (true, 0) => Reaction::Stay(self.cancel_question()),
            (true, _) => match self.asking { Some(Ask::Back) => Reaction::Run(DialogAct::GoBack, None), Some(Ask::Discard) => Reaction::Close, _ => Reaction::Run(DialogAct::EmptyTrash, None) },
            (false, FOCUS_EMPTY) if self.can_empty() => Reaction::Run(DialogAct::EmptyTrash, None),
            (false, FOCUS_EMPTY) => Reaction::Stay(false),
            (false, FOCUS_RESTORE) if self.can_restore() => Reaction::Run(DialogAct::ListTrash, None),
            (false, FOCUS_RESTORE) => Reaction::Stay(false),
            // "Reset to default" of a prompt: its field gets the built-in text (kept when the page closes).
            (false, k) if (FOCUS_RESET..FOCUS_RESET + Prompt::ALL.len()).contains(&k) => {
                self.prompts.0[k - FOCUS_RESET].set_text(Prompt::ALL[k - FOCUS_RESET].default_text());
                Reaction::Stay(true)
            }
            // "Go back to rustam …": the question comes first; its "Go back" is the window's (`Ui::go_back_now`).
            (false, FOCUS_BACK) if self.about.back.is_some() => { self.asking = Some(Ask::Back); self.focus = 0; Reaction::Stay(true) }
            (false, FOCUS_BACK) => Reaction::Stay(false),
            // A language: it is chosen, pending until "Apply" (`Ui::language_pick`); the page stays.
            (false, k) if (FOCUS_LANG..FOCUS_LANG + Lang::ALL.len()).contains(&k) => Reaction::Run(DialogAct::Language(Lang::ALL[k - FOCUS_LANG]), None),
            // A place of the group "Style": the page acts on it and stays (`Ui::style_act`).
            (false, k) if super::settings_style::is_focus(k) => Reaction::Run(DialogAct::Style(super::settings_style::act_of(k)), None),
            // "Apply" is dimmed while nothing is pending: it does nothing then.
            (false, FOCUS_APPLY) if self.is_pending() => Reaction::Run(DialogAct::Apply, None),
            (false, FOCUS_APPLY) => Reaction::Stay(false),
            (false, _) => self.close(),
        }
    }
    /// "Close": with nothing pending the page closes; with something pending it asks "Discard the changes?" first.
    fn close(&mut self) -> Reaction {
        if !self.is_pending() { return Reaction::Close; }
        self.asking = Some(Ask::Discard);
        self.focus = 0; // Cancel: a stray Enter never throws the changes away
        Reaction::Stay(true)
    }
    /// Esc: the question, the chooser are answered Cancel; on the page itself it is "Close".
    pub fn escape(&mut self) -> Reaction { if self.cancel_question() { Reaction::Stay(true) } else { self.close() } }
    /// Cancel of the question (its button, Esc): back to the page, "Empty…" focused. True when a question was asked.
    pub fn cancel_question(&mut self) -> bool {
        if self.listing.take().is_some() || self.list_busy { self.list_busy = false; self.selected = None; self.focus = 2; return true; }
        let Some(asked) = self.asking.take() else { return false };
        self.focus = match asked { Ask::Back => FOCUS_BACK, Ask::Discard => FOCUS_APPLY, Ask::Empty(_) => 0 };
        true
    }
    pub fn caption(&self) -> String {
        match &self.state {
            State::Sample => tr("sample data").into_owned(),
            State::Counting => tr("Counting…").into_owned(),
            State::Emptying => tr("Emptying…").into_owned(),
            State::Count(s) => trf("{0} copies · {1} · {2}", &[&s.entries, &human_size(s.bytes), &s.root.display()]),
            State::Failed(text) => i18n::tr_known(text).into_owned(),
        }
    }
}

fn wrapped(key: Key, value: &str, size: f32) -> Node {
    let mut n = text(key, value, rustam_style::Role::TextMuted.color(), size, false);
    if let Kind::Leaf(Leaf::Text(spec)) = &mut n.kind { spec.wrap = true; }
    n.size.w = fill();
    n
}
/// The lines above the window's buttons: the title and the groups, the group "Trash" with its two buttons among them.
pub fn content(page: &Page) -> Vec<Node> {
    let key = dialog_key();
    let mut out = vec![text(key.child_text("title"), tr("Settings"), rustam_style::Role::Text.color(), 16.0, false)];
    // The group "About" comes first: which build runs and the way back are read without scrolling past the prompts.
    out.extend(about_content(page));
    out.extend([
        text(key.child_text("group"), tr("Trash"), rustam_style::Role::TextMuted.color(), 12.0, false),
        super::dialog::wrapped_sized(key.child_text("row"), &tr("Deleted and moved sessions"), rustam_style::Role::Text.color(), 13.0),
        wrapped(key.child_text("caption"), &page.caption(), 12.0),
    ]);
    if let (Some(phrase), false) = (page.denied, page.state == State::Sample) { out.push(wrapped(key.child_text("denied"), phrase, 12.0)); }
    // Its two buttons, left-aligned in a row of their own so the page's column does not stretch them.
    let asking = page.asking.is_some();
    let restore = super::dialog::button_with(super::dialog::button_key(FOCUS_RESTORE), &tr("Restore…"), false, !asking && page.focus == FOCUS_RESTORE);
    let empty = super::dialog::button_with(super::dialog::button_key(FOCUS_EMPTY), &tr("Empty…"), true, !asking && page.focus == FOCUS_EMPTY);
    let mut trash_row = rustam_tree::Node::new(key.child_text("trash-buttons"), rustam_tree::Kind::Row);
    trash_row.size.w = super::widgets::fill(); trash_row.size.h = super::widgets::fixed(32.0);
    trash_row.flex.gap = 8.0;
    trash_row.children.push(if page.can_restore() { restore } else { super::view::dimmed(restore) });
    trash_row.children.push(if page.can_empty() { empty } else { super::view::dimmed(empty) });
    out.push(trash_row);
    // The section "Memory": a one-line field of GB for the heavy work of all sessions, what it means under it (and why a
    // text is not taken, when it is not).
    out.push(text(key.child_text("group-memory"), tr("Memory"), rustam_style::Role::TextMuted.color(), 12.0, false));
    let k = MEMORY_AT;
    out.push(super::dialog::wrapped_sized(key.child_text("memory-title").child_number(0), &tr(MEMORY_TITLE), rustam_style::Role::Text.color(), 13.0));
    out.push(super::dialog::text_box(super::dialog::field_n_key(k), page.field_focus() == Some(k), &page.prompts.0[k]));
    out.push(wrapped(key.child_text("memory-note").child_number(0), &memory_note(&page.machine), 12.0));
    if let Some(problem) = page.memory_problem() { out.push(wrapped(key.child_text("memory-problem").child_number(0), &tr(problem), 12.0)); }
    if let Some(over) = page.memory_over_fence() { out.push(wrapped(key.child_text("memory-fence").child_number(0), &over, 12.0)); }
    // The section "Prompts": each prompt's title, its field of lines, what its labels stand for, "Reset to default".
    out.push(text(key.child_text("group-prompts"), tr("Prompts"), rustam_style::Role::TextMuted.color(), 12.0, false));
    for (k, prompt) in Prompt::ALL.iter().enumerate() {
        out.push(super::dialog::wrapped_sized(key.child_text("prompt-title").child_number(k as u64), &tr(prompt.title()), rustam_style::Role::Text.color(), 13.0));
        out.push(super::dialog::text_box(super::dialog::field_n_key(k), page.field_focus() == Some(k), &page.prompts.0[k]));
        out.push(wrapped(key.child_text("prompt-note").child_number(k as u64), &tr(prompt.note()), 12.0));
        let reset = super::dialog::button_with(super::dialog::button_key(FOCUS_RESET + k), &tr("Reset to default"), false, page.asking.is_none() && page.focus == FOCUS_RESET + k);
        let reset = if page.prompts.0[k].text() == prompt.default_text() { super::view::dimmed(reset) } else { reset };
        // In a row of its own, so the page's column does not stretch the button across: it fits its words.
        let mut row = rustam_tree::Node::new(key.child_text("prompt-reset").child_number(k as u64), rustam_tree::Kind::Row);
        row.size.w = super::widgets::fill(); row.size.h = super::widgets::fixed(32.0);
        row.children.push(reset);
        out.push(row);
    }
    out
}
/// The group "About": which build runs, how it came here and, when the install keeps one, the way back to the previous.
fn about_content(page: &Page) -> Vec<Node> {
    let key = dialog_key();
    let mut out = vec![text(key.child_text("group-about"), tr("About"), rustam_style::Role::TextMuted.color(), 12.0, false)];
    out.push(super::dialog::wrapped_sized(key.child_text("about-own"), page.about.own.as_str(), rustam_style::Role::Text.color(), 13.0));
    out.push(wrapped(key.child_text("about-line"), &page.about.line, 12.0));
    if let Some((_, label)) = &page.about.back {
        let back = super::dialog::button_with(super::dialog::button_key(FOCUS_BACK), &trf("Go back to rustam {0}", &[&label]), false, page.asking.is_none() && page.focus == FOCUS_BACK);
        let mut row = rustam_tree::Node::new(key.child_text("about-back"), rustam_tree::Kind::Row);
        row.size.w = super::widgets::fill(); row.size.h = super::widgets::fixed(32.0);
        row.children.push(back);
        out.push(row);
    } else if let Some(label) = &page.about.stale_back {
        let line = trf("The previous build ({0}) is older than restart-in-place: rustam-ctl update --back switches to it for the next start.", &[&label]);
        out.push(wrapped(key.child_text("about-back-old"), &line, 12.0));
    }
    out.extend(super::settings_style::content(page));
    out.extend(language_content(page));
    out
}
/// The group "Language": one choice per language, each in its own name (never translated); the one in force is filled.
fn language_content(page: &Page) -> Vec<Node> {
    let key = dialog_key();
    let mut row = rustam_tree::Node::new(key.child_text("language-row"), rustam_tree::Kind::Row);
    row.size.w = super::widgets::fill(); row.size.h = super::widgets::fixed(32.0);
    row.flex.gap = 8.0;
    for (k, lang) in Lang::ALL.into_iter().enumerate() {
        row.children.push(super::dialog::choice(FOCUS_LANG + k, lang.native_name(), lang == page.language_shown(), page.asking.is_none() && page.focus == FOCUS_LANG + k));
    }
    vec![text(key.child_text("group-language"), tr("Language"), rustam_style::Role::TextMuted.color(), 12.0, false), row]
}
/// The existing dialog's button rows form the restore chooser, four copies at a time.
pub fn restore_content(page: &Page) -> Vec<Node> {
    let key = dialog_key();
    let mut out = vec![super::dialog::wrapped_sized(key.child_text("restore-title"), &tr("Restore a conversation"), rustam_style::Role::Text.color(), 16.0)];
    if page.list_busy { out.push(text(key.child_text("restore-wait"), tr("Reading the trash…"), rustam_style::Role::TextMuted.color(), 12.0, false)); return out; }
    let Some(list) = &page.listing else { return out };
    if list.entries.is_empty() { out.push(text(key.child_text("restore-empty"), tr("No readable copies"), rustam_style::Role::TextMuted.color(), 12.0, false)); }
    for (index, entry) in list.entries.iter().enumerate().skip(page.offset).take(4) {
        let project = entry.project.file_name().unwrap_or_default().to_string_lossy();
        let when = super::data::ago(chrono::Utc::now(), entry.time);
        let moved = if entry.moved_to.is_some() { tr(" · moved") } else { "".into() };
        let label = format!("{} · {} · {}{}", entry.name, project, when, moved);
        out.push(super::dialog::button_with(super::dialog::button_key(index - page.offset + 2), &label, false, page.selected == Some(index)));
    }
    if list.unreadable > 0 { out.push(text(key.child_text("unreadable"), trf("{0} unreadable copies", &[&list.unreadable]), rustam_style::Role::TextMuted.color(), 12.0, false)); }
    if list.entries.len() > 4 {
        out.push(super::dialog::button_with(super::dialog::button_key(6), &tr("Previous"), false, page.focus == 6));
        out.push(super::dialog::button_with(super::dialog::button_key(7), &tr("Next"), false, page.focus == 7));
    }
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
    let (title, body, go, danger) = match page.asking.as_ref()? {
        Ask::Empty(sizes) => (tr("Empty the hub trash?").into_owned(), trf("{0} copies ({1}) are removed for good.", &[&sizes.entries, &human_size(sizes.bytes)]), tr("Empty"), true),
        Ask::Back => {
            let label = page.about.back.as_ref().map_or("", |(_, label)| label.as_str());
            let body = tr("The window restarts; sessions keep running.").into_owned();
            (trf("Go back to rustam {0}?", &[&label]), body, tr("Go back"), false)
        }
        Ask::Discard => (tr("Discard the changes?").into_owned(), tr("The settings you changed were not applied.").into_owned(), tr("Discard"), true),
    };
    let key = question_key();
    let mut col = super::dialog::card(key, super::dialog::WIDTH);
    let mut body = text(key.child_text("body"), body, rustam_style::Role::Text.color(), 13.0, false);
    if let Kind::Leaf(Leaf::Text(spec)) = &mut body.kind { spec.wrap = true; }
    body.size.w = fill();
    col.children.push(text(key.child_text("title"), title, rustam_style::Role::Text.color(), 16.0, false));
    col.children.push(body);
    let buttons = vec![
        super::dialog::button_with(question_button_key(0), &tr("Cancel"), false, page.focus == 0),
        super::dialog::button_with(question_button_key(1), &go, danger, page.focus == 1),
    ];
    Some(super::dialog::finish(col, key, buttons, super::dialog::upper_third(super::dialog::WIDTH, viewport, scale120)))
}

impl super::Ui {
    /// "Settings…": the page opens (the menus close) and the trash is counted.
    pub(super) fn open_settings(&mut self, cx: &mut crate::app::Cx) {
        self.settings_parked = None;
        self.show_settings(Page::open(&self.trash, &self.settings, self.settings_about()), cx);
    }
    /// The page comes back after the question of "New style…" (the question stood in its place, `Ui::style_ask_name`): the page
    /// that was parked, with what the owner chose still pending; a fresh page when none is parked.
    pub(super) fn reopen_settings(&mut self, cx: &mut crate::app::Cx) {
        let Some(mut page) = self.settings_parked.take() else { return self.open_settings(cx) };
        page.reopened(&self.trash, self.settings_about());
        self.show_settings(*page, cx);
    }
    fn show_settings(&mut self, page: Page, cx: &mut crate::app::Cx) {
        self.close_chrome();
        self.open_dialog(Dialog::Settings(Box::new(page)), cx);
        self.trash.ask(Job::Count);
        // A job that could not start has answered already.
        self.take_trash(cx);
    }
    /// A click on a language of the page: it is chosen and waits for "Apply"; the window stays in the language in force.
    pub(super) fn language_pick(&mut self, lang: Lang, cx: &mut crate::app::Cx) {
        let Some(Dialog::Settings(page)) = self.dialog.as_mut() else { return };
        page.pending.language = Some(lang);
        self.rebuild(cx);
    }
    /// The script's `language CODE`: on the open page it is a click on that language (pending); with no page open it sets the
    /// window's language at once (how a rig shot starts in a language).
    pub(super) fn script_language(&mut self, lang: Lang, cx: &mut crate::app::Cx) {
        if matches!(self.dialog, Some(Dialog::Settings(_))) { self.language_pick(lang, cx); } else { self.set_language(lang, cx); }
    }
    /// "Apply" of the page (its button, Ctrl+Enter, the script's `settings-apply`): everything pending is given to the window
    /// in this order: the style choice, the colours (each one key of `style.toml`; the window takes them by the file watch), the language, the memory, the prompts. Each step does what it did when it ran by
    /// itself and says its own failure by its own toast; the rest still applies. Afterwards nothing is pending and the page
    /// stays open, showing what is in force.
    pub(super) fn apply_settings(&mut self, cx: &mut crate::app::Cx) {
        let Some(Dialog::Settings(page)) = self.dialog.as_mut() else { return };
        if !page.is_pending() { return; }
        let pending = std::mem::take(&mut page.pending);
        page.palette = None;
        let (prompts, memory) = page.prompts.split();
        let memory_opened = page.memory_opened.clone();
        if let Some(id) = pending.style { self.set_style(&id, cx); }
        for (base, value) in pending.colours { self.palette_write(base, value, cx); }
        if let Some(lang) = pending.language { self.set_language(lang, cx); }
        self.keep_memory(memory, memory_opened, cx);
        self.keep_prompts(prompts, cx);
        let Some(Dialog::Settings(page)) = self.dialog.as_mut() else { return };
        // the memory field shows the value in force: a number above the fence is the fence now
        if page.memory_over_fence().is_some() { page.prompts.0[MEMORY_AT].set_text(&memory_shown(&self.settings.memory)); }
        // A memory field that is not a number was not taken (`keep_memory`): it stays pending, and the line under it says why.
        let (prompts_now, memory_now) = page.prompts.split();
        page.prompts_opened = prompts_now;
        if page.memory_problem().is_none() { page.memory_opened = memory_now; }
        // "Apply" is dimmed now: the keyboard moves on to "Close"
        if page.focus == FOCUS_APPLY && !page.is_pending() { page.focus = FOCUS_CLOSE; }
        self.rebuild(cx);
    }
    /// The script's `settings-prompt N`: the page (opened when it is not) with the keyboard in the field of prompt `N`.
    pub(super) fn script_settings_prompt(&mut self, k: usize, cx: &mut crate::app::Cx) {
        if !matches!(self.dialog, Some(Dialog::Settings(_))) { self.open_settings(cx); }
        let before = self.dialog.as_ref().and_then(Dialog::focused_node);
        if let Some(dialog) = self.dialog.as_mut() && dialog.focus_field(k) { self.rebuild(cx); }
        self.dialog_reveal(before, cx);
    }
    /// The script's `settings-memory GB`: the page (opened when it is not: this step's one rule) with the memory field typed as
    /// the owner would. It is pending like any typed change; `settings-apply` takes it.
    pub(super) fn script_settings_memory(&mut self, gb: String, cx: &mut crate::app::Cx) {
        if !matches!(self.dialog, Some(Dialog::Settings(_))) { self.open_settings(cx); }
        let Some(Dialog::Settings(page)) = self.dialog.as_mut() else { return };
        page.prompts.0[MEMORY_AT].set_text(&gb);
        self.rebuild(cx);
    }
    /// The memory field's `texts` (one), against `opened`, the texts the page had: a field left as it was keeps its value
    /// (a default stays the default), an empty one is the default, a number is taken (at least `MIN_GB`), a text that is not
    /// a number is not taken. A change is saved into `config.toml` and the main window gives the slice its new budget.
    pub(super) fn keep_memory(&mut self, texts: Vec<String>, opened: Vec<String>, cx: &mut crate::app::Cx) {
        let mut gb = self.settings.memory_gb;
        if let Some(text) = texts.first() && opened.first() != Some(text) && let Ok(parsed) = parse_gb(text) { gb = parsed.map_or(0.0, |v| v.max(MIN_GB)); }
        if gb == self.settings.memory_gb { return; }
        self.set_memory_gb(gb, cx);
        self.apply_budget(false);
    }
    /// The budget of all heavy work is `gb` GB (zero: the machine's default): the settings take it and `config.toml` keeps it
    /// (`sessions_memory_gb`). The slice is given it by `apply_budget`.
    pub(super) fn set_memory_gb(&mut self, gb: f64, cx: &mut crate::app::Cx) {
        self.settings.memory_gb = gb;
        self.settings.memory = limits_over(self.settings.machine, gb);
        self.memory_sync();
        if self.data.is_some() && self.registry.why_off().is_none() {
            let path = self.places.paths.config.join("config.toml");
            if let Err(why) = rustam_data::store::projects::save_memory(&path, 0.0, gb) { self.toast_error(trf("Could not save the memory budget: {0}", &[&why]), cx); }
        }
    }
    /// "Apply" gives `lang` to the window: the settings take it (`i18n::set` is called here and in `config_taken`, nowhere
    /// else), `config.toml` keeps it (`language`), and the whole window is drawn again in it, the page too.
    pub(super) fn set_language(&mut self, lang: Lang, cx: &mut crate::app::Cx) {
        if self.settings.language == lang { return; }
        self.settings.language = lang;
        i18n::set(lang);
        if self.data.is_some() && self.registry.why_off().is_none() {
            let path = self.places.paths.config.join("config.toml");
            if let Err(why) = rustam_data::store::projects::save_language(&path, lang.code()) { self.toast_error(trf("Could not save the language: {0}", &[&why]), cx); }
        }
        // what the page took when it opened (the group "About") is said in the new language too
        let about = self.settings_about();
        if let Some(Dialog::Settings(page)) = self.dialog.as_mut() { page.about = about; }
        self.language_changed(cx);
    }
    /// The window's language is another one now (`set_language`, or a load of `config.toml` that names another): what the
    /// window kept of words made in the old one is made again by its owner, then the window is drawn again. The tray tells its
    /// tooltip again; the reader makes the label lines of its paragraphs again; the chat panel drops the note a click made;
    /// the rows of the data are made from the data again (the rows the window made itself keep English and are said at their
    /// drawing, `view.rs`).
    pub(super) fn language_changed(&mut self, cx: &mut crate::app::Cx) {
        self.retranslate_tray();
        self.reader.language_changed();
        self.chat.language_changed();
        let model = self.data.as_ref().map(super::data::Data::model_now);
        if !model.is_some_and(|model| self.apply_model(model, cx)) { self.rebuild(cx); }
    }
    /// A load of `config.toml` the window took: the settings are its. The main window gives the slice the budget it names
    /// when it is the first load (the budget waited for it, `BudgetInputs`) or names another budget than the one in force,
    /// once the sessions' bus is up (before it, `SessionEvent::UnitsReady` gives it).
    /// A load that does not parse names no budget (RU-141 (4): it gave the slice the machine's 80 % until the file was
    /// fixed): the budget in force stays, owned by the last good load, and before any good load the budget still waits.
    pub(super) fn config_taken(&mut self, config: &rustam_data::store::projects::Config) {
        let (before, language) = (self.settings.memory, self.settings.language);
        let good = config.load_error.is_none();
        let first = good && std::mem::take(&mut self.budget_inputs.config_due);
        self.settings = Settings::from_config_on(config, self.settings.machine);
        // A file that does not parse names no language either: the window keeps the one of the last good load (a typo in
        // config.toml turned a Russian window English until the file was fixed).
        if !good { self.settings.memory = before; self.settings.language = language; }
        i18n::set(self.settings.language);
        // The style is the same: a file that does not parse names none, the style of the last good load stays; the
        // terminal's look is the file's `font` under the style's own (`apply_look`).
        self.style_owner.set_config_look(self.settings.look.clone());
        if good { self.style_named(&config.style); }
        self.apply_look();
        self.memory_sync();
        if self.budget_inputs.bus_up && good && (first || self.settings.memory != before) { self.apply_budget(false); }
    }
    /// Give the work slice the settings' budget. Only the main window on the real folders does (`limits_live`), and only
    /// once its settings are those of `config.toml` (`config_taken`): the sessions' bus can be up before the first load is
    /// read, and the defaults given then stayed on the slice. At the start (`start`) any other window only looks at the
    /// slice (`watch_budget`). The slice answers as `SessionEvent::BudgetSet`, then `SessionEvent::Budget`.
    pub(super) fn apply_budget(&mut self, start: bool) {
        let limits = self.limits_live.then_some(self.settings.memory);
        if limits.is_none() && !start { return; }
        if limits.is_some() && self.budget_inputs.config_due { return; }
        #[cfg(test)]
        self.limits_asked.push(limits);
        let Some(sessions) = self.data.as_ref().and_then(super::data::Data::sessions) else { return };
        match limits { Some(limits) => sessions.set_budget(limits), None => sessions.watch_budget() }
    }
    /// The page closed with `texts` in its prompt fields (in `Prompt::ALL` order): the settings take them, and a window
    /// that reads the hub's data and may change it writes them into its `config.toml` (`save_prompts`: only their keys).
    /// An empty field is the default. The config's next load gives the same prompts back.
    pub(super) fn keep_prompts(&mut self, texts: Vec<String>, cx: &mut crate::app::Cx) {
        let [summary, continue_new]: [String; 2] = match texts.try_into() { Ok(texts) => texts, Err(_) => return };
        let config = rustam_data::store::projects::Config { prompt_summary: summary.clone(), prompt_continue: continue_new.clone(), ..Default::default() };
        let prompts = Prompts::from_config(&config);
        if prompts == self.settings.prompts { return; }
        self.settings.prompts = prompts;
        // config.toml, not the registry: a registry file that cannot be read does not stop it (the gate's reasons do).
        if self.data.is_none() || self.registry.why_off().is_some() { return; }
        let path = self.places.paths.config.join("config.toml");
        if let Err(why) = rustam_data::store::projects::save_prompts(&path, &summary, &continue_new) { self.toast_error(trf("Could not save the prompts: {0}", &[&why]), cx); }
    }
    /// "Empty…" of the page (or the script's `settings-empty`) asks "Empty the hub trash?" about the count shown; Empty of
    /// the question starts the emptying. Only a page that may empty does either; the right is checked again by the
    /// emptying itself (`write::empty_trash`).
    pub(super) fn empty_trash_now(&mut self, cx: &mut crate::app::Cx) {
        let Some(Dialog::Settings(page)) = self.dialog.as_mut() else { return };
        if !page.can_empty() || page.asking == Some(Ask::Back) { return; }
        if page.asking.is_none() {
            let State::Count(sizes) = &page.state else { return };
            page.asking = Some(Ask::Empty(sizes.clone()));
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
    /// "Go back" of the question over the page: the window hands over to the previous build, unless something in it would
    /// be lost (`Ui::restart_on`, the path of "Restart to update"). The question is closed either way.
    pub(super) fn go_back_now(&mut self, cx: &mut crate::app::Cx) {
        let Some(Dialog::Settings(page)) = self.dialog.as_mut() else { return };
        if page.asking != Some(Ask::Back) { return; }
        let Some((id, _)) = page.about.back.clone() else { return };
        page.asking = None;
        page.focus = FOCUS_BACK;
        self.rebuild(cx);
        self.restart_on(id, cx);
    }
    pub(super) fn list_trash_now(&mut self, cx: &mut crate::app::Cx) {
        let Some(Dialog::Settings(page)) = self.dialog.as_mut() else { return };
        if !page.can_restore() || !self.trash.ask(Job::List) { return; }
        page.list_busy = true;
        page.focus = 0;
        self.rebuild(cx);
        self.take_trash(cx);
    }
    pub(super) fn restore_trash_now(&mut self, cx: &mut crate::app::Cx) {
        let Some(Dialog::Settings(page)) = self.dialog.as_mut() else { return };
        let Some(entry) = page.listing.as_ref().and_then(|list| page.selected.and_then(|k| list.entries.get(k))).cloned() else { return };
        if !self.trash.ask(Job::Restore(entry)) { return; }
        page.listing = None;
        page.selected = None;
        page.state = State::Counting;
        self.rebuild(cx);
        self.take_trash(cx);
    }
    pub(super) fn restore_pick(&mut self, index: usize, cx: &mut crate::app::Cx) {
        let Some(Dialog::Settings(page)) = self.dialog.as_mut() else { return };
        if page.listing.as_ref().is_none_or(|list| index >= list.entries.len()) { return; }
        page.offset = index / 4 * 4;
        page.selected = Some(index);
        page.focus = 1;
        self.rebuild(cx);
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
                    Ok(removed) => self.toast(trf("Trash emptied: {0} freed", &[&human_size(removed.bytes)]), cx),
                    Err(error) => self.toast_error(trf("Could not empty the trash: {0}", &[&error]), cx),
                }
                // Whatever came of it, what is left is counted again.
                let Some(Dialog::Settings(page)) = self.dialog.as_mut() else { return };
                page.state = State::Counting;
                self.trash.ask(Job::Count);
                self.rebuild(cx);
                self.take_trash(cx);
            }
            Done::Listed(result) => {
                let Some(Dialog::Settings(page)) = self.dialog.as_mut() else { return };
                if !page.list_busy { return; }
                page.list_busy = false;
                match result { Ok(list) => page.listing = Some(list), Err(error) => { self.toast_error(trf("Could not read the trash: {0}", &[&error]), cx); return; } }
                self.rebuild(cx);
            }
            Done::Restored(result) => {
                match result {
                    Ok(restored) => {
                        // back, but the trash entry stayed: said in the same toast, it is not an error of the restore
                        match &restored.entry_left {
                            Some(note) => self.toast(trf("Restored: {0}, but {1}", &[&restored.name, &note]), cx),
                            None => self.toast(trf("Restored: {0}", &[&restored.name]), cx),
                        }
                        if let Some(data) = self.data.as_mut() { data.transcripts_changed(); } },
                    Err(error) => self.toast_error(trf("Could not restore: {0}", &[&error]), cx),
                }
                if let Some(Dialog::Settings(page)) = self.dialog.as_mut() { page.state = State::Counting; }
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
    /// RU-109 (8): in a low window the Prompts fields are below the page's view; Tab (and the script's `settings-prompt`)
    /// giving one the keyboard scrolls the page so the field stands whole in view.
    #[test]
    fn a_prompt_field_that_takes_the_keyboard_comes_into_the_pages_view() {
        use crate::ui::dialog::{field_n_key, scroll_key};
        let (mut ui, mut cx) = rig(None);
        ui.resize(Size { w: 1405, h: 400 }, 120, &mut cx);
        ui.open_settings(&mut cx);
        let view = |ui: &Ui| ui.laid.get(scroll_key()).unwrap().inner;
        let whole = |ui: &Ui, key: Key| { let (r, v) = (ui.laid.get(key).unwrap().rect, view(ui)); r.y >= v.y && r.y + r.h <= v.y + v.h };
        let last = Prompt::ALL.len() - 1;
        assert!(!whole(&ui, field_n_key(last)), "the last prompt is below the view at first: {:?} in {:?}", ui.laid.get(field_n_key(last)).unwrap().rect, view(&ui));
        let tab = |ui: &mut Ui, cx: &mut Cx, raw: u32| ui.event(InputEvent::Key { raw, keysym: 0xff09, unshifted: 0xff09, base: 0xff09, keypad: false, text: None, mods: Default::default(), pressed: true, repeat: false }, cx);
        let mut raw = 30;
        while !matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.field_focus() == Some(last)) {
            raw += 1;
            assert!(raw < 60, "Tab reaches the last prompt");
            tab(&mut ui, &mut cx, raw);
        }
        assert!(whole(&ui, field_n_key(last)), "Tab into the field brought it into view");
        // The owner scrolls back up: the field keeps the keyboard and the page stays where he left it.
        ui.state.tree.scroll.insert(scroll_key(), rustam_tree::Offset::default());
        ui.rebuild(&mut cx);
        ui.event(InputEvent::Key { raw: 70, keysym: 'a' as u32, unshifted: 'a' as u32, base: 'a' as u32, keypad: false, text: Some("a".into()), mods: Default::default(), pressed: true, repeat: false }, &mut cx);
        assert_eq!(ui.state.tree.scroll.get(&scroll_key()).copied().unwrap_or_default().y, 0, "only a move of the keyboard scrolls");
        // The script's step does the same.
        ui.run_script(parse_script("settings-prompt 0").unwrap().remove(0), &mut cx);
        ui.state.tree.scroll.insert(scroll_key(), rustam_tree::Offset::default());
        ui.rebuild(&mut cx);
        ui.run_script(parse_script(&format!("settings-prompt {last}")).unwrap().remove(0), &mut cx);
        assert!(whole(&ui, field_n_key(last)), "settings-prompt brings its field into view");
    }
    /// RU-109 (8), the click: a prompt field whose top edge only shows under the page's view takes the keyboard by a click
    /// there, and the page scrolls so the field stands whole in view (it stayed cut by the edge).
    #[test]
    fn a_prompt_field_clicked_at_the_pages_edge_comes_into_view() {
        use crate::ui::dialog::{field_n_key, scroll_key};
        if !std::path::Path::new("/usr/share/fonts/TTF/DejaVuSans.ttf").is_file() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::with_text(std::rc::Rc::new(std::cell::RefCell::new(crate::fonts::Fonts::new(Some("DejaVu Sans")).unwrap())), 120, std::time::Instant::now());
        ui.resize(Size { w: 1405, h: 400 }, 120, &mut cx);
        ui.open_settings(&mut cx);
        let last = Prompt::ALL.len() - 1;
        let view = ui.laid.get(scroll_key()).unwrap().inner;
        let field = ui.laid.get(field_n_key(last)).unwrap().rect;
        // The page scrolled so that only the field's top 12 px show at the bottom of its view.
        ui.state.tree.scroll.insert(scroll_key(), rustam_tree::Offset { x: 0, y: field.y - (view.y + view.h - 12) });
        ui.rebuild(&mut cx);
        let field = ui.laid.get(field_n_key(last)).unwrap().rect;
        assert!(field.y < view.y + view.h && field.y + field.h > view.y + view.h, "the field is cut by the view's bottom: {field:?} in {view:?}");
        let at = (f64::from(field.x + 30), f64::from(view.y + view.h - 6));
        ui.event(InputEvent::PointerMove { x: at.0, y: at.1 }, &mut cx);
        for pressed in [true, false] { ui.event(InputEvent::PointerButton { x: at.0, y: at.1, button: 0x110, pressed }, &mut cx); }
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.field_focus() == Some(last)), "the click gave the field the keyboard");
        let (field, view) = (ui.laid.get(field_n_key(last)).unwrap().rect, ui.laid.get(scroll_key()).unwrap().inner);
        assert!(field.y >= view.y && field.y + field.h <= view.y + view.h, "the clicked field stands whole in view: {field:?} in {view:?}");
    }
    /// The page did not move by the keys of the old hub's GtkScrolledWindow: off a prompt's field, Page Up / Page Down
    /// scroll it a page (nine tenths of its view), Home / End to its top and end; in a prompt's field they are the field's.
    #[test]
    fn page_up_page_down_home_and_end_scroll_the_page_off_a_field() {
        use crate::ui::dialog::scroll_key;
        let (mut ui, mut cx) = rig(None);
        ui.resize(Size { w: 1405, h: 300 }, 120, &mut cx);
        ui.open_settings(&mut cx);
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.field_focus().is_none()), "a button has the keyboard");
        let at = |ui: &Ui| ui.state.tree.scroll.get(&scroll_key()).copied().unwrap_or_default().y;
        let press = |ui: &mut Ui, cx: &mut Cx, raw: u32, keysym: u32| ui.event(InputEvent::Key { raw, keysym, unshifted: keysym, base: keysym, keypad: false, text: None, mods: Default::default(), pressed: true, repeat: false }, cx);
        let item = ui.laid.get(scroll_key()).unwrap();
        let (view, content) = (item.scroll_viewport.unwrap().h, item.content_size.unwrap().h);
        assert!(content > view + view * 9 / 10, "a page longer than two views: {content} in {view}");
        press(&mut ui, &mut cx, 40, 0xff56);
        assert_eq!(at(&ui), view * 9 / 10, "Page Down: nine tenths of the view");
        press(&mut ui, &mut cx, 41, 0xff57);
        assert_eq!(at(&ui), content - view, "End: the end of the page");
        press(&mut ui, &mut cx, 42, 0xff55);
        assert_eq!(at(&ui), content - view - view * 9 / 10, "Page Up");
        press(&mut ui, &mut cx, 43, 0xff50);
        assert_eq!(at(&ui), 0, "Home: the top");
        press(&mut ui, &mut cx, 44, 0xff55);
        assert_eq!(at(&ui), 0, "the top stops it");
        // in a prompt's field Home is the field's: the page stays
        ui.run_script(parse_script("settings-prompt 0").unwrap().remove(0), &mut cx);
        let before = at(&ui);
        press(&mut ui, &mut cx, 45, 0xff57);
        assert_eq!(at(&ui), before, "End in a field moves its caret, not the page");
    }
    /// The page is a dialog window of the old hub's: it stands in the middle of the window (it stood on the window's bottom
    /// edge: placed below a point at 3/10 of the height, it did not fit there and was pushed up to the edge); in a low
    /// window it is as tall as the window less `MARGIN` above and below, and its lines scroll.
    #[test]
    fn the_page_stands_in_the_middle_of_the_window_and_its_lines_scroll_in_a_low_one() {
        use crate::ui::dialog::{MARGIN, scroll_key};
        let (mut ui, mut cx) = rig(None);
        ui.resize(Size { w: 1405, h: 1400 }, 120, &mut cx);
        ui.open_settings(&mut cx);
        let card = ui.laid.get(dialog_key()).expect("the page").rect;
        assert!((card.y - (1400 - card.y - card.h)).abs() <= 1 && (card.x - (1405 - card.x - card.w)).abs() <= 1, "centred: {card:?}");
        let (scroll, lines) = (ui.laid.get(scroll_key()).expect("scroll").rect, ui.laid.get(scroll_key().child_text("lines")).expect("lines").rect);
        assert_eq!(scroll.h, lines.h, "a tall window: the lines are whole, nothing to scroll");
        ui.resize(Size { w: 900, h: 500 }, 120, &mut cx);
        let card = ui.laid.get(dialog_key()).expect("the page").rect;
        let margin = MARGIN as i32;
        assert!(card.y >= margin && card.y + card.h <= 500 - margin && (card.y - (500 - card.y - card.h)).abs() <= 1, "limited and centred: {card:?}");
        let (scroll, lines) = (ui.laid.get(scroll_key()).expect("scroll").rect, ui.laid.get(scroll_key().child_text("lines")).expect("lines").rect);
        assert!(lines.h > scroll.h && scroll.y + scroll.h <= card.y + card.h, "the lines ({lines:?}) scroll in the room left ({scroll:?})");
        let buttons = ui.laid.get(dialog_key().child_text("buttons")).expect("buttons").rect;
        assert!(buttons.y >= scroll.y + scroll.h && buttons.y + buttons.h <= card.y + card.h, "the buttons stay in the frame under the lines");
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
    fn about(back: bool) -> About {
        About { own: "rustam 0.2.0 (9fd2ba5, 2026-11-29)".into(), line: "Installed from a release; it updates itself from the account menu.".into(), back: back.then(|| ("abc123".to_owned(), "0.1.0 (1234567, 2026-11-01)".to_owned())), ..Default::default() }
    }
    fn open_about(ui: &mut Ui, cx: &mut Cx, about: About) {
        let page = Page::open(&ui.trash, &ui.settings, about);
        ui.open_dialog(Dialog::Settings(Box::new(page)), cx);
    }
    const BACK_LABEL: &str = "Go back to rustam 0.1.0 (1234567, 2026-11-01)";
    #[test]
    fn the_group_about_says_which_build_runs_and_offers_the_way_back_only_with_a_previous_build() {
        let (mut ui, mut cx) = rig(None);
        open_about(&mut ui, &mut cx, about(true));
        assert!(has(&ui, "About") && has(&ui, "rustam 0.2.0 (9fd2ba5, 2026-11-29)"));
        assert!(has(&ui, "Installed from a release; it updates itself from the account menu."));
        assert!(has(&ui, BACK_LABEL));
        // The group heads the page: the build and its way back are read before the trash, the memory and the prompts.
        let mut all = Vec::new();
        texts(&ui.root, &mut all);
        let at = |wanted: &str| all.iter().position(|t| t == wanted).unwrap_or_else(|| panic!("{wanted} is drawn"));
        assert!(at("Settings") < at("About") && at(BACK_LABEL) < at("Trash") && at(BACK_LABEL) < at("Memory") && at(BACK_LABEL) < at("Prompts"), "{all:?}");
        open_about(&mut ui, &mut cx, about(false));
        assert!(has(&ui, "rustam 0.2.0 (9fd2ba5, 2026-11-29)") && !has(&ui, BACK_LABEL), "no previous build: no button");
        // A previous build older than the hand-over: no button, the muted line that says why.
        open_about(&mut ui, &mut cx, About { stale_back: Some("0.1.0".into()), ..about(false) });
        assert!(has(&ui, "The previous build (0.1.0) is older than restart-in-place: rustam-ctl update --back switches to it for the next start.") && !has(&ui, "Go back to rustam 0.1.0"));
        // the page that opens from the menu of a window outside the install says so and has no way back
        ui.close_dialog(&mut cx);
        ui.open_settings(&mut cx);
        assert!(has(&ui, "About") && matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.about.back.is_none() && p.about.line.starts_with("Not installed: it runs from ")));
    }
    #[test]
    fn go_back_asks_first_cancel_asks_nothing_and_go_back_hands_over_to_the_previous_build() {
        let (mut ui, mut cx) = rig(None);
        open_about(&mut ui, &mut cx, about(true));
        assert!(ui.dialog_button(FOCUS_BACK, &mut cx));
        assert!(has(&ui, "Go back to rustam 0.1.0 (1234567, 2026-11-01)?") && has(&ui, "The window restarts; sessions keep running."));
        assert!(has(&ui, "Go back") && has(&ui, "Cancel"));
        assert!(cx.take_hand_over().is_none(), "the question is not the answer");
        click(&mut ui, &mut cx, question_button_key(0));
        assert!(!has(&ui, "The window restarts; sessions keep running.") && cx.take_hand_over().is_none());
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.asking.is_none() && p.focus == FOCUS_BACK), "Cancel: back on the button");
        assert!(ui.dialog_button(FOCUS_BACK, &mut cx));
        click(&mut ui, &mut cx, question_button_key(1));
        assert_eq!(cx.take_hand_over().map(|ask| ask.id), Some("abc123".to_owned()));
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.asking.is_none()));
    }
    #[test]
    fn go_back_is_refused_with_the_reason_while_the_window_holds_unsent_text() {
        let (mut ui, mut cx) = rig(None);
        open_about(&mut ui, &mut cx, about(true));
        if let Some(Dialog::Settings(page)) = ui.dialog.as_mut() { page.prompts.0[0].set_text("typed"); }
        assert!(ui.dialog_button(FOCUS_BACK, &mut cx));
        click(&mut ui, &mut cx, question_button_key(1));
        assert!(cx.take_hand_over().is_none());
        assert_eq!(ui.toasts.current(), Some(("Can't restart now: a dialog with unsent text is open", false)));
    }
    fn page_style_first() -> usize { Page::open(&Trash::default(), &Settings::default(), about(false)).style.order(true)[0] }
    #[test]
    fn tab_reaches_go_back_right_after_close_and_only_when_it_is_there() {
        let walk = |back: bool| {
            let mut page = Page::open(&Trash::default(), &Settings::default(), about(back));
            let mut seen = Vec::new();
            for _ in 0..12 { page.tab(false, 3); seen.push(page.focus); }
            seen
        };
        let with = walk(true);
        assert_eq!(with[0], FOCUS_BACK, "the page opens on Close; the next Tab is the first field of the page, Go back");
        assert_eq!(with[1], page_style_first(), "then the group Style below it");
        assert!(!walk(false).contains(&FOCUS_BACK));
        let mut page = Page::open(&Trash::default(), &Settings::default(), about(false));
        page.focus = FOCUS_BACK;
        assert_eq!(page.activate(), Reaction::Stay(false), "no previous build: the key does nothing, not even closes");
    }
    /// The owner 6.12: "Empty…" and "Restore…" act only on the trash, so they stand in the group Trash (under its count
    /// line, above the next group's heading) and the window's bottom row is "Close" alone.
    #[test]
    fn the_trash_buttons_stand_in_the_group_trash_and_the_bottom_row_is_apply_and_close() {
        let (mut ui, mut cx) = rig(granted());
        ui.open_settings(&mut cx);
        feed(&mut ui, &mut cx, Done::Counted(Ok(found(2, 100))));
        let key = dialog_key();
        let rect = |k: Key| ui.laid.get(k).unwrap_or_else(|| panic!("{k:?} is not laid out")).rect;
        let (caption, memory) = (rect(key.child_text("caption")), rect(key.child_text("group-memory")));
        let (restore, empty) = (rect(button_key(FOCUS_RESTORE)), rect(button_key(FOCUS_EMPTY)));
        for b in [restore, empty] { assert!(b.y >= caption.y + caption.h && b.y + b.h <= memory.y, "{b:?} between {caption:?} and {memory:?}"); }
        assert!(restore.x < empty.x && restore.x <= caption.x + 1, "left-aligned, Restore… then Empty…: {restore:?} {empty:?}");
        let row = rect(key.child_text("buttons-flow"));
        let inside = |b: rustam_tree::RectPx| b.y >= row.y && b.y + b.h <= row.y + row.h;
        let (apply, close) = (rect(button_key(FOCUS_APPLY)), rect(button_key(FOCUS_CLOSE)));
        assert!(inside(close) && inside(apply) && !inside(restore) && !inside(empty), "the bottom row holds Apply and Close only");
        assert!(apply.x + apply.w <= close.x, "Apply, then Close, last at the right: {apply:?} {close:?}");
        assert!(has(&ui, "Close") && has(&ui, "Apply") && has(&ui, "Empty…") && has(&ui, "Restore…"));
    }
    /// Tab walks the page as it is drawn: the group Trash's Restore… and Empty… between Language and the memory field,
    /// Close last; Enter and Space on each do what a click does.
    #[test]
    fn tab_walks_the_trash_buttons_where_the_group_stands_and_close_is_last() {
        let mut page = Page::open(&Trash::default(), &Settings::default(), about(true));
        let mut seen = Vec::new();
        for _ in 0..60 { page.tab(false, 3); seen.push(page.focus); if page.focus == FOCUS_CLOSE { break; } }
        assert_eq!(seen.last(), Some(&FOCUS_CLOSE), "Close comes last");
        assert_eq!(seen[seen.len() - 2], FOCUS_APPLY, "Apply comes right before Close");
        let at = |f: usize| seen.iter().position(|x| *x == f).unwrap();
        assert_eq!(seen.first(), Some(&FOCUS_BACK), "the walk starts at the top of the page");
        assert!(at(FOCUS_LANG + Lang::ALL.len() - 1) + 1 == at(FOCUS_RESTORE) && at(FOCUS_RESTORE) + 1 == at(FOCUS_EMPTY) && at(FOCUS_EMPTY) + 1 == at(FOCUS_FIELD + MEMORY_AT), "{seen:?}");
        page.focus = FOCUS_RESTORE;
        page.tab(true, 3);
        assert_eq!(page.focus, FOCUS_LANG + Lang::ALL.len() - 1, "Shift+Tab goes back the same way");

        let (mut ui, mut cx) = rig(granted());
        ui.open_settings(&mut cx);
        feed(&mut ui, &mut cx, Done::Counted(Ok(found(2, 100))));
        let press = |ui: &mut Ui, cx: &mut Cx, sym: u32| ui.event(InputEvent::Key { raw: 7, keysym: sym, unshifted: sym, base: sym, keypad: false, text: None, mods: Default::default(), pressed: true, repeat: false }, cx);
        for sym in [0xff0d, 0x20] {
            if let Some(Dialog::Settings(p)) = ui.dialog.as_mut() { p.focus = FOCUS_EMPTY; }
            press(&mut ui, &mut cx, sym);
            assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.asking == Some(Ask::Empty(found(2, 100)))), "{sym:#x} on Empty… asks the question");
            click(&mut ui, &mut cx, question_button_key(0));
            if let Some(Dialog::Settings(p)) = ui.dialog.as_mut() { p.focus = FOCUS_RESTORE; }
            press(&mut ui, &mut cx, sym);
            assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.list_busy), "{sym:#x} on Restore… reads the trash");
            feed(&mut ui, &mut cx, Done::Listed(Ok(TrashList { entries: vec![entry()], unreadable: 0 })));
            click(&mut ui, &mut cx, button_key(0));
            assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.listing.is_none() && !p.list_busy), "Cancel of the chooser: back on the page");
        }
        assert_eq!(ui.trash.asked.iter().filter(|j| **j == Job::List).count(), 2);
    }
    /// In a low window the group Trash is below the page's view; Tab giving Restore… or Empty… the keyboard scrolls the page
    /// so the button stands whole in view, as it does for a prompt's field.
    #[test]
    fn a_trash_button_that_takes_the_keyboard_comes_into_the_pages_view() {
        use crate::ui::dialog::scroll_key;
        let (mut ui, mut cx) = rig(granted());
        ui.resize(Size { w: 1405, h: 300 }, 120, &mut cx);
        ui.open_settings(&mut cx);
        let whole = |ui: &Ui, key: Key| { let (r, v) = (ui.laid.get(key).unwrap().rect, ui.laid.get(scroll_key()).unwrap().inner); r.y >= v.y && r.y + r.h <= v.y + v.h };
        assert!(!whole(&ui, button_key(FOCUS_EMPTY)), "Empty… is below the view at first");
        feed(&mut ui, &mut cx, Done::Counted(Ok(found(2, 100))));
        for (n, want) in [FOCUS_RESTORE, FOCUS_EMPTY].into_iter().enumerate() {
            let mut raw = 30;
            while !matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.focus == want) {
                raw += 1;
                assert!(raw < 90, "Tab reaches the button {n}");
                ui.event(InputEvent::Key { raw, keysym: 0xff09, unshifted: 0xff09, base: 0xff09, keypad: false, text: None, mods: Default::default(), pressed: true, repeat: false }, &mut cx);
            }
            assert!(whole(&ui, button_key(want)), "Tab into the button {n} brought it into view");
        }
    }
    fn found(entries: usize, bytes: u64) -> Sizes { Sizes { entries, bytes, root: PathBuf::from("/x/trash") } }
    fn entry() -> TrashEntry { TrashEntry { folder: PathBuf::from("/x/trash/copy"), id: "s1".into(), name: "Example".into(), project: PathBuf::from("/work/project"), time: chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(), paths: vec![PathBuf::from("/x/projects/p/s1.jsonl")], moved_to: None } }
    fn feed(ui: &mut Ui, cx: &mut Cx, done: Done) { ui.trash.inbox.borrow_mut().push_back(done); ui.take_trash(cx); }
    fn granted() -> Option<Access> { Some(Access::Granted(write::Why::Copy)) }
    /// A test window on the real folders (nothing of them is opened: the rule only compares the folders).
    fn denied() -> Option<Access> {
        let home = write::real_home().expect("a home folder");
        let real = rustam_data::load::Paths { config: home.join(".config/rustam"), cache: home.join(".cache/rustam"), claude: home.join(".claude") };
        Some(write::empty_trash_access(&real, false, &home.join(".local/share/rustam/trash")))
    }

    /// The section "Prompts": typed lines (Enter is a new line) and "Reset to default" stay in the field; Esc closes the
    /// page and the settings take the texts — what a summary is then asked; an emptied field is the default.
    #[test]
    fn the_prompts_section_edits_resets_and_the_settings_take_it_on_close() {
        let (mut ui, mut cx) = rig(granted());
        ui.run_script(parse_script("settings-prompt 0").unwrap().remove(0), &mut cx);
        for line in ["Prompts", "Generate summary", "Continue in new session", "Reset to default"] { assert!(has(&ui, line), "{line}"); }
        let key = |ui: &mut Ui, cx: &mut Cx, sym: u32, typed: Option<&str>| { if let Some(d) = ui.dialog.as_mut() { let _ = d.key(sym, sym, crate::wl::input::Modifiers::default(), typed, cx); } };
        if let Some(Dialog::Settings(page)) = ui.dialog.as_mut() { page.prompts.0[0].set_text("Mine"); }
        key(&mut ui, &mut cx, 0xff0d, None);
        key(&mut ui, &mut cx, 0x78, Some("x"));
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.prompts.texts()[0] == "Mine\nx"), "Enter is a new line, not Close");
        if let Some(Dialog::Settings(page)) = ui.dialog.as_mut() { page.prompts.0[1].set_text("changed"); page.focus = 4; }
        if let Some(d) = ui.dialog.as_mut() { assert_eq!(d.press(4), Reaction::Stay(true)); }
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.prompts.texts()[1] == crate::ui::settings::Prompt::Continue.default_text()));
        // nothing is kept while the page is open: Esc asks, Cancel gives the page back as it was, Apply keeps the texts
        let reaction = ui.dialog.as_mut().unwrap().key(0xff1b, 0xff1b, Default::default(), None, &mut cx);
        assert_eq!(reaction, Reaction::Stay(true));
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.asking == Some(Ask::Discard)), "Esc on a changed page asks");
        assert_eq!(ui.settings.prompts.summary, rustam_data::store::summary::PROMPT, "nothing is kept before Apply");
        ui.dialog_button(0, &mut cx);
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.asking.is_none() && p.focus == FOCUS_APPLY && p.prompts.texts()[0] == "Mine\nx"), "Cancel: back on the page, Apply focused, the texts intact");
        apply_now(&mut ui, &mut cx);
        assert_eq!(ui.settings.prompts.summary, "Mine\nx");
        assert_eq!(ui.settings.prompts.continue_new, rustam_data::store::projects::CONTINUE_PROMPT);
        assert!(!page_of(&ui).is_pending(), "after Apply nothing is pending");
        ui.close_dialog(&mut cx);
        ui.open_settings(&mut cx);
        assert!(has(&ui, "Mine\nx"), "the page opens on the kept text");
        if let Some(Dialog::Settings(page)) = ui.dialog.as_mut() { page.prompts.0[0].set_text(""); }
        apply_now(&mut ui, &mut cx);
        assert_eq!(ui.settings.prompts.summary, rustam_data::store::summary::PROMPT);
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
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.focus == 0 && p.asking == Some(Ask::Empty(found(3, 3 << 20)))), "Cancel has the focus");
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
    /// RU-109 (9): the old hub's Settings is GTK's: the arrows move the focus between its buttons (Left / Up back, Right /
    /// Down on) and Space presses the focused one as Enter does; before, both did nothing. A prompt's field keeps them.
    #[test]
    fn the_arrows_walk_the_settings_buttons_and_space_presses_the_focused_one() {
        let (mut ui, mut cx) = rig(granted());
        ui.open_settings(&mut cx);
        feed(&mut ui, &mut cx, Done::Counted(Ok(found(3, 3 << 20))));
        let key = |ui: &mut Ui, cx: &mut Cx, sym: u32, typed: Option<&str>| {
            ui.event(InputEvent::Key { raw: 7, keysym: sym, unshifted: sym, base: sym, keypad: false, text: typed.map(str::to_owned), mods: Default::default(), pressed: true, repeat: false }, cx);
        };
        let focus = |ui: &Ui| if let Some(Dialog::Settings(p)) = &ui.dialog { p.focus } else { usize::MAX };
        assert_eq!(focus(&ui), FOCUS_CLOSE, "Close has the focus on open");
        key(&mut ui, &mut cx, 0xff51, None);
        assert_eq!(focus(&ui), FOCUS_APPLY, "Left from Close: Apply");
        key(&mut ui, &mut cx, 0xff51, None);
        assert_eq!(focus(&ui), FOCUS_RESET + MEMORY_AT - 1, "Left from Apply, the last place of the page: the last Reset to default");
        key(&mut ui, &mut cx, 0xff54, None);
        key(&mut ui, &mut cx, 0xff54, None);
        assert_eq!(focus(&ui), FOCUS_CLOSE, "Down, Down: on to Close");
        if let Some(Dialog::Settings(p)) = ui.dialog.as_mut() { p.focus = FOCUS_LANG + Lang::ALL.len() - 1; }
        key(&mut ui, &mut cx, 0xff53, None);
        assert_eq!(focus(&ui), FOCUS_RESTORE, "Right from the last language: Restore…, the first button of the group Trash");
        key(&mut ui, &mut cx, 0xff53, None);
        assert_eq!(focus(&ui), FOCUS_EMPTY, "Right: Empty…");
        key(&mut ui, &mut cx, 0xff52, None);
        assert_eq!(focus(&ui), FOCUS_RESTORE, "Up: back to Restore…");
        key(&mut ui, &mut cx, 0xff53, None);
        key(&mut ui, &mut cx, 0xff53, None);
        assert_eq!(focus(&ui), FOCUS_FIELD + MEMORY_AT, "Right from Empty…: the first field of the page, the memory one");
        // in a field the arrows are the field's: Tab walks on, from the memory field to the first prompt
        key(&mut ui, &mut cx, 0xff09, None);
        assert_eq!(focus(&ui), FOCUS_FIELD, "Tab: the first prompt");
        key(&mut ui, &mut cx, 0x20, Some(" "));
        key(&mut ui, &mut cx, 0xff51, None);
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.focus == FOCUS_FIELD && p.prompts.0[0].text().ends_with(' ')), "the field's own Space and Left");
        if let Some(Dialog::Settings(p)) = ui.dialog.as_mut() { p.focus = 0; }
        key(&mut ui, &mut cx, 0x20, Some(" "));
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.asking.is_some()), "Space pressed Empty…: the question is asked");
        key(&mut ui, &mut cx, 0x20, Some(" "));
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.asking.is_none()), "Space on Cancel answered it");
        if let Some(Dialog::Settings(p)) = ui.dialog.as_mut() { p.focus = 1; }
        key(&mut ui, &mut cx, 0x20, Some(" "));
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.asking == Some(Ask::Discard)), "Space on Close with a typed change asks first");
        if let Some(Dialog::Settings(p)) = ui.dialog.as_mut() { p.focus = 1; }
        key(&mut ui, &mut cx, 0x20, Some(" "));
        assert!(ui.dialog.is_none(), "Space on Discard closed the page");
    }
    const GIB: u64 = 1 << 30;
    fn apply_now(ui: &mut Ui, cx: &mut Cx) { ui.run_script(parse_script("settings-apply").unwrap().remove(0), cx); }
    fn memory_applied(ui: &mut Ui, cx: &mut Cx, gb: &str) {
        ui.run_script(parse_script(&format!("settings-memory {gb}")).unwrap().remove(0), cx);
        apply_now(ui, cx);
    }
    fn page_of(ui: &Ui) -> &Page { match &ui.dialog { Some(Dialog::Settings(p)) => p, _ => panic!("the page is not open") } }
    /// The limits whose budget is the machine's fence.
    fn machine_fence(machine: MemoryLimits) -> MemoryLimits { MemoryLimits { all_high: machine.all_max, ..machine } }
    fn memory_rig() -> (Ui, Cx) {
        let (mut ui, cx) = rig(granted());
        ui.settings = Settings::from_config_on(&rustam_data::store::projects::Config::default(), MemoryLimits::for_machine(32 * GIB, 8 * GIB));
        (ui, cx)
    }
    /// The section "Memory": one one-line field over the prompts with what it means and the machine's default under it;
    /// a text that is not a number says so under its field and is not taken.
    #[test]
    fn the_memory_section_shows_the_budget_in_force_and_says_why_a_text_is_not_taken() {
        let (mut ui, mut cx) = memory_rig();
        ui.open_settings(&mut cx);
        for line in ["Memory", MEMORY_TITLE, "25.5", &memory_note(&ui.settings.machine)] { assert!(has(&ui, line), "{line}"); }
        assert!(!has(&ui, "Memory per session, GB"), "one field, not two");
        let at = |ui: &Ui, key: Key| ui.laid.get(key).unwrap().rect.y;
        assert!(at(&ui, crate::ui::dialog::field_n_key(MEMORY_AT)) < at(&ui, crate::ui::dialog::field_n_key(0)), "Memory is above Prompts");
        assert!(!has(&ui, "Not a number of GB: the last value stays."));
        if let Some(Dialog::Settings(page)) = ui.dialog.as_mut() { page.prompts.0[MEMORY_AT].set_text("lots"); }
        ui.rebuild(&mut cx);
        assert!(has(&ui, "Not a number of GB: the last value stays."));
        apply_now(&mut ui, &mut cx);
        assert_eq!(ui.settings.memory_gb, 0.0, "the last value stays");
        ui.open_settings(&mut cx);
        assert!(has(&ui, "25.5") && !has(&ui, "lots"), "the page opens on the value in force");
    }
    /// Keeping the page's memory field: a changed value is taken and only the main window gives the slice its budget; a field
    /// left alone changes nothing; an empty one is the default.
    #[test]
    fn a_changed_memory_value_is_kept_and_only_the_main_window_sets_the_budget() {
        let (mut ui, mut cx) = memory_rig();
        let machine = ui.settings.machine;
        memory_applied(&mut ui, &mut cx, "20");
        assert_eq!((ui.settings.memory.all_high, ui.settings.memory_gb), (20 * GIB, 20.0));
        assert!(ui.limits_asked.is_empty(), "not the main window on the real folders: no unit is touched");
        ui.limits_live = true;
        memory_applied(&mut ui, &mut cx, "22");
        assert_eq!(ui.limits_asked, vec![Some(ui.settings.memory)], "the budget of the slice");        assert_eq!(ui.settings.memory.all_high, 22 * GIB);
        memory_applied(&mut ui, &mut cx, "22");
        assert_eq!(ui.limits_asked.len(), 1, "the same value is no change");
        // one under the minimum is the minimum; the fence never goes up: a budget over it is the fence, and the field says so
        memory_applied(&mut ui, &mut cx, "0.2");
        assert_eq!((ui.settings.memory.all_high, ui.settings.memory_gb), (GIB, 1.0));
        memory_applied(&mut ui, &mut cx, "40");
        assert_eq!((ui.settings.memory.all_high, ui.settings.memory.all_max), (machine.all_max, machine.all_max));
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.prompts.0[MEMORY_AT].text() == memory_shown(&machine_fence(machine))), "the field shows the fence");
        if let Some(Dialog::Settings(page)) = ui.dialog.as_mut() { page.prompts.0[MEMORY_AT].set_text(""); }
        apply_now(&mut ui, &mut cx);
        assert_eq!(ui.settings.memory, machine, "an empty field is the machine's default");
        assert_eq!(ui.limits_asked.last(), Some(&Some(machine)), "Apply kept the field");
        // a field the owner did not touch keeps what it had, however it was drawn
        ui.open_settings(&mut cx);
        ui.close_dialog(&mut cx);
        assert_eq!(ui.limits_asked.len(), 4);
        ui.settings.memory_gb = 30.0;
        ui.settings.memory = limits_over(machine, 30.0);
        ui.open_settings(&mut cx);
        ui.close_dialog(&mut cx);
        assert_eq!(ui.settings.memory_gb, 30.0, "merely opening the page does not rewrite the value");
    }
    /// At the start the main window gives the slice its budget; another window only looks at it.
    #[test]
    fn the_main_window_sets_the_budget_at_the_start_and_any_other_only_watches_it() {
        use rustam_client::sessions::SessionEvent;
        let (mut ui, mut cx) = memory_rig();
        ui.session_event(SessionEvent::UnitsReady(Ok(vec!["a".into()])), &mut cx);
        assert_eq!(ui.limits_asked, vec![None], "not the main window: it only watches the slice");
        ui.limits_live = true;
        ui.session_event(SessionEvent::UnitsReady(Ok(vec!["a".into(), "b".into()])), &mut cx);
        assert_eq!(ui.limits_asked, vec![None, Some(ui.settings.memory)]);
        ui.session_event(SessionEvent::BudgetSet(Err("no bus".into())), &mut cx);
        assert_eq!(ui.toasts.current(), Some(("Could not set the memory budget: no bus", true)));
    }
    /// The main window gives the slice the budget of `config.toml`, whether the sessions' bus is up before its first load
    /// is read or after: the defaults of the settings before that load are never given (the owner's 20 GB stood at the
    /// machine's 80 % on 2.12 after such a start). A later load that names another budget gives it; the same one does not.
    #[test]
    fn the_main_window_gives_the_slice_the_budget_of_config_toml_whichever_comes_first() {
        use rustam_client::sessions::SessionEvent;
        use rustam_data::store::projects::Config;
        let with = |gb: f64| Config { sessions_memory_gb: gb, ..Config::default() };
        // the bus first, then the config
        let (mut ui, mut cx) = memory_rig();
        let machine = ui.settings.machine;
        (ui.limits_live, ui.budget_inputs.config_due) = (true, true);
        ui.session_event(SessionEvent::UnitsReady(Ok(vec!["a".into()])), &mut cx);
        assert_eq!(ui.limits_asked, vec![], "the settings are not config.toml's yet: nothing is given");
        ui.config_taken(&with(3.0));
        assert_eq!(ui.limits_asked, vec![Some(limits_over(machine, 3.0))], "the config's budget, once read");
        assert_eq!(ui.state.memory.limit(), Some(3 * GIB), "the window shows the budget it gave");
        ui.config_taken(&with(3.0));
        assert_eq!(ui.limits_asked.len(), 1, "a load with the same budget gives nothing");
        ui.config_taken(&with(5.0));
        assert_eq!(ui.limits_asked.last(), Some(&Some(limits_over(machine, 5.0))), "another budget in the file is given");
        // the config first, then the bus; a config without the key gives the machine's default
        let (mut ui, mut cx) = memory_rig();
        (ui.limits_live, ui.budget_inputs.config_due) = (true, true);
        ui.config_taken(&with(3.0));
        assert_eq!(ui.limits_asked, vec![], "the bus is not up: nothing is given yet");
        ui.session_event(SessionEvent::UnitsReady(Ok(vec![])), &mut cx);
        assert_eq!(ui.limits_asked, vec![Some(limits_over(machine, 3.0))]);
        let (mut ui, mut cx) = memory_rig();
        (ui.limits_live, ui.budget_inputs.config_due) = (true, true);
        ui.session_event(SessionEvent::UnitsReady(Ok(vec![])), &mut cx);
        ui.config_taken(&Config::default());
        assert_eq!(ui.limits_asked, vec![Some(machine)], "the first load is given even when it names the default");
    }
    /// RU-141 (4): a `config.toml` that does not parse names no budget. The budget in force stays (the last good load owns
    /// it), and a first load that fails gives the slice nothing until a good one comes; it fell to the machine's 80 %.
    #[test]
    fn a_config_that_does_not_parse_leaves_the_budget_as_it_was() {
        use rustam_client::sessions::SessionEvent;
        use rustam_data::store::projects::Config;
        let with = |gb: f64| Config { sessions_memory_gb: gb, ..Config::default() };
        let broken = || Config { load_error: Some("config.toml is not used: line 3".into()), ..Config::default() };
        let (mut ui, mut cx) = memory_rig();
        let machine = ui.settings.machine;
        (ui.limits_live, ui.budget_inputs.config_due) = (true, true);
        ui.session_event(SessionEvent::UnitsReady(Ok(vec![])), &mut cx);
        ui.config_taken(&with(3.0));
        ui.config_taken(&broken());
        assert_eq!(ui.limits_asked, vec![Some(limits_over(machine, 3.0))], "a mistake in the file gives the default nothing");
        assert_eq!(ui.settings.memory, limits_over(machine, 3.0), "the settings keep the last good budget");
        ui.config_taken(&with(3.0));
        assert_eq!(ui.limits_asked.len(), 1, "the file fixed with the same budget: nothing new");
        // The window starts on a broken file: the slice is left as it is, whichever comes first, until the file is fixed.
        let (mut ui, mut cx) = memory_rig();
        (ui.limits_live, ui.budget_inputs.config_due) = (true, true);
        ui.config_taken(&broken());
        ui.session_event(SessionEvent::UnitsReady(Ok(vec![])), &mut cx);
        assert_eq!(ui.limits_asked, vec![], "no budget is known: nothing is given");
        ui.config_taken(&with(5.0));
        assert_eq!(ui.limits_asked, vec![Some(limits_over(machine, 5.0))], "the first good load gives its budget");
    }
    /// The critic of the translation (3.12): a `config.toml` that does not parse names no language either; the window
    /// keeps the last good one instead of falling back to English until the file is fixed.
    #[test]
    fn a_config_that_does_not_parse_leaves_the_language_as_it_was() {
        use rustam_data::store::projects::Config;
        let (mut ui, _cx) = memory_rig();
        ui.config_taken(&Config { language: "ru".into(), ..Config::default() });
        assert_eq!((ui.settings.language, crate::i18n::current()), (Lang::Ru, Lang::Ru));
        ui.config_taken(&Config { load_error: Some("config.toml is not used: line 3".into()), ..Config::default() });
        let kept = (ui.settings.language, crate::i18n::current());
        ui.config_taken(&Config { language: "uk".into(), ..Config::default() });
        let fixed = crate::i18n::current();
        crate::i18n::set(Lang::En);
        assert_eq!(kept, (Lang::Ru, Lang::Ru), "a mistake in the file keeps Russian");
        assert_eq!(fixed, Lang::Uk, "a good file names the language again");
    }
    /// Shift+Tab on the question and the restore chooser walks their buttons back, as GTK does; it went forward.
    #[test]
    fn shift_tab_walks_the_question_and_the_chooser_back() {
        let mut page = Page::open(&Trash::default(), &Settings::default(), About::default());
        page.list_busy = true;
        page.focus = 0;
        page.tab(true, 8);
        assert_eq!(page.focus, 7);
        page.tab(false, 8);
        assert_eq!(page.focus, 0);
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
    #[test]
    fn restore_button_opens_worker_list_and_confirmation_sends_selected_entry() {
        let (mut ui, mut cx) = rig(granted());
        ui.open_settings(&mut cx);
        feed(&mut ui, &mut cx, Done::Counted(Ok(found(1, 20))));
        click(&mut ui, &mut cx, button_key(2));
        assert_eq!(ui.trash.asked.last(), Some(&Job::List));
        assert!(has(&ui, "Reading the trash…"));
        feed(&mut ui, &mut cx, Done::Listed(Ok(TrashList { entries: vec![entry()], unreadable: 1 })));
        let when = super::super::data::ago(chrono::Utc::now(), entry().time);
        assert!(has(&ui, &format!("Example · project · {when}")) && has(&ui, "1 unreadable copies"));
        click(&mut ui, &mut cx, button_key(2));
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(page)) if page.selected == Some(0)));
        click(&mut ui, &mut cx, button_key(1));
        assert_eq!(ui.trash.asked.last(), Some(&Job::Restore(entry())));
    }
    #[test]
    fn restore_answer_says_error_or_success_and_recounts() {
        let (mut ui, mut cx) = rig(granted());
        ui.open_settings(&mut cx);
        feed(&mut ui, &mut cx, Done::Counted(Ok(found(1, 20))));
        feed(&mut ui, &mut cx, Done::Restored(Err("occupied".into())));
        assert_eq!(ui.toasts.current(), Some(("Could not restore: occupied", true)));
        assert_eq!(ui.trash.asked.last(), Some(&Job::Count));
    }
    #[test]
    fn restore_success_says_so_and_recounts() {
        let (mut ui, mut cx) = rig(granted());
        ui.open_settings(&mut cx);
        feed(&mut ui, &mut cx, Done::Counted(Ok(found(1, 20))));
        feed(&mut ui, &mut cx, Done::Restored(Ok(Restored { name: "Example".into(), paths: vec![], entry_left: None })));
        assert_eq!(ui.toasts.current(), Some(("Restored: Example", false)));
        ui.toasts.dismiss(std::time::Instant::now()); // the first toast is shown; the next one queues behind it
        feed(&mut ui, &mut cx, Done::Restored(Ok(Restored { name: "Example".into(), paths: vec![], entry_left: Some("its copy stays".into()) })));
        assert_eq!(ui.toasts.current(), Some(("Restored: Example, but its copy stays", false)), "restored, not an error, with the note");
        assert_eq!(ui.trash.asked.last(), Some(&Job::Count));
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(page)) if page.state == State::Counting));
        assert!(matches!(parse_script("settings-restore;settings-restore-pick 0;settings-restore-confirm"), Ok(steps) if steps.len() == 3));
    }
    /// The group "Language": a click on a language only chooses it (shown chosen, "Apply" lit); the window and the settings stay
    /// in the language in force until "Apply"; the script's `language` on the open page is the same choice, and with no page
    /// open it sets the language at once; a load of `config.toml` changes the one in force under the page and leaves the
    /// choice pending. The thread goes back to English for the next test.
    #[test]
    fn the_language_choice_waits_for_apply() {
        use rustam_data::store::projects::Config;
        let (mut ui, mut cx) = rig(granted());
        ui.open_settings(&mut cx);
        for line in ["Language", "English", "Русский", "Українська", "Settings", "Apply"] { assert!(has(&ui, line), "{line}"); }
        assert!(!page_of(&ui).is_pending());
        ui.dialog_button(FOCUS_APPLY, &mut cx);
        assert_eq!(ui.settings.language, Lang::En, "Apply is dimmed while nothing is pending: a click does nothing");
        ui.dialog_button(FOCUS_LANG + 1, &mut cx);
        assert_eq!((ui.settings.language, i18n::current()), (Lang::En, Lang::En), "the window stays in the language in force");
        assert!(has(&ui, "Settings") && !has(&ui, "Настройки"), "the page stays English");
        assert_eq!((page_of(&ui).language_shown(), page_of(&ui).is_pending()), (Lang::Ru, true), "Russian is chosen, Apply is lit");
        // the one in force chosen again: nothing is pending
        ui.dialog_button(FOCUS_LANG, &mut cx);
        assert!(!page_of(&ui).is_pending());
        ui.run_script(parse_script("language uk").unwrap().remove(0), &mut cx);
        assert_eq!((ui.settings.language, page_of(&ui).pending.language), (Lang::En, Some(Lang::Uk)), "the script's step on the open page is a choice");
        // a load of config.toml names another language: it is in force under the page, the choice stays pending
        ui.config_taken(&Config { language: "ru".into(), ..Config::default() });
        ui.rebuild(&mut cx);
        assert_eq!((ui.settings.language, i18n::current(), page_of(&ui).language), (Lang::Ru, Lang::Ru, Lang::Ru));
        assert_eq!((page_of(&ui).pending.language, page_of(&ui).is_pending()), (Some(Lang::Uk), true));
        ui.dialog_button(FOCUS_APPLY, &mut cx);
        assert_eq!((ui.settings.language, i18n::current()), (Lang::Uk, Lang::Uk));
        assert!(has(&ui, "Налаштування") && has(&ui, "Мова") && !page_of(&ui).is_pending(), "Applied: the page is Ukrainian and nothing is pending");
        ui.close_dialog(&mut cx);
        ui.run_script(parse_script("language en").unwrap().remove(0), &mut cx);
        assert_eq!((ui.settings.language, i18n::current()), (Lang::En, Lang::En), "with no page open the step sets the language at once");
    }
    /// "Close" with nothing pending closes; with something pending it asks "Discard the changes?": Cancel gives the page back
    /// with the pending set intact and Apply focused, Esc on the page is Close and on the question is Cancel, Discard closes and
    /// applies nothing (what was typed in the memory field is not kept either).
    #[test]
    fn close_asks_when_something_is_pending_and_cancel_keeps_it_and_discard_drops_it() {
        let (mut ui, mut cx) = memory_rig();
        ui.open_settings(&mut cx);
        click(&mut ui, &mut cx, button_key(FOCUS_CLOSE));
        assert!(ui.dialog.is_none(), "nothing pending: Close closes");
        ui.open_settings(&mut cx);
        ui.dialog_button(FOCUS_LANG + 1, &mut cx);
        ui.run_script(parse_script("settings-memory 20").unwrap().remove(0), &mut cx);
        click(&mut ui, &mut cx, button_key(FOCUS_CLOSE));
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.asking == Some(Ask::Discard)));
        assert!(has(&ui, "Discard the changes?") && has(&ui, "The settings you changed were not applied.") && has(&ui, "Discard"));
        click(&mut ui, &mut cx, question_button_key(0));
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.asking.is_none() && p.focus == FOCUS_APPLY && p.pending.language == Some(Lang::Ru) && p.prompts.texts()[MEMORY_AT] == "20"), "Cancel: the pending set is intact");
        let esc = |ui: &mut Ui, cx: &mut Cx| ui.event(InputEvent::Key { raw: 7, keysym: 0xff1b, unshifted: 0xff1b, base: 0xff1b, keypad: false, text: None, mods: Default::default(), pressed: true, repeat: false }, cx);
        esc(&mut ui, &mut cx);
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.asking == Some(Ask::Discard)), "Esc on the page is Close");
        esc(&mut ui, &mut cx);
        assert!(matches!(&ui.dialog, Some(Dialog::Settings(p)) if p.asking.is_none() && p.pending.language == Some(Lang::Ru)), "Esc on the question is Cancel");
        click(&mut ui, &mut cx, button_key(FOCUS_CLOSE));
        click(&mut ui, &mut cx, question_button_key(1));
        assert!(ui.dialog.is_none(), "Discard closes the page");
        assert_eq!((ui.settings.language, ui.settings.memory_gb), (Lang::En, 0.0), "nothing was applied");
        ui.open_settings(&mut cx);
        assert!(!page_of(&ui).is_pending(), "a page opened again has nothing pending");
    }
    /// Ctrl+Enter anywhere on the page is "Apply" (a field, a button); with nothing pending it does nothing.
    #[test]
    fn ctrl_enter_applies_from_anywhere_on_the_page() {
        let (mut ui, mut cx) = memory_rig();
        ui.open_settings(&mut cx);
        let ctrl_enter = |ui: &mut Ui, cx: &mut Cx| ui.event(InputEvent::Key { raw: 7, keysym: 0xff0d, unshifted: 0xff0d, base: 0xff0d, keypad: false, text: None, mods: crate::wl::input::Modifiers { ctrl: true, ..Default::default() }, pressed: true, repeat: false }, cx);
        ctrl_enter(&mut ui, &mut cx);
        assert!(ui.dialog.is_some(), "nothing pending: nothing happens");
        ui.run_script(parse_script("settings-memory 20").unwrap().remove(0), &mut cx);
        if let Some(Dialog::Settings(p)) = ui.dialog.as_mut() { p.focus = FOCUS_FIELD + MEMORY_AT; }
        assert_eq!(ui.settings.memory_gb, 0.0, "typed, not applied");
        ctrl_enter(&mut ui, &mut cx);
        assert_eq!(ui.settings.memory_gb, 20.0);
        assert!(ui.dialog.is_some() && !page_of(&ui).is_pending(), "the page stays open with nothing pending");
    }
}
