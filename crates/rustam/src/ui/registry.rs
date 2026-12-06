//! The one owner of the project registry in the window.
//!
//! Who owns what:
//! - the right to write and the right to delete: `Gate`, made once at start from `rustam_data::write::access` and
//!   `write::delete_access` (`Ui::live_data`): the real folders are the main window's, a test window (`--instance`)
//!   has no right to them, copies are any window's; the sample data has no right. Without the right every writer is
//!   dimmed and says the one reason this gate holds;
//! - where the registry is: `Gate.held`, the one instance held in `Ui.registry`. The real one is opened on a worker
//!   when the window joins its loop, read again on a worker when it is older than the files or than a new load of the
//!   window's data (`refresh`), and a move of a transcript is done on a worker too; each answer comes back as an
//!   event (`take_registry`). While it is away every writer is dimmed with `READING` and a call is refused, so the
//!   window's thread never runs the store's scan.
//!   Every writer of the window goes through it: the overview page (pin, archive, title, summary, a generated
//!   summary), the menus (pin, archive, the name and the deletion of a conversation), the reordering of the pinned
//!   projects and the dialog of a new project. Two open instances would be two copies of one file, each written whole
//!   from memory: the second writer would erase what the first one added;
//! - whether that instance is as current as the file: `rustam_data::write::Registry`, which reads the store again
//!   before a call when another writer (a second window on a copy) changed the file since.
//!
//! What the window shows is not taken from here: a write changes the file, the window's watch brings the new model.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use calloop::LoopHandle;
#[cfg(test)]
use rustam_data::load::Paths;
use rustam_data::store::{BgSession, Project};
use rustam_data::write::{self, Access, Aside, Registry};
use super::Ui;
use super::dialog::{Button, Dialog, DialogAct};
use crate::app::Cx;
use crate::i18n::{tr, tr_key, tr_known, trf};
use crate::wl::Win;

/// Why deleting is off when only writing is on.
const NO_DELETE: &str = tr_key("Deleting is off: this window may not change the project list");

/// The calls of the registry the window makes.
pub trait Sink {
    fn set_pinned(&mut self, project: &Path, value: bool) -> io::Result<()>;
    fn set_archived(&mut self, project: &Path, value: bool) -> io::Result<()>;
    fn set_title(&mut self, project: &Path, value: Option<String>) -> io::Result<()>;
    fn set_summary(&mut self, project: &Path, value: String) -> io::Result<()>;
    /// Put the pinned project at `to_index` among the shown pinned projects.
    fn move_pinned(&mut self, project: &Path, to_index: usize) -> io::Result<()>;
    fn set_session_name(&mut self, id: &str, name: String) -> io::Result<()>;
    /// The calls of the owner's folders of projects (`folders.rs`). A test's registry that does not look at folders takes
    /// them as done.
    /// A new folder at the end of the tabs, holding `projects`; its id.
    fn create_folder(&mut self, _name: &str, _projects: &[PathBuf]) -> io::Result<u64> { Ok(0) }
    fn rename_folder(&mut self, _id: u64, _name: &str) -> io::Result<()> { Ok(()) }
    /// The folder goes, its projects stay.
    fn delete_folder(&mut self, _id: u64) -> io::Result<()> { Ok(()) }
    /// The tab of a folder (`None`: "All") goes to `to_index` among all the tabs.
    fn move_tab(&mut self, _tab: Option<u64>, _to_index: usize) -> io::Result<()> { Ok(()) }
    /// `projects` go into the folder (`value`) or out of it.
    fn set_in_folder(&mut self, _id: u64, _projects: &[PathBuf], _value: bool) -> io::Result<()> { Ok(()) }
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
    /// A new session named `name` has started in `cwd`: the folder's counter of names goes on (the store's
    /// `record_started_name`: to the number of a name `<folder>-<N>`, else by one). A test's registry that does not
    /// look at names takes it as done.
    fn record_started_name(&mut self, _cwd: &Path, _name: &str) -> io::Result<()> { Ok(()) }
    /// The owner's way out of a registry file that cannot be read (`Registry::set_aside_unreadable`). A test's registry
    /// that has no such file has nothing to set aside.
    fn set_aside_unreadable(&mut self) -> io::Result<Aside> { Ok(Aside::NothingToDo) }
    /// The copy is older than the files or than `listed` (the window's load) and is to be read again before a call
    /// (`Registry::behind`). A test's registry never is.
    fn behind(&self, _listed: &[Project]) -> bool { false }
    /// Read the copy again: heavy, done on a worker (`Registry::reload`).
    fn reload(&mut self) {}
}
impl Sink for Registry {
    fn behind(&self, listed: &[Project]) -> bool { Registry::behind(self, listed) }
    fn reload(&mut self) { Registry::reload(self) }
    fn set_aside_unreadable(&mut self) -> io::Result<Aside> { Registry::set_aside_unreadable(self) }
    fn touch_opened(&mut self, project: &Path) -> io::Result<()> { Registry::touch_opened(self, project) }
    fn record_started_name(&mut self, cwd: &Path, name: &str) -> io::Result<()> { Registry::record_started_name(self, cwd, name) }
    fn set_pinned(&mut self, project: &Path, value: bool) -> io::Result<()> { Registry::set_pinned(self, project, value) }
    fn set_archived(&mut self, project: &Path, value: bool) -> io::Result<()> { Registry::set_archived(self, project, value) }
    fn set_title(&mut self, project: &Path, value: Option<String>) -> io::Result<()> { Registry::set_title(self, project, value) }
    fn set_summary(&mut self, project: &Path, value: String) -> io::Result<()> { Registry::set_summary(self, project, value) }
    fn move_pinned(&mut self, project: &Path, to_index: usize) -> io::Result<()> { Registry::move_pinned(self, project, to_index) }
    fn set_session_name(&mut self, id: &str, name: String) -> io::Result<()> { Registry::set_session_name(self, id, name) }
    fn create_folder(&mut self, name: &str, projects: &[PathBuf]) -> io::Result<u64> { Registry::create_folder(self, name, projects) }
    fn rename_folder(&mut self, id: u64, name: &str) -> io::Result<()> { Registry::rename_folder(self, id, name) }
    fn delete_folder(&mut self, id: u64) -> io::Result<()> { Registry::delete_folder(self, id) }
    fn move_tab(&mut self, tab: Option<u64>, to_index: usize) -> io::Result<()> { Registry::move_tab(self, tab, to_index) }
    fn set_in_folder(&mut self, id: u64, projects: &[PathBuf], value: bool) -> io::Result<()> { Registry::set_in_folder(self, id, projects, value) }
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

/// Opens the registry for writing in the window's thread; called at the first write (again after an opening that
/// failed). A test's registry (`Gate::granted`); the real one is opened on a worker (`Gate::real`, `WorkerOpener`).
pub type Opener = Box<dyn FnMut() -> Result<Box<dyn Sink>, String>>;
/// The work of opening the registry, done on a worker: the store's whole transcript scan (`Registry::open`).
pub type Job = Box<dyn FnOnce() -> Result<Box<dyn Sink + Send>, String> + Send>;
/// Gives the work of opening the registry; asked once per opening.
pub type WorkerOpener = Box<dyn FnMut() -> Job>;
enum Opening { Here(Opener), Worker(WorkerOpener) }

/// What a call made on a worker leaves for the window to finish (`Ui::take_registry`).
#[derive(Debug)]
pub enum Done {
    /// "Move to project…" of `conversation`: the new transcript's path, or the store's text.
    Moved { conversation: String, result: Result<PathBuf, String> },
    /// The picture of "Image file…" copied for the project in `dir`: the copy, or why not.
    Copied { dir: PathBuf, result: Result<PathBuf, String> },
    /// The home folder `dir` registered at start (`start_home`), or the store's text. `select`: the project selected
    /// when it was asked, when the home project is to be selected (no project of the last run).
    Homed { dir: PathBuf, select: Option<u64>, result: Result<(), String> },
    /// The name of a new session written to its folder's counter (`Ui::record_started`), or the store's text.
    Counted { result: Result<(), String> },
    /// The unreadable registry file set aside on the owner's word (`Ui::set_aside_now`): what was done, or why not.
    Aside { result: Result<Aside, String> },
}
/// What a worker of the gate sends back to the window.
pub enum Answer {
    /// The registry, opened or read again (with what a call made on it left), or why it could not be opened.
    Registry(Result<Box<dyn Sink + Send>, String>, Option<Done>),
    /// A job that needed no registry.
    Job(Done),
}
/// The way back of one worker into the window's loop.
pub type Back = Box<dyn FnOnce(Answer) + Send>;
/// Gives each worker its way back (`attach`: the loop's channel; a test: its own).
pub type Post = Box<dyn Fn() -> Back>;

/// Where the registry is.
enum Held {
    /// Not open (never yet, or a window-thread opening failed).
    Shut,
    /// On a worker: being opened, read again, or doing a call. Every writer is dimmed until it comes back.
    Reading,
    /// The worker's opening failed: said at the next call, which opens again.
    Failed(String),
    /// Open, a registry that stays in the window's thread (a test's).
    Here(Box<dyn Sink>),
    /// Open, a registry that can go to a worker (the real one).
    Mine(Box<dyn Sink + Send>),
}
/// Why the writers are dimmed while the registry is on a worker.
pub const READING: &str = tr_key("Reading the project registry…");
/// Why a call of the registry did not go.
pub(super) enum Refused {
    /// The registry is away on a worker, or went to one with this very call: not a failure, the call waits for it.
    Reading,
    /// The registry could not be opened or a call of it failed: the text for the owner.
    Failed(String),
}
impl Refused {
    /// The sentence for the owner.
    pub(super) fn text(self) -> String { match self { Self::Reading => tr(READING).into_owned(), Self::Failed(why) => tr_known(&why).into_owned() } }
}
/// The refusal of a rename while this window may not write the registry at all.
const RENAME_OFF: &str = tr_key("Renaming is off: this window may not change the project list");
/// The start of the message when the home folder could not be registered.
const HOME_FAILED: &str = tr_key("Could not register the home folder");
/// The start of the message when the start of a new session could not be counted.
const COUNT_FAILED: &str = tr_key("Could not save the session counter");
/// The start of the message when the unreadable registry could not be set aside.
const ASIDE_FAILED: &str = tr_key("Could not set the registry aside");
/// Why the writers of the registry are dimmed while its file cannot be read (`Ui::why_registry_off`): the store refuses
/// every write until the file is set aside (the note under the projects offers it) or fixed.
pub(super) const UNREADABLE_OFF: &str = tr_key("projects.json cannot be read: nothing is saved until it is set aside (Set aside… under the projects)");

/// The right to write to the registry and the registry once it is open.
/// `icons`: the folder the chosen badge pictures are copied to (`icons` of the settings folder, rustam's
/// `~/.config/rustam/icons`); known only with the right to write, so a picture is never copied into the real
/// settings folder without it.
/// The heavy work of the real registry (`Store::load` when it is opened or read again, a move of a transcript, a copy
/// of a picture) is done on a worker and comes back as an event (`take`); the gate is the one owner of where the
/// registry is (`Held`), so no call can reach it while it is away.
pub struct Gate {
    off: Option<String>, delete_off: Option<String>, opener: Opening, held: Held, icons: Option<PathBuf>,
    post: Option<Post>,
    inbox: Rc<RefCell<VecDeque<Answer>>>,
    /// What came back from workers for the window to finish.
    done: VecDeque<Done>,
    /// The load of the window's data the copy was last compared with (`Data::generation`).
    pub(super) seen: u64,
    /// The home folder to register at start (`start_home`), kept while the registry was on a worker.
    home: Option<(PathBuf, bool)>,
    /// The new sessions (folder, name) whose start is to be counted, kept while the registry was on a worker
    /// (`record_started`); written when it is back (`take_registry`).
    started: Vec<(PathBuf, String)>,
    /// The owner pressed "Set aside and start empty" while the registry was on a worker (`set_aside_now`); made when it
    /// is back (`take_registry`). One flag: pressing again while it waits is the same wish.
    aside: bool,
    /// The owner pressed "Set aside…" (the question) while the registry was on a worker (`ask_set_aside`); the
    /// question opens when it is back (`take_registry`). One flag: pressing again while it waits is the same wish.
    ask_aside: bool,
}
impl Default for Gate {
    fn default() -> Self { Self::off(tr_key("sample data")) }
}
impl Gate {
    fn made(off: Option<String>, delete_off: Option<String>, opener: Opening) -> Self {
        Self { off, delete_off, opener, held: Held::Shut, icons: None, post: None, inbox: Rc::default(), done: VecDeque::new(), seen: 0, home: None, started: Vec::new(), aside: false, ask_aside: false }
    }
    /// No right to write (and none to delete): `phrase` says why.
    pub fn off(phrase: &str) -> Self {
        let phrase = phrase.to_owned();
        let opener: Opener = { let phrase = phrase.clone(); Box::new(move || Err(phrase.clone())) };
        Self::made(Some(phrase.clone()), Some(phrase), Opening::Here(opener))
    }
    /// The right to write is given; `opener` opens the registry when the first write comes. Deleting is a separate
    /// right (`write::delete_access`): it stays off here until `with_delete` or `real` gives it.
    #[cfg(test)]
    pub fn granted(opener: Opener) -> Self { Self::made(None, Some(NO_DELETE.to_owned()), Opening::Here(opener)) }
    /// The right to write is given; the registry is opened on a worker (`attach` starts it). Deleting stays off until
    /// `real` gives it.
    pub fn worker(opener: WorkerOpener) -> Self { Self::made(None, Some(NO_DELETE.to_owned()), Opening::Worker(opener)) }
    /// Join the window's loop: the workers' answers land in the inbox and wake the loop; the opening starts now, so the
    /// registry is ready by the first write (the old hub, too, loads its store at start).
    pub fn attach(&mut self, handle: &LoopHandle<'static, Win>) {
        let Some(tx) = super::account::pipe(handle, self.inbox.clone(), "registry") else { return };
        self.post = Some(Box::new(move || { let tx = tx.clone(); Box::new(move |answer| { let _ = tx.send(answer); }) }));
        self.start();
    }
    /// The way back of the workers, as a test gives it.
    #[cfg(test)]
    pub fn with_post(mut self, post: Post) -> Self { self.post = Some(post); self }
    /// The inbox the loop fills, as a test fills it.
    #[cfg(test)]
    pub fn deliver(&mut self, answer: Answer) { self.inbox.borrow_mut().push_back(answer); }
    /// Open the registry on a worker now, when the right is given and it is neither open nor away.
    pub fn start(&mut self) {
        if self.off.is_none() && matches!(self.opener, Opening::Worker(_)) && matches!(self.held, Held::Shut | Held::Failed(_)) { self.open_on_worker(); }
    }
    fn open_on_worker(&mut self) {
        let Opening::Worker(open) = &mut self.opener else { return };
        let job = open();
        self.held = Held::Reading;
        self.spawn(move || Answer::Registry(job(), None));
    }
    /// `work` on a worker whose answer comes back through the loop; without a loop (a test, a window not attached) it
    /// is done at once. The caller has put `held` where it is while the work runs.
    fn spawn(&mut self, work: impl FnOnce() -> Answer + Send + 'static) {
        if let Some(post) = &self.post {
            let back = post();
            std::thread::spawn(move || back(work()));
            return;
        }
        let answer = work();
        self.arrived(answer);
    }
    /// An answer of a worker: the registry is the gate's again; what a job left waits for the window (`take`).
    fn arrived(&mut self, answer: Answer) {
        match answer {
            Answer::Registry(result, done) => {
                self.held = match result { Ok(sink) => Held::Mine(sink), Err(why) => Held::Failed(why) };
                self.done.extend(done);
            }
            Answer::Job(done) => self.done.push_back(done),
        }
    }
    /// Everything the workers sent since the last call: whether the registry came back, and what is left to finish.
    pub(super) fn take(&mut self) -> (bool, Vec<Done>) {
        let answers: Vec<Answer> = self.inbox.borrow_mut().drain(..).collect();
        let back = answers.iter().any(|a| matches!(a, Answer::Registry(..)));
        for answer in answers { self.arrived(answer); }
        (back, self.done.drain(..).collect())
    }
    /// The registry is away on a worker.
    pub fn reading(&self) -> bool { matches!(self.held, Held::Reading) }
    /// The copy is compared with `listed` (the projects of a new load of the window's data): when it is older (another
    /// writer, or a project or conversation it does not list), it is read again on a worker. True when it went.
    pub(super) fn refresh(&mut self, listed: &[rustam_data::store::Project]) -> bool {
        let Held::Mine(sink) = &self.held else { return false };
        if !sink.behind(listed) { return false; }
        self.reload_on_worker();
        true
    }
    fn reload_on_worker(&mut self) {
        let Held::Mine(mut sink) = std::mem::replace(&mut self.held, Held::Reading) else { return };
        self.spawn(move || { sink.reload(); Answer::Registry(Ok(sink), None) });
    }
    /// The registry made ready for a call in the window's thread: opened (in the thread for a test's registry, on a
    /// worker for the real one), and read again on a worker when another writer changed the files. `Err` while it is
    /// away (or has just been sent): the call is refused as `Refused::Reading` (the writers are dimmed meanwhile,
    /// `why_off`), which is no failure: the caller keeps what it wanted and does it when the registry is back.
    fn ready(&mut self) -> Result<(), Refused> {
        match std::mem::replace(&mut self.held, Held::Shut) {
            Held::Reading => { self.held = Held::Reading; return Err(Refused::Reading); }
            Held::Failed(why) => { self.open_on_worker(); return Err(Refused::Failed(why)); }
            Held::Here(sink) => { self.held = Held::Here(sink); return Ok(()); }
            Held::Mine(sink) => self.held = Held::Mine(sink),
            Held::Shut => match &mut self.opener {
                Opening::Here(open) => { self.held = Held::Here(open().map_err(Refused::Failed)?); return Ok(()); }
                Opening::Worker(_) => self.open_on_worker(),
            },
        }
        if matches!(&self.held, Held::Mine(sink) if sink.behind(&[])) { self.reload_on_worker(); }
        match &self.held {
            Held::Here(_) | Held::Mine(_) => Ok(()),
            Held::Failed(why) => Err(Refused::Failed(why.clone())),
            Held::Reading | Held::Shut => Err(Refused::Reading),
        }
    }
    /// A call of the registry on a worker (a move of a transcript): its rest comes back as `Done` (`take`). A test's
    /// registry, or a window without a loop, does it at once; its `Done` waits in the same place.
    pub(super) fn run_call(&mut self, call: impl FnOnce(&mut dyn Sink) -> Done + Send + 'static) -> Result<(), Refused> {
        self.ready()?;
        match std::mem::replace(&mut self.held, Held::Reading) {
            Held::Here(mut sink) => { let done = call(sink.as_mut()); self.held = Held::Here(sink); self.done.push_back(done); }
            Held::Mine(mut sink) => self.spawn(move || { let done = call(sink.as_mut()); Answer::Registry(Ok(sink), Some(done)) }),
            other => { self.held = other; return Err(Refused::Reading); }
        }
        Ok(())
    }
    /// Work that needs no registry (a copy of a picture) on a worker; its `Done` comes back as `run_call`'s.
    pub(super) fn run_job(&mut self, job: impl FnOnce() -> Done + Send + 'static) { self.spawn(move || Answer::Job(job())); }
    /// The right to delete too, as a test gives it.
    #[cfg(test)]
    pub fn with_delete(mut self) -> Self { self.delete_off = None; self }
    /// The folder of the badge pictures, with the right to write (`real` gives it; a test gives its own folder).
    pub fn with_icons(mut self, dir: PathBuf) -> Self { if self.off.is_none() { self.icons = Some(dir); } self }
    /// Where a chosen badge picture is copied; `None` without the right to write.
    pub fn icons_dir(&self) -> Option<&Path> { self.icons.as_deref().filter(|_| self.off.is_none()) }
    /// The right for the folders of `paths`, asked once: the real folders are the main window's (`main_window`: started
    /// without `--instance`), a test window gets no right to them; copies are any window's (`write::access`,
    /// `write::delete_access`).
    pub fn real(places: std::sync::Arc<rustam_data::load::Places>, main_window: bool) -> Self {
        let delete = write::delete_access(&places.paths, main_window);
        match write::access(&places.paths, main_window) {
            Access::Denied(phrase) => Self::off(phrase),
            access @ Access::Granted(_) => {
                let icons = places.paths.config.join("icons");
                let opener: WorkerOpener = Box::new(move || {
                    let places = places.clone();
                    Box::new(move || Registry::open(&places, &access).map(|r| Box::new(r) as Box<dyn Sink + Send>))
                });
                let mut gate = Self::worker(opener).with_icons(icons);
                gate.delete_off = match delete { Access::Granted(_) => None, Access::Denied(phrase) => Some(phrase.to_owned()) };
                gate
            }
        }
    }
    /// Why deleting a conversation is off, or `None` when it is allowed (while the registry is away: `READING`).
    pub fn why_delete_off(&self) -> Option<&str> { self.delete_off.as_deref().or_else(|| self.reading().then_some(READING)) }
    /// The right to write was given (whether or not the registry is away now): the window's loads and plugin follow it.
    pub fn may_write(&self) -> bool { self.off.is_none() }
    /// Why writing is off, or `None` when it is allowed (while the registry is away: `READING`).
    pub fn why_off(&self) -> Option<&str> { self.off.as_deref().or_else(|| self.reading().then_some(READING)) }
    /// The open registry, opened now when it is not yet (`ready`).
    pub(super) fn sink(&mut self) -> Result<&mut dyn Sink, String> {
        self.ready().map_err(Refused::text)?;
        match &mut self.held {
            Held::Here(sink) => Ok(sink.as_mut()),
            Held::Mine(sink) => Ok(sink.as_mut()),
            Held::Shut | Held::Reading | Held::Failed(_) => Err(READING.to_owned()),
        }
    }
}

impl Ui {
    /// Whether the registry may be written (the controls are dimmed when it may not).
    pub(super) fn registry_writable(&self) -> bool { self.why_registry_off().is_none() }
    /// Why the registry's records may not be written now, or `None` when they may: the gate's reason (no right, or the
    /// registry away on a worker, `Gate::why_off`), else a registry file the last load could not read (the store refuses
    /// every write then; before, the writers stayed lit and their click was the store's refusal as a red toast). The
    /// moves and deletes of transcripts do not need the registry and keep the gate's own reasons.
    pub(super) fn why_registry_off(&self) -> Option<&str> {
        self.registry.why_off().or_else(|| self.registry_unreadable().then_some(UNREADABLE_OFF))
    }
    /// The last load found the registry file unreadable (`Model::registry_unreadable`, shown as the note with "Set
    /// aside…"): the store refuses every write until the file is fixed or set aside, so the window's own writes (the
    /// home folder at start, the counter of names) are not made.
    fn registry_unreadable(&self) -> bool { self.model.registry_unreadable.is_some() }
    /// A call of the registry; an error is shown as a message "Could not save the {what}: …".
    pub(super) fn registry_write(&mut self, what: &str, cx: &mut Cx, call: impl FnOnce(&mut dyn Sink) -> io::Result<()>) -> bool {
        let failure = match what {
            "pin" => tr("Could not save the pin").into_owned(),
            "archive state" => tr("Could not save the archive state").into_owned(),
            "title" => tr("Could not save the title").into_owned(),
            "summary" => tr("Could not save the summary").into_owned(),
            "name" => tr("Could not save the name").into_owned(),
            other => trf("Could not save the {0}", &[&other]),
        };
        self.registry_call(&failure, cx, call)
    }
    /// A call of the registry; an error is shown as a message "{failure}: …".
    pub(super) fn registry_call(&mut self, failure: &str, cx: &mut Cx, call: impl FnOnce(&mut dyn Sink) -> io::Result<()>) -> bool {
        let result = match self.registry.sink() { Ok(sink) => call(sink).map_err(|e| e.to_string()), Err(e) => Err(e) };
        match result {
            Ok(()) => true,
            Err(why) => { self.toast_error(format!("{failure}: {}", tr_known(&why)), cx); false }
        }
    }
    /// At the first model, as the old hub at start (`window.rs:103-105, 536-538`): the home folder is made a project
    /// when the registry lacks it (only with the right to write; the old hub did it on every start), and without a
    /// project of the last run (`restored`) the home project is the one selected. Listed already, it is selected now;
    /// just registered, it is selected when the model that holds it comes from the watch (`new_project.want`, the
    /// same wait the dialog of a new project uses), unless the owner has picked another project by then.
    /// While the registry is on a worker, the home folder waits for it (`take_registry` does this again then). The
    /// registration reads the store for a folder it does not list, so it is a call on the registry's worker, as every
    /// other write; its answer is `home_registered`.
    /// A registry file that could not be read is not written (the store refuses it, `registry_unreadable`): the folder is
    /// not asked for, so the refusal does not come back as a message over the note that already says the file is
    /// unreadable and offers "Set aside…". It waits in the gate as for a registry on a worker, and is registered when a
    /// load reads the registry again (`home_owed`: after "Set aside…", or a file fixed by hand), not at the next start.
    pub(super) fn start_home(&mut self, home: &Path, restored: bool, cx: &mut Cx) {
        let listed = self.model.projects.iter().find(|p| p.dir == home).map(|p| p.id);
        if listed.is_none() && self.registry.reading() { self.registry.home = Some((home.to_path_buf(), restored)); return; }
        match listed {
            Some(_) if restored => {}
            Some(id) => { self.reselect(cx, |s| s.project = id); }
            None if !self.registry.may_write() => {}
            None if self.registry_unreadable() => self.registry.home = Some((home.to_path_buf(), restored)),
            None => {
                let (dir, select) = (home.to_path_buf(), (!restored).then_some(self.state.selected_project));
                let call = move |sink: &mut dyn Sink| { let result = sink.touch_opened(&dir).map_err(|e| e.to_string()); Done::Homed { dir, select, result } };
                match self.registry.run_call(call) {
                    Ok(()) => self.take_registry(cx),
                    // The registry went to its worker with this very call: no failure, the folder waits for it as above.
                    Err(Refused::Reading) => self.registry.home = Some((home.to_path_buf(), restored)),
                    Err(Refused::Failed(why)) => self.toast_error(format!("{}: {why}", tr(HOME_FAILED)), cx),
                }
            }
        }
    }
    /// A new model: the home folder that waited for a registry file that could not be read is registered once a load
    /// reads it again (the model no longer says it is unreadable). While the registry is on a worker it keeps waiting for
    /// it there (`take_registry`). Registered this late, it is not selected: the owner works in the window by then (the
    /// rig showed his selected project left for Home after "Set aside…").
    pub(super) fn home_owed(&mut self, cx: &mut Cx) {
        if self.registry_unreadable() || self.registry.reading() { return; }
        if let Some((home, _)) = self.registry.home.take() { self.start_home(&home, true, cx); }
    }
    /// The answer of the home folder's registration: just registered, it is selected when the model that holds it comes
    /// from the watch (`new_project.want`), unless the owner has picked another project since it was asked.
    fn home_registered(&mut self, dir: PathBuf, select: Option<u64>, result: Result<(), String>, cx: &mut Cx) {
        match (result, select) {
            (Err(why), _) => self.toast_error(format!("{}: {why}", tr(HOME_FAILED)), cx),
            (Ok(()), Some(from)) => self.new_project.want = Some(super::new_project::Want { dir, from }),
            (Ok(()), None) => {}
        }
    }
    /// A new session named `name` came up in `cwd` (not a resume, a branch or an attach): its folder's counter of
    /// names in the registry goes on, as the old hub's `record_started_name` after a start. The write is a call on the
    /// registry's worker like every other; the changed file brings the new counter back with the window's next load.
    /// While the registry is away the start waits in the gate and is written when it is back (`take_registry`). A
    /// window without the right to write names its sessions by the same rule and writes nothing; so does a window whose
    /// registry file could not be read (the store refuses the write, and the note already says why).
    pub(super) fn record_started(&mut self, cwd: PathBuf, name: String, cx: &mut Cx) {
        if !self.registry.may_write() || self.registry_unreadable() { return; }
        let (dir, named) = (cwd.clone(), name.clone());
        let call = move |sink: &mut dyn Sink| Done::Counted { result: sink.record_started_name(&dir, &named).map_err(|e| e.to_string()) };
        match self.registry.run_call(call) {
            Ok(()) => {}
            Err(Refused::Reading) => self.registry.started.push((cwd, name)),
            Err(Refused::Failed(why)) => self.toast_error(format!("{}: {why}", tr(COUNT_FAILED)), cx),
        }
    }
    /// "Set aside…" under the note of an unreadable registry: the question first. Without the right to write, why; a
    /// registry that is not unreadable (the note is gone) has nothing to ask about. While the registry is on a worker
    /// the press waits for it and the question opens when it is back (`take_registry`), asked of the registry as it
    /// came back. True when something changed on screen.
    pub(super) fn ask_set_aside(&mut self, cx: &mut Cx) -> bool {
        // Only the standing reason: a registry that is away on a worker is no refusal.
        if let Some(why) = self.registry.off.clone() { self.toast(tr_known(&why).into_owned(), cx); return true; }
        if self.registry.reading() { self.registry.ask_aside = true; return false; }
        let Some(error) = self.model.registry_unreadable.clone() else { return false };
        let file = self.places.paths.config.join("projects.json");
        let body = trf("The project registry {0} cannot be read: {1}. It is kept next to itself as projects.json.bad-<time>, and the registry starts empty: pins, titles, badges and session names begin again. Your conversations are not touched.", &[&file.display(), &error]);
        let buttons = vec![
            Button { label: tr("Cancel").into_owned(), act: DialogAct::Close, danger: false },
            Button { label: tr("Set aside and start empty").into_owned(), act: DialogAct::SetAsideRegistry, danger: true },
        ];
        self.open_dialog(Dialog::alert(tr("Set the project registry aside?"), body, buttons), cx);
        true
    }
    /// The «Set aside and start empty» of that question: the right again, then the work on the registry's worker like
    /// every other write. Its answer is `aside_done`.
    pub(super) fn set_aside_now(&mut self, cx: &mut Cx) {
        // Only the standing reason: a registry that is away on a worker is no refusal (`Refused::Reading`).
        if let Some(why) = self.registry.off.clone() { self.toast_error(format!("{}: {why}", tr(ASIDE_FAILED)), cx); return; }
        let call = |sink: &mut dyn Sink| Done::Aside { result: sink.set_aside_unreadable().map_err(|e| e.to_string()) };
        match self.registry.run_call(call) {
            Ok(()) => self.take_registry(cx),
            // The owner pressed the button of a question: the press waits for the registry and is made when it is back.
            Err(Refused::Reading) => self.registry.aside = true,
            Err(Refused::Failed(why)) => self.toast_error(format!("{}: {why}", tr(ASIDE_FAILED)), cx),
        }
    }
    /// The answer of the work: the data are read again (the registry file is new or gone), and the owner is told where
    /// the old file is kept, or why it was not set aside.
    fn aside_done(&mut self, result: Result<Aside, String>, cx: &mut Cx) {
        match result {
            Ok(Aside::Moved(kept)) => self.toast(trf("The old registry is kept as {0}; starting empty", &[&kept.display()]), cx),
            Ok(Aside::NothingToDo) => self.toast(tr("The registry file reads fine now; nothing was set aside"), cx),
            Err(why) => { self.toast_error(format!("{}: {why}", tr(ASIDE_FAILED)), cx); return; }
        }
        if let Some(data) = self.data.as_mut() { data.transcripts_changed(); }
    }
    /// Why renaming a conversation is refused now, or `None` when the name may be written. While the registry is on a
    /// worker it is the reason every writer gives (`READING`, said as `registry_write` says it); with the right, the
    /// registry file cannot be read (`UNREADABLE_OFF`); otherwise this window does not own the registry.
    pub(super) fn rename_off(&self) -> Option<String> {
        if self.registry_writable() { return None; }
        Some(if self.registry.reading() { trf("Could not save the name: {0}", &[&tr(READING)]) }
            else if self.registry.may_write() { trf("Could not save the name: {0}", &[&tr(UNREADABLE_OFF)]) }
            else { tr(RENAME_OFF).into_owned() })
    }
    /// The registry's events, at every wake of the loop: a new load of the window's data is compared with the copy once
    /// (read again on a worker when the copy is older); what the workers sent back is taken: the registry is the
    /// window's again (the writers light up), a move or a copy is finished, the home folder that waited is registered.
    pub(super) fn take_registry(&mut self, cx: &mut Cx) {
        let mut changed = false;
        if let Some(data) = &self.data && data.generation() != self.registry.seen && !self.registry.reading() {
            self.registry.seen = data.generation();
            changed |= self.registry.refresh(data.projects());
        }
        let (back, done) = self.registry.take();
        for item in done {
            match item {
                Done::Moved { conversation, result } => self.move_done(&conversation, result, cx),
                Done::Copied { dir, result } => self.icon_copied(&dir, result, cx),
                Done::Homed { dir, select, result } => self.home_registered(dir, select, result, cx),
                Done::Counted { result } => if let Err(why) = result { self.toast_error(format!("{}: {why}", tr(COUNT_FAILED)), cx); },
                Done::Aside { result } => self.aside_done(result, cx),
            }
            changed = true;
        }
        if back && let Some((home, restored)) = self.registry.home.take() { self.start_home(&home, restored, cx); }
        if back { for (cwd, name) in std::mem::take(&mut self.registry.started) { self.record_started(cwd, name, cx); } }
        if back && std::mem::take(&mut self.registry.aside) { self.set_aside_now(cx); }
        if back && std::mem::take(&mut self.registry.ask_aside) { self.ask_set_aside(cx); }
        if changed || back { self.rebuild(cx); }
    }
}

#[cfg(test)]
pub(in crate::ui) mod tests {
    use std::fs;
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;
    use super::*;

    pub(in crate::ui) type Log = Arc<Mutex<Vec<String>>>;
    /// A registry that can go to a worker: it records the calls; `behind` says it is older than the files until it is
    /// read again.
    pub(in crate::ui) struct SendRec { pub log: Log, pub behind: Arc<AtomicBool> }
    impl SendRec {
        fn note(&self, call: String) { self.log.lock().unwrap().push(call); }
    }
    impl Sink for SendRec {
        fn set_pinned(&mut self, p: &Path, v: bool) -> io::Result<()> { self.note(format!("pin {} {v}", p.display())); Ok(()) }
        fn set_archived(&mut self, _: &Path, _: bool) -> io::Result<()> { Ok(()) }
        fn set_title(&mut self, _: &Path, _: Option<String>) -> io::Result<()> { Ok(()) }
        fn set_summary(&mut self, _: &Path, _: String) -> io::Result<()> { Ok(()) }
        fn move_pinned(&mut self, _: &Path, _: usize) -> io::Result<()> { Ok(()) }
        fn set_session_name(&mut self, _: &str, _: String) -> io::Result<()> { Ok(()) }
        fn delete_session(&mut self, _: &str, _: bool, _: &[BgSession]) -> io::Result<PathBuf> { Ok(PathBuf::new()) }
        fn project_delete_blocker(&mut self, _: &Path, _: &[BgSession]) -> Option<String> { None }
        fn delete_project(&mut self, _: &Path, _: &[BgSession]) -> io::Result<usize> { Ok(0) }
        fn move_session(&mut self, id: &str, p: &Path, _: &[String]) -> io::Result<PathBuf> { self.note(format!("move {id}")); Ok(p.join(format!("{id}.jsonl"))) }
        fn apply_generated_summary(&mut self, _: &Path, _: &str, _: &str) -> io::Result<bool> { Ok(false) }
        fn set_claude_summary(&mut self, _: &Path, _: String) -> io::Result<()> { Ok(()) }
        fn missing_summaries(&mut self) -> io::Result<Vec<PathBuf>> { Ok(Vec::new()) }
        fn registration_blocker(&mut self, _: &Path) -> Option<String> { None }
        fn register_project(&mut self, _: &Path) -> io::Result<()> { Ok(()) }
        fn set_icon(&mut self, _: &Path, _: Option<String>) -> io::Result<()> { Ok(()) }
        fn touch_opened(&mut self, p: &Path) -> io::Result<()> { self.note(format!("home {}", p.display())); Ok(()) }
        fn record_started_name(&mut self, cwd: &Path, name: &str) -> io::Result<()> { self.note(format!("count {} {name}", cwd.display())); Ok(()) }
        fn set_aside_unreadable(&mut self) -> io::Result<Aside> { self.note("aside".into()); Ok(Aside::Moved(PathBuf::from("/kept/projects.json.bad-1"))) }
        fn behind(&self, _: &[Project]) -> bool { self.behind.load(Ordering::SeqCst) }
        fn reload(&mut self) { self.note("reload".into()); self.behind.store(false, Ordering::SeqCst); }
    }
    /// A gate whose worker opens `SendRec` only when the test lets it (`release`): a slow scan. The workers' answers go to
    /// `answers`, which the test hands to the gate as the loop would (`Gate::deliver`).
    pub(in crate::ui) struct Slow { pub release: mpsc::Sender<()>, pub answers: mpsc::Receiver<Answer>, pub log: Log, pub behind: Arc<AtomicBool> }
    pub(in crate::ui) fn slow_gate() -> (Gate, Slow) {
        let (release, wait) = mpsc::channel::<()>();
        let wait = Arc::new(Mutex::new(wait));
        let (log, behind) = (Log::default(), Arc::new(AtomicBool::new(false)));
        let (l, b) = (log.clone(), behind.clone());
        let opener: WorkerOpener = Box::new(move || {
            let (wait, log, behind) = (wait.clone(), l.clone(), b.clone());
            Box::new(move || { let _ = wait.lock().unwrap().recv(); Ok(Box::new(SendRec { log, behind }) as Box<dyn Sink + Send>) })
        });
        let (tx, answers) = mpsc::channel::<Answer>();
        let post: Post = Box::new(move || { let tx = tx.clone(); Box::new(move |a| { let _ = tx.send(a); }) });
        (Gate::worker(opener).with_post(post), Slow { release, answers, log, behind })
    }
    impl Slow {
        /// The next answer of a worker, handed to the window as the loop would.
        pub(in crate::ui) fn back(&self, r: &mut Rig) {
            let answer = self.answers.recv_timeout(Duration::from_secs(10)).expect("the worker answers");
            r.ui.registry.deliver(answer);
            r.ui.take_registry(&mut r.cx);
        }
    }

    /// A4-03: the store's scan of opening and of reading the registry again runs on a worker. While it runs, the window
    /// goes on taking events (the scan here waits for the test, so a window that waited for it would hang); the writers
    /// are dimmed with the one reason and a write is refused; the registry comes back as an event and the write goes.
    #[test]
    fn a_slow_scan_of_the_registry_runs_on_a_worker_and_comes_back_as_an_event() {
        let mut r = rig("w66-slow");
        let (mut gate, slow) = slow_gate();
        gate.start();
        r.ui.registry = gate;
        r.ui.rebuild(&mut r.cx);
        assert!(r.ui.registry.reading() && r.ui.registry.why_off() == Some(READING));
        // The next events are taken while the scan waits: the menu opens, its Pin is dimmed.
        run(&mut r, "menu project 0");
        assert!(r.ui.laid.get(item_key(0)).is_some_and(|i| i.behave.disabled), "the menu's Pin is dimmed while the registry is read");
        run(&mut r, "menu-close");
        let dir = r.ui.model.projects[0].dir.clone();
        assert!(!r.ui.registry_write("pin", &mut r.cx, |s| s.set_pinned(&dir, true)), "refused while away");
        assert!(slow.log.lock().unwrap().is_empty());
        // The scan ends: its answer is an event; the writers light up and the write goes.
        slow.release.send(()).unwrap();
        slow.back(&mut r);
        assert!(!r.ui.registry.reading() && r.ui.registry.why_off().is_none());
        assert!(r.ui.registry_write("pin", &mut r.cx, |s| s.set_pinned(&dir, true)));
        assert_eq!(slow.log.lock().unwrap().len(), 1);
        // Another writer changed the files: the next call sends the copy to be read again on the worker, the call is
        // refused meanwhile, and after the answer it goes to the fresh copy.
        slow.behind.store(true, Ordering::SeqCst);
        assert!(!r.ui.registry_write("pin", &mut r.cx, |s| s.set_pinned(&dir, false)));
        assert!(r.ui.registry.reading());
        slow.back(&mut r);
        assert!(r.ui.registry_write("pin", &mut r.cx, |s| s.set_pinned(&dir, false)));
        assert_eq!(slow.log.lock().unwrap()[1..], ["reload".to_owned(), format!("pin {} false", dir.display())]);
        // A new load of the window's data that the copy does not cover is compared once and sends it to be read again.
        slow.behind.store(true, Ordering::SeqCst);
        assert!(r.ui.registry.refresh(&[]) && r.ui.registry.reading());
        slow.back(&mut r);
        assert!(!r.ui.registry.reading());
    }

    /// The home folder at start waits for the registry that is away, and is registered when it comes back.
    #[test]
    fn the_home_folder_waits_for_the_registry_on_its_worker() {
        let mut r = rig("w66-home");
        let (mut gate, slow) = slow_gate();
        gate.start();
        r.ui.registry = gate;
        let home = r.dir.join("home-w66");
        r.ui.start_home(&home, false, &mut r.cx);
        assert!(slow.log.lock().unwrap().is_empty());
        slow.release.send(()).unwrap();
        slow.back(&mut r);
        // w65e: the registration of a folder the store does not list reads the store: it is a call on the worker too,
        // not in the window's thread. The registry is away until its answer comes back.
        assert!(r.ui.registry.home.is_none() && r.ui.registry.reading(), "the registration went to the worker");
        assert!(r.ui.new_project.want.is_none(), "nothing is selected before the answer");
        let selected = r.ui.state.selected_project;
        slow.back(&mut r);
        assert!(!r.ui.registry.reading());
        assert_eq!(*slow.log.lock().unwrap(), [format!("home {}", home.display())], "registered by the worker");
        assert_eq!(r.ui.new_project.want.as_ref().map(|w| (w.dir.clone(), w.from)), Some((home, selected)), "selected when its model comes");
    }
    /// RU-109: with a registry file that could not be read, the note says so and offers "Set aside…"; the window's own
    /// writes (the home folder at start, the counter of a started session's name) are not sent to the store, which
    /// refuses them ("projects.json cannot be read …; nothing is written"), so no message of that refusal comes over the
    /// note. Before, the home folder's registration went and its refusal was a red toast saying the same as the note.
    #[test]
    fn an_unreadable_registry_is_told_by_the_note_alone_and_the_window_writes_nothing_of_its_own() {
        let mut r = rig("ru109-unreadable");
        let (mut gate, slow) = slow_gate();
        gate.start();
        r.ui.registry = gate;
        r.ui.model.registry_unreadable = Some("key must be a string at line 1 column 3".into());
        r.ui.model.note = Some("Could not read the registry: key must be a string at line 1 column 3".into());
        let home = r.dir.join("home-ru109");
        r.ui.start_home(&home, false, &mut r.cx);
        slow.release.send(()).unwrap();
        slow.back(&mut r);
        assert!(!r.ui.registry.reading(), "nothing went to the worker after the opening");
        r.ui.record_started(r.dir.join("work"), "work-2".into(), &mut r.cx);
        assert!(slow.log.lock().unwrap().is_empty(), "no write was asked of the store: {:?}", slow.log.lock().unwrap());
        assert!(!r.ui.toasts.is_shown(), "no message over the note: {:?}", r.ui.toasts.current());
        r.ui.rebuild(&mut r.cx);
        assert!(r.ui.laid.get(rustam_tree::Key::from_text(super::super::view::REGISTRY_ASIDE)).is_some(), "the note with its way out stays");
        // The file set aside (the next load reads it fine): the counter is written again, and the home folder that waited
        // for a readable registry is registered when the registry is back from that write.
        r.ui.model.registry_unreadable = None;
        r.ui.record_started(r.dir.join("work"), "work-3".into(), &mut r.cx);
        slow.back(&mut r);
        slow.back(&mut r);
        assert_eq!(*slow.log.lock().unwrap(), [format!("count {} work-3", r.dir.join("work").display()), format!("home {}", home.display())]);
    }
    /// p-misc 6: while the registry file cannot be read, the writers of the registry are dimmed and say why (the menu's
    /// Pin, Archive, Icon… and a session's Rename…, the page's Pin and Archive with the reason under them, "New project")
    /// and write nothing; before, they were lit and their click was the store's refusal as a red toast. What does not
    /// need the registry stays: the menu's Open folder, the prompts of Settings.
    #[test]
    fn an_unreadable_registry_dims_its_writers_with_the_reason() {
        let mut r = rig("w3data-unreadable-dim");
        let (mut gate, slow) = slow_gate();
        gate.start();
        r.ui.registry = gate;
        slow.release.send(()).unwrap();
        slow.back(&mut r);
        assert!(r.ui.registry_writable() && r.ui.why_registry_off().is_none(), "a readable registry is written");
        r.ui.model.registry_unreadable = Some("key must be a string at line 1 column 3".into());
        assert_eq!(r.ui.why_registry_off(), Some(UNREADABLE_OFF));
        assert!(!r.ui.registry_writable());
        run(&mut r, "menu project 0");
        let items = r.ui.menu.as_ref().expect("the menu opened").items.clone();
        let of = |label: &str| items.iter().find(|i| i.label == label || i.shown.as_deref() == Some(label)).cloned().unwrap_or_else(|| panic!("{label}"));
        let pin = of(if r.ui.model.projects[0].pinned { "Unpin" } else { "Pin" });
        let archive = of(if r.ui.model.projects[0].archived { "Unarchive" } else { "Archive" });
        for it in [&pin, &archive, &of("Icon…")] { assert_eq!((it.act, it.why), (None, Some(UNREADABLE_OFF)), "{}", it.label); }
        assert!(of("Open folder").act.is_some(), "what needs no registry stays");
        run(&mut r, "menu-close");
        let session = r.ui.model.sessions.iter().find(|s| s.card.is_none()).map(|s| s.id).expect("a session row");
        let rename = super::super::menu::items_of(&r.ui.model, super::super::menu::Target::Session(session), super::super::menu::Rights { write: false, delete: true }).unwrap().into_iter().find(|i| i.label == "Rename…").unwrap();
        assert_eq!((rename.act, rename.why), (None, Some(UNREADABLE_OFF)));
        assert_eq!(r.ui.rename_off(), Some(format!("Could not save the name: {UNREADABLE_OFF}")));
        // The page: Pin and Archive dimmed, the reason under them; a click writes nothing and shows no message.
        let id = r.ui.model.projects[0].id;
        r.ui.reselect(&mut r.cx, |s| { s.project = id; s.session = None; });
        r.ui.rebuild(&mut r.cx);
        for key in [super::super::overview::pin_key(), super::super::overview::archive_key()] {
            assert!(r.ui.laid.get(key).is_some_and(|i| i.behave.disabled), "dimmed on the page");
        }
        assert!(r.ui.laid.get(super::super::overview::off_key()).is_some(), "the reason is said on the page");
        r.ui.toggle_pinned(id, &mut r.cx);
        r.ui.toggle_archived(id, &mut r.cx);
        assert!(slow.log.lock().unwrap().is_empty() && !r.ui.toasts.is_shown(), "nothing written, no refusal: {:?}", r.ui.toasts.current());
        // The file read again: the writers light up.
        r.ui.model.registry_unreadable = None;
        assert!(r.ui.registry_writable());
    }
    /// p-misc 6: the home folder that could not be registered at start because the registry file could not be read is
    /// registered as soon as a load reads the registry again ("Set aside…" done), not at the next start.
    #[test]
    fn the_home_folder_is_registered_once_the_unreadable_registry_is_set_aside() {
        let mut r = rig("w3data-home-aside");
        let (mut gate, slow) = slow_gate();
        gate.start();
        r.ui.registry = gate;
        slow.release.send(()).unwrap();
        slow.back(&mut r);
        r.ui.model.registry_unreadable = Some("key must be a string at line 1 column 3".into());
        let home = r.dir.join("home-aside");
        r.ui.start_home(&home, false, &mut r.cx);
        assert!(slow.log.lock().unwrap().is_empty() && !r.ui.toasts.is_shown(), "nothing asked of the store while unreadable");
        // Another load that still cannot read it changes nothing.
        let mut still = r.ui.model.clone();
        still.registry_unreadable = Some("another fault".into());
        r.ui.apply_model(still, &mut r.cx);
        assert!(slow.log.lock().unwrap().is_empty());
        // The file set aside: the next load reads the registry, and the home folder goes to the registry's worker now.
        let mut read = r.ui.model.clone();
        read.registry_unreadable = None;
        r.ui.apply_model(read, &mut r.cx);
        assert!(r.ui.registry.reading(), "the registration went to the worker");
        slow.back(&mut r);
        assert_eq!(*slow.log.lock().unwrap(), [format!("home {}", home.display())], "registered without a new start");
        assert!(r.ui.new_project.want.is_none(), "registered this late, it does not take the selection");
        let mut again = r.ui.model.clone();
        again.note = Some("another load".into());
        r.ui.apply_model(again, &mut r.cx);
        assert!(!r.ui.registry.reading() && slow.log.lock().unwrap().len() == 1, "once");
    }
    /// The first start: the registry is not opened yet when the home folder is asked for (nothing has started it), and the
    /// call itself sends it to its worker. That is no failure: no message, and the folder is registered when it is back.
    #[test]
    fn the_home_folder_asked_before_the_registry_is_opened_is_no_failure() {
        let mut r = rig("w66-home-shut");
        let (gate, slow) = slow_gate();
        r.ui.registry = gate;
        assert!(!r.ui.registry.reading(), "not opened, not away");
        let home = r.dir.join("home-shut");
        r.ui.start_home(&home, false, &mut r.cx);
        assert!(!r.ui.toasts.is_shown(), "no message while the registry opens");
        assert!(r.ui.registry.home.is_some() && r.ui.registry.reading(), "the folder waits for the registry");
        slow.release.send(()).unwrap();
        slow.back(&mut r);
        slow.back(&mut r);
        assert!(!r.ui.toasts.is_shown(), "no message when it came back");
        assert_eq!(*slow.log.lock().unwrap(), [format!("home {}", home.display())], "registered by the worker");
        // A registry that cannot be opened is a failure and is told.
        let mut r = rig("w66-home-failed");
        r.ui.registry = Gate::granted(Box::new(|| Err("the store is broken".to_owned())));
        r.ui.start_home(&r.dir.join("home-failed"), false, &mut r.cx);
        assert_eq!(r.ui.toasts.current(), Some(("Could not register the home folder: the store is broken", true)));
    }
    /// w65e: a rename while the registry is read says that, as every other write does, not that the window has no right.
    #[test]
    fn a_rename_while_the_registry_is_read_says_it_is_being_read() {
        let mut r = rig("w65e-rename");
        let (mut gate, slow) = slow_gate();
        gate.start();
        r.ui.registry = gate;
        r.ui.rename_conversation(super::super::menu::Target::Session(1), "x".into(), &mut r.cx);
        assert_eq!(r.ui.toasts.current(), Some(("Could not save the name: Reading the project registry…", true)));
        assert_eq!(r.ui.rename_off(), Some(format!("Could not save the name: {READING}")));
        slow.release.send(()).unwrap();
        slow.back(&mut r);
        assert_eq!(r.ui.rename_off(), None, "the registry is back: the name may be written");
        r.ui.registry = Gate::off("sample data");
        assert_eq!(r.ui.rename_off().as_deref(), Some(RENAME_OFF), "without the right the name may not be written");
    }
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

    /// The note of an unreadable registry carries "Set aside…": it asks first (Cancel does nothing), the work runs on the
    /// registry's worker, the data are read again and the owner is told where the old file is kept. Without the right
    /// to write it says why, and a readable registry has no button.
    #[test]
    fn an_unreadable_registry_is_set_aside_after_a_question_on_the_registry_worker() {
        let aside_key = || rustam_tree::Key::from_text(super::super::view::REGISTRY_ASIDE);
        let mut r = rig("qf4-aside");
        let (mut gate, slow) = slow_gate();
        gate.start();
        r.ui.registry = gate;
        slow.release.send(()).unwrap();
        slow.back(&mut r);
        r.ui.rebuild(&mut r.cx);
        assert!(r.ui.laid.get(aside_key()).is_none(), "a readable registry has no button");
        r.ui.model.registry_unreadable = Some("key must be a string at line 1 column 3".into());
        r.ui.model.note = Some("Could not read the registry: key must be a string at line 1 column 3".into());
        r.ui.rebuild(&mut r.cx);
        assert!(r.ui.laid.get(aside_key()).is_some(), "the note offers the way out");
        // The question names the file's fault and what happens; Cancel changes nothing.
        run(&mut r, "registry-aside");
        match r.ui.dialog.as_ref() {
            Some(Dialog::Alert { title, body, buttons, .. }) => {
                assert_eq!(title, "Set the project registry aside?");
                for part in ["key must be a string at line 1 column 3", "projects.json.bad-", "start", "not touched"] { assert!(body.contains(part), "{part}: {body}"); }
                assert_eq!(buttons.iter().map(|b| b.label.as_str()).collect::<Vec<_>>(), ["Cancel", "Set aside and start empty"]);
            }
            other => panic!("no question: {other:?}"),
        }
        run(&mut r, "dialog-key esc");
        assert!(r.ui.dialog.is_none() && slow.log.lock().unwrap().is_empty(), "Cancel does nothing");
        // Set aside: the registry goes to its worker; the answer is an event with the toast.
        run(&mut r, "registry-aside");
        assert!(r.ui.dialog_button(1, &mut r.cx));
        assert!(r.ui.dialog.is_none() && r.ui.registry.reading(), "the work is on the worker");
        slow.back(&mut r);
        assert_eq!(*slow.log.lock().unwrap(), ["aside".to_owned()]);
        assert_eq!(r.ui.toasts.current(), Some(("The old registry is kept as /kept/projects.json.bad-1; starting empty", false)));
        assert!(!r.ui.registry.reading());
        // Without the right to write: the reason, no question.
        r.ui.registry = Gate::off("the one reason");
        r.ui.toasts.dismiss(std::time::Instant::now());
        run(&mut r, "registry-aside");
        assert!(r.ui.dialog.is_none());
        assert_eq!(r.ui.toasts.current(), Some(("the one reason", false)));
    }

    /// "Set aside and start empty" pressed while the registry is on a worker is not lost and not a failure: no message,
    /// and the work goes to the registry once it is back, exactly once. A registry that cannot be opened is a failure.
    #[test]
    fn a_set_aside_pressed_while_the_registry_is_read_waits_for_it() {
        let mut r = rig("qf8-aside-wait");
        let (mut gate, slow) = slow_gate();
        gate.start();
        r.ui.registry = gate;
        assert!(r.ui.registry.reading());
        r.ui.set_aside_now(&mut r.cx);
        r.ui.set_aside_now(&mut r.cx);
        assert!(!r.ui.toasts.is_shown(), "no message while the registry is read: {:?}", r.ui.toasts.current());
        assert!(slow.log.lock().unwrap().is_empty());
        slow.release.send(()).unwrap();
        slow.back(&mut r);
        assert!(r.ui.registry.reading(), "the wish went to the worker with the registry");
        slow.back(&mut r);
        assert_eq!(*slow.log.lock().unwrap(), ["aside".to_owned()], "made once, on the registry that came back");
        assert_eq!(r.ui.toasts.current(), Some(("The old registry is kept as /kept/projects.json.bad-1; starting empty", false)));
        r.ui.take_registry(&mut r.cx);
        assert_eq!(slow.log.lock().unwrap().len(), 1, "the wish is gone once it is made");
        let mut r = rig("qf8-aside-failed");
        r.ui.registry = Gate::granted(Box::new(|| Err("the store is broken".to_owned())));
        r.ui.set_aside_now(&mut r.cx);
        assert_eq!(r.ui.toasts.current(), Some(("Could not set the registry aside: the store is broken", true)));
    }

    /// "Set aside…" pressed while the registry is on a worker shows no message: the question opens once the registry is
    /// back, once however often it was pressed, and only if the registry is still unreadable then.
    #[test]
    fn the_set_aside_question_asked_while_the_registry_is_read_opens_when_it_is_back() {
        let mut r = rig("data-ask-aside-wait");
        let (mut gate, slow) = slow_gate();
        gate.start();
        r.ui.registry = gate;
        r.ui.model.registry_unreadable = Some("key must be a string at line 1 column 3".into());
        assert!(r.ui.registry.reading());
        run(&mut r, "registry-aside");
        run(&mut r, "registry-aside");
        assert!(r.ui.dialog.is_none() && !r.ui.toasts.is_shown(), "no question and no message yet: {:?}", r.ui.toasts.current());
        slow.release.send(()).unwrap();
        slow.back(&mut r);
        assert!(matches!(r.ui.dialog.as_ref(), Some(Dialog::Alert { title, .. }) if title == "Set the project registry aside?"), "the question opened when the registry came back");
        assert!(!r.ui.toasts.is_shown(), "{:?}", r.ui.toasts.current());
        run(&mut r, "dialog-key esc");
        r.ui.take_registry(&mut r.cx);
        assert!(r.ui.dialog.is_none(), "the wish is gone once the question opened");
        // A registry that reads fine by the time it is back has nothing to ask about.
        let mut r = rig("data-ask-aside-fine");
        let (mut gate, slow) = slow_gate();
        gate.start();
        r.ui.registry = gate;
        r.ui.model.registry_unreadable = Some("broken".into());
        run(&mut r, "registry-aside");
        r.ui.model.registry_unreadable = None;
        slow.release.send(()).unwrap();
        slow.back(&mut r);
        assert!(r.ui.dialog.is_none() && !r.ui.toasts.is_shown());
    }

    // ---- the real registry of the store, on a copy of the folders ----
    /// Set (to the copy's root) only in the child process `in_copy` starts.
    const COPY: &str = "RUSTAM_TEST_REGISTRY_COPY";

    /// Runs the test `name` of this module again, in a child process whose settings, cache, data and Claude folders
    /// are copies under a folder of the test: `Registry::open` takes its folders from the environment, and the
    /// environment of this process is not changed.
    fn in_copy(name: &str) {
        let root = super::super::test_dir::TestDir::new("g1", name);
        for dir in ["cfg/rustam", "cache", "data", "claude/projects", "work"] { fs::create_dir_all(root.join(dir)).unwrap(); }
        // No roots: the store lists only what its registry holds (nothing of the real home is looked at).
        fs::write(root.join("cfg/rustam/config.toml"), "roots = []\n").unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .args([format!("ui::registry::tests::{name}").as_str(), "--exact", "--ignored", "--nocapture", "--test-threads=1"])
            .env(COPY, &*root).env("XDG_CONFIG_HOME", root.join("cfg")).env("XDG_CACHE_HOME", root.join("cache"))
            .env("XDG_DATA_HOME", root.join("data")).env("RUSTAM_CLAUDE_DIR", root.join("claude"))
            .output().unwrap();
        let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success() && stdout.contains("1 passed"), "{name} in the copy:\n{stdout}\n{stderr}");
    }
    /// In the child: the copy's folders, the right to write there, and two projects `b`, `c` registered by a registry of
    /// their own; a window that shows them with `b` selected and the one owner made as at start (`Gate::real`).
    fn copy_window(name: &str) -> Option<(Rig, Paths, PathBuf)> {
        let root = PathBuf::from(std::env::var_os(COPY)?);
        let places = std::sync::Arc::new(super::super::Ui::copy_places(&root));
        let paths = places.paths.clone();
        assert!(paths.config.starts_with(&root) && paths.cache.starts_with(&root) && paths.claude.starts_with(&root), "only the copy is written");
        let work = root.join("work").canonicalize().unwrap();
        for p in ["b", "c"] { fs::create_dir_all(work.join(p)).unwrap(); }
        let access = write::access(&paths, false);
        let mut seed = Registry::open(&places, &access).expect("the copy may be written");
        for p in ["b", "c"] { seed.register_project(&work.join(p)).unwrap(); }
        drop(seed);
        let mut r = rig(name);
        r.ui.set_places(places.clone());
        let row = |id: u64, name: &str| ProjectRow { id, name: name.into(), path: name.into(), dir: work.join(name), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: None };
        let mut model = r.ui.model.clone();
        model.projects = vec![row(1, "b"), row(2, "c")];
        model.sessions.clear();
        model.background.clear();
        r.ui.apply_model(model, &mut r.cx);
        // A test window (not the main one) on copies: copies are any window's.
        r.ui.registry = Gate::real(places, false);
        assert!(r.ui.registry_writable());
        r.ui.state.selected_project = 1;
        r.ui.state.selected_session = None;
        r.ui.rebuild(&mut r.cx);
        Some((r, paths, work))
    }
    fn record(paths: &Paths, project: &Path) -> Option<registry::Record> { registry::load(&paths.config.join("projects.json")).projects.get(project).cloned() }
    fn no_error(r: &Rig) { assert!(r.ui.toasts.current().is_none_or(|(_, error)| !error), "{:?}", r.ui.toasts.current()); }

    /// The gate of the real folders: the main window gets the right to write and to delete, a test window (`--instance`)
    /// neither, with its phrase. Nothing is opened: the registry opens on a worker only when the gate joins a loop.
    #[test]
    fn the_real_folders_are_the_main_windows_and_not_a_test_windows() {
        let home = write::real_home().expect("a home folder");
        let real = Paths { config: home.join(".config/rustam"), cache: home.join(".cache/rustam"), claude: home.join(".claude") };
        let real = std::sync::Arc::new(rustam_data::load::Places { paths: real, ..rustam_data::load::Places::under(Path::new("/nonexistent/rustam-test")) });
        let test = Gate::real(real.clone(), false);
        assert!(!test.may_write());
        assert_eq!((test.why_off(), test.why_delete_off()), (Some(write::TEST_WINDOW), Some(write::TEST_WINDOW)));
        let main = Gate::real(real, true);
        assert!(main.may_write() && main.why_off().is_none() && main.why_delete_off().is_none());
    }

    /// The input-redo plugin follows the right to write (`launch::plugin_hook`): without it the window only looks for
    /// the folder, with it the files are written into the data folder. Run in a child whose data folder is a copy.
    #[test]
    fn the_plugin_is_written_only_with_the_right_to_write() { in_copy("plugin_in_the_copy"); }
    #[test]
    #[ignore = "run by the_plugin_is_written_only_with_the_right_to_write in a child process with copied folders"]
    fn plugin_in_the_copy() {
        use super::super::launch::plugin_hook;
        let Some(root) = std::env::var_os(COPY).map(PathBuf::from) else { return };
        let dir = root.join("data/rustam/mods/input-redo");
        let places = std::sync::Arc::new(super::super::Ui::copy_places(&root));
        assert_eq!(plugin_hook(&places, false)(), None, "without the right nothing is there and nothing is written");
        assert!(!dir.exists());
        assert_eq!(plugin_hook(&places, true)(), Some(dir.clone()), "with the right the files are written");
        assert!(dir.join(".claude-plugin/plugin.json").is_file());
        assert_eq!(plugin_hook(&places, false)(), Some(dir), "and then found by a window without the right");
    }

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
        // A copy of its own, to see what `behind` (the gate's question before every call) says.
        let mut mine = Registry::open(r.ui.places(), &write::access(&paths, false)).unwrap();
        assert!(!mine.behind(&rustam_data::load::load(&paths, false).projects), "fresh: as the files and the list are");
        // Another writer of the same file (a second window on the copy) pins `c` and registers `e`.
        fs::create_dir_all(work.join("e")).unwrap();
        let mut other = Registry::open(r.ui.places(), &write::access(&paths, false)).unwrap();
        other.set_pinned(&work.join("c"), true).unwrap();
        other.register_project(&work.join("e")).unwrap();
        drop(other);
        assert!(mine.behind(&[]), "another writer changed the file");
        mine.reload();
        assert!(!mine.behind(&[]));
        // A new conversation changes no settings file: the window's load lists it, the copy does not.
        let b = work.join("b");
        let folder = paths.claude.join("projects").join(rustam_data::store::sessions_fs::encode(&b));
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("conv-f.jsonl"), format!("{{\"cwd\":\"{}\",\"type\":\"user\",\"timestamp\":\"2026-11-18T00:00:00Z\",\"message\":{{\"content\":\"hello\"}}}}\n", b.display())).unwrap();
        let listed = rustam_data::load::load(&paths, false).projects;
        assert!(listed.iter().any(|p| p.sessions.iter().any(|s| s.id == "conv-f")), "the load lists the new conversation");
        assert!(mine.behind(&listed), "a conversation of the load the copy lacks");
        mine.reload();
        assert!(!mine.behind(&listed));
        drop(mine);
        r.ui.run_script(ScriptAction::OverviewTitle("B two".into()), &mut r.cx);
        no_error(&r);
        assert_eq!(record(&paths, &work.join("b")).and_then(|r| r.title).as_deref(), Some("B two"));
        assert!(record(&paths, &work.join("c")).is_some_and(|r| r.pinned), "the outside pin is not erased");
        assert!(record(&paths, &work.join("e")).is_some(), "the outside project is not erased");
    }
}
