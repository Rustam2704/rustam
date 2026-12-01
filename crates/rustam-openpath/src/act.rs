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

/// An editor rustam knows how to start at a line.
pub struct Editor {
    /// The desktop entries of the editor (what `xdg-mime query default` answers).
    pub desktop: &'static [&'static str],
    /// The programs that start it; the first one found on the PATH is used.
    pub programs: &'static [&'static str],
    /// The program's arguments; `{path}` and `{line}` inside a word are replaced.
    pub args: &'static [&'static str],
    /// The window class raised after the hand-off, if the editor has a window worth raising.
    pub class: Option<&'static str>,
}

/// The known editors, in the order the first one found on the PATH is chosen. Editors that run in a terminal (Helix, Vim,
/// Neovim, nano) are left out on purpose: starting one needs a terminal.
pub const EDITORS: &[Editor] = &[
    Editor { desktop: &["sublime_text.desktop"], programs: &["subl"], args: &["{path}:{line}"], class: Some("Sublime_text") },
    Editor {
        desktop: &["code.desktop", "code-oss.desktop", "visual-studio-code.desktop", "codium.desktop", "vscodium.desktop", "cursor.desktop"],
        programs: &["code", "code-oss", "codium", "cursor"],
        args: &["-g", "{path}:{line}"],
        class: None,
    },
    Editor { desktop: &["org.kde.kate.desktop"], programs: &["kate"], args: &["-l", "{line}", "{path}"], class: None },
    Editor { desktop: &["dev.zed.Zed.desktop", "zed.desktop"], programs: &["zed", "zeditor"], args: &["{path}:{line}"], class: None },
    Editor { desktop: &["org.gnome.gedit.desktop"], programs: &["gedit"], args: &["+{line}", "{path}"], class: None },
    Editor { desktop: &["org.gnome.TextEditor.desktop"], programs: &["gnome-text-editor"], args: &["+{line}", "{path}"], class: None },
    Editor {
        desktop: &[
            "jetbrains-idea.desktop",
            "jetbrains-idea-ce.desktop",
            "jetbrains-pycharm.desktop",
            "jetbrains-pycharm-ce.desktop",
            "jetbrains-clion.desktop",
            "jetbrains-rustrover.desktop",
            "jetbrains-goland.desktop",
            "jetbrains-webstorm.desktop",
        ],
        programs: &["idea", "pycharm", "clion", "rustrover", "goland", "webstorm"],
        args: &["--line", "{line}", "{path}"],
        class: None,
    },
];

/// `word` with `{path}` and `{line}` replaced.
fn fill(word: &str, path: &str, line: u32) -> String {
    word.replace("{path}", path).replace("{line}", &line.to_string())
}

/// The command of a template such as `kate -l {line} {path}`: its words are split on blanks, then filled one by one, so a
/// path with blanks stays one argument. `None` for a template of nothing but blanks.
fn template_argv(template: &str, path: &str, line: u32) -> Option<Vec<String>> {
    let argv: Vec<String> = template.split_whitespace().map(|word| fill(word, path, line)).collect();
    if argv.is_empty() { None } else { Some(argv) }
}

/// Whether `program` is an executable file in one of the directories of the PATH.
fn on_path(out: &dyn Outside, program: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Some(path) = out.env("PATH") else { return false };
    path.split(':').filter(|dir| !dir.is_empty()).any(|dir| {
        std::fs::metadata(Path::new(dir).join(program)).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    })
}

impl Editor {
    /// The command that opens `path` at `line` with the first of the editor's programs that is on the PATH.
    fn command(&self, out: &dyn Outside, path: &str, line: u32) -> Option<Vec<String>> {
        let program = self.programs.iter().find(|program| on_path(out, program))?;
        Some(std::iter::once((*program).to_string()).chain(self.args.iter().map(|word| fill(word, path, line))).collect())
    }
}

/// `open_it(path, line)` (181-192): a folder to the file manager. A file with a line goes to an editor that can open it at
/// that line: the program of the `open_at_line` template of the settings; else the desktop's default program for the
/// file's type, when it is one of [`EDITORS`] and one of its programs is on the PATH; else the first of [`EDITORS`] found
/// on the PATH. Anything else (no editor, no line) goes to `xdg-open`, which cannot carry a line. Then the window of the
/// program started is raised, if it is one we know.
pub fn open_it(out: &dyn Outside, t: &Target, open_at_line: Option<&str>) -> io::Result<()> {
    if Path::new(&t.path).is_dir() {
        file_manager(out, "ShowFolders", &t.path);
        return Ok(());
    }
    let Some(line) = t.line.filter(|&n| n != 0) else {
        return xdg_open(out, &t.path, || default_entry(out, &t.path));
    };
    if let Some(argv) = open_at_line.and_then(|template| template_argv(template, &t.path, line)) {
        out.spawn(&argv)?;
        let class = EDITORS.iter().find(|editor| editor.programs.contains(&program_name(&argv[0]))).and_then(|editor| editor.class);
        return class.map_or(Ok(()), |class| raise(out, class));
    }
    let entry = default_entry(out, &t.path);
    let chosen = entry
        .as_deref()
        .and_then(|entry| EDITORS.iter().filter(|editor| editor.desktop.contains(&entry)).find_map(|editor| editor.command(out, &t.path, line).map(|argv| (editor, argv))))
        .or_else(|| EDITORS.iter().find_map(|editor| editor.command(out, &t.path, line).map(|argv| (editor, argv))));
    match chosen {
        Some((editor, argv)) => {
            out.spawn(&argv)?;
            editor.class.map_or(Ok(()), |class| raise(out, class))
        }
        None => xdg_open(out, &t.path, move || entry),
    }
}

/// The file name of a program given as a path.
fn program_name(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

/// The hand-off to the desktop's choice: `xdg-open`, then the window of its handler is raised if it is one we know. `entry`
/// is asked after the start, for the handler's desktop entry.
fn xdg_open(out: &dyn Outside, path: &str, entry: impl FnOnce() -> Option<String>) -> io::Result<()> {
    out.spawn(&argv(&["xdg-open", path]))?;
    match entry().as_deref().and_then(window_class) {
        Some(class) => raise(out, class),
        None => Ok(()),
    }
}

/// Raise the window of `class`; a script that fails is told on stderr, a script file that cannot be written is the error.
fn raise(out: &dyn Outside, class: &str) -> io::Result<()> {
    if let Err(message) = bring_up(out, class)? {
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

/// The desktop entry of the default app for this file (the two `xdg-mime` queries of `handler_class`, 123-132).
fn default_entry(out: &dyn Outside, path: &str) -> Option<String> {
    let mime = out.output(&argv(&["xdg-mime", "query", "filetype", path]), XDG_MIME_TIMEOUT)?;
    let entry = out.output(&argv(&["xdg-mime", "query", "default", mime.trim_matches(py_isspace)]), XDG_MIME_TIMEOUT)?;
    Some(entry.trim_matches(py_isspace).to_string())
}

/// `handler_class(path)` (123-132): the window class of the app of this desktop entry, if it is one we know.
fn window_class(entry: &str) -> Option<&'static str> {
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

    /// A folder `bin` in `dir` with an executable stub for each of `names`; the recorder's PATH is that folder only.
    fn with_path(dir: &Temp, names: &[&str]) -> Recorder {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.dir("bin");
        for name in names {
            let stub = Path::new(&bin).join(name);
            std::fs::write(&stub, b"#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut out = with_runtime(dir);
        out.env.insert("PATH".to_string(), bin);
        out
    }

    fn spawns(out: &Recorder) -> Vec<Vec<String>> {
        out.calls().into_iter().filter_map(|c| if let Call::Spawn(argv) = c { Some(argv) } else { None }).collect()
    }

    #[test]
    fn the_template_of_the_settings_wins_over_a_known_default_and_the_editors_on_the_path() {
        let d = Temp::new("act-template");
        let f = d.file("my dir/m.rs");
        let out = with_path(&d, &["subl", "kate"]);
        *out.outputs.borrow_mut() = vec![Some("text/plain\n".into()), Some("org.kde.kate.desktop\n".into())];
        open_it(&out, &target(&f, Some(42)), Some("  myedit --at {line}  {path}:{line} ")).unwrap();
        assert_eq!(spawns(&out), [s(&["myedit", "--at", "42", &format!("{f}:42")])], "the path with a blank is one argument");
        assert_eq!(out.calls().len(), 1, "nothing else was asked or run");
        // a template of blanks is not set
        let out = with_path(&d, &["subl"]);
        open_it(&out, &target(&f, Some(7)), Some("   ")).unwrap();
        assert_eq!(spawns(&out), [s(&["subl", &format!("{f}:7")])]);
        // a template of a known program raises its window
        let out = with_path(&d, &[]);
        open_it(&out, &target(&f, Some(7)), Some("/opt/bin/subl {path}:{line}")).unwrap();
        assert_eq!(spawns(&out), [s(&["/opt/bin/subl", &format!("{f}:7")])]);
        assert!(out.calls().contains(&Call::Kwin));
    }

    #[test]
    fn the_default_program_of_the_file_type_is_used_when_it_is_a_known_editor() {
        let d = Temp::new("act-default");
        let f = d.file("m.rs");
        let out = with_path(&d, &["subl", "kate"]);
        *out.outputs.borrow_mut() = vec![Some("text/rust\n".into()), Some("org.kde.kate.desktop\n".into())];
        open_it(&out, &target(&f, Some(42)), None).unwrap();
        assert_eq!(
            out.calls(),
            [
                Call::Output(s(&["xdg-mime", "query", "filetype", &f]), XDG_MIME_TIMEOUT),
                Call::Output(s(&["xdg-mime", "query", "default", "text/rust"]), XDG_MIME_TIMEOUT),
                Call::Spawn(s(&["kate", "-l", "42", &f])),
            ],
            "the default wins over subl, which comes first in the table; the type is asked once"
        );
    }

    #[test]
    fn a_known_default_whose_program_is_missing_goes_on_to_the_first_editor_found() {
        let d = Temp::new("act-default-missing");
        let f = d.file("m.rs");
        let out = with_path(&d, &["codium"]);
        *out.outputs.borrow_mut() = vec![Some("text/rust\n".into()), Some("org.kde.kate.desktop\n".into())];
        open_it(&out, &target(&f, Some(5)), None).unwrap();
        assert_eq!(spawns(&out), [s(&["codium", "-g", &format!("{f}:5")])]);
    }

    #[test]
    fn a_terminal_editor_as_the_default_goes_on_to_the_first_editor_found() {
        let d = Temp::new("act-default-nvim");
        let f = d.file("m.rs");
        let out = with_path(&d, &["gedit", "kate"]);
        *out.outputs.borrow_mut() = vec![Some("text/rust\n".into()), Some("nvim.desktop\n".into())];
        open_it(&out, &target(&f, Some(9)), None).unwrap();
        assert_eq!(spawns(&out), [s(&["kate", "-l", "9", &f])], "kate is before gedit in the table");
    }

    #[test]
    fn the_first_editor_on_the_path_is_sublime_whose_window_is_raised() {
        let d = Temp::new("act-first");
        let f = d.file("m.rs");
        let out = with_path(&d, &["code", "subl"]);
        open_it(&out, &target(&f, Some(42)), None).unwrap();
        let calls = out.calls();
        assert_eq!(calls[0], Call::Output(s(&["xdg-mime", "query", "filetype", &f]), XDG_MIME_TIMEOUT));
        assert_eq!(calls[1], Call::Spawn(s(&["subl", &format!("{f}:42")])));
        assert_eq!(calls[2], Call::Kwin);
        assert_eq!(calls[3], Call::Unload(SCRIPT_NAME.into()));
        let Call::Load(_, _, text) = &calls[4] else { panic!("{calls:?}") };
        assert_eq!(text, &raise_script("Sublime_text"));
        assert_eq!(calls[5], Call::Run(7));
        assert_eq!(calls.len(), 6);
        // an editor without a window class is not raised
        let d = Temp::new("act-first-code");
        let out = with_path(&d, &["code"]);
        open_it(&out, &target(&f, Some(3)), None).unwrap();
        assert_eq!(spawns(&out), [s(&["code", "-g", &format!("{f}:3")])]);
        assert!(!out.calls().contains(&Call::Kwin));
    }

    #[test]
    fn a_stub_that_is_not_executable_is_not_on_the_path() {
        let d = Temp::new("act-not-exec");
        let f = d.file("m.rs");
        let out = with_path(&d, &[]);
        std::fs::write(Path::new(&d.s()).join("bin/subl"), b"x").unwrap();
        open_it(&out, &target(&f, Some(3)), None).unwrap();
        assert_eq!(spawns(&out), [s(&["xdg-open", &f])]);
    }

    #[test]
    fn no_setting_and_no_editor_on_the_path_goes_to_xdg_open_without_the_line() {
        let d = Temp::new("act-line");
        let f = d.file("m.rs");
        let out = with_runtime(&d);
        *out.outputs.borrow_mut() = vec![Some("text/plain\n".into()), Some("sublime_text.desktop\n".into())];
        open_it(&out, &target(&f, Some(42)), None).unwrap();
        let calls = out.calls();
        assert_eq!(calls[2], Call::Spawn(s(&["xdg-open", &f])), "no editor: xdg-open, which takes no line");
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
        // an empty PATH finds nothing either
        let mut out = Recorder::default();
        out.env.insert("PATH".to_string(), String::new());
        open_it(&out, &target(&f, Some(42)), None).unwrap();
        assert_eq!(spawns(&out), [s(&["xdg-open", &f])]);
    }

    #[test]
    fn a_file_without_a_line_goes_to_xdg_open_even_with_an_editor_on_the_path() {
        let d = Temp::new("act-no-line");
        let f = d.file("m.rs");
        for line in [None, Some(0)] {
            let out = with_path(&d, &["subl"]);
            open_it(&out, &target(&f, line), Some("subl {path}:{line}")).unwrap();
            assert_eq!(spawns(&out), [s(&["xdg-open", &f])], "line {line:?} is no line");
        }
    }

    #[test]
    fn a_folder_opens_in_the_file_manager() {
        let d = Temp::new("act-folder");
        let sub = d.dir("a b");
        let out = with_path(&d, &["subl"]);
        open_it(&out, &target(&sub, Some(3)), Some("subl {path}:{line}")).ok();
        assert_eq!(out.calls(), [Call::FileManager("ShowFolders".into(), vec![format!("file://{}/a%20b", d.s())], String::new())]);
    }

    #[test]
    fn a_file_without_a_line_goes_to_xdg_open_and_its_handler_is_asked() {
        let d = Temp::new("act-xdg");
        let f = d.file("n.txt");
        let out = with_runtime(&d);
        *out.outputs.borrow_mut() = vec![Some("text/plain\n".into()), Some("org.kde.kate.desktop\n".into())];
        open_it(&out, &target(&f, None), None).ok();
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
        open_it(&out, &target(&f, Some(0)), None).ok();
        let calls = out.calls();
        assert_eq!(calls[0], Call::Spawn(s(&["xdg-open", &f])));
        assert_eq!(calls[3], Call::Kwin);
        assert_eq!(calls.len(), 7);
        // the first query failing ends the lookup
        let out = with_runtime(&d);
        open_it(&out, &target("https://example.org", None), None).ok();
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
        assert!(open_it(&out, &target(&f, Some(1)), None).is_ok());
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
