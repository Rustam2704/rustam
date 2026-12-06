//! The rustam window state file: what only the window itself owns.
//!
//! The owner of the file is the one [`Store`] that holds the exclusive lock `<name>.lock` for its whole life (the
//! kernel drops the lock when the process ends). A second `Store` on the same path may read the file but never
//! writes, renames or sets it aside: its writes fail with `PermissionDenied`.
//!
//! The owner writes only on change, the whole file, through a temporary
//! file and a rename: at once (`update`) or when the owner's write deadline comes (`change`, then `flush`). A file that does not parse (including a `version` newer than the known one)
//! or cannot be read (no permission, a directory in its place) is not silently overwritten but moved to
//! `<name>.bad-<unix-seconds>`; if it cannot be moved aside, the file is not written at all in this run.
//! Column widths in memory and in the file are only finite numbers: a non-finite width becomes the default of that field.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// The known version of the file format.
pub const VERSION: u32 = 1;

/// The default width of the projects column.
const PROJECT_WIDTH: f32 = 234.0;
/// The default width of the sessions column.
const SESSION_WIDTH: f32 = 173.0;

/// A width from the file: a number; `null` (how `serde_json` writes NaN and infinity) or a non-finite value gives `default`.
fn finite_or(default: f32, width: Option<f32>) -> f32 {
    width.filter(|w| w.is_finite()).unwrap_or(default)
}

fn project_width<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f32, D::Error> {
    Ok(finite_or(PROJECT_WIDTH, Option::deserialize(d)?))
}

fn session_width<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f32, D::Error> {
    Ok(finite_or(SESSION_WIDTH, Option::deserialize(d)?))
}

/// The window state; every field has a default value when read.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct WindowState {
    pub version: u32,
    #[serde(deserialize_with = "project_width")]
    pub project_width: f32,
    #[serde(deserialize_with = "session_width")]
    pub session_width: f32,
    pub collapsed: [bool; 4],
    /// The projects column is folded into a rail (`project_width` is its full width, which it returns to).
    pub project_folded: bool,
    /// The same for the sessions column.
    pub session_folded: bool,
    /// The projects panel is hidden entirely (F9).
    pub projects_hidden: bool,
    pub selected_project: Option<PathBuf>,
    /// Tabs in the order they appeared.
    pub tabs: Vec<Tab>,
    /// Project → the identifier of the selected rustam session.
    pub selected_tab: BTreeMap<PathBuf, String>,
    /// The window size in logical points `[width, height]`, as the owner left it; none means the default size.
    pub window_size: Option<[u32; 2]>,
    /// The work area showed the project overview page rather than a tab (`selected_tab` is kept meanwhile).
    pub overview_active: bool,
    /// The full width of the questions panel right of the terminal, logical points, once the owner has dragged it; none
    /// means the default. Written only when set, so a window that does not know the field reads the file as before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask_width: Option<f32>,
    /// The kinds of messages the chat panel shows (`you`, `claude`, `thinking`, `tools`, `output`, `other`), one choice
    /// for every session; none means the default (`you`, `claude`). Written only once chosen, as `ask_width`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_kinds: Option<Vec<String>>,
    /// The height of the draft panel over the bottom of the window, logical points, once the owner has dragged its edge;
    /// none means the default. Written only when set (a window that does not know the field reads the file as before).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft_height: Option<f32>,
    /// The draft the owner writes for each session (by its id) in the draft panel; a session with an empty draft has no
    /// entry. A draft goes with its tab (`remove_tab`). Written only when there is one.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub drafts: BTreeMap<String, String>,
    /// Session → the ids of its question sets the owner closed the right panel for. Written only when there is one (a
    /// window that does not know the field reads the file as before and a file without it reads as no panel closed).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub ask_closed: BTreeMap<String, Vec<String>>,
    /// The id of the folder of projects whose tab the project column shows (`Registry::folders`); none: "All". Written
    /// only when one is chosen (a window that does not know the field reads the file as before).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_folder: Option<u64>,
}

impl WindowState {
    /// A tab appeared (or changed: the same `session` replaces the entry in place, keeping its position). A new
    /// tab goes last: its position is 1 more than the largest.
    pub fn put_tab(&mut self, mut tab: Tab) {
        match self.tabs.iter_mut().find(|t| t.session == tab.session) {
            Some(slot) => *slot = tab,
            None => {
                tab.position = self.tabs.iter().map(|t| t.position + 1).max().unwrap_or(0);
                self.tabs.push(tab);
            }
        }
    }
    /// A tab went away: from the list and from the selection of the projects where it was selected.
    pub fn remove_tab(&mut self, session: &str) {
        self.tabs.retain(|t| t.session != session);
        self.selected_tab.retain(|_, s| s != session);
        self.drafts.remove(session);
    }
    /// The draft of `session` is `text` now; an empty one is no entry.
    pub fn set_draft(&mut self, session: &str, text: &str) {
        if text.is_empty() { self.drafts.remove(session); } else { self.drafts.insert(session.to_owned(), text.to_owned()); }
    }
    /// The session `to` continues `from` (a resumed tab in its place): the draft of `from` is the draft of `to` now.
    pub fn carry_draft(&mut self, from: &str, to: &str) {
        if let Some(text) = self.drafts.remove(from) { self.drafts.insert(to.to_owned(), text); }
    }
    /// Tabs by position (tabs from an old file have no position: all are 0, and the file order stays).
    pub fn tabs_in_order(&self) -> Vec<&Tab> {
        let mut tabs: Vec<&Tab> = self.tabs.iter().collect();
        tabs.sort_by_key(|t| t.position);
        tabs
    }
    /// Non-finite widths go back to the default of their field (nothing else is touched).
    fn keep_finite(&mut self) {
        self.project_width = finite_or(PROJECT_WIDTH, Some(self.project_width));
        self.session_width = finite_or(SESSION_WIDTH, Some(self.session_width));
    }
}

impl Default for WindowState {
    fn default() -> Self {
        WindowState {
            version: VERSION,
            project_width: PROJECT_WIDTH,
            session_width: SESSION_WIDTH,
            collapsed: [false, false, false, true],
            project_folded: false,
            session_folded: false,
            projects_hidden: false,
            selected_project: None,
            tabs: Vec::new(),
            selected_tab: BTreeMap::new(),
            window_size: None,
            overview_active: false,
            ask_width: None,
            chat_kinds: None,
            draft_height: None,
            drafts: BTreeMap::new(),
            ask_closed: BTreeMap::new(),
            selected_folder: None,
        }
    }
}

/// How a tab was opened (the old hub's words: `new`, `resume`, `fork`, `attach`, `reader`).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum TabKind {
    /// A new launch (and a tab from an old file, where there was no kind yet).
    #[default]
    New,
    /// A continuation of a saved conversation.
    Resume,
    /// A branch of a saved conversation (`--fork-session`).
    Fork,
    /// A background job opened in the terminal (`claude attach`).
    Attach,
    /// A conversation opened only for reading: the tab has no process.
    Reader,
}

/// One tab: a rustam session opened in a project.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Tab {
    pub session: String,
    pub project: PathBuf,
    pub launch_name: String,
    pub program: String,
    pub claude_session_id: Option<String>,
    pub kind: TabKind,
    /// The position in the tab order: smaller is higher. A new tab gets the one after the largest; reordering
    /// changes only these numbers.
    pub position: u32,
}

/// The `session` of the reader tab of a conversation (one reader per conversation).
pub fn reader_session(conversation: &str) -> String {
    format!("reader-{conversation}")
}

/// `$XDG_STATE_HOME/rustam/window.json` (without the variable, `~/.local/state`); with an instance name,
/// `…/rustam/window-<name>.json`. The name is `[A-Za-z0-9_]+`, otherwise an error.
pub fn state_path(
    instance: Option<&str>,
    env: &impl Fn(&str) -> Option<OsString>,
) -> Result<PathBuf, String> {
    let file = match instance {
        None => "window.json".to_string(),
        Some(name) => {
            let valid = !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !valid {
                return Err(format!(
                    "invalid instance name {name:?}: only the letters A-Z a-z, digits and \"_\" are allowed"
                ));
            }
            format!("window-{name}.json")
        }
    };
    let base = match env("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => {
            let home = env("HOME")
                .filter(|v| !v.is_empty())
                .ok_or_else(|| "neither XDG_STATE_HOME nor HOME is set".to_string())?;
            PathBuf::from(home).join(".local/state")
        }
    };
    Ok(base.join("rustam").join(file))
}

/// The bytes of the file. An error (a non-UTF-8 path as a map key) is a write error, not an empty file.
fn serialize(state: &WindowState) -> io::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(state)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("the state cannot be written as JSON: {e}")))?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn parse(bytes: &[u8]) -> Result<WindowState, String> {
    let state: WindowState = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    if state.version > VERSION {
        return Err(format!(
            "the file's version {} is newer than the known version {VERSION}",
            state.version
        ));
    }
    Ok(state)
}

/// A temporary file of the state with `bytes`: created with mode 0600 and given it once more explicitly (`fchmod`,
/// independent of the umask and of a leftover from a past run with the same pid), then `fsync`ed.
fn write_private(tmp: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(tmp)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path
        .file_name()
        .map(OsString::from)
        .unwrap_or_else(|| OsString::from("window.json"));
    name.push(suffix);
    path.with_file_name(name)
}

/// Takes the exclusive lock on `<path>.lock` without waiting. `Ok(Some(file))`: taken (held while the file is
/// open); `Ok(None)`: another process holds it; `Err`: the folder or the lock file cannot be made or locked.
fn take_lock(path: &Path) -> io::Result<Option<fs::File>> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir)?;
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(sibling(path, ".lock"))?;
    loop {
        // SAFETY: `flock` on a descriptor that `file` owns and keeps open for the whole call.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(Some(file));
        }
        let e = io::Error::last_os_error();
        match e.kind() {
            io::ErrorKind::Interrupted => continue,
            io::ErrorKind::WouldBlock => return Ok(None),
            _ => return Err(e),
        }
    }
}

/// Who owns the state file, as this `Store` last learned it.
enum Owner {
    /// This `Store`: the open lock file (the lock lives as long as the file is open).
    Held(#[expect(dead_code, reason = "held, never read: closing it is what releases the lock")] fs::File),
    /// Another `Store` held the lock when this one last asked. Asked again at each write: the window that starts
    /// while the previous one is still closing becomes the owner once that one is gone.
    Other,
    /// The lock could not be set up (a read-only folder): there is nobody to ask, the writes report their own errors.
    Unlocked,
}

/// The state file's owner is the one `Store` that holds the exclusive lock `<name>.lock`. A `Store` that does not
/// hold it reads the file but never writes, renames or sets it aside.
pub struct Store {
    path: PathBuf,
    owner: Owner,
    state: WindowState,
    /// The bytes of the last write (or of the read or default state).
    last: Vec<u8>,
    /// A file that did not parse or could not be read and could not be moved aside: it stays in its place, and
    /// writing is forbidden in this run (the text says why), so that defaults do not overwrite it.
    refused: Option<String>,
}

impl Store {
    /// Reads the file. No file gives the default state. A file that does not parse or cannot be read is
    /// renamed to `<name>.bad-<unix-seconds>` (nothing is deleted), the state is the default, and the error
    /// text is returned as the second value so that the window shows it to the owner. If the rename fails, the
    /// file stays in place, and this `Store` does not write it.
    ///
    /// The lock `<name>.lock` is taken first, then the file is read. If another process holds the lock, this
    /// `Store` only reads (a file that does not parse is not set aside: it is the owner's), returns no message,
    /// and refuses a write with `PermissionDenied` for as long as the other one holds it (`own`). If the lock
    /// cannot be set up at all (a read-only folder), it behaves as if there were no lock.
    pub fn open(path: PathBuf) -> (Store, Option<String>) {
        let mut owner = Some(match take_lock(&path) {
            Ok(Some(file)) => Owner::Held(file),
            Ok(None) => Owner::Other,
            Err(_) => Owner::Unlocked,
        });
        let busy = matches!(owner, Some(Owner::Other));
        let mut make = |state: WindowState, refused: Option<String>| {
            // It would not be written anyway, since `last` is empty: `pending` honestly says the file does not match memory.
            let last = serialize(&state).unwrap_or_default();
            Store { path: path.clone(), owner: owner.take().unwrap_or(Owner::Unlocked), state, last, refused }
        };
        let why = match fs::read(&path) {
            Ok(bytes) => match parse(&bytes) {
                Ok(state) => return (make(state, None), None),
                Err(why) => format!("could not be parsed ({why})"),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => return (make(WindowState::default(), None), None),
            Err(e) => format!("could not be read ({e})"),
        };
        if busy {
            // The file is the other window's to set aside. It is never written from here, also after that window
            // is gone: the defaults in memory are not what the file held.
            let kept = format!("the state file {} {why} while another rustam window owned it; it is not overwritten in this run", path.display());
            return (make(WindowState::default(), Some(kept)), None);
        }
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let bad = sibling(&path, &format!(".bad-{secs}"));
        match fs::rename(&path, &bad) {
            Ok(()) => {
                let msg = format!("the state file {} {why}; it was kept as {}", path.display(), bad.display());
                (make(WindowState::default(), None), Some(msg))
            }
            Err(e) => {
                let msg = format!(
                    "the state file {} {why}; could not rename it to {}: {e}; it is not overwritten in this run",
                    path.display(),
                    bad.display()
                );
                (make(WindowState::default(), Some(msg.clone())), Some(msg))
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn state(&self) -> &WindowState {
        &self.state
    }

    /// Changes the state and writes the file only if the serialized bytes differ from the last
    /// write. Returns whether there was a write. The write: the directory is created, a temporary file next to it
    /// (`<name>.tmp-<pid>`), `fsync`, `rename` over the file. If the write fails, the change stays in
    /// memory, and the next `update` (or `flush`) repeats the write.
    pub fn update(&mut self, change: impl FnOnce(&mut WindowState)) -> io::Result<bool> {
        self.change(change);
        self.flush()
    }

    /// Changes the state only in memory (the write is `flush`, when its deadline comes). Returns whether the
    /// state changed by this call. A non-finite width becomes the default of its field right here: in memory,
    /// as in the file, only finite numbers.
    pub fn change(&mut self, change: impl FnOnce(&mut WindowState)) -> bool {
        let before = self.state.clone();
        change(&mut self.state);
        self.state.keep_finite();
        self.state != before
    }

    /// Memory has something the file does not.
    pub fn pending(&self) -> bool {
        serialize(&self.state).map_or(true, |bytes| bytes != self.last)
    }

    /// Writes the state if it differs from the last write. Returns whether there was a write.
    pub fn flush(&mut self) -> io::Result<bool> {
        let bytes = serialize(&self.state)?;
        if bytes == self.last {
            return Ok(false);
        }
        if let Some(why) = &self.refused {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, why.clone()));
        }
        self.own()?;
        self.write(&bytes)?;
        self.last = bytes;
        Ok(true)
    }

    /// The right to write, asked at the write itself. A `Store` that found the lock held asks again here: the
    /// previous window may have ended since (a window started while the old one was closing), and then this one is
    /// the owner from now on, with the state it shows. While another `Store` holds the lock: `PermissionDenied`.
    fn own(&mut self) -> io::Result<()> {
        if !matches!(self.owner, Owner::Other) {
            return Ok(());
        }
        match take_lock(&self.path) {
            Ok(Some(file)) => self.owner = Owner::Held(file),
            Ok(None) => {
                let why = format!("another rustam window owns the state file {}; this window does not write it", self.path.display());
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, why));
            }
            Err(_) => self.owner = Owner::Unlocked,
        }
        Ok(())
    }

    /// The temporary file is written by [`write_private`]; after `rename`, the directory is `fsync`ed so that the rename
    /// survives a power cut.
    fn write(&self, bytes: &[u8]) -> io::Result<()> {
        let dir = match self.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            Some(dir) => {
                fs::create_dir_all(dir)?;
                dir
            }
            None => Path::new("."),
        };
        let tmp = sibling(&self.path, &format!(".tmp-{}", std::process::id()));
        let result = (|| {
            write_private(&tmp, bytes)?;
            fs::rename(&tmp, &self.path)?;
            fs::File::open(dir)?.sync_all()
        })();
        if result.is_err() {
            // Our own temporary file with an exact name; a cleanup error is not disguised as the main one.
            let _ = fs::remove_file(&tmp);
        }
        result
    }

    /// [`WindowState::put_tab`] and an immediate write.
    pub fn put_tab(&mut self, tab: Tab) -> io::Result<bool> {
        self.update(|s| s.put_tab(tab))
    }

    /// [`WindowState::remove_tab`] and an immediate write.
    pub fn remove_tab(&mut self, session: &str) -> io::Result<bool> {
        self.update(|s| s.remove_tab(session))
    }
}

/// The reconciliation after the window starts: `live` holds the identifiers of live units. Returns the file's tabs
/// split into live and dead ones (dead ones stay in the file: they are shown as a card until
/// the owner closes them).
pub fn split_tabs<'a>(tabs: &'a [Tab], live: &BTreeSet<String>) -> (Vec<&'a Tab>, Vec<&'a Tab>) {
    tabs.iter().partition(|t| live.contains(&t.session))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    /// A test's temporary directory: removed with its contents when the test lets it go (also when the test fails).
    pub(super) fn dir(name: &str) -> rustam_testdir::TestDir {
        rustam_testdir::TestDir::new("state", name)
    }

    fn tab(session: &str, program: &str) -> Tab {
        Tab {
            session: session.into(),
            project: PathBuf::from("/p"),
            launch_name: "p-r1".into(),
            program: program.into(),
            claude_session_id: None,
            ..Tab::default()
        }
    }

    #[test]
    fn an_old_file_without_kind_place_and_size_reads_and_survives_a_round_trip() {
        let d = dir("old-form");
        let path = d.join("window.json");
        fs::write(
            &path,
            "{\"version\":1,\"tabs\":[{\"session\":\"a\",\"project\":\"/p\",\"launch_name\":\"p-r1\",\"program\":\"claude\",\"claude_session_id\":\"c-1\"},\
             {\"session\":\"b\",\"project\":\"/p\",\"launch_name\":\"p-r2\",\"program\":\"claude\",\"claude_session_id\":null}]}",
        )
        .unwrap();
        let (mut store, err) = Store::open(path.clone());
        assert!(err.is_none());
        let s = store.state();
        assert_eq!((s.window_size, s.overview_active), (None, false));
        assert_eq!(s.tabs.iter().map(|t| (t.session.as_str(), t.kind, t.position)).collect::<Vec<_>>(), [("a", TabKind::New, 0), ("b", TabKind::New, 0)]);
        assert_eq!(s.tabs_in_order().iter().map(|t| t.session.as_str()).collect::<Vec<_>>(), ["a", "b"], "without positions, the file order");
        assert!(store.change(|w| {
            w.window_size = Some([1200, 800]);
            w.overview_active = true;
            w.put_tab(Tab { session: "c".into(), kind: TabKind::Reader, ..Tab::default() });
            w.tabs[0].kind = TabKind::Resume;
        }));
        assert!(store.pending() && fs::read_to_string(&path).unwrap().contains("\"a\""), "in memory, the file is still old");
        assert!(store.flush().unwrap());
        assert!(!store.pending() && !store.flush().unwrap());
        let (again, err) = Store::open(path);
        assert!(err.is_none());
        assert_eq!(again.state(), store.state());
        assert_eq!(again.state().tabs[2].position, 1, "a new tab goes after the largest position");
        assert_eq!(again.state().tabs[2].kind, TabKind::Reader);
    }

    #[test]
    fn change_without_difference_is_not_pending_and_remove_tab_clears_its_choice() {
        let d = dir("change-mem");
        let path = d.join("window.json");
        let (mut store, _) = Store::open(path.clone());
        assert!(!store.change(|w| w.overview_active = false));
        assert!(!store.pending() && !path.exists());
        store.change(|w| {
            w.put_tab(tab("s1", "claude"));
            w.selected_tab.insert(PathBuf::from("/p"), "s1".into());
        });
        assert!(store.change(|w| w.remove_tab("s1")));
        assert!(store.state().tabs.is_empty() && store.state().selected_tab.is_empty());
        assert!(!store.pending(), "back to what was written: nothing to write");
    }

    #[test]
    fn missing_file_gives_defaults() {
        let d = dir("missing");
        let path = d.join("window.json");
        let (store, err) = Store::open(path.clone());
        assert!(err.is_none());
        assert_eq!(store.state(), &WindowState::default());
        assert!(!path.exists());
    }

    #[test]
    fn update_without_change_does_not_write() {
        let d = dir("nochange");
        let path = d.join("window.json");
        let (mut store, _) = Store::open(path.clone());
        assert!(store.update(|s| s.project_width = 300.0).unwrap());
        let before = fs::metadata(&path).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert!(!store.update(|s| s.project_width = 300.0).unwrap());
        let after = fs::metadata(&path).unwrap();
        assert_eq!(before.modified().unwrap(), after.modified().unwrap());
        assert_eq!(before.ino(), after.ino());
    }

    #[test]
    fn change_is_written_and_reopens_equal() {
        let d = dir("change");
        let path = d.join("sub").join("window.json");
        let (mut store, _) = Store::open(path.clone());
        let wrote = store
            .update(|s| {
                s.session_width = 200.5;
                s.collapsed[0] = true;
                s.selected_project = Some(PathBuf::from("/x"));
                s.selected_tab.insert(PathBuf::from("/x"), "s1".into());
            })
            .unwrap();
        assert!(wrote);
        assert!(path.exists());
        let leftovers = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .count();
        assert_eq!(leftovers, 0);
        let (again, err) = Store::open(path);
        assert!(err.is_none());
        assert_eq!(again.state(), store.state());
    }

    fn bad_file_case(name: &str, content: &str) {
        let d = dir(name);
        let path = d.join("window.json");
        fs::write(&path, content).unwrap();
        let (store, err) = Store::open(path.clone());
        assert!(!err.expect("there must be an error").is_empty());
        assert_eq!(store.state(), &WindowState::default());
        assert!(!path.exists());
        let bad: Vec<_> = fs::read_dir(&*d)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with("window.json.bad-"))
            .collect();
        assert_eq!(bad.len(), 1);
        assert_eq!(fs::read_to_string(bad[0].path()).unwrap(), content);
    }

    #[test]
    fn broken_file_goes_to_bad() {
        bad_file_case("broken", "{ not json");
    }

    #[test]
    fn newer_version_goes_to_bad() {
        bad_file_case("newer", "{\"version\": 2, \"project_width\": 10.0}");
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let d = dir("unknown");
        let path = d.join("window.json");
        fs::write(&path, "{\"version\":1,\"future\":[1,2],\"project_width\":111.0}").unwrap();
        let (store, err) = Store::open(path);
        assert!(err.is_none());
        assert_eq!(store.state().project_width, 111.0);
        assert_eq!(store.state().session_width, 173.0);
    }

    #[test]
    /// The launch names are counted by the project list now (`session_counter`); a window file of before, with its own
    /// `name_counters`, is read as it was: the field is passed over and nothing else of the file is lost.
    fn a_file_with_the_old_name_counters_is_read_as_before() {
        let d = dir("names");
        let path = d.join("window.json");
        fs::write(&path, r#"{"version":1,"project_width":250.0,"selected_project":"/w/p","name_counters":{"p":3},"overview_active":true}"#).unwrap();
        let (store, problem) = Store::open(path.clone());
        assert_eq!(problem, None, "the file is not taken for broken");
        let state = store.state();
        assert_eq!((state.project_width, state.selected_project.as_deref(), state.overview_active), (250.0, Some(Path::new("/w/p")), true));
        assert!(!fs::read_to_string(&path).unwrap().is_empty());
    }

    #[test]
    fn put_and_remove_tab() {
        let d = dir("tabs");
        let path = d.join("window.json");
        let (mut store, _) = Store::open(path);
        assert!(store.put_tab(tab("s1", "claude")).unwrap());
        assert!(!store.put_tab(tab("s1", "claude")).unwrap());
        assert!(store.put_tab(tab("s1", "codex")).unwrap());
        assert_eq!(store.state().tabs.len(), 1);
        assert_eq!(store.state().tabs[0].program, "codex");
        assert!(store.put_tab(tab("s2", "claude")).unwrap());
        assert!(store.remove_tab("s1").unwrap());
        assert!(!store.remove_tab("s1").unwrap());
        assert_eq!(store.state().tabs.len(), 1);
        assert_eq!(store.state().tabs[0].session, "s2");
    }

    #[test]
    fn split_tabs_by_live_set() {
        let tabs = vec![tab("a", "x"), tab("b", "x"), tab("c", "x")];
        let live: BTreeSet<String> = ["a".to_string(), "c".to_string()].into();
        let (alive, dead) = split_tabs(&tabs, &live);
        assert_eq!(alive.iter().map(|t| t.session.as_str()).collect::<Vec<_>>(), ["a", "c"]);
        assert_eq!(dead.iter().map(|t| t.session.as_str()).collect::<Vec<_>>(), ["b"]);
    }

    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn bad_names(d: &Path) -> Vec<PathBuf> {
        fs::read_dir(d)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with("window.json.bad-"))
            .map(|e| e.path())
            .collect()
    }

    #[test]
    fn a_non_finite_width_becomes_its_default_and_the_tabs_survive() {
        let d = dir("nan");
        let path = d.join("window.json");
        let (mut store, _) = Store::open(path.clone());
        store.put_tab(tab("s1", "claude")).unwrap();
        store
            .update(|w| {
                w.project_width = f32::NAN;
                w.session_width = f32::INFINITY;
            })
            .unwrap();
        assert_eq!((store.state().project_width, store.state().session_width), (234.0, 173.0), "in memory, the field defaults");
        assert!(!store.change(|w| w.project_width = f32::NAN), "NaN is not equal to itself: without the conversion every edit would be a \"change\"");
        let (again, err) = Store::open(path.clone());
        assert!(err.is_none(), "{err:?}");
        assert_eq!(again.state(), store.state());
        assert_eq!(again.state().tabs.len(), 1);
        // A file written by the previous version (NaN → `null`), and a width that does not fit in f32.
        fs::write(&path, "{\"version\":1,\"project_width\":null,\"session_width\":1e39,\"tabs\":[{\"session\":\"a\"}]}").unwrap();
        let (old, err) = Store::open(path);
        assert!(err.is_none(), "{err:?}");
        assert_eq!((old.state().project_width, old.state().session_width), (234.0, 173.0));
        assert_eq!(old.state().tabs.iter().map(|t| t.session.as_str()).collect::<Vec<_>>(), ["a"]);
        assert!(bad_names(&d).is_empty());
    }

    #[test]
    fn a_state_that_is_not_json_is_an_error_and_not_an_empty_file() {
        use std::os::unix::ffi::OsStrExt;
        let d = dir("not-json");
        let path = d.join("window.json");
        let (mut store, _) = Store::open(path.clone());
        store.put_tab(tab("s1", "claude")).unwrap();
        let key = PathBuf::from(std::ffi::OsStr::from_bytes(b"/p\xff"));
        assert!(store.update(|w| { w.selected_tab.insert(key, "s1".into()); }).is_err());
        assert!(store.pending());
        let (again, err) = Store::open(path);
        assert!(err.is_none(), "{err:?}");
        assert_eq!(again.state().tabs.len(), 1, "the previous file is intact");
    }

    #[test]
    fn an_unreadable_file_is_set_aside_and_not_overwritten() {
        let d = dir("unreadable");
        let path = d.join("window.json");
        let content = "{\"version\":1,\"tabs\":[{\"session\":\"keep\"}]}";
        fs::write(&path, content).unwrap();
        set_mode(&path, 0o000);
        if fs::read(&path).is_ok() {
            return; // running as root: permissions do not prevent reading, nothing to check
        }
        let (mut store, err) = Store::open(path.clone());
        let err = err.expect("there must be an error");
        assert!(err.contains("could not be read") && err.contains("it was kept as"), "{err}");
        assert_eq!(store.state(), &WindowState::default());
        assert!(store.update(|w| w.project_width = 300.0).unwrap());
        let bad = bad_names(&d);
        assert_eq!(bad.len(), 1);
        set_mode(&bad[0], 0o600);
        assert_eq!(fs::read_to_string(&bad[0]).unwrap(), content, "the owner's file is intact");
        assert_eq!(Store::open(path).0.state().project_width, 300.0);
    }

    #[test]
    fn a_directory_in_place_of_the_file_is_set_aside() {
        let d = dir("is-dir");
        let path = d.join("window.json");
        fs::create_dir(&path).unwrap();
        fs::write(path.join("inside"), "x").unwrap();
        let (mut store, err) = Store::open(path.clone());
        assert!(err.expect("there must be an error").contains("could not be read"));
        assert!(store.update(|w| w.project_width = 300.0).unwrap());
        let bad = bad_names(&d);
        assert_eq!(bad.len(), 1);
        assert_eq!(fs::read_to_string(bad[0].join("inside")).unwrap(), "x");
    }

    #[test]
    fn a_file_that_cannot_be_set_aside_is_not_written_in_this_run() {
        let d = dir("stuck");
        let sub = d.join("sub");
        fs::create_dir(&sub).unwrap();
        let path = sub.join("window.json");
        let content = "{\"version\":1,\"tabs\":[{\"session\":\"keep\"}]}";
        fs::write(&path, content).unwrap();
        set_mode(&path, 0o000);
        set_mode(&sub, 0o500);
        let readable = fs::read(&path).is_ok();
        let (mut store, err) = Store::open(path.clone());
        set_mode(&sub, 0o700);
        if readable {
            return; // running as root
        }
        assert!(err.expect("there must be an error").contains("not overwritten"));
        // The directory is open for writing again: the write would succeed if `Store` itself did not forbid it.
        let refused = store.update(|w| w.project_width = 300.0).unwrap_err();
        assert!(refused.to_string().contains("not overwritten"), "{refused}");
        assert!(!store.flush().is_ok_and(|w| w), "and at the next deadline too");
        set_mode(&path, 0o600);
        assert_eq!(fs::read_to_string(&path).unwrap(), content);
        assert!(bad_names(&sub).is_empty());
    }

    #[test]
    fn the_written_file_is_0600_even_over_a_stale_temporary_file() {
        let d = dir("mode");
        let path = d.join("window.json");
        let stale = sibling(&path, &format!(".tmp-{}", std::process::id()));
        fs::write(&stale, "old").unwrap();
        set_mode(&stale, 0o644);
        let (mut store, _) = Store::open(path.clone());
        assert!(store.update(|w| w.project_width = 300.0).unwrap());
        assert_eq!(mode(&path), 0o600);
        assert!(!stale.exists());
    }

    #[test]
    fn a_test_directory_is_removed_when_released() {
        let d = dir("released");
        fs::write(d.join("f"), "x").unwrap();
        let kept = d.to_path_buf();
        drop(d);
        assert!(!kept.exists());
    }

    #[test]
    fn a_second_store_on_the_same_file_reads_it_and_never_writes() {
        let d = dir("second");
        let path = d.join("window.json");
        let (mut first, _) = Store::open(path.clone());
        first.put_tab(tab("s1", "claude")).unwrap();
        let bytes = fs::read(&path).unwrap();
        let (mut second, msg) = Store::open(path.clone());
        assert_eq!(msg, None, "a second start prints nothing");
        assert_eq!(second.state().tabs.len(), 1);
        let err = second.update(|w| w.project_width = 300.0).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err}");
        assert_eq!(fs::read(&path).unwrap(), bytes, "the file is untouched");
        first.put_tab(tab("s2", "claude")).unwrap();
        let (third, _) = Store::open(path.clone());
        assert_eq!(third.state().tabs.len(), 2, "the file is the first one's");
        assert_eq!(&third.state().tabs, &first.state().tabs);
    }

    #[test]
    fn the_lock_goes_with_its_store() {
        let d = dir("lock-life");
        let path = d.join("window.json");
        let (mut first, _) = Store::open(path.clone());
        first.put_tab(tab("s1", "claude")).unwrap();
        drop(first);
        let (mut next, msg) = Store::open(path.clone());
        assert_eq!(msg, None);
        assert!(next.put_tab(tab("s2", "claude")).unwrap());
        assert_eq!(Store::open(path).0.state().tabs.len(), 2);
    }

    #[test]
    fn a_bad_file_is_not_set_aside_by_a_store_that_does_not_own_it() {
        let d = dir("not-owner-bad");
        let path = d.join("window.json");
        let (owner, _) = Store::open(path.clone());
        fs::write(&path, "{ garbage").unwrap();
        let (second, msg) = Store::open(path.clone());
        assert_eq!(msg, None);
        assert_eq!(second.state(), &WindowState::default());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{ garbage");
        assert!(bad_names(&d).is_empty());
        drop(owner);
        // also with the owner gone the defaults do not go over a file this store could not read
        let mut second = second;
        assert_eq!(second.update(|w| w.project_width = 300.0).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read_to_string(&path).unwrap(), "{ garbage");
    }

    /// A window started while the previous one was still closing: it found the lock held, and its first write after
    /// that one is gone makes it the owner, with the state it shows.
    #[test]
    fn a_store_that_found_the_lock_held_owns_the_file_once_the_holder_is_gone() {
        let d = dir("late-owner");
        let path = d.join("window.json");
        let (mut old, _) = Store::open(path.clone());
        old.put_tab(tab("s1", "claude")).unwrap();
        let (mut new, _) = Store::open(path.clone());
        assert_eq!(new.put_tab(tab("s2", "claude")).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        drop(old);
        assert!(new.flush().unwrap(), "the write that was refused is done now");
        let (mut third, _) = Store::open(path.clone());
        assert_eq!(third.state().tabs.len(), 2);
        let refused = third.update(|w| w.project_width = 300.0).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied, "the late owner holds the lock: {refused}");
    }

    /// The drafts and the draft panel's height: kept per session, read back, gone with the tab, carried to the session
    /// that resumes it; a file without them reads as before and a state without them writes neither key (an older window
    /// reads the file as it always did).
    #[test]
    fn drafts_are_kept_by_session_go_with_their_tab_and_are_written_only_when_there_are_some() {
        let d = dir("drafts");
        let path = d.join("window.json");
        let (mut store, _) = Store::open(path.clone());
        store.put_tab(tab("s1", "claude")).unwrap();
        store.flush().unwrap();
        let bare = fs::read_to_string(&path).unwrap();
        assert!(!bare.contains("drafts") && !bare.contains("draft_height"), "{bare}");
        store.update(|w| { w.set_draft("s1", "line one\nline two"); w.set_draft("s2", "other"); w.draft_height = Some(320.0); }).unwrap();
        drop(store);
        let (mut store, _) = Store::open(path.clone());
        assert_eq!(store.state().drafts.get("s1").map(String::as_str), Some("line one\nline two"));
        assert_eq!(store.state().draft_height, Some(320.0));
        store.update(|w| w.carry_draft("s2", "s3")).unwrap();
        assert_eq!((store.state().drafts.get("s2"), store.state().drafts.get("s3").map(String::as_str)), (None, Some("other")));
        store.update(|w| w.remove_tab("s1")).unwrap();
        assert!(!store.state().drafts.contains_key("s1"), "the draft went with its tab");
        store.update(|w| w.set_draft("s3", "")).unwrap();
        assert!(store.state().drafts.is_empty(), "an empty draft is no entry");
        // A file of an older window: no keys, the defaults.
        let old: WindowState = serde_json::from_str(r#"{"version":1,"project_width":200.0}"#).unwrap();
        assert!(old.drafts.is_empty() && old.draft_height.is_none());
    }

    /// The sets the owner closed the right panel for are kept in the file, written only when there is one; a file without
    /// the field reads as no panel closed.
    #[test]
    fn the_sets_the_panel_was_closed_for_are_kept_and_written_only_when_there_are_some() {
        let d = dir("ask-closed");
        let path = d.join("window.json");
        let (mut store, _) = Store::open(path.clone());
        store.put_tab(tab("s1", "claude")).unwrap();
        store.flush().unwrap();
        assert!(!fs::read_to_string(&path).unwrap().contains("ask_closed"));
        store.update(|w| { w.ask_closed.insert("s1".into(), vec!["set-1".into(), "set-2".into()]); }).unwrap();
        drop(store);
        let (store, _) = Store::open(path.clone());
        assert_eq!(store.state().ask_closed.get("s1").map(Vec::as_slice), Some(["set-1".to_owned(), "set-2".to_owned()].as_slice()));
        let old: WindowState = serde_json::from_str(r#"{"version":1,"project_width":200.0}"#).unwrap();
        assert!(old.ask_closed.is_empty());
    }

    /// The folder of projects the owner left chosen is kept in the file, written only once one is chosen; a file without
    /// the field reads as "All" (none chosen).
    #[test]
    fn the_chosen_folder_of_projects_is_kept_and_written_only_when_there_is_one() {
        let d = dir("selected-folder");
        let path = d.join("window.json");
        let (mut store, _) = Store::open(path.clone());
        store.put_tab(tab("s1", "claude")).unwrap();
        store.flush().unwrap();
        assert!(!fs::read_to_string(&path).unwrap().contains("selected_folder"));
        store.update(|w| w.selected_folder = Some(7)).unwrap();
        drop(store);
        let (store, _) = Store::open(path.clone());
        assert_eq!(store.state().selected_folder, Some(7));
        let old: WindowState = serde_json::from_str(r#"{"version":1,"project_width":200.0}"#).unwrap();
        assert_eq!(old.selected_folder, None);
    }

    #[test]
    fn two_instance_names_are_two_files_and_both_write() {
        let d = dir("instances");
        let base = d.to_path_buf();
        let env = |k: &str| (k == "XDG_STATE_HOME").then(|| base.clone().into_os_string());
        let named = state_path(Some("a"), &env).unwrap();
        let plain = state_path(None, &env).unwrap();
        assert_ne!(named, plain);
        let (mut a, _) = Store::open(named.clone());
        let (mut b, _) = Store::open(plain.clone());
        a.update(|w| w.project_width = 300.0).unwrap();
        b.update(|w| w.project_width = 400.0).unwrap();
        drop((a, b));
        assert_eq!(Store::open(named).0.state().project_width, 300.0);
        assert_eq!(Store::open(plain).0.state().project_width, 400.0);
    }

    #[test]
    fn state_path_cases() {
        let xdg = |k: &str| (k == "XDG_STATE_HOME").then(|| OsString::from("/s"));
        assert_eq!(state_path(None, &xdg).unwrap(), PathBuf::from("/s/rustam/window.json"));
        assert_eq!(
            state_path(Some("test_1"), &xdg).unwrap(),
            PathBuf::from("/s/rustam/window-test_1.json")
        );
        let home = |k: &str| (k == "HOME").then(|| OsString::from("/h"));
        assert_eq!(
            state_path(None, &home).unwrap(),
            PathBuf::from("/h/.local/state/rustam/window.json")
        );
        assert!(state_path(Some("a/b"), &xdg).is_err());
        assert!(state_path(Some("a-b"), &xdg).is_err());
        assert!(state_path(Some(""), &xdg).is_err());
    }
}
