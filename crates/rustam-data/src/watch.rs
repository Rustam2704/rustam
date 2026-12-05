//! Event driven observation of Claude's session records and background jobs.
use std::{cell::RefCell, collections::HashMap, ffi::CString, io, os::{fd::{FromRawFd, OwnedFd}, unix::ffi::OsStrExt}, path::{Path, PathBuf}, rc::Rc, sync::Arc};

use calloop::{channel, generic::Generic, Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use crate::{load::Paths, store::{self, BgSession, LiveSession, subagents}, sys::proc};

const MASK: u32 = libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_TO | libc::IN_MOVED_FROM |
    libc::IN_CLOSE_WRITE | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF;

#[derive(Debug)]
pub enum Event {
    Records, Gone(u32), BgChanged, Bg(Vec<BgSession>), Tasks(PathBuf),
    /// `projects.json` appeared or was replaced in the settings directory (by this app or by the old hub).
    Registry,
    /// A transcript waited for (`Watch::await_transcripts`) appeared or was written.
    Transcript,
}

const REGISTRY_FILE: &str = "projects.json";
const REGISTRY_MASK: u32 = libc::IN_CREATE | libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE;

type EventCallback<'l> = Rc<RefCell<Box<dyn FnMut(Event) + 'l>>>;

/// What the parent of a missing settings folder is watched for: the folder appearing.
const PARENT_MASK: u32 = libc::IN_CREATE | libc::IN_MOVED_TO;

#[derive(Clone, PartialEq)]
enum Kind {
    Root, Config, ConfigParent, Records, Daemon, Jobs, Transcript(PathBuf), TaskDir(PathBuf),
    /// Claude Code's `projects` folder, for the folder of a transcript waited for to appear.
    Projects,
    /// A folder of transcripts (its path), for the ones waited for in it.
    Folder(PathBuf),
}

/// What a folder of transcripts is watched for: a file appearing and being written (Claude Code adds to it record by
/// record; `follow.rs` reads the same two events of a write).
const AWAITED_MASK: u32 = libc::IN_CREATE | libc::IN_MOVED_TO | libc::IN_MODIFY | libc::IN_CLOSE_WRITE;
/// And the folder itself moved away: its watch would follow it, while the transcript is waited for under the old name.
const FOLDER_MASK: u32 = AWAITED_MASK | libc::IN_MOVE_SELF;

/// The transcripts waited for (`Watch::await_transcripts`), by file.
type Awaited = Rc<RefCell<std::collections::HashSet<PathBuf>>>;

type Watches = Rc<RefCell<HashMap<i32, Vec<Kind>>>>;

struct BgState {
    running: bool,
    pending: bool,
    sender: channel::Sender<Option<Vec<BgSession>>>,
    read: Arc<dyn Fn() -> Option<Vec<BgSession>> + Send + Sync>,
}

fn start_bg(state: &Rc<RefCell<BgState>>) {
    let (sender, read) = {
        let mut state = state.borrow_mut();
        if state.running { state.pending = true; return; }
        state.running = true;
        (state.sender.clone(), state.read.clone())
    };
    std::thread::spawn(move || { let _ = sender.send(read()); });
}

fn emit(callback: &EventCallback<'_>, event: Event) {
    (callback.borrow_mut())(event);
}

fn add_dir(fd: i32, path: &Path, kind: Kind, watches: &Watches) -> io::Result<Option<i32>> {
    if !path.is_dir() { return Ok(None); }
    add_watch(fd, path, kind, watches)
}

fn add_watch(fd: i32, path: &Path, kind: Kind, watches: &Watches) -> io::Result<Option<i32>> {
    add_watch_mask(fd, path, kind, MASK, watches)
}

/// Watching a path twice gives the same `wd` (`IN_MASK_ADD`): the kind is listed once, so asking again changes nothing.
fn add_watch_mask(fd: i32, path: &Path, kind: Kind, mask: u32, watches: &Watches) -> io::Result<Option<i32>> {
    let path = CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: `fd` is our inotify descriptor and the C string lives through this call.
    let wd = unsafe { libc::inotify_add_watch(fd, path.as_ptr(), mask | libc::IN_MASK_ADD) };
    if wd < 0 { return Err(io::Error::last_os_error()); }
    let mut watches = watches.borrow_mut();
    let kinds = watches.entry(wd).or_default();
    if !kinds.contains(&kind) { kinds.push(kind); }
    Ok(Some(wd))
}

/// The kinds `gone` names are watched no more; a watch left with no kind is taken off.
fn unwatch(fd: i32, watches: &Watches, gone: impl Fn(&Kind) -> bool) {
    let mut watches = watches.borrow_mut();
    let wds: Vec<i32> = watches.iter().filter(|(_, kinds)| kinds.iter().any(&gone)).map(|(wd, _)| *wd).collect();
    for wd in wds {
        let Some(kinds) = watches.get_mut(&wd) else { continue };
        kinds.retain(|kind| !gone(kind));
        if kinds.is_empty() {
            watches.remove(&wd);
            // SAFETY: `fd` is our inotify descriptor; `wd` is a watch of it.
            unsafe { libc::inotify_rm_watch(fd, wd); }
        }
    }
}

/// The folder of a transcript waited for is watched for the file. While the folder is not there, `projects` is watched
/// for it; while `projects` is not there, the root's watch tells it appearing. The folder is looked at again after the
/// watch of `projects` is set, and the file after the folder's, so one made in between is not missed. `Fresh` when the
/// folder's watch was set by this call, with whether the file is there: a file in a folder watched before is told by the
/// folder's own events.
fn watch_awaited(fd: i32, claude: &Path, file: &Path, watches: &Watches) -> io::Result<Awaiting> {
    let Some(folder) = file.parent() else { return Ok(Awaiting::NoFolder) };
    if !folder.is_dir() {
        let projects = claude.join("projects");
        if !projects.is_dir() { return Ok(Awaiting::NoFolder); }
        add_watch_mask(fd, &projects, Kind::Projects, PARENT_MASK, watches)?;
        if !folder.is_dir() { return Ok(Awaiting::NoFolder); }
    }
    let kind = Kind::Folder(folder.to_path_buf());
    if watches.borrow().values().any(|kinds| kinds.contains(&kind)) { return Ok(Awaiting::Watched); }
    add_watch_mask(fd, folder, kind, FOLDER_MASK, watches)?;
    Ok(Awaiting::Fresh { there: file.exists() })
}

/// What `watch_awaited` found: no folder for the file yet; its folder under watch since before; or the watch set now.
enum Awaiting { NoFolder, Watched, Fresh { there: bool } }

/// The settings folder is watched for the registry (it is replaced by rename, so the folder, not the file). While the
/// folder does not exist, its parent is watched for the folder to appear; once it is there the parent is let go. Asked
/// at the start, when the parent says the folder appeared, when the folder's own watch ends (it was removed) and after a
/// lost queue. The folder is looked at again after the parent's watch is set, so one made in between is not missed.
fn watch_config(fd: i32, config: &Path, watches: &Watches) -> io::Result<()> {
    if config.is_dir() {
        add_watch(fd, config, Kind::Config, watches)?;
        unwatch(fd, watches, |kind| *kind == Kind::ConfigParent);
        return Ok(());
    }
    let Some(parent) = config.parent().filter(|parent| parent.is_dir()) else { return Ok(()) };
    add_watch_mask(fd, parent, Kind::ConfigParent, PARENT_MASK, watches)?;
    if config.is_dir() { return watch_config(fd, config, watches); }
    Ok(())
}

/// A task file's change is told at once, once per file per pass of the inotify source (one write gives several
/// events). The old hub's GIO monitors (`TASK_FILE_RATE_LIMIT_MS`, 2 s) limit only `CHANGED` (`IN_MODIFY`), which is
/// not watched here; the events watched here (`IN_CLOSE_WRITE`, create, delete, move) GIO passes on at once. The read
/// they start is itself one at a time with one follow-up (`start_live` in the window).
fn note_task(tasks: &mut Vec<PathBuf>, path: PathBuf) {
    if !tasks.contains(&path) { tasks.push(path); }
}

pub struct Watch<'l, D> {
    paths: Paths,
    handle: LoopHandle<'l, D>,
    inotify: RegistrationToken,
    channel: RegistrationToken,
    fd: i32,
    watches: Rc<RefCell<HashMap<i32, Vec<Kind>>>>,
    processes: Rc<RefCell<HashMap<u32, RegistrationToken>>>,
    tasks: HashMap<String, Vec<i32>>,
    awaited: Awaited,
    callback: EventCallback<'l>,
    bg: Rc<RefCell<BgState>>,
}

impl<'l, D: 'l> Watch<'l, D> {
    pub fn new(handle: &LoopHandle<'l, D>, paths: &Paths, on_event: impl FnMut(Event) + 'l) -> io::Result<Self> {
        Self::with_bg_reader(handle, paths, on_event, Arc::new(|| store::read_bg("claude")))
    }

    /// The reader can be substituted to test coalescing without starting Claude.
    pub fn with_bg_reader(handle: &LoopHandle<'l, D>, paths: &Paths, on_event: impl FnMut(Event) + 'l,
        read: Arc<dyn Fn() -> Option<Vec<BgSession>> + Send + Sync>) -> io::Result<Self> {
        // SAFETY: returns a new owned file descriptor or -1.
        let raw = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if raw < 0 { return Err(io::Error::last_os_error()); }
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let watches: Watches = Rc::new(RefCell::new(HashMap::new()));
        // A missing directory is not watched; a missing settings directory is waited for in its parent.
        watch_config(raw, &paths.config, &watches)?;
        add_dir(raw, &paths.claude, Kind::Root, &watches)?;
        add_dir(raw, &paths.claude.join("sessions"), Kind::Records, &watches)?;
        add_dir(raw, &paths.claude.join("daemon"), Kind::Daemon, &watches)?;
        add_dir(raw, &paths.claude.join("jobs"), Kind::Jobs, &watches)?;
        let callback: EventCallback<'l> = Rc::new(RefCell::new(Box::new(on_event)));
        let (sender, receiver) = channel::channel();
        let bg = Rc::new(RefCell::new(BgState { running: false, pending: false, sender, read }));
        let bg_done = bg.clone();
        let callback_bg = callback.clone();
        let channel = handle.insert_source(receiver, move |event, _, _| {
            if let channel::Event::Msg(result) = event {
                if let Some(sessions) = result { emit(&callback_bg, Event::Bg(sessions)); }
                let again = {
                    let mut state = bg_done.borrow_mut();
                    state.running = false;
                    std::mem::take(&mut state.pending)
                };
                if again { start_bg(&bg_done); }
            }
        }).map_err(|error| io::Error::other(error.to_string()))?;
        let processes = Rc::new(RefCell::new(HashMap::new()));
        let watches_event = watches.clone();
        let callback_event = callback.clone();
        let bg_event = bg.clone();
        let awaited: Awaited = Rc::default();
        let awaited_event = awaited.clone();
        let claude = paths.claude.clone();
        let config = paths.config.clone();
        let config_name = paths.config.file_name().map(std::ffi::OsStr::to_os_string).unwrap_or_default();
        let inotify = handle.insert_source(Generic::new(fd, Interest::READ, Mode::Level), move |_, _, _| {
            let mut bytes = [0u8; 8192];
            // One write gives several inotify events; the registry is announced once per pass of this source.
            let mut registry = false;
            // The kernel's queue was full (`IN_Q_OVERFLOW`, `wd` −1): events were dropped, which ones is unknown.
            let mut overflow = false;
            // The task files that changed in this pass, each told once after it (`note_task`).
            let mut tasks = Vec::new();
            // A transcript waited for appeared or was written: told once per pass. `folders`: a folder one of them is to
            // lie in may have appeared or gone, so each one's watch is set again (`watch_awaited`).
            let (mut transcript, mut folders) = (false, false);
            // The folders of transcripts that were moved away in this pass: their watches go (`FOLDER_MASK`).
            let mut moved: Vec<PathBuf> = Vec::new();
            loop {
                // SAFETY: the buffer is writable and `raw` remains owned by the registered source.
                let n = unsafe { libc::read(raw, bytes.as_mut_ptr().cast(), bytes.len()) };
                if n < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::WouldBlock { break; }
                    if error.kind() == io::ErrorKind::Interrupted { continue; }
                    eprintln!("read inotify: {error}");
                    break;
                }
                if n == 0 { break; }
                let mut at = 0;
                while at + std::mem::size_of::<libc::inotify_event>() <= n as usize {
                    // SAFETY: bounds are checked; read_unaligned avoids relying on byte-buffer alignment.
                    let event = unsafe { std::ptr::read_unaligned(bytes[at..].as_ptr().cast::<libc::inotify_event>()) };
                    let size = std::mem::size_of::<libc::inotify_event>() + event.len as usize;
                    if at + size > n as usize { break; }
                    let name = &bytes[at + std::mem::size_of::<libc::inotify_event>()..at + size];
                    let name = std::ffi::OsStr::from_bytes(name.split(|b| *b == 0).next().unwrap_or_default());
                    if event.mask & libc::IN_Q_OVERFLOW != 0 { overflow = true; }
                    let kinds = watches_event.borrow().get(&event.wd).cloned().unwrap_or_default();
                    if event.mask & libc::IN_IGNORED != 0 { watches_event.borrow_mut().remove(&event.wd); }
                    for kind in kinds {
                        match kind {
                            Kind::Root => {
                                if event.mask & (libc::IN_CREATE | libc::IN_MOVED_TO) == 0 { continue; }
                                if name == "sessions" {
                                    let _ = add_dir(raw, &claude.join("sessions"), Kind::Records, &watches_event);
                                    emit(&callback_event, Event::Records);
                                } else if name == "daemon" || name == "jobs" {
                                    let kind = if name == "daemon" { Kind::Daemon } else { Kind::Jobs };
                                    let _ = add_dir(raw, &claude.join(name), kind, &watches_event);
                                    emit(&callback_event, Event::BgChanged);
                                    start_bg(&bg_event);
                                } else if name == "projects" { folders = true; }
                            }
                            Kind::Projects if event.mask & PARENT_MASK != 0 && event.mask & libc::IN_ISDIR != 0 => folders = true,
                            // The folder went (its watch ended): it is waited for in `projects` again.
                            Kind::Folder(_) if event.mask & libc::IN_IGNORED != 0 => folders = true,
                            Kind::Folder(folder) if event.mask & libc::IN_MOVE_SELF != 0 => moved.push(folder),
                            Kind::Folder(folder) if event.mask & AWAITED_MASK != 0 => transcript |= awaited_event.borrow().contains(&folder.join(name)),
                            // The settings folder appeared (made or moved in, perhaps with the registry in it) or its
                            // watch ended (the folder was removed: its parent is watched again): the registry is read.
                            Kind::ConfigParent if name == config_name.as_os_str() && event.mask & PARENT_MASK != 0 && event.mask & libc::IN_ISDIR != 0 => {
                                if let Err(error) = watch_config(raw, &config, &watches_event) { eprintln!("watch {}: {error}", config.display()); }
                                registry = true;
                            }
                            Kind::Config if event.mask & libc::IN_IGNORED != 0 => {
                                if let Err(error) = watch_config(raw, &config, &watches_event) { eprintln!("watch {}: {error}", config.display()); }
                                registry = true;
                            }
                            Kind::Config if name == REGISTRY_FILE && event.mask & REGISTRY_MASK != 0 => registry = true,
                            Kind::Records if name.as_bytes().ends_with(b".json") && event.mask & MASK != 0 => emit(&callback_event, Event::Records),
                            Kind::Daemon | Kind::Jobs if event.mask & MASK != 0 => {
                                emit(&callback_event, Event::BgChanged);
                                start_bg(&bg_event);
                            }
                            Kind::Transcript(path) if event.mask & (libc::IN_CLOSE_WRITE | libc::IN_MOVE_SELF | libc::IN_DELETE_SELF) != 0 => {
                                note_task(&mut tasks, path);
                            }
                            Kind::TaskDir(dir) if event.mask & MASK != 0 => note_task(&mut tasks, dir.join(name)),
                            _ => {}
                        }
                    }
                    at += size;
                }
            }
            if overflow {
                // Whatever the lost events said is read again, once, as at the start: the folders that may have
                // appeared unseen are put under watch (asking again for a watched one changes nothing), then the
                // registry (a full load), the session records and the background jobs.
                if let Err(error) = watch_config(raw, &config, &watches_event) { eprintln!("watch {}: {error}", config.display()); }
                for (dir, kind) in [("sessions", Kind::Records), ("daemon", Kind::Daemon), ("jobs", Kind::Jobs)] {
                    let _ = add_dir(raw, &claude.join(dir), kind, &watches_event);
                }
                registry = true;
                folders = true;
                emit(&callback_event, Event::Records);
                emit(&callback_event, Event::BgChanged);
                start_bg(&bg_event);
            }
            if !moved.is_empty() {
                unwatch(raw, &watches_event, |kind| matches!(kind, Kind::Folder(folder) if moved.contains(folder)));
                folders = true;
            }
            if folders {
                for file in awaited_event.borrow().iter() {
                    match watch_awaited(raw, &claude, file, &watches_event) {
                        Ok(Awaiting::Fresh { there }) => transcript |= there,
                        Ok(Awaiting::NoFolder | Awaiting::Watched) => {}
                        Err(error) => eprintln!("watch {}: {error}", file.display()),
                    }
                }
            }
            if transcript { emit(&callback_event, Event::Transcript); }
            if registry { emit(&callback_event, Event::Registry); }
            for path in tasks { emit(&callback_event, Event::Tasks(path)); }
            Ok(PostAction::Continue)
        }).map_err(|error| io::Error::other(error.to_string()))?;
        start_bg(&bg);
        Ok(Self { paths: paths.clone(), handle: handle.clone(), inotify, channel, fd: raw, watches, processes, tasks: HashMap::new(), awaited, callback, bg })
    }

    pub fn sync(&mut self, live: &[LiveSession]) {
        let pids: std::collections::HashSet<u32> = live.iter().map(|s| s.pid).collect();
        self.processes.borrow_mut().retain(|pid, token| {
            if pids.contains(pid) { true } else { self.handle.remove(*token); false }
        });
        for pid in pids {
            if self.processes.borrow().contains_key(&pid) { continue; }
            let Some(process) = proc::pidfd(pid as i32) else {
                if !proc::alive(pid, None) { emit(&self.callback, Event::Gone(pid)); }
                else { eprintln!("watch: no pidfd for live pid {pid}"); }
                continue;
            };
            let callback = self.callback.clone();
            let processes = self.processes.clone();
            match self.handle.insert_source(Generic::new(process, Interest::READ, Mode::Level), move |_, _, _| {
                processes.borrow_mut().remove(&pid);
                emit(&callback, Event::Gone(pid));
                Ok(PostAction::Remove)
            }) {
                Ok(token) => { self.processes.borrow_mut().insert(pid, token); }
                Err(error) => eprintln!("watch pid {pid}: {error}"),
            }
        }
        let wanted: std::collections::HashSet<_> = live.iter().filter(|s| s.status == "idle" && s.agents).map(|s| s.session_id.as_str()).collect();
        self.tasks.retain(|id, wds| {
            if wanted.contains(id.as_str()) { return true; }
            for wd in wds { self.watches.borrow_mut().remove(wd); unsafe { libc::inotify_rm_watch(self.fd, *wd); } }
            false
        });
        for session in live.iter().filter(|s| s.status == "idle" && s.agents) {
            if self.tasks.contains_key(&session.session_id) { continue; }
            let mut wds = Vec::new();
            let transcript = subagents::transcript_path(&self.paths.claude, &session.cwd, &session.session_id);
            if transcript.exists() {
                if let Ok(Some(wd)) = add_watch(self.fd, &transcript, Kind::Transcript(transcript.clone()), &self.watches) { wds.push(wd); }
            }
            if let Some(dir) = subagents::tasks_dir(self.paths.cache.parent(), &session.cwd, &session.session_id) {
                if let Ok(Some(wd)) = add_dir(self.fd, &dir, Kind::TaskDir(dir.clone()), &self.watches) { wds.push(wd); }
            }
            self.tasks.insert(session.session_id.clone(), wds);
        }
    }

    /// The live sessions whose transcript the list has not read yet (a session just started writes its file with its
    /// first message, after its record said `busy`): each one's file is waited for, and `Event::Transcript` tells it
    /// appearing and every write to it, until the session is waited for no more. A file that is there when the wait
    /// begins is told at once (it may have been written before its name was waited for). Asking again for the same
    /// sessions changes nothing; a session whose watch could not be set is not waited for, so the next asking sets it.
    pub fn await_transcripts(&mut self, sessions: &[&LiveSession]) {
        let wanted: std::collections::HashSet<PathBuf> = sessions.iter().map(|s| subagents::transcript_path(&self.paths.claude, &s.cwd, &s.session_id)).collect();
        if *self.awaited.borrow() == wanted { return; }
        let new: Vec<PathBuf> = wanted.difference(&self.awaited.borrow()).cloned().collect();
        unwatch(self.fd, &self.watches, |kind| match kind {
            Kind::Folder(folder) => !wanted.iter().any(|file| file.parent() == Some(folder)),
            Kind::Projects => wanted.is_empty(),
            _ => false,
        });
        *self.awaited.borrow_mut() = wanted;
        let mut there = false;
        for file in new {
            match watch_awaited(self.fd, &self.paths.claude, &file, &self.watches) {
                Ok(_) => there |= file.exists(),
                Err(error) => {
                    eprintln!("watch {}: {error}", file.display());
                    self.awaited.borrow_mut().remove(&file);
                }
            }
        }
        if there { emit(&self.callback, Event::Transcript); }
    }

    pub fn refresh_bg(&self) { start_bg(&self.bg); }
}

impl<D> Drop for Watch<'_, D> {
    fn drop(&mut self) {
        for (_, token) in self.processes.borrow_mut().drain() { self.handle.remove(token); }
        self.handle.remove(self.inotify);
        self.handle.remove(self.channel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, sync::{atomic::{AtomicUsize, Ordering}, mpsc, Mutex}, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};
    use calloop::EventLoop;

    fn paths() -> (Paths, crate::test_dir::TestDir) {
        let id = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = crate::test_dir::TestDir::new("watch", &id.to_string());
        let paths = Paths { config: root.join("config"), cache: root.join("cache"), claude: root.join("claude") };
        for dir in ["sessions", "daemon", "jobs"] { fs::create_dir_all(paths.claude.join(dir)).unwrap(); }
        (paths, root)
    }

    type Seen = Rc<RefCell<Vec<Event>>>;
    /// Runs the loop until `done` holds: each pass blocks until a source fires, so the test waits for the event itself.
    /// The limit only ends a test whose event never comes; nothing waits for it to run out.
    fn until(loop_: &mut EventLoop<()>, done: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() { return false; }
            loop_.dispatch(Some(left), &mut ()).unwrap();
        }
        true
    }
    /// The last action of a step: a record moved into `sessions` (one `IN_MOVED_TO`, so exactly one `Records`), returning
    /// once its event has come. One inotify queue keeps its order, so every event of the actions before it has been read
    /// and announced by then: what was not announced will not be, whatever the speed of the machine.
    fn marker(loop_: &mut EventLoop<()>, paths: &Paths, seen: &Seen) {
        let before = count(seen, |e| matches!(e, Event::Records));
        fs::create_dir_all(&paths.cache).unwrap();
        let tmp = paths.cache.join("marker.json");
        fs::write(&tmp, b"{}").unwrap();
        fs::rename(&tmp, paths.claude.join(format!("sessions/marker-{before}.json"))).unwrap();
        assert!(until(loop_, || count(seen, |e| matches!(e, Event::Records)) > before), "the marker's event came");
    }

    /// The transcript of a live session the list has not read: its folder does not exist yet, then it does, another
    /// conversation is written there (not told), the file appears (told) and is added to (told again); once the session
    /// is waited for no more, a write to its file is not told.
    #[test]
    fn a_transcript_waited_for_is_told_when_it_appears_and_when_it_is_written() {
        use std::io::Write;
        let (paths, _dir) = paths();
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let seen: Seen = Rc::new(RefCell::new(Vec::new()));
        let events = seen.clone();
        let mut watch = Watch::with_bg_reader(&loop_.handle(), &paths, move |event| events.borrow_mut().push(event), Arc::new(|| Some(Vec::new()))).unwrap();
        let told = |seen: &Seen| count(seen, |e| matches!(e, Event::Transcript));
        let session = LiveSession { session_id: "s1".into(), cwd: "/w/a".into(), ..LiveSession::default() };
        let file = subagents::transcript_path(&paths.claude, &session.cwd, &session.session_id);
        let folder = file.parent().unwrap();
        watch.await_transcripts(&[&session]);
        assert_eq!(told(&seen), 0, "no file yet");
        fs::create_dir_all(folder).unwrap();
        marker(&mut loop_, &paths, &seen);
        fs::write(folder.join("other.jsonl"), b"{}\n").unwrap();
        marker(&mut loop_, &paths, &seen);
        assert_eq!(told(&seen), 0, "the folder and another conversation in it are not the file waited for");
        fs::write(&file, b"").unwrap();
        assert!(until(&mut loop_, || told(&seen) > 0), "the file appeared");
        marker(&mut loop_, &paths, &seen);
        let before = told(&seen);
        fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(b"{}\n").unwrap();
        assert!(until(&mut loop_, || told(&seen) > before), "a record was added to it");
        marker(&mut loop_, &paths, &seen);
        // Another project's folder appears in `projects`: the file here is not told again.
        let before = told(&seen);
        fs::create_dir(paths.claude.join("projects/-w-other")).unwrap();
        marker(&mut loop_, &paths, &seen);
        assert_eq!(told(&seen), before, "a new folder beside it tells nothing of this file");
        // The folder is moved away and made again with the file in it: the wait is for the name, not for the old folder.
        fs::rename(folder, paths.claude.join("projects/-w-moved")).unwrap();
        marker(&mut loop_, &paths, &seen);
        let before = told(&seen);
        fs::write(paths.claude.join("projects/-w-moved/s1.jsonl"), b"{}\n{}\n").unwrap();
        marker(&mut loop_, &paths, &seen);
        assert_eq!(told(&seen), before, "a write in the folder that was moved away is not this session's");
        fs::create_dir(folder).unwrap();
        fs::write(&file, b"{}\n").unwrap();
        assert!(until(&mut loop_, || told(&seen) > before), "the file under the folder made again");
        marker(&mut loop_, &paths, &seen);
        watch.await_transcripts(&[]);
        let before = told(&seen);
        fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(b"{}\n").unwrap();
        marker(&mut loop_, &paths, &seen);
        assert_eq!(told(&seen), before, "the session is waited for no more");
    }

    /// A file written between the load that did not find it and the start of the wait is told at once; asking again for
    /// the same session tells nothing more.
    #[test]
    fn a_transcript_that_is_there_when_the_wait_begins_is_told_at_once() {
        let (paths, _dir) = paths();
        let loop_ = EventLoop::<()>::try_new().unwrap();
        let seen: Seen = Rc::new(RefCell::new(Vec::new()));
        let events = seen.clone();
        let mut watch = Watch::with_bg_reader(&loop_.handle(), &paths, move |event| events.borrow_mut().push(event), Arc::new(|| Some(Vec::new()))).unwrap();
        let session = LiveSession { session_id: "s1".into(), cwd: "/w/a".into(), ..LiveSession::default() };
        let file = subagents::transcript_path(&paths.claude, &session.cwd, &session.session_id);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, b"{}\n").unwrap();
        watch.await_transcripts(&[&session]);
        watch.await_transcripts(&[&session]);
        assert_eq!(count(&seen, |e| matches!(e, Event::Transcript)), 1);
    }

    #[test]
    fn records_create_and_delete_and_daemon_rename_wake_the_loop() {
        let (paths, _dir) = paths();
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let events = seen.clone();
        let _watch = Watch::with_bg_reader(&loop_.handle(), &paths, move |event| events.borrow_mut().push(event), Arc::new(|| Some(Vec::new()))).unwrap();
        let record = paths.claude.join("sessions/123.json");
        fs::write(&record, b"{}").unwrap();
        assert!(until(&mut loop_, || seen.borrow().iter().any(|e| matches!(e, Event::Records))), "a new record wakes the loop");
        marker(&mut loop_, &paths, &seen);
        seen.borrow_mut().clear();
        fs::remove_file(record).unwrap();
        assert!(until(&mut loop_, || seen.borrow().iter().any(|e| matches!(e, Event::Records))), "a removed record wakes the loop");
        marker(&mut loop_, &paths, &seen);
        seen.borrow_mut().clear();
        let tmp = paths.claude.join("daemon/roster.json.tmp.test");
        fs::write(&tmp, b"{}").unwrap();
        fs::rename(tmp, paths.claude.join("daemon/roster.json")).unwrap();
        assert!(until(&mut loop_, || seen.borrow().iter().any(|e| matches!(e, Event::BgChanged))), "the daemon's rename wakes the loop");
    }

    /// A task file's change is told with the events read in the same pass, not two seconds later: by the time the
    /// marker behind it is announced, so is the task file (one inotify queue keeps the order).
    #[test]
    fn a_task_file_change_is_told_at_once() {
        let (paths, root) = paths();
        let cwd = root.join("project");
        let id = "task-session";
        let tasks = subagents::tasks_dir(paths.cache.parent(), &cwd, id).unwrap();
        fs::create_dir_all(&tasks).unwrap();
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let events = seen.clone();
        let mut watch = Watch::with_bg_reader(&loop_.handle(), &paths, move |event| events.borrow_mut().push(event), Arc::new(|| Some(Vec::new()))).unwrap();
        let session = LiveSession { session_id: id.into(), pid: std::process::id(), cwd, status: "idle".into(), agents: true,
            ..LiveSession::default() };
        watch.sync(&[session]);
        fs::write(tasks.join("a.output"), b"done").unwrap();
        fs::write(tasks.join("b.output"), b"done").unwrap();
        marker(&mut loop_, &paths, &seen);
        let told: Vec<PathBuf> = seen.borrow().iter().filter_map(|e| match e { Event::Tasks(p) => Some(p.clone()), _ => None }).collect();
        for name in ["a.output", "b.output"] {
            assert!(told.contains(&tasks.join(name)), "{name} was not told with its pass: {told:?}");
        }
        // each file at most once per pass: a create and a close of one write are one word
        assert!(told.len() <= 4, "{told:?}");
    }

    fn registry_events(seen: &Seen) -> usize { seen.borrow().iter().filter(|e| matches!(e, Event::Registry)).count() }

    #[test]
    fn registry_replaced_by_rename_gives_one_event_and_other_files_none() {
        let id = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = crate::test_dir::TestDir::new("t34", &id.to_string());
        let paths = Paths { config: root.join("config"), cache: root.join("cache"), claude: root.join("claude") };
        fs::create_dir_all(&paths.config).unwrap();
        fs::create_dir_all(paths.claude.join("sessions")).unwrap();
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let events = seen.clone();
        let _watch = Watch::with_bg_reader(&loop_.handle(), &paths, move |event| events.borrow_mut().push(event), Arc::new(|| Some(Vec::new()))).unwrap();
        fs::write(paths.config.join("PROJECTS.md"), b"x").unwrap();
        fs::write(paths.config.join("config.toml"), b"x").unwrap();
        marker(&mut loop_, &paths, &seen);
        assert_eq!(registry_events(&seen), 0, "other files of the directory give nothing");
        let tmp = paths.config.join("projects.json.tmp.test");
        fs::write(&tmp, b"{}").unwrap();
        fs::rename(&tmp, paths.config.join("projects.json")).unwrap();
        assert!(until(&mut loop_, || registry_events(&seen) >= 1), "the rename is seen");
        marker(&mut loop_, &paths, &seen);
        assert_eq!(registry_events(&seen), 1, "one write, one event, nothing left over for the next pass");
        fs::write(paths.config.join("projects.json"), b"[]").unwrap();
        assert!(until(&mut loop_, || registry_events(&seen) >= 2), "a direct write is seen too");
        marker(&mut loop_, &paths, &seen);
        assert_eq!(registry_events(&seen), 2, "a direct write gives one event");
    }

    fn count(seen: &Seen, which: fn(&Event) -> bool) -> usize { seen.borrow().iter().filter(|e| which(e)).count() }

    /// A full kernel queue drops events; the one `IN_Q_OVERFLOW` (wd −1) that says so reads everything again, once.
    #[test]
    fn a_lost_queue_reads_everything_again_once() {
        let (paths, _dir) = paths();
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let events = seen.clone();
        let _watch = Watch::with_bg_reader(&loop_.handle(), &paths, move |event| events.borrow_mut().push(event), Arc::new(|| Some(Vec::new()))).unwrap();
        // Each file gives two queued events (create, close after writing); the names are not records', so only the
        // overflow can announce anything.
        let queue: usize = fs::read_to_string("/proc/sys/fs/inotify/max_queued_events").ok().and_then(|s| s.trim().parse().ok()).unwrap_or(16_384);
        for n in 0..queue / 2 + 64 { fs::write(paths.claude.join(format!("sessions/{n}.tmp")), b"").unwrap(); }
        assert!(until(&mut loop_, || count(&seen, |e| matches!(e, Event::Registry)) >= 1), "the overflow is read");
        // The pass that read the overflow emptied the queue, so the marker's event is not dropped.
        marker(&mut loop_, &paths, &seen);
        assert_eq!(count(&seen, |e| matches!(e, Event::Registry)), 1, "one full load");
        assert_eq!(count(&seen, |e| matches!(e, Event::Records)), 2, "one read of the records, and the marker's");
        assert_eq!(count(&seen, |e| matches!(e, Event::BgChanged)), 1, "one read of the background jobs");
    }

    /// The settings folder made after the start (and made again after it was removed) is watched from then on.
    #[test]
    fn a_settings_folder_made_after_the_start_is_watched() {
        let (paths, _dir) = paths();
        assert!(!paths.config.exists());
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let events = seen.clone();
        let _watch = Watch::with_bg_reader(&loop_.handle(), &paths, move |event| events.borrow_mut().push(event), Arc::new(|| Some(Vec::new()))).unwrap();
        fs::create_dir(&paths.config).unwrap();
        assert!(until(&mut loop_, || registry_events(&seen) >= 1), "the folder appeared: the registry is read");
        marker(&mut loop_, &paths, &seen);
        assert_eq!(registry_events(&seen), 1, "one folder, one reading");
        // A new file is two events (made, then closed after writing), which one pass or two may read: at least one more.
        fs::write(paths.config.join("projects.json"), b"{}").unwrap();
        assert!(until(&mut loop_, || registry_events(&seen) >= 2), "the registry written in the new folder is seen");
        fs::remove_file(paths.config.join("projects.json")).unwrap();
        fs::remove_dir(&paths.config).unwrap();
        marker(&mut loop_, &paths, &seen);
        let after_removal = registry_events(&seen);
        fs::create_dir(&paths.config).unwrap();
        fs::write(paths.config.join("projects.json"), b"{}").unwrap();
        assert!(until(&mut loop_, || registry_events(&seen) > after_removal), "made again: watched again");
        fs::write(paths.config.join("config.toml"), b"x").unwrap();
        marker(&mut loop_, &paths, &seen);
        let before = registry_events(&seen);
        // The file is there: its write is one event (closed after writing), so exactly one reading per watch.
        fs::write(paths.config.join("projects.json"), b"[]").unwrap();
        assert!(until(&mut loop_, || registry_events(&seen) > before), "the write is seen");
        marker(&mut loop_, &paths, &seen);
        assert_eq!(registry_events(&seen), before + 1, "one watch of the folder: one event per write");
    }

    #[test]
    fn three_requests_while_running_make_one_followup_read() {
        let (paths, _dir) = paths();
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let reads = count.clone();
        let read = Arc::new(move || {
            let n = reads.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                started_tx.send(()).unwrap();
                release_rx.lock().unwrap().recv().unwrap();
            }
            Some(Vec::new())
        });
        let watch = Watch::with_bg_reader(&loop_.handle(), &paths, |_| {}, read).unwrap();
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        watch.refresh_bg();
        watch.refresh_bg();
        watch.refresh_bg();
        release_tx.send(()).unwrap();
        assert!(until(&mut loop_, || count.load(Ordering::SeqCst) >= 2), "the follow-up read ran");
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn pidfd_exit_wakes_the_loop() {
        let (paths, _dir) = paths();
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let events = seen.clone();
        let mut watch = Watch::with_bg_reader(&loop_.handle(), &paths, move |event| events.borrow_mut().push(event), Arc::new(|| Some(Vec::new()))).unwrap();
        let mut child = std::process::Command::new("sh").args(["-c", "sleep 0.1"]).spawn().unwrap();
        let pid = child.id();
        watch.sync(&[LiveSession { pid, ..LiveSession::default() }]);
        child.wait().unwrap();
        assert!(until(&mut loop_, || seen.borrow().iter().any(|event| matches!(event, Event::Gone(gone) if *gone == pid))), "the exit is seen");
    }
}
