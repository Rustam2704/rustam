//! The one-time move of the old hub's (Demon Watcher's) data into rustam's own directories, at the first start of the
//! main window. The old hub's files are only read; it stays a working program with its own data.
//!
//! The only sign that the move is due: `<config>/rustam` is not there and `<config>/claude-hub/projects.json` is. The
//! steps, each safe to repeat: the window state file (made only when there is none), the cache index (made only when
//! there is none; a failure is no error, the cache is rebuilt), and the settings, put together next to `<config>/rustam`
//! and renamed into it at once, which is the point where the move is done. A failure before it is returned, and the
//! next start repeats the move from the beginning. (On a file system without a no-replace rename the settings go in
//! place in two steps, and a complete copy left between them, `<config>/rustam.import-ready`, is the second sign that
//! the move is due: the next start finishes it. See `import::import_settings_with`.)
use std::cell::RefCell;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;

use calloop::{LoopHandle, channel};

use rustam_data::import::{self, Settings};
use rustam_data::load::Places;
use rustam_data::store::projects::{Config, load_config};
use rustam_state::old_hub;

/// Every directory the move reads or writes.
#[derive(Clone)]
pub struct Dirs {
    /// `<config>/claude-hub`.
    pub old_config: PathBuf,
    /// `<config>/rustam`.
    pub new_config: PathBuf,
    /// `<cache>/claude-hub`.
    pub old_cache: PathBuf,
    /// `<cache>/rustam`.
    pub new_cache: PathBuf,
    /// rustam's window state file (`<state>/rustam/window.json`).
    pub window: PathBuf,
    /// The home folder, for badges written as `file:~/…` (`None` when `HOME` is unset or empty).
    pub home: Option<PathBuf>,
    /// The old hub's trash (`<data>/claude-hub/trash`).
    pub old_trash: PathBuf,
    /// rustam's trash (`<data>/rustam/trash`, `sessions_fs::trash_root`).
    pub new_trash: PathBuf,
}

impl Dirs {
    /// The directories of this user: rustam's ones as the data loader takes them (`places`), the old hub's ones next to
    /// them.
    pub fn from_places(places: &Places, window: PathBuf) -> Self {
        let paths = places.paths.clone();
        Self {
            old_config: paths.config.with_file_name("claude-hub"),
            old_cache: paths.cache.with_file_name("claude-hub"),
            new_config: paths.config,
            new_cache: paths.cache,
            window,
            home: std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from),
            old_trash: places.data.with_file_name("claude-hub").join("trash"),
            new_trash: rustam_data::store::sessions_fs::trash_root(places),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The old hub's data is in rustam now. `tabs` became reader tabs; `skipped_tabs` had no conversation;
    /// `state_error` says why the old window state was not taken (its tabs and sizes), when it was not.
    Imported { projects: usize, tabs: usize, skipped_tabs: usize, state_error: Option<String> },
    /// rustam has its own settings: nothing was done.
    AlreadyThere,
    /// There is no old hub's data: nothing was done.
    NoOldHub,
}

impl Outcome {
    /// The line for stderr, for a move that happened.
    pub fn line(&self) -> Option<String> {
        let Outcome::Imported { projects, tabs, state_error, .. } = self else { return None };
        let mut line = format!("rustam: imported {projects} projects and {tabs} tabs from Demon Watcher");
        if let Some(why) = state_error {
            line.push_str(&format!(" (the window state was not imported: {why})"));
        }
        Some(line)
    }
}

/// The move, when it is due (see the module).
pub fn run(dirs: &Dirs) -> io::Result<Outcome> {
    if dirs.old_config.join("projects.json").symlink_metadata().is_err() {
        return Ok(Outcome::NoOldHub);
    }
    // One import at a time; held to the end of the move (see `import::lock`).
    let _lock = import::lock(&dirs.new_config)?;
    // An empty `new_config` with a complete `….import-ready` beside it is an import to finish, not one that is done.
    if dirs.new_config.symlink_metadata().is_ok() && !import::is_unfinished(&dirs.new_config) {
        return Ok(Outcome::AlreadyThere);
    }
    // `load_config` writes a default file when there is none; the old hub's folder is only read, so a missing file
    // means the defaults without asking it.
    let old_settings = dirs.old_config.join("config.toml");
    let config = if old_settings.symlink_metadata().is_ok() { load_config(&old_settings, dirs.home.as_deref()) } else { Config::default() };
    let program = crate::ui::Settings::from_config(&config).claude_bin;
    let state = dirs.old_config.join("state.json");
    let (tabs, skipped_tabs, state_error) = match fs::read(&state) {
        Ok(bytes) => match old_hub::convert(&bytes, &program) {
            Ok(converted) => {
                let tabs = if old_hub::create_new(&dirs.window, &converted.state)? { converted.state.tabs.len() } else { 0 };
                (tabs, converted.skipped_tabs, None)
            }
            Err(why) => (0, 0, Some(format!("{} could not be parsed ({why})", state.display()))),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => (0, 0, None),
        Err(e) => (0, 0, Some(format!("{} could not be read ({e})", state.display()))),
    };
    // The cache is rebuilt from the transcripts when its index is missing: a failed copy only costs that rebuild.
    let _ = import::import_cache_index(&dirs.old_cache, &dirs.new_cache);
    Ok(match import::import_settings(&dirs.old_config, &dirs.new_config, dirs.home.as_deref())? {
        Settings::Imported { projects } => Outcome::Imported { projects, tabs, skipped_tabs, state_error },
        Settings::AlreadyThere => Outcome::AlreadyThere,
    })
}

/// The step of the settings after the move, at every start of the main window: a config that came from the old hub and
/// names no project roots gets the roots that applied to it until rustam stopped having built-in ones
/// (`import::carry_roots`, under the import's lock). True when the file was written.
pub fn carry_roots(dirs: &Dirs) -> io::Result<bool> {
    let _lock = import::lock(&dirs.new_config)?;
    import::carry_roots(&dirs.old_config, &dirs.new_config)
}

/// The step after the move, at every start of the main window until it is done once: the old hub's trash entries and
/// its saved Claude usage answer, which the move of 2026-11-23 did not copy (`import::carry_trash_and_usage`, under
/// the import's lock). `None`: not due (no move from the old hub, or done before).
pub fn carry_trash_and_usage(dirs: &Dirs) -> io::Result<Option<import::Carried>> {
    let _lock = import::lock(&dirs.new_config)?;
    import::carry_trash_and_usage(&dirs.old_config, &dirs.new_config, &dirs.old_trash, &dirs.new_trash, &dirs.old_cache, &dirs.new_cache)
}

/// The shared cell the import window gives its end through: `Some` when a retry moved the data, `None` when the window
/// was left without it (Quit, the close button, a signal).
pub type End = Rc<RefCell<Option<Outcome>>>;

/// The state of a failed import that waits for the owner's decision (the import-error window, `ui/import_gate.rs`). The
/// window only shows it and forwards its two buttons; what the error was, where the data goes and what a retry does
/// belong here.
pub struct Gate {
    dirs: Dirs,
    error: String,
    end: End,
    /// An import runs on a worker and its result has not come back yet. At most one runs.
    running: bool,
    /// Where the worker puts its result: the window's loop takes it from the channel (`attach`) into `result`, and the
    /// window's `wake` takes it from there (`finish`).
    sender: channel::Sender<io::Result<Outcome>>,
    receiver: Option<channel::Channel<io::Result<Outcome>>>,
    result: Rc<RefCell<Option<io::Result<Outcome>>>>,
}

impl Gate {
    pub fn new(dirs: Dirs, error: &io::Error, end: End) -> Self {
        let (sender, receiver) = channel::channel();
        Self { dirs, error: error.to_string(), end, running: false, sender, receiver: Some(receiver), result: Rc::default() }
    }
    pub fn title(&self) -> &'static str { "Could not import the data of Demon Watcher" }
    /// An import runs now; the window shows it and takes no second Retry.
    pub fn running(&self) -> bool { self.running }
    /// Joins the window's loop: what a worker sends wakes it. Before a window's loop has it, no import can start.
    pub fn attach<D>(&mut self, handle: &LoopHandle<'_, D>) -> io::Result<()> {
        let Some(receiver) = self.receiver.take() else { return Ok(()) };
        let result = self.result.clone();
        let source = handle.insert_source(receiver, move |event, _, _| {
            if let channel::Event::Msg(done) = event { *result.borrow_mut() = Some(done); }
        });
        // A refused source comes back: the gate stays "not joined" and `retry` says so instead of waiting for a result.
        source.map(|_| ()).map_err(|refused| { self.receiver = Some(refused.inserted); io::Error::other(refused.error) })
    }
    /// The error text, then what to do; while an import runs, that it runs.
    pub fn body(&self) -> String {
        if self.running {
            return "Importing the data of Demon Watcher…\n\nAnother rustam may be importing it at this moment: the import waits for it. Quit leaves without the move.".to_owned();
        }
        let parent = self.dirs.new_config.parent().unwrap_or(&self.dirs.new_config);
        format!(
            "{}\n\nrustam moves the projects and tabs of Demon Watcher into its own folders once, at its first start. Nothing was changed. Free some disk space or fix the permissions of {}, then press Retry.",
            self.error,
            parent.display()
        )
    }
    /// Start the move again on a worker thread: it can wait for another process's lock for long, and the window must
    /// answer meanwhile. The result comes back through the window's loop (`finish`). While one runs, nothing is started.
    pub fn retry(&mut self) {
        if self.running { return; }
        if self.receiver.is_some() {
            self.error = "the window cannot take the result of the import (its event loop did not accept the channel)".to_owned();
            return;
        }
        self.running = true;
        let (sender, dirs) = (self.sender.clone(), self.dirs.clone());
        std::thread::spawn(move || { let _ = sender.send(run(&dirs)); });
    }
    /// The result of the worker, when it has come back: true when the move is done (the outcome is in the cell), false
    /// when it failed (the body shows the new text). `None`: no result yet.
    pub fn finish(&mut self) -> Option<bool> {
        let done = self.result.borrow_mut().take()?;
        self.running = false;
        Some(match done {
            Ok(outcome) => { *self.end.borrow_mut() = Some(outcome); true }
            Err(error) => { self.error = error.to_string(); false }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::test_dir::TestDir;
    use std::collections::BTreeMap;
    use std::path::Path;

    fn dirs(root: &Path) -> Dirs {
        Dirs {
            old_config: root.join("config/claude-hub"),
            new_config: root.join("config/rustam"),
            old_cache: root.join("cache/claude-hub"),
            new_cache: root.join("cache/rustam"),
            window: root.join("state/rustam/window.json"),
            home: None,
            old_trash: root.join("data/claude-hub/trash"),
            new_trash: root.join("data/rustam/trash"),
        }
    }

    const STATE: &str = r#"{"tabs":[{"kind":"resume","cwd":"/p/a","session_id":"c1","title":"a-r1","position":1},
        {"kind":"new","cwd":"/p/a","session_id":null,"title":"fresh","position":0},
        {"kind":"reader","cwd":"/p/b","session_id":"c2","title":"b","position":0}],
        "selected":0,"width":1879,"height":994,"paned":185,"current_project":"/p/a","column_width":150,
        "collapsed_sections":["Recent"]}"#;

    /// The old hub as it is on disk: settings, two badge files, the window state, the cache index.
    fn old_hub(root: &Path, state: &str) -> Dirs {
        let d = dirs(root);
        let icons = d.old_config.join("icons");
        fs::create_dir_all(&icons).unwrap();
        fs::write(icons.join("x.jpg"), [0xff, 0xd8, 0x00]).unwrap();
        fs::write(icons.join("y.svg"), "<svg/>").unwrap();
        fs::write(d.old_config.join("config.toml"), "claude_bin = \"/opt/claude\"\n# kept\n").unwrap();
        let projects = serde_json::json!({
            "projects": {
                "/p/a": {"title": "A", "icon": format!("file:{}/x.jpg", icons.display()), "pinned": true, "future": [1, 2]},
                "/p/b": {"title": "B", "icon": "emoji:🦊", "session_counter": 7},
                "/p/c": {"title": "C", "icon": "folder"},
            },
            "session_names": {"c1": "first"},
            "deleted_projects": ["/p/gone"],
            "unknown_top": {"x": 1},
        });
        fs::write(d.old_config.join("projects.json"), serde_json::to_vec(&projects).unwrap()).unwrap();
        fs::write(d.old_config.join("state.json"), state).unwrap();
        fs::write(d.old_config.join("PROJECTS.md"), "# not moved").unwrap();
        fs::create_dir_all(&d.old_cache).unwrap();
        fs::write(d.old_cache.join("index.json"), "{\"cached\":true}").unwrap();
        d
    }

    /// Every file under `dir` with its bytes.
    fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut out = BTreeMap::new();
        let mut todo = vec![dir.to_path_buf()];
        while let Some(d) = todo.pop() {
            for entry in fs::read_dir(&d).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() { todo.push(path); } else { out.insert(path.clone(), fs::read(&path).unwrap()); }
            }
        }
        out
    }

    fn listing(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn the_whole_move_copies_everything_and_leaves_the_old_hub_as_it_was() {
        let root = TestDir::new("m2", "full");
        let d = old_hub(&root, STATE);
        let before = (snapshot(&d.old_config), snapshot(&d.old_cache));
        let outcome = run(&d).unwrap();
        assert_eq!(outcome, Outcome::Imported { projects: 3, tabs: 2, skipped_tabs: 1, state_error: None });
        assert_eq!(outcome.line().unwrap(), "rustam: imported 3 projects and 2 tabs from Demon Watcher");
        assert_eq!((snapshot(&d.old_config), snapshot(&d.old_cache)), before, "not one byte of the old hub changed");
        assert_eq!(listing(&d.new_config), ["config.toml", "icons", "projects.json"]);
        assert_eq!(fs::read(d.new_config.join("config.toml")).unwrap(), fs::read(d.old_config.join("config.toml")).unwrap());
        assert_eq!(listing(&d.new_config.join("icons")), ["x.jpg", "y.svg"]);
        assert_eq!(fs::read(d.new_config.join("icons/x.jpg")).unwrap(), [0xff, 0xd8, 0x00]);
        let old: serde_json::Value = serde_json::from_slice(&fs::read(d.old_config.join("projects.json")).unwrap()).unwrap();
        let mut expected = old.clone();
        expected["projects"]["/p/a"]["icon"] = format!("file:{}/x.jpg", d.new_config.join("icons").display()).into();
        let new: serde_json::Value = serde_json::from_slice(&fs::read(d.new_config.join("projects.json")).unwrap()).unwrap();
        assert_eq!(new, expected, "only the file badge moved; emoji, names and unknown fields as they were");
        assert_eq!(fs::read_to_string(d.new_cache.join("index.json")).unwrap(), "{\"cached\":true}");
        let (store, err) = rustam_state::Store::open(d.window.clone());
        assert!(err.is_none(), "{err:?}");
        let s = store.state();
        let tabs: Vec<_> = s.tabs_in_order().iter().map(|t| (t.session.clone(), t.program.as_str(), t.launch_name.as_str())).collect();
        assert_eq!(tabs, [(rustam_state::reader_session("c2"), "/opt/claude", "b"), (rustam_state::reader_session("c1"), "/opt/claude", "a-r1")]);
        assert_eq!(s.selected_tab.get(Path::new("/p/a")), Some(&rustam_state::reader_session("c1")));
        assert_eq!((s.window_size, s.project_width, s.session_width), (Some([1879, 994]), 185.0, 150.0));
        assert_eq!(s.collapsed, [false, true, false, true]);
        assert_eq!(s.selected_project.as_deref(), Some(Path::new("/p/a")));
        assert_eq!(listing(&root.join("config")), ["claude-hub", "rustam"], "no temporary directory is left");
    }

    /// After the move, a config without roots (the old hub's had none) gets the former default once; the old hub's
    /// file is not touched; without the old hub nothing is written.
    #[test]
    fn the_moved_config_gets_the_former_roots_once() {
        let root = TestDir::new("m2", "roots");
        let d = old_hub(&root, STATE);
        run(&d).unwrap();
        let old_before = snapshot(&d.old_config);
        assert!(carry_roots(&d).unwrap());
        assert!(!carry_roots(&d).unwrap());
        let config = load_config(&d.new_config.join("config.toml"), None);
        assert_eq!(config.roots, rustam_data::import::FORMER_DEFAULT_ROOTS.map(PathBuf::from));
        assert_eq!(config.claude_bin, "/opt/claude");
        assert_eq!(snapshot(&d.old_config), old_before);
        let bare = TestDir::new("m2", "roots-none");
        let d = dirs(&bare);
        fs::create_dir_all(&d.new_config).unwrap();
        fs::write(d.new_config.join("config.toml"), "").unwrap();
        assert!(!carry_roots(&d).unwrap());
        assert_eq!(fs::read_to_string(d.new_config.join("config.toml")).unwrap(), "");
    }

    /// The step after a move: the old hub's trash entry and usage answer reach rustam's places (the ones
    /// `Dirs::from_places` names beside rustam's own), once, and the old hub's folders are not touched.
    #[test]
    fn the_moved_installation_gets_the_old_trash_and_usage_once() {
        let root = TestDir::new("m2", "trash");
        let places = Places::under(&root);
        let mut d = Dirs::from_places(&places, root.join("state/rustam/window.json"));
        d.home = None;
        assert_eq!((d.old_trash.clone(), d.new_trash.clone()), (root.join("data/claude-hub/trash"), root.join("data/rustam/trash")));
        assert_eq!(d.old_cache, dirs(&root).old_cache);
        old_hub(&root, STATE);
        let entry = d.old_trash.join("20261101-100000--p-a");
        fs::create_dir_all(&entry).unwrap();
        fs::write(entry.join("c1.jsonl"), "{}\n").unwrap();
        fs::write(entry.join("manifest.json"), "{}").unwrap();
        fs::write(d.old_cache.join("claude-usage.json"), "{}").unwrap();
        assert_eq!(carry_trash_and_usage(&d).unwrap(), None, "before the move it is not due");
        run(&d).unwrap();
        let old_before = (snapshot(&d.old_config), snapshot(&d.old_cache), snapshot(&d.old_trash));
        assert_eq!(carry_trash_and_usage(&d).unwrap(), Some(import::Carried { trash_entries: 1, usage: true }));
        assert_eq!(carry_trash_and_usage(&d).unwrap(), None);
        assert_eq!(listing(&d.new_trash), ["20261101-100000--p-a"]);
        assert!(d.new_cache.join("claude-usage.json").is_file());
        assert_eq!((snapshot(&d.old_config), snapshot(&d.old_cache), snapshot(&d.old_trash)), old_before);
    }

    #[test]
    fn a_second_run_finds_rustam_there_and_touches_nothing() {
        let root = TestDir::new("m2", "again");
        let d = old_hub(&root, STATE);
        run(&d).unwrap();
        fs::write(d.new_config.join("projects.json"), "{\"own\":{}}").unwrap();
        fs::remove_file(&d.window).unwrap();
        let before = snapshot(&root);
        assert_eq!(run(&d).unwrap(), Outcome::AlreadyThere);
        assert_eq!(snapshot(&root), before);
        assert!(!d.window.exists());
    }

    #[test]
    fn without_the_old_hub_nothing_is_made() {
        let root = TestDir::new("m2", "none");
        let d = dirs(&root);
        assert_eq!(run(&d).unwrap(), Outcome::NoOldHub);
        assert!(listing(&root).is_empty());
    }

    #[test]
    fn an_existing_window_file_is_not_replaced() {
        let root = TestDir::new("m2", "window");
        let d = old_hub(&root, STATE);
        fs::create_dir_all(d.window.parent().unwrap()).unwrap();
        fs::write(&d.window, "{\"version\":1,\"project_width\":300.0}").unwrap();
        let outcome = run(&d).unwrap();
        assert_eq!(outcome, Outcome::Imported { projects: 3, tabs: 0, skipped_tabs: 1, state_error: None });
        assert_eq!(fs::read_to_string(&d.window).unwrap(), "{\"version\":1,\"project_width\":300.0}");
        assert_eq!(listing(d.window.parent().unwrap()), ["window.json"]);
    }

    #[test]
    fn a_broken_state_file_still_moves_the_settings_without_tabs() {
        let root = TestDir::new("m2", "broken");
        let d = old_hub(&root, "{ not json");
        let Outcome::Imported { projects: 3, tabs: 0, skipped_tabs: 0, state_error: Some(why) } = run(&d).unwrap() else { panic!("not imported") };
        assert!(why.contains("state.json could not be parsed"), "{why}");
        assert!(!d.window.exists());
        assert!(d.new_config.join("projects.json").is_file() && d.new_config.join("icons/x.jpg").is_file());
    }

    #[test]
    fn an_interrupted_move_is_done_again_by_the_next_run() {
        let root = TestDir::new("m2", "interrupted");
        let d = old_hub(&root, STATE);
        // What a run that died before the rename leaves: its half-filled directory (its lock went with it).
        let left = root.join("config/rustam.import");
        fs::create_dir_all(left.join("icons")).unwrap();
        fs::write(left.join("projects.json"), "{\"half").unwrap();
        fs::write(left.join("icons/stale.png"), "old").unwrap();
        assert!(matches!(run(&d).unwrap(), Outcome::Imported { projects: 3, .. }));
        assert_eq!(listing(&root.join("config")), ["claude-hub", "rustam"], "the leftover is gone");
        assert_eq!(listing(&d.new_config.join("icons")), ["x.jpg", "y.svg"], "nothing of the leftover got in");
        let again = root.join("again");
        fs::rename(&d.new_config, &again).unwrap();
        assert_eq!(run(&d).unwrap(), Outcome::Imported { projects: 3, tabs: 0, skipped_tabs: 1, state_error: None });
        assert_eq!(snapshot(&d.new_config).into_values().collect::<Vec<_>>(), snapshot(&again).into_values().collect::<Vec<_>>());
    }

    /// A run that broke at any step is followed by a run that ends with the very tree an unbroken run gives, and the
    /// old hub's folders are not touched. The state a break leaves is made from the result of an unbroken run by taking
    /// away what the steps after the break would have made (the three steps: window file, cache index, settings).
    #[test]
    fn a_run_after_a_break_at_any_step_ends_like_an_unbroken_one() {
        type Break = fn(&Dirs, &Path);
        let breaks: [(&str, Break); 7] = [
            ("nothing", |d, _| {
                fs::remove_dir_all(&d.new_config).unwrap();
                fs::remove_dir_all(&d.new_cache).unwrap();
                fs::remove_dir_all(d.window.parent().unwrap()).unwrap();
            }),
            ("window file only", |d, _| {
                fs::remove_dir_all(&d.new_config).unwrap();
                fs::remove_dir_all(&d.new_cache).unwrap();
            }),
            ("window and cache index", |d, _| fs::remove_dir_all(&d.new_config).unwrap()),
            ("cache copy half made, no index", |d, _| {
                fs::remove_dir_all(&d.new_config).unwrap();
                fs::rename(d.new_cache.join("index.json"), d.new_cache.join("index.json.import")).unwrap();
                fs::write(d.new_cache.join("index.json.import"), "{\"hal").unwrap();
            }),
            ("settings half filled", |d, root| {
                fs::remove_dir_all(&d.new_config).unwrap();
                let left = root.join("config/rustam.import");
                fs::create_dir_all(left.join("icons")).unwrap();
                fs::write(left.join("projects.json"), "{\"half").unwrap();
            }),
            ("settings ready, not in place", |d, root| {
                fs::rename(&d.new_config, root.join("config/rustam.import-ready")).unwrap();
            }),
            ("settings ready, empty directory in place", |d, root| {
                fs::rename(&d.new_config, root.join("config/rustam.import-ready")).unwrap();
                fs::create_dir(&d.new_config).unwrap();
            }),
        ];
        for (name, make_break) in breaks {
            let root = TestDir::new("m2", &format!("break-{}", name.replace([' ', ','], "-")));
            let d = old_hub(&root, STATE);
            assert!(matches!(run(&d).unwrap(), Outcome::Imported { projects: 3, .. }), "{name}");
            let (expected, config) = (snapshot(&root), listing(&root.join("config")));
            let old_hub_before = (snapshot(&d.old_config), snapshot(&d.old_cache));
            make_break(&d, &root);
            assert_ne!(snapshot(&root), expected, "{name}: the break leaves something undone");
            assert!(matches!(run(&d).unwrap(), Outcome::Imported { projects: 3, .. }), "{name}");
            assert_eq!(snapshot(&root), expected, "{name}");
            assert_eq!(listing(&root.join("config")), config, "{name}");
            assert_eq!((snapshot(&d.old_config), snapshot(&d.old_cache)), old_hub_before, "{name}: the old hub is untouched");
            assert_eq!(run(&d).unwrap(), Outcome::AlreadyThere, "{name}");
        }
    }

    /// A tilde badge reaches the copy through `run`, with the home folder from `Dirs`.
    #[test]
    fn a_tilde_badge_is_pointed_at_the_copy() {
        let root = TestDir::new("m2", "tilde");
        let mut d = old_hub(&root, STATE);
        fs::write(d.old_config.join("projects.json"), r#"{"projects":{"/p/a":{"icon":"file:~/config/claude-hub/icons/x.jpg"}}}"#).unwrap();
        d.home = Some(root.to_path_buf());
        run(&d).unwrap();
        let new: serde_json::Value = serde_json::from_slice(&fs::read(d.new_config.join("projects.json")).unwrap()).unwrap();
        assert_eq!(new["projects"]["/p/a"]["icon"], format!("file:{}/x.jpg", d.new_config.join("icons").display()));
    }
}
