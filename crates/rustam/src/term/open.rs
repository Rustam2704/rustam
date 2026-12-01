//! Opening what a text of the screen names — a file (with its line), a folder, a web address — inside the window, for
//! any session: `rustam-openpath` resolves the text and acts on it, on a worker thread, because both look at the disk,
//! start programs and call the bus. The answer comes back as an event: the worker's message wakes the loop (`ping`),
//! and the node takes it in its wake (`Pane::take_opened`), as it takes a loaded snapshot. The window never waits.

use std::path::{Path, PathBuf};
use std::sync::mpsc;

use calloop::LoopHandle;
use rustam_openpath::{self as openpath, Target, act};

use crate::wl::Win;

/// A text of the screen that may name a path: the word under the pointer (or a selected text), its readings glued to
/// the pieces a program that wraps its own text left on the rows around it (`glued`, the longest first, checked with
/// the word as `near`), and its runs with the words beside it on its line (`spaced`, the longest first, each a whole
/// path or nothing: a name with blanks in it). Only a file that exists says which reading is the path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PathText {
    pub(crate) text: String,
    pub(crate) glued: Vec<String>,
    pub(crate) spaced: Vec<String>,
}

impl PathText {
    pub(crate) fn plain(text: String) -> Self {
        Self { text, ..Self::default() }
    }

    /// What the text names: the glued readings, then the runs with blanks, then the word alone as open-path reads any
    /// text (`--resolve --near WORD -- GLUED…`, then `open-path WORD`, as the window asked the tool before). An empty
    /// `cwd` stands for the window's own folder.
    pub(crate) fn resolve(&self, cwd: &Path, home: &Path) -> Option<Target> {
        openpath::resolve_first(&self.glued, cwd, home, Some(&self.text))
            .or_else(|| self.spaced.iter().find_map(|run| openpath::resolve::resolve_one(run, cwd, home)))
            .or_else(|| openpath::resolve::resolve(&self.text, cwd, home, None))
    }
}

/// What the worker is asked to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Job {
    /// Open what the text names (Ctrl+click, Ctrl+Shift+O); nothing: "Nothing to open" with the word.
    Open(PathText),
    /// Show what the text names in the file manager; nothing: "Nothing to open" with the word.
    Reveal(PathText),
    /// Open a target already resolved, as it is (an item of the menu, an OSC 8 link).
    OpenTarget(Target),
    /// Show a resolved target in the file manager, as it is: not resolved again, so a name with a blank stays whole.
    RevealTarget(Target),
    /// What the first of these texts that resolves names, for the context menu at `at` (`serial`: the menu asked last).
    Menu { at: (i32, i32), serial: u64, texts: Vec<PathText> },
}

/// The worker's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    /// A message for the window's toast: nothing to open, or a program that could not be started.
    Say(String),
    /// The context menu asked with `serial` may open at `at`, with the target its texts resolved to.
    Menu { at: (i32, i32), serial: u64, target: Option<Target> },
}

/// Run one job (on the worker): `out` is the world outside, `cwd` the session's folder (empty: the window's).
pub(crate) fn run(job: Job, out: &dyn act::Outside, cwd: &Path, home: &Path) -> Option<Answer> {
    let open = |target: &Target| act::open_it(out, target).err().map(|e| Answer::Say(format!("Could not open {}: {e}", target.path)));
    match job {
        Job::Open(text) => match text.resolve(cwd, home) {
            Some(target) => open(&target),
            None => Some(Answer::Say(act::complaint(&text.text))),
        },
        Job::Reveal(text) => match text.resolve(cwd, home) {
            Some(target) => {
                act::reveal(out, &target.path);
                None
            }
            None => Some(Answer::Say(act::complaint(&text.text))),
        },
        Job::OpenTarget(target) => open(&target),
        Job::RevealTarget(target) => {
            act::reveal(out, &target.path);
            None
        }
        Job::Menu { at, serial, texts } => Some(Answer::Menu { at, serial, target: texts.iter().find_map(|t| t.resolve(cwd, home)) }),
    }
}

/// The node's way to its worker: the answers' channel and the loop source that wakes the window when one comes. The
/// source belongs to it: a node that goes leaves nothing in the loop.
pub(crate) struct Opener {
    answers: mpsc::Receiver<Answer>,
    give: mpsc::Sender<Answer>,
    ping: calloop::ping::Ping,
    handle: LoopHandle<'static, Win>,
    token: calloop::RegistrationToken,
}

impl Drop for Opener {
    fn drop(&mut self) { self.handle.remove(self.token); }
}

impl Opener {
    /// The channel and its wake-up source on the window's loop; `None` when the loop takes no source.
    pub(crate) fn new(handle: &LoopHandle<'static, Win>) -> Option<Self> {
        let (ping, source) = calloop::ping::make_ping().ok()?;
        // The ping only wakes the loop: the loop's pass wakes the node, which takes the answers.
        let token = handle.insert_source(source, |(), _, _| {}).ok()?;
        let (give, answers) = mpsc::channel();
        Some(Self { answers, give, ping, handle: handle.clone(), token })
    }

    /// Start `job` on a thread of its own with the session's folder; its answer, if any, comes back through the channel.
    pub(crate) fn start(&self, job: Job, cwd: Option<PathBuf>) {
        let (give, ping) = (self.give.clone(), self.ping.clone());
        let worker = std::thread::Builder::new().name("rustam-open".into()).spawn(move || {
            let answer = run(job, &act::System, &cwd.unwrap_or_default(), &openpath::home());
            if let Some(answer) = answer
                && give.send(answer).is_ok()
            {
                ping.ping();
            }
        });
        if let Err(error) = worker {
            eprintln!("rustam: opening a path: {error}");
        }
    }

    /// The answers that came since the last call.
    pub(crate) fn take(&self) -> Vec<Answer> { self.answers.try_iter().collect() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::io;
    use std::time::Duration;

    /// The world outside as the tests see it: what was started and shown.
    #[derive(Default)]
    struct Seen {
        calls: RefCell<Vec<String>>,
        fail: bool,
    }
    impl act::Outside for Seen {
        fn spawn(&self, argv: &[String]) -> io::Result<()> {
            self.calls.borrow_mut().push(argv.join(" "));
            if self.fail { Err(io::Error::from(io::ErrorKind::NotFound)) } else { Ok(()) }
        }
        fn output(&self, _: &[String], _: Duration) -> Option<String> { None }
        fn file_manager(&self, method: &str, uris: &[String], _: &str) {
            self.calls.borrow_mut().push(format!("{method} {}", uris.join(" ")));
        }
        fn kwin(&self) -> Result<Box<dyn rustam_openpath::kwin::Scripting>, String> { Err("no KWin in a test".into()) }
        fn env(&self, _: &str) -> Option<String> { None }
    }

    fn own(list: &[&str]) -> Vec<String> { list.iter().map(|s| (*s).to_owned()).collect() }

    #[test]
    fn a_word_opens_what_it_names_or_says_nothing_to_open() {
        let dir = rustam_testdir::TestDir::new("term", "open-word");
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/a.rs"), "x").unwrap();
        let file = dir.path().join("src/a.rs").display().to_string();
        let seen = Seen::default();
        assert_eq!(run(Job::Open(PathText::plain("src/a.rs:12".into())), &seen, dir.path(), dir.path()), None);
        assert_eq!(seen.calls.take(), [format!("xdg-open {file}")], "a line needs an editor setting rustam has not: xdg-open without it");
        let said = run(Job::Open(PathText::plain("no-such-thing".into())), &seen, dir.path(), dir.path());
        assert_eq!(said, Some(Answer::Say("Nothing to open: no-such-thing".into())));
        assert!(seen.calls.take().is_empty());
        let failing = Seen { fail: true, ..Seen::default() };
        let said = run(Job::OpenTarget(Target { path: "https://example.org".into(), line: None }), &failing, dir.path(), dir.path());
        assert!(matches!(said, Some(Answer::Say(text)) if text.starts_with("Could not open https://example.org: ")));
    }

    #[test]
    fn the_glued_readings_then_the_runs_with_blanks_then_the_word() {
        let dir = rustam_testdir::TestDir::new("term", "open-readings");
        std::fs::write(dir.path().join("my notes.txt"), "x").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "x").unwrap();
        std::fs::write(dir.path().join("2026-11-16.md"), "x").unwrap();
        let at = |name: &str| Some(Target { path: dir.path().join(name).display().to_string(), line: None });
        let text = |word: &str, glued: &[&str], spaced: &[&str]| PathText { text: word.into(), glued: own(glued), spaced: own(spaced) };
        // a run with a blank wins over the word alone, which is a file too
        assert_eq!(text("notes.txt", &[], &["cat my notes.txt", "my notes.txt"]).resolve(dir.path(), dir.path()), at("my notes.txt"));
        // a glued reading comes first
        assert_eq!(text("2026-11", &["2026-11-16.md"], &["my notes.txt"]).resolve(dir.path(), dir.path()), at("2026-11-16.md"));
        // nothing longer exists: the word alone, read as any text
        assert_eq!(text("notes.txt.", &["notes.txt.x"], &["the notes.txt."]).resolve(dir.path(), dir.path()), at("notes.txt"));
        assert_eq!(text("nothing", &[], &[]).resolve(dir.path(), dir.path()), None);
    }

    #[test]
    fn the_menu_gets_the_first_text_that_resolves_and_reveal_shows_the_path_as_it_is() {
        let dir = rustam_testdir::TestDir::new("term", "open-menu");
        std::fs::write(dir.path().join("a b.txt"), "x").unwrap();
        let path = dir.path().join("a b.txt").display().to_string();
        let seen = Seen::default();
        let texts = vec![PathText::plain("nothing".into()), PathText::plain(path.clone())];
        let target = Some(Target { path: path.clone(), line: None });
        assert_eq!(run(Job::Menu { at: (3, 4), serial: 7, texts }, &seen, dir.path(), dir.path()), Some(Answer::Menu { at: (3, 4), serial: 7, target: target.clone() }));
        assert_eq!(run(Job::RevealTarget(Target { path: path.clone(), line: None }), &seen, dir.path(), dir.path()), None);
        assert_eq!(seen.calls.take(), [format!("ShowItems file://{}", path.replace(' ', "%20"))], "the name with a blank is whole");
        assert_eq!(run(Job::Reveal(PathText::plain("a b.txt".into())), &seen, dir.path(), dir.path()), None);
        assert_eq!(seen.calls.take(), [format!("ShowItems file://{}", path.replace(' ', "%20"))]);
        assert_eq!(run(Job::Reveal(PathText::plain("a".into())), &seen, dir.path(), dir.path()), Some(Answer::Say("Nothing to open: a".into())));
    }
}
