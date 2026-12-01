//! What is done with a resolved target: open, reveal in the file manager, complain.
//!
//! A translation of open-path's `act.rs` (`open_it`, `reveal`, `complain`, `handler_class`, `bring_up` and `file_manager` of
//! the Python `open-path`, 123-200, 224-230). Everything that leaves the process goes through [`Outside`]: [`System`] is
//! the real one, the tests record the calls instead. Two things are the window's here, not the tool's: "Nothing to open"
//! is the text of the window's toast ([`complaint`]), not a desktop notification, and "Copy path" puts the path on the
//! clipboard with the code the window copies a selection with (open-path fed `wl-copy`).

use std::io::{self, Read};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use crate::kwin::{self, ScriptFile, Scripting, ZbusScripting};
use crate::resolve::{Target, abspath, py_isspace};

/// `WINDOW_CLASS = {"sublime_text.desktop": "Sublime_text"}` (25): the desktop entry whose window is raised after the hand-off.
pub const WINDOW_CLASS: &[(&str, &str)] = &[("sublime_text.desktop", "Sublime_text")];
/// `name = "sky-open-path"` (151): one script name for every run.
pub const SCRIPT_NAME: &str = "sky-open-path";
/// `bus.call_sync(..., 2000, None)` (156).
pub const KWIN_TIMEOUT: Duration = Duration::from_millis(2000);
/// `subprocess.run(..., timeout=2)` of the two `xdg-mime` queries (126-129).
pub const XDG_MIME_TIMEOUT: Duration = Duration::from_secs(2);

pub const FILE_MANAGER: &str = "org.freedesktop.FileManager1";
pub const FILE_MANAGER_PATH: &str = "/org/freedesktop/FileManager1";

/// The one seam to the world outside the process.
pub trait Outside {
    /// `subprocess.Popen(argv, start_new_session=True)`: a child in a session of its own, not waited for by the caller.
    /// An error to start it is the original's uncaught `OSError`.
    fn spawn(&self, argv: &[String]) -> io::Result<()>;
    /// `subprocess.run(argv, capture_output=True, text=True, timeout=timeout).stdout`; `None` where the original catches
    /// `OSError` or `SubprocessError` (no such program, the time ran out: the child is killed).
    fn output(&self, argv: &[String], timeout: Duration) -> Option<String>;
    /// `org.freedesktop.FileManager1.<method>(as uris, s startup_id)` with no reply expected; nothing is reported (the original's
    /// detached `gdbus` had no one to report to).
    fn file_manager(&self, method: &str, uris: &[String], startup_id: &str);
    /// A session connection to KWin's scripting whose calls wait at most [`KWIN_TIMEOUT`].
    fn kwin(&self) -> Result<Box<dyn Scripting>, String>;
    /// `os.environ.get(name)`.
    fn env(&self, name: &str) -> Option<String>;
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| s.to_string()).collect()
}

/// `open_it(path, line)` (181-192): a folder to the file manager; anything else to `xdg-open`; then the window of a known
/// handler is raised. The original gave a file with a line to `subl path:line`; rustam has no editor setting and most
/// users have no `subl`, so a file with a line goes to `xdg-open` too, without the line (it cannot carry one).
pub fn open_it(out: &dyn Outside, t: &Target) -> io::Result<()> {
    if Path::new(&t.path).is_dir() {
        file_manager(out, "ShowFolders", &t.path);
        return Ok(());
    }
    out.spawn(&argv(&["xdg-open", &t.path]))?;
    if let Some(class) = handler_class(out, &t.path)
        && let Err(message) = bring_up(out, class)?
    {
        eprintln!("rustam: the window of {class} was not raised: {message}");
    }
    Ok(())
}

/// `reveal(path)` (195-196): a folder is shown, a file is shown selected in its folder.
pub fn reveal(out: &dyn Outside, path: &str) {
    file_manager(out, if Path::new(path).is_dir() { "ShowFolders" } else { "ShowItems" }, path);
}

/// The message of `complain(text)` (224-230), for the window's toast: "Nothing to open" and the text cut to 60
/// characters, or "(no text selected)" (the summary and the body of the original's notification in one line).
pub fn complaint(text: &str) -> String {
    let short = text.trim_matches(py_isspace);
    let short = if short.chars().count() > 60 { format!("{}…", short.chars().take(60).collect::<String>()) } else { short.to_string() };
    format!("Nothing to open: {}", if short.is_empty() { "(no text selected)".to_string() } else { short })
}

/// `quote(s)` of `urllib.parse` with its default `safe='/'`: every byte of the UTF-8 text but `A-Za-z0-9_.-~` and `/`
/// is percent-encoded (upper-case hex).
fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'~' | b'/') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `"file://" + quote(os.path.abspath(path))` (174).
pub fn file_uri(path: &str) -> String {
    format!("file://{}", quote(&abspath(path)))
}

/// `file_manager(method, path)` (170-178).
fn file_manager(out: &dyn Outside, method: &str, path: &str) {
    out.file_manager(method, &[file_uri(path)], "");
}

/// `handler_class(path)` (123-132): the window class of the default app for this file, if it is one we know.
fn handler_class(out: &dyn Outside, path: &str) -> Option<&'static str> {
    let mime = out.output(&argv(&["xdg-mime", "query", "filetype", path]), XDG_MIME_TIMEOUT)?;
    let entry = out.output(&argv(&["xdg-mime", "query", "default", mime.trim_matches(py_isspace)]), XDG_MIME_TIMEOUT)?;
    let entry = entry.trim_matches(py_isspace);
    WINDOW_CLASS.iter().find(|(e, _)| *e == entry).map(|(_, class)| *class)
}

/// `json.dumps(s)` for a string (`ensure_ascii=True`).
fn json_string(s: &str) -> String {
    let mut out = String::from('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (c as u32) > 0x7e => {
                let mut units = [0u16; 2];
                for u in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{u:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `RAISE % {"cls": json.dumps(window_class.lower())}` (135-140, 159).
pub fn raise_script(window_class: &str) -> String {
    format!(
        "\nconst wanted = {};\nconst mine = workspace.stackingOrder.filter(w => w.normalWindow && (w.resourceClass || \"\").toLowerCase() === wanted);\nconst top = mine[mine.length - 1];      // the stacking order ends with the topmost: the window of the app used last\nif (top) {{ top.minimized = false; workspace.activeWindow = top; }}\n",
        json_string(&window_class.to_lowercase())
    )
}

/// `bring_up(window_class)` (143-167): the bus, then the script file in `$XDG_RUNTIME_DIR`, then unload / load / run, stopping at
/// the first error, the file removed after. The inner `Err` is the message the original prints; the outer one is the file
/// that could not be written (the original's uncaught `OSError`).
fn bring_up(out: &dyn Outside, window_class: &str) -> io::Result<Result<(), String>> {
    let kwin = match out.kwin() {
        Ok(kwin) => kwin,
        Err(message) => return Ok(Err(message)),
    };
    let dir = kwin::runtime_dir(&|name| out.env(name));
    let file = ScriptFile::write(&dir, &raise_script(window_class))?;
    let result = kwin.unload(SCRIPT_NAME).and_then(|()| kwin.load(file.path(), SCRIPT_NAME)).and_then(|number| kwin.run(number));
    drop(file);
    Ok(result)
}

/// The real [`Outside`]: child processes and the session bus.
pub struct System;

fn command(argv: &[String]) -> io::Result<Command> {
    let (program, args) = argv.split_first().ok_or_else(|| io::Error::other("empty argv"))?;
    let mut cmd = Command::new(program);
    cmd.args(args);
    Ok(cmd)
}

impl Outside for System {
    /// The child's input is nothing (the window's own input is no one's to share); its exit is collected by a thread
    /// that owns its wait, so a program that ended is never left `<defunct>` under the long-lived window (open-path was
    /// a short process whose children went to init).
    fn spawn(&self, argv: &[String]) -> io::Result<()> {
        let mut cmd = command(argv)?;
        cmd.stdin(Stdio::null());
        // SAFETY: setsid is async-signal-safe; nothing else runs between fork and exec.
        unsafe {
            cmd.pre_exec(|| if libc::setsid() == -1 { Err(io::Error::last_os_error()) } else { Ok(()) });
        }
        let mut child = cmd.spawn()?;
        std::thread::Builder::new().name("rustam-opened".into()).spawn(move || { let _ = child.wait(); })?;
        Ok(())
    }

    fn output(&self, argv: &[String], timeout: Duration) -> Option<String> {
        let mut child = command(argv).ok()?.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().ok()?;
        let mut stdout = child.stdout.take()?;
        let mut stderr = child.stderr.take()?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let err = std::thread::spawn(move || {
                let mut sink = Vec::new();
                let _ = stderr.read_to_end(&mut sink);
            });
            let mut buf = Vec::new();
            let _ = stdout.read_to_end(&mut buf);
            let _ = err.join();
            let _ = tx.send(buf);
        });
        match rx.recv_timeout(timeout) {
            Ok(buf) => {
                let _ = child.wait();
                Some(String::from_utf8_lossy(&buf).into_owned())
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                None
            }
        }
    }

    fn file_manager(&self, method: &str, uris: &[String], startup_id: &str) {
        let send = || -> zbus::Result<()> {
            let conn = zbus::blocking::Connection::session()?;
            let msg = zbus::Message::method_call(FILE_MANAGER_PATH, method)?
                .destination(FILE_MANAGER)?
                .interface(FILE_MANAGER)?
                .with_flags(zbus::message::Flags::NoReplyExpected)?
                .build(&(uris, startup_id))?;
            conn.send(&msg)
        };
        let _ = send();
    }

    fn kwin(&self) -> Result<Box<dyn Scripting>, String> {
        ZbusScripting::session(KWIN_TIMEOUT).map(|s| Box::new(s) as Box<dyn Scripting>).map_err(|e| e.to_string())
    }

    fn env(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
}

/// A recording [`Outside`] for the tests of this crate.
#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::rc::Rc;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) enum Call {
        Spawn(Vec<String>),
        Output(Vec<String>, Duration),
        FileManager(String, Vec<String>, String),
        Kwin,
        /// unloadScript / loadScript / run with their arguments; `Load` holds the script's text read at that moment
        Unload(String),
        Load(PathBuf, String, String),
        Run(i32),
    }

    #[derive(Default)]
    pub(crate) struct Recorder {
        pub calls: Rc<RefCell<Vec<Call>>>,
        /// the answers of `output`, in order (`None` past the end)
        pub outputs: RefCell<Vec<Option<String>>>,
        pub env: HashMap<String, String>,
        /// the KWin methods that fail; `"bus"` fails the connection
        pub fail: Vec<&'static str>,
    }

    impl Recorder {
        pub(crate) fn calls(&self) -> Vec<Call> {
            self.calls.borrow().clone()
        }
    }

    struct FakeKwin {
        calls: Rc<RefCell<Vec<Call>>>,
        fail: Vec<&'static str>,
    }

    impl FakeKwin {
        fn result(&self, method: &str) -> Result<(), String> {
            if self.fail.contains(&method) { Err(format!("{method} failed")) } else { Ok(()) }
        }
    }

    impl Scripting for FakeKwin {
        fn unload(&self, name: &str) -> Result<(), String> {
            self.calls.borrow_mut().push(Call::Unload(name.to_string()));
            self.result("unloadScript")
        }
        fn load(&self, file: &Path, name: &str) -> Result<i32, String> {
            let text = std::fs::read_to_string(file).unwrap_or_default();
            self.calls.borrow_mut().push(Call::Load(file.to_path_buf(), name.to_string(), text));
            self.result("loadScript").map(|()| 7)
        }
        fn run(&self, number: i32) -> Result<(), String> {
            self.calls.borrow_mut().push(Call::Run(number));
            self.result("run")
        }
    }

    impl Outside for Recorder {
        fn spawn(&self, argv: &[String]) -> io::Result<()> {
            self.calls.borrow_mut().push(Call::Spawn(argv.to_vec()));
            Ok(())
        }
        fn output(&self, argv: &[String], timeout: Duration) -> Option<String> {
            self.calls.borrow_mut().push(Call::Output(argv.to_vec(), timeout));
            let mut outputs = self.outputs.borrow_mut();
            if outputs.is_empty() { None } else { outputs.remove(0) }
        }
        fn file_manager(&self, method: &str, uris: &[String], startup_id: &str) {
            self.calls.borrow_mut().push(Call::FileManager(method.to_string(), uris.to_vec(), startup_id.to_string()));
        }
        fn kwin(&self) -> Result<Box<dyn Scripting>, String> {
            self.calls.borrow_mut().push(Call::Kwin);
            if self.fail.contains(&"bus") {
                return Err("no bus".to_string());
            }
            Ok(Box::new(FakeKwin { calls: Rc::clone(&self.calls), fail: self.fail.clone() }))
        }
        fn env(&self, name: &str) -> Option<String> {
            self.env.get(name).cloned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{Call, Recorder};
    use super::*;
    use crate::resolve::tests::Temp;
    use std::collections::HashMap;

    fn s(parts: &[&str]) -> Vec<String> {
        argv(parts)
    }

    fn target(path: &str, line: Option<u32>) -> Target {
        Target { path: path.to_string(), line }
    }

    fn with_runtime(dir: &Temp) -> Recorder {
        Recorder { env: HashMap::from([("XDG_RUNTIME_DIR".to_string(), dir.s())]), ..Recorder::default() }
    }

    #[test]
    fn a_folder_opens_in_the_file_manager() {
        let d = Temp::new("act-folder");
        let sub = d.dir("a b");
        let out = Recorder::default();
        open_it(&out, &target(&sub, Some(3))).ok();
        assert_eq!(out.calls(), [Call::FileManager("ShowFolders".into(), vec![format!("file://{}/a%20b", d.s())], String::new())]);
    }

    #[test]
    fn a_file_with_a_line_goes_to_xdg_open_without_the_line_and_its_handler_is_raised() {
        let d = Temp::new("act-line");
        let f = d.file("m.rs");
        let out = with_runtime(&d);
        *out.outputs.borrow_mut() = vec![Some("text/plain\n".into()), Some("sublime_text.desktop\n".into())];
        open_it(&out, &target(&f, Some(42))).ok();
        let calls = out.calls();
        assert_eq!(calls[0], Call::Spawn(s(&["xdg-open", &f])), "no subl: xdg-open, which takes no line");
        assert!(!calls.iter().any(|c| matches!(c, Call::Spawn(argv) if argv[0] == "subl")));
        assert_eq!(calls[3], Call::Kwin);
        assert_eq!(calls[4], Call::Unload(SCRIPT_NAME.into()));
        let Call::Load(file, name, text) = &calls[5] else { panic!("{calls:?}") };
        assert_eq!(file.parent(), Some(d.0.as_path()));
        assert_eq!(name, SCRIPT_NAME);
        assert_eq!(text, &raise_script("Sublime_text"));
        assert!(text.contains("const wanted = \"sublime_text\";"));
        assert_eq!(calls[6], Call::Run(7));
        assert_eq!(calls.len(), 7);
        assert!(!file.exists(), "the script file is removed after the run");
    }

    #[test]
    fn a_file_without_a_line_goes_to_xdg_open_and_its_handler_is_asked() {
        let d = Temp::new("act-xdg");
        let f = d.file("n.txt");
        let out = with_runtime(&d);
        *out.outputs.borrow_mut() = vec![Some("text/plain\n".into()), Some("org.kde.kate.desktop\n".into())];
        open_it(&out, &target(&f, None)).ok();
        assert_eq!(
            out.calls(),
            [
                Call::Spawn(s(&["xdg-open", &f])),
                Call::Output(s(&["xdg-mime", "query", "filetype", &f]), XDG_MIME_TIMEOUT),
                Call::Output(s(&["xdg-mime", "query", "default", "text/plain"]), XDG_MIME_TIMEOUT),
            ]
        );
        // line 0 is no line (`if line:`), and a Sublime Text handler is raised
        let out = with_runtime(&d);
        *out.outputs.borrow_mut() = vec![Some("text/plain\n".into()), Some(" sublime_text.desktop\n".into())];
        open_it(&out, &target(&f, Some(0))).ok();
        let calls = out.calls();
        assert_eq!(calls[0], Call::Spawn(s(&["xdg-open", &f])));
        assert_eq!(calls[3], Call::Kwin);
        assert_eq!(calls.len(), 7);
        // the first query failing ends the lookup
        let out = with_runtime(&d);
        open_it(&out, &target("https://example.org", None)).ok();
        assert_eq!(
            out.calls(),
            [
                Call::Spawn(s(&["xdg-open", "https://example.org"])),
                Call::Output(s(&["xdg-mime", "query", "filetype", "https://example.org"]), XDG_MIME_TIMEOUT),
            ]
        );
    }

    #[test]
    fn a_kwin_error_stops_the_sequence() {
        let d = Temp::new("act-kwin");
        let f = d.file("m.rs");
        let out = Recorder { fail: vec!["loadScript"], ..with_runtime(&d) };
        *out.outputs.borrow_mut() = vec![Some("text/plain\n".into()), Some("sublime_text.desktop\n".into())];
        assert!(open_it(&out, &target(&f, Some(1))).is_ok());
        let calls = out.calls();
        assert!(matches!(calls.last(), Some(Call::Load(..))), "{calls:?}");
        let out = Recorder { fail: vec!["bus"], ..with_runtime(&d) };
        assert_eq!(bring_up(&out, "Sublime_text").ok(), Some(Err("no bus".to_string())));
        assert_eq!(out.calls(), [Call::Kwin]);
        let out = Recorder { fail: vec!["unloadScript"], ..with_runtime(&d) };
        assert_eq!(bring_up(&out, "Sublime_text").ok(), Some(Err("unloadScript failed".to_string())));
        assert_eq!(out.calls(), [Call::Kwin, Call::Unload(SCRIPT_NAME.into())]);
        assert_eq!(std::fs::read_dir(&d.0).map(|r| r.count()).ok(), Some(1), "only m.rs is left");
    }

    #[test]
    fn a_script_file_that_cannot_be_written_is_an_error() {
        let out = Recorder { env: HashMap::from([("XDG_RUNTIME_DIR".to_string(), "/nonexistent/open-path".to_string())]), ..Recorder::default() };
        assert!(bring_up(&out, "Sublime_text").is_err());
        assert_eq!(out.calls(), [Call::Kwin]);
    }

    #[test]
    fn reveal_shows_folders_and_items() {
        let d = Temp::new("act-reveal");
        let f = d.file("x.txt");
        let out = Recorder::default();
        reveal(&out, &f);
        reveal(&out, &d.s());
        assert_eq!(
            out.calls(),
            [
                Call::FileManager("ShowItems".into(), vec![format!("file://{f}")], String::new()),
                Call::FileManager("ShowFolders".into(), vec![format!("file://{}", d.s())], String::new()),
            ]
        );
    }

    #[test]
    fn complain_says_nothing_to_open() {
        let long = "x".repeat(59) + "яя";
        assert_eq!(complaint("  plain words \n"), "Nothing to open: plain words");
        assert_eq!(complaint(" \t"), "Nothing to open: (no text selected)");
        assert_eq!(complaint(&long), format!("Nothing to open: {}я…", "x".repeat(59)));
        assert_eq!(complaint(&"y".repeat(60)), format!("Nothing to open: {}", "y".repeat(60)));
    }

    #[test]
    fn uris_are_quoted_like_urllib() {
        assert_eq!(file_uri("/a b/c~d_e.f-g/ä%#?"), "file:///a%20b/c~d_e.f-g/%C3%A4%25%23%3F");
        assert_eq!(file_uri("/a/./b/../c"), "file:///a/c");
    }

    #[test]
    fn json_strings_are_pythons() {
        assert_eq!(json_string("sublime_text"), "\"sublime_text\"");
        assert_eq!(json_string("a\"\\\n\u{1}é😀"), "\"a\\\"\\\\\\n\\u0001\\u00e9\\ud83d\\ude00\"");
    }
}
