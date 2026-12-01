//! Opening what a text of the screen names — a file (with its line), a folder, a web address — inside the window, for
//! any session: `rustam-openpath` resolves the text and acts on it, on a worker thread, because both look at the disk,
//! start programs and call the bus. The answer comes back as an event: the worker's message wakes the loop (`ping`),
//! and the node takes it in its wake (`Pane::take_opened`), as it takes a loaded snapshot. The window never waits.

use std::path::{Path, PathBuf};
use std::sync::mpsc;

use calloop::LoopHandle;
use rustam_openpath::{self as openpath, Target, act, resolve::Place};

use crate::wl::Win;

/// The path word of a text that is not a screen (the reader's, the Chat panel's), for a Ctrl+click there.
pub(crate) use super::behave::path_text_in;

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
    /// `cwd` of `place` stands for the window's own folder. Every reading is looked for in the one list of folders of
    /// the request (`Place`): the readings do not walk the disk again each.
    pub(crate) fn resolve(&self, place: &Place) -> Option<Target> {
        openpath::resolve_first_in(&self.glued, place, Some(&self.text))
            .or_else(|| self.spaced.iter().find_map(|run| openpath::resolve::resolve_one_in(run, place)))
            .or_else(|| openpath::resolve::resolve_in(&self.text, place, None))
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
    /// What the first of these texts that resolves names, for the context menu opened at `at` (`serial`: the number of
    /// the request; only the node's last one counts).
    Menu { at: (i32, i32), serial: u64, texts: Vec<PathText> },
    /// Whether one of these texts names something, for the word under the pointer while Ctrl is held (`serial`: the
    /// number of the request; only the node's last one counts). Nothing is opened.
    Hover { serial: u64, texts: Vec<PathText> },
}

/// The worker's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    /// A message for the window's toast: nothing to open, or a program that could not be started.
    Say(String),
    /// The target the texts of the menu request `serial`, opened at `at`, resolved to (`None`: nothing).
    Menu { at: (i32, i32), serial: u64, target: Option<Target> },
    /// Whether the texts of the hover request `serial` name something a Ctrl+click would open.
    Hover { serial: u64, found: bool },
}

/// Run one job (on the worker): `out` is the world outside, `place` where the request looks for a relative name,
/// `open_at_line` the template of the settings that opens a file at a line (`Search::open_at_line`).
pub(crate) fn run(job: Job, out: &dyn act::Outside, place: &Place, open_at_line: Option<&str>) -> Option<Answer> {
    let open = |target: &Target| act::open_it(out, target, open_at_line).err().map(|e| Answer::Say(format!("Could not open {}: {e}", target.path)));
    match job {
        Job::Open(text) => match text.resolve(place) {
            Some(target) => open(&target),
            None => Some(Answer::Say(act::complaint(&text.text))),
        },
        Job::Reveal(text) => match text.resolve(place) {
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
        Job::Menu { at, serial, texts } => Some(Answer::Menu { at, serial, target: texts.iter().find_map(|t| t.resolve(place)) }),
        Job::Hover { serial, texts } => Some(Answer::Hover { serial, found: texts.iter().any(|t| t.resolve(place).is_some()) }),
    }
}

/// Where the node's requests look for a relative name: the session's folder (`None`: the window's), then the search
/// roots the window gave the node — the session's project and the project roots of the settings (`Pane::set_roots`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Search {
    pub(crate) cwd: Option<PathBuf>,
    pub(crate) roots: Vec<PathBuf>,
    /// The program that opens a file at a line, as the settings give it (`open_at_line`; `None`: not set).
    pub(crate) open_at_line: Option<String>,
}

impl Search {
    /// The place of one request, with `home` as the home.
    pub(crate) fn place(&self, home: &Path) -> Place {
        Place::new(self.cwd.as_deref().unwrap_or(Path::new("")), home).with_roots(self.roots.clone())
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

    /// Start `job` on a thread of its own with where it looks (`search`); its answer, if any, comes back through the
    /// channel.
    pub(crate) fn start(&self, job: Job, search: Search) {
        let (give, ping) = (self.give.clone(), self.ping.clone());
        let worker = std::thread::Builder::new().name("rustam-open".into()).spawn(move || {
            let answer = run(job, &act::System, &search.place(&openpath::home()), search.open_at_line.as_deref());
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

    /// `run` with no `open_at_line` template set.
    fn run(job: Job, out: &dyn act::Outside, place: &Place) -> Option<Answer> { super::run(job, out, place, None) }

    #[test]
    fn a_word_opens_what_it_names_or_says_nothing_to_open() {
        let dir = rustam_testdir::TestDir::new("term", "open-word");
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/a.rs"), "x").unwrap();
        let file = dir.path().join("src/a.rs").display().to_string();
        let seen = Seen::default();
        assert_eq!(run(Job::Open(PathText::plain("src/a.rs:12".into())), &seen, &Place::new(dir.path(), dir.path())), None);
        assert_eq!(seen.calls.take(), [format!("xdg-open {file}")], "no template and no editor on the PATH of this world: xdg-open, without the line");
        let at_line = super::run(Job::Open(PathText::plain("src/a.rs:12".into())), &seen, &Place::new(dir.path(), dir.path()), Some("subl {path}:{line}"));
        assert_eq!(at_line, None);
        assert_eq!(seen.calls.take(), [format!("subl {file}:12")], "the template of the settings opens the file at the line");
        let said = run(Job::Open(PathText::plain("no-such-thing".into())), &seen, &Place::new(dir.path(), dir.path()));
        assert_eq!(said, Some(Answer::Say("Nothing to open: no-such-thing".into())));
        assert!(seen.calls.take().is_empty());
        let failing = Seen { fail: true, ..Seen::default() };
        let said = run(Job::OpenTarget(Target { path: "https://example.org".into(), line: None }), &failing, &Place::new(dir.path(), dir.path()));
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
        assert_eq!(text("notes.txt", &[], &["cat my notes.txt", "my notes.txt"]).resolve(&Place::new(dir.path(), dir.path())), at("my notes.txt"));
        // a glued reading comes first
        assert_eq!(text("2026-11", &["2026-11-16.md"], &["my notes.txt"]).resolve(&Place::new(dir.path(), dir.path())), at("2026-11-16.md"));
        // nothing longer exists: the word alone, read as any text
        assert_eq!(text("notes.txt.", &["notes.txt.x"], &["the notes.txt."]).resolve(&Place::new(dir.path(), dir.path())), at("notes.txt"));
        assert_eq!(text("nothing", &[], &[]).resolve(&Place::new(dir.path(), dir.path())), None);
    }

    #[test]
    fn the_menu_gets_the_first_text_that_resolves_and_reveal_shows_the_path_as_it_is() {
        let dir = rustam_testdir::TestDir::new("term", "open-menu");
        std::fs::write(dir.path().join("a b.txt"), "x").unwrap();
        let path = dir.path().join("a b.txt").display().to_string();
        let seen = Seen::default();
        let texts = vec![PathText::plain("nothing".into()), PathText::plain(path.clone())];
        let target = Some(Target { path: path.clone(), line: None });
        assert_eq!(run(Job::Menu { at: (3, 4), serial: 7, texts }, &seen, &Place::new(dir.path(), dir.path())), Some(Answer::Menu { at: (3, 4), serial: 7, target: target.clone() }));
        assert_eq!(run(Job::RevealTarget(Target { path: path.clone(), line: None }), &seen, &Place::new(dir.path(), dir.path())), None);
        assert_eq!(seen.calls.take(), [format!("ShowItems file://{}", path.replace(' ', "%20"))], "the name with a blank is whole");
        assert_eq!(run(Job::Reveal(PathText::plain("a b.txt".into())), &seen, &Place::new(dir.path(), dir.path())), None);
        assert_eq!(seen.calls.take(), [format!("ShowItems file://{}", path.replace(' ', "%20"))]);
        assert_eq!(run(Job::Reveal(PathText::plain("a".into())), &seen, &Place::new(dir.path(), dir.path())), Some(Answer::Say("Nothing to open: a".into())));
    }

    /// A relative name is looked for in the session's folder, the home, then the roots the window gave (the project,
    /// the settings' roots) and their folders.
    #[test]
    fn the_roots_of_the_search() {
        let dir = rustam_testdir::TestDir::new("term", "open-roots");
        let (cwd, home, root) = (dir.path().join("cwd"), dir.path().join("home"), dir.path().join("projects"));
        std::fs::create_dir_all(root.join("tool/docs")).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(root.join("tool/docs/guide.md"), "x").unwrap();
        let seen = Seen::default();
        let text = || PathText::plain("docs/guide.md".into());
        let bare = Search { cwd: Some(cwd.clone()), roots: Vec::new(), open_at_line: None };
        assert_eq!(run(Job::Menu { at: (1, 1), serial: 4, texts: vec![text()] }, &seen, &bare.place(&home)), Some(Answer::Menu { at: (1, 1), serial: 4, target: None }));
        let rooted = Search { cwd: Some(cwd), roots: vec![root.clone()], open_at_line: None };
        let at = Some(Target { path: root.join("tool/docs/guide.md").display().to_string(), line: None });
        assert_eq!(run(Job::Menu { at: (1, 1), serial: 5, texts: vec![text()] }, &seen, &rooted.place(&home)), Some(Answer::Menu { at: (1, 1), serial: 5, target: at }));
    }

    /// A hover asks only whether the texts name something: the worker opens nothing and shows nothing.
    #[test]
    fn a_hover_says_whether_the_text_names_something_and_opens_nothing() {
        let dir = rustam_testdir::TestDir::new("term", "open-hover");
        std::fs::write(dir.path().join("a.txt"), "x").unwrap();
        let seen = Seen::default();
        let place = Place::new(dir.path(), dir.path());
        let texts = vec![PathText::plain("nothing".into()), PathText::plain("a.txt".into())];
        assert_eq!(run(Job::Hover { serial: 3, texts }, &seen, &place), Some(Answer::Hover { serial: 3, found: true }));
        assert_eq!(run(Job::Hover { serial: 4, texts: vec![PathText::plain("nothing".into())] }, &seen, &place), Some(Answer::Hover { serial: 4, found: false }));
        assert!(seen.calls.take().is_empty());
    }

    /// A Ctrl+click in a text that is not a screen (the reader, the Chat panel) reads the word at the place as the
    /// terminal does, on the place's own line, with the runs a name with blanks may be; a web address alone.
    #[test]
    fn the_word_of_a_text_at_a_place_is_read_as_on_a_line_of_the_terminal() {
        let text = "Saved to /tmp/a.txt, see\nthe file /w/мой отчёт.txt now and https://e.org/a b";
        let at = text.find("a.txt").unwrap();
        assert_eq!(path_text_in(text, at).map(|t| t.text), Some("/tmp/a.txt,".to_owned()));
        // Right after the word (a click on the right half of its last letter) is the word's too.
        assert_eq!(path_text_in(text, text.find(", see").unwrap() + 1).map(|t| t.text), Some("/tmp/a.txt,".to_owned()));
        let name = path_text_in(text, text.find("отчёт").unwrap() + 2).unwrap();
        assert_eq!(name.text, "отчёт.txt");
        assert!(name.glued.is_empty() && name.spaced.contains(&"/w/мой отчёт.txt".to_owned()), "{name:?}");
        assert!(!name.spaced.iter().any(|run| run.contains("see")), "the runs stay on the place's line: {name:?}");
        let web = path_text_in(text, text.find("e.org").unwrap()).unwrap();
        assert_eq!((web.text.as_str(), web.spaced.len()), ("https://e.org/a", 0));
        assert_eq!(path_text_in(text, text.find(" now").unwrap() + 1).map(|t| t.text), Some("now".to_owned()));
        assert_eq!(path_text_in("a  b", 2), None, "between two blanks: no word");
    }

    /// The time of one request (a new `Place`, as each job builds one, and one resolve) on real folders, read only:
    /// `RUSTAM_BENCH_ROOTS` (colon-separated) are the search roots, `RUSTAM_BENCH_CWD` the session's folder (else the
    /// test's own). Without the roots it does nothing. `cargo test -p rustam bench_resolve -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_resolve() {
        let Ok(roots) = std::env::var("RUSTAM_BENCH_ROOTS") else { return };
        let roots: Vec<PathBuf> = roots.split(':').filter(|r| !r.is_empty()).map(PathBuf::from).collect();
        let cwd = std::env::var("RUSTAM_BENCH_CWD").map(PathBuf::from).unwrap_or_else(|_| std::env::current_dir().unwrap());
        let home = openpath::home();
        let words = ["see", "the", "notes", "no-such-name-xyz/file.rs", "for", "more"];
        let k: usize = 3;
        let mut spaced: Vec<String> = Vec::new();
        for len in (2..=words.len()).rev() {
            for from in k.saturating_sub(len - 1)..=k {
                if from + len <= words.len() {
                    spaced.push(words[from..from + len].join(" "));
                }
            }
        }
        let cases = [("word", PathText::plain(words[k].into())), ("spaced run of 6 words", PathText { text: words[k].into(), glued: Vec::new(), spaced })];
        for (name, text) in cases {
            for _ in 0..5 {
                let started = std::time::Instant::now();
                let place = Place::new(&cwd, &home).with_roots(roots.clone());
                let found = text.resolve(&place);
                println!("bench_resolve {name}: {:.1} ms, folders {}, found {found:?}", started.elapsed().as_secs_f64() * 1000.0, place.dirs().len());
            }
        }
    }
}
