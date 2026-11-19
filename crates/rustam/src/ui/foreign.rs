//! The card of a conversation that runs in another terminal (a live record of the store whose process is not a rustam
//! session): "Show its window", "Process monitor" and "Read".
//!
//! Who owns what: the pid is on the row (`SessionRow::foreign_pid`, from the store's live record); the card is drawn by
//! `view::foreign_card`; "Read" is `ViewState::reading` (the reader opens for that row only until the selection changes).
//! The calls to the outside world (the window activation, the start of the monitor) are `Hooks`, replaceable in tests.
use super::Ui;
use super::view::selected_foreign;

impl Ui {
    fn foreign_pid(&self) -> Option<u32> { selected_foreign(&self.model, &self.state).and_then(|row| row.foreign_pid) }
    /// "Show its window": the window of the terminal that holds the process (the process or one of its ancestors) comes forward.
    pub(super) fn foreign_show(&mut self) -> bool {
        let Some(pid) = self.foreign_pid() else { return false };
        self.show_window_of(pid);
        true
    }
    /// The window of the terminal that holds process `pid` comes forward (the card's "Show its window", the "Show" of the
    /// toast that refuses to resume a conversation running there).
    /// KWin is called by the client's worker (it may not answer at all: the window's loop does not wait for it); the
    /// answer is `SessionEvent::Focused`. Without the window's sessions (tests, the sample) the hook answers at once.
    pub(super) fn show_window_of(&mut self, pid: u32) {
        let pids = rustam_client::focus::ancestors(pid);
        match self.data.as_ref().and_then(super::data::Data::sessions) {
            Some(sessions) => sessions.focus(pids),
            None => { let result = (self.link.hooks.focus)(&pids); self.answer_now(rustam_client::sessions::SessionEvent::Focused(result)); }
        }
    }
    /// "Process monitor": the first of the monitor commands that starts.
    pub(super) fn foreign_monitor(&mut self) -> bool {
        let Some(pid) = self.foreign_pid() else { return false };
        let mut last = None;
        let mut started = false;
        for command in rustam_client::focus::monitor_commands(pid) {
            match (self.link.hooks.spawn)(self.handle.as_ref(), command) {
                Ok(_) => { started = true; break; }
                Err(error) => last = Some(error.to_string()),
            }
        }
        self.set_command_note((!started).then(|| format!("Could not open a process monitor for pid {pid}: {}", last.unwrap_or_else(|| "no commands".into()))));
        true
    }
    /// "Read": the reader of this conversation takes the work area in place of the card.
    pub(super) fn foreign_read(&mut self) -> bool {
        let Some(id) = selected_foreign(&self.model, &self.state).filter(|row| row.transcript.is_some()).map(|row| row.id) else { return false };
        self.state.reading = Some(id);
        self.sync_pane(true);
        true
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;
    use rustam_client::launch::{PendingSession, SessionRequest};
    use rustam_proto::ProgramState;
    use rustam_tree::Key;
    use super::super::Ui;
    use super::super::UiStats;
    use super::super::model::{BgRow, Model, OwnState, ProjectRow, SessionRow, Status};
    use super::super::view::{FOREIGN_MONITOR, FOREIGN_READ, FOREIGN_SHOW, background_key, session_key};
    use crate::app::{Content, Cx, Rect, Size};
    use crate::wl::input::InputEvent;

    type Log<T> = Rc<RefCell<Vec<T>>>;
    /// A test's own folder `rustam-TAG-PID-NAME` under the temporary folder, removed with everything in it when the test
    /// drops this. It reads as `path`: the folder itself, or a file in it after `file`.
    pub(in crate::ui) struct TestDir { root: std::path::PathBuf, path: std::path::PathBuf }
    impl TestDir {
        pub(in crate::ui) fn new(tag: &str, name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("rustam-{tag}-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            Self { path: root.clone(), root }
        }
        /// The same folder, read as the file `leaf` in it.
        pub(in crate::ui) fn file(mut self, leaf: &str) -> Self {
            self.path = self.root.join(leaf);
            self
        }
    }
    impl std::ops::Deref for TestDir {
        type Target = std::path::PathBuf;
        fn deref(&self) -> &std::path::PathBuf { &self.path }
    }
    impl AsRef<std::path::Path> for TestDir {
        fn as_ref(&self) -> &std::path::Path { &self.path }
    }
    impl Drop for TestDir {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.root); }
    }
    /// The window with its calls to the outside world replaced by records; `dir` is the folder of the one project, in
    /// `scratch` (removed with the rig; the last field, so it goes after the window).
    pub(in crate::ui) struct Rig { pub ui: Ui, pub cx: Cx, pub started: Log<SessionRequest>, pub focused: Log<Vec<u32>>, pub spawned: Log<(String, Vec<String>)>, pub trusted: std::sync::Arc<std::sync::atomic::AtomicU32>, pub dir: std::path::PathBuf, pub scratch: TestDir }
    fn row(id: u64, terminal: Option<&str>, pid: Option<u32>, transcript: bool) -> SessionRow {
        SessionRow { id, project_id: 0, name: format!("s{id}"), subtitle: String::new(), live: true, status: Status::Idle, time: String::new(), terminal: terminal.map(str::to_string), card: None,
            own: terminal.map(|_| OwnState { state: Some(ProgramState::Running), agents: 0, tasks: 0 }), transcript: transcript.then(|| std::path::PathBuf::from("/nonexistent/t.jsonl")), claude: Some(format!("c{id}")), foreign_pid: pid }
    }
    pub(in crate::ui) fn rig(name: &str) -> Rig {
        let base = TestDir::new("t42", name);
        let dir = base.join("p");
        std::fs::create_dir_all(&dir).unwrap();
        let project = ProjectRow { id: 0, name: "p".into(), path: "/p".into(), dir: dir.clone(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: None };
        let background = vec![BgRow { id: 9, project_id: 0, name: "job".into(), subtitle: String::new(), status: Status::Idle, time: String::new(), job: "bg-9".into() }];
        let sessions = vec![row(1, Some("s1"), None, false), row(2, None, Some(std::process::id()), true), row(3, None, None, true)];
        let model = Model { projects: vec![project], sessions, background, background_total: 1, ..Model::default() };
        let mut ui = Ui::new(model, Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let file = base.join("window.json");
        let _ = std::fs::remove_file(&file);
        ui.open_state(file);
        let started: Log<SessionRequest> = Log::default();
        let focused: Log<Vec<u32>> = Log::default();
        let spawned: Log<(String, Vec<String>)> = Log::default();
        let requests = started.clone();
        ui.link.hooks.start = Box::new(move |request| { requests.borrow_mut().push(request); Ok(PendingSession { id: "n1".into(), job: 1 }) });
        let trusted = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let count = trusted.clone();
        ui.link.trusts.work = std::sync::Arc::new(move |_| { count.fetch_add(1, std::sync::atomic::Ordering::Relaxed); Ok(true) });
        let log = focused.clone();
        ui.link.hooks.focus = Box::new(move |pids| { log.borrow_mut().push(pids.to_vec()); Ok(()) });
        let programs = spawned.clone();
        ui.link.hooks.spawn = Box::new(move |_, command| {
            programs.borrow_mut().push((command.get_program().to_string_lossy().into_owned(), command.get_args().map(|a| a.to_string_lossy().into_owned()).collect()));
            Ok(1)
        });
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        cx.take_marks(Rect::new(0, 0, 1405, 942));
        Rig { ui, cx, started, focused, spawned, trusted, dir, scratch: base }
    }
    pub(in crate::ui) fn click(r: &mut Rig, key: Key) {
        let b = r.ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} is not laid out")).rect;
        let (x, y) = (f64::from(b.x + b.w / 2), f64::from(b.y + b.h / 2));
        r.ui.event(InputEvent::PointerMove { x, y }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, &mut r.cx);
    }
    fn card_shown(r: &Rig) -> bool { r.ui.laid.get(Key::from_text("foreign-card")).is_some() }

    /// A test leaves nothing in the temporary folder: the rig's folder, with what was written in it, goes with the rig; a
    /// file guard takes its whole folder.
    #[test]
    fn the_rig_and_a_file_guard_remove_their_folders_when_dropped() {
        let r = rig("gone");
        let base = r.scratch.to_path_buf();
        std::fs::write(r.dir.join("notes.md"), "x").unwrap();
        assert!(base.join("p").join("notes.md").is_file(), "the project's folder is in the rig's");
        drop(r);
        assert!(!base.exists(), "the rig's folder went with it");
        let file = TestDir::new("t42", "gone-file").file("x.json");
        std::fs::write(&file, "{}").unwrap();
        let folder = file.parent().unwrap().to_path_buf();
        drop(file);
        assert!(!folder.exists(), "the file's folder went with it");
    }

    #[test]
    fn a_live_row_of_the_store_shows_the_card_and_a_rustam_session_does_not() {
        let mut r = rig("card");
        click(&mut r, session_key(2));
        assert!(card_shown(&r) && r.ui.laid.get(Key::from_text(FOREIGN_SHOW)).is_some() && r.ui.laid.get(Key::from_text(FOREIGN_MONITOR)).is_some() && r.ui.laid.get(Key::from_text(FOREIGN_READ)).is_some());
        assert!(r.ui.reader.node(&r.ui.state, None).is_none(), "the reader is not open: the card is");
        click(&mut r, session_key(1));
        assert!(!card_shown(&r), "a rustam session has its terminal, not the card");
        click(&mut r, session_key(3));
        assert!(!card_shown(&r), "a saved conversation (no process) has no card");
    }
    #[test]
    fn show_its_window_asks_for_the_process_and_its_ancestors() {
        let mut r = rig("show");
        click(&mut r, session_key(2));
        click(&mut r, Key::from_text(FOREIGN_SHOW));
        assert_eq!(*r.focused.borrow(), vec![rustam_client::focus::ancestors(std::process::id())]);
        assert_eq!(r.focused.borrow()[0].first(), Some(&std::process::id()));
        assert!(r.ui.state.note.is_none());
        r.ui.link.hooks.focus = Box::new(|_| Err("no window".into()));
        click(&mut r, Key::from_text(FOREIGN_SHOW));
        assert!(r.ui.state.note.as_deref().is_some_and(|n| n.contains("no window")), "{:?}", r.ui.state.note);
    }
    #[test]
    fn process_monitor_starts_the_first_command_that_starts() {
        let mut r = rig("monitor");
        click(&mut r, session_key(2));
        click(&mut r, Key::from_text(FOREIGN_MONITOR));
        let spawned = r.spawned.borrow();
        assert_eq!(spawned.len(), 1, "the first command started, the others were not tried");
        assert_eq!(spawned[0].0, "kitty");
        assert!(spawned[0].1.iter().any(|a| a.contains(&std::process::id().to_string())), "{:?}", spawned[0]);
        drop(spawned);
        r.ui.link.hooks.spawn = Box::new(|_, _| Err(std::io::Error::other("nope")));
        click(&mut r, Key::from_text(FOREIGN_MONITOR));
        assert!(r.ui.state.note.as_deref().is_some_and(|n| n.contains("nope")), "{:?}", r.ui.state.note);
    }
    #[test]
    fn read_opens_the_reader_and_a_new_selection_brings_the_card_back() {
        let mut r = rig("read");
        click(&mut r, session_key(2));
        click(&mut r, Key::from_text(FOREIGN_READ));
        assert!(!card_shown(&r) && r.ui.reader.node(&r.ui.state, None).is_some(), "the reader took the work area");
        click(&mut r, session_key(3));
        click(&mut r, session_key(2));
        assert!(card_shown(&r), "the card is what a chosen row shows first");
    }
    /// The old hub's refusals of Resume (`sessions.rs:724-766`): a conversation running in another terminal or as a
    /// background session is not started a second time; the toast says where it runs. Any other Resume starts.
    #[test]
    fn resume_of_a_conversation_running_elsewhere_is_refused_with_its_toast() {
        let mut r = rig("refuse");
        let (dir, pid) = (r.dir.clone(), std::process::id());
        assert!(r.ui.begin(dir.clone(), 0, "p", None, Some("c2".into()), None, &mut r.cx));
        assert!(r.started.borrow().is_empty() && !r.ui.link.is_waiting(), "nothing starts");
        let text = format!("This conversation is running in another terminal (pid {pid})");
        assert_eq!((r.ui.toasts.current(), r.ui.toasts.button()), (Some((text.as_str(), false)), Some("Show")));
        click(&mut r, super::super::toast::toast_button_key());
        assert_eq!(*r.focused.borrow(), vec![rustam_client::focus::ancestors(pid)], "Show is the card's \"Show its window\"");
        assert!(!r.ui.toasts.is_shown());
        r.ui.deleting.bg = vec![rustam_data::store::BgSession { id: "bg-7".into(), state: String::new(), status: String::new(), cwd: dir.clone(), name: None,
            session_id: Some("c3".into()), waiting_for: None, pid: Some(pid), started_at: chrono::Utc::now() }];
        assert!(r.ui.begin(dir.clone(), 0, "p", None, Some("c3".into()), None, &mut r.cx));
        assert!(r.started.borrow().is_empty() && !r.ui.link.is_waiting());
        assert_eq!((r.ui.toasts.current(), r.ui.toasts.button()), (Some(("This conversation is running as background session bg-7", false)), None));
        // Fork of a running conversation is a new conversation: it starts; so does a Resume of one that runs nowhere.
        assert!(r.ui.launch_program(vec!["claude".into()], dir.clone(), 0, "p", None, Some("c3".into()), None, true, None, &mut r.cx));
        assert_eq!(r.started.borrow().len(), 1);
        let mut r = rig("refuse-plain");
        assert!(r.ui.begin(r.dir.clone(), 0, "p", None, Some("c3".into()), None, &mut r.cx));
        assert_eq!(r.started.borrow().iter().map(|s| s.resume.clone()).collect::<Vec<_>>(), vec![Some("c3".to_string())]);
        assert!(!r.ui.toasts.is_shown());
    }
    #[test]
    fn a_click_on_a_background_row_attaches_like_the_menu_item_and_a_second_one_waits() {
        let mut r = rig("attach");
        click(&mut r, background_key(9));
        {
            let started = r.started.borrow();
            assert_eq!(started.len(), 1);
            assert_eq!(started[0].program, vec!["claude".to_string(), "attach".to_string(), "bg-9".to_string()]);
        }
        assert!(r.ui.link.is_waiting());
        click(&mut r, background_key(9));
        assert_eq!(r.started.borrow().len(), 1, "an earlier launch is unresolved: nothing else starts");
    }
}
