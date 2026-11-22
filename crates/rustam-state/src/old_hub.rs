//! The old hub's (Demon Watcher's) `state.json` as a rustam [`WindowState`], and the one-time creation of the state
//! file from it without replacing a file that is already there.
//!
//! The old hub's tabs run their processes inside the old hub and do not move: every old tab with a conversation becomes
//! a reader tab of that conversation (as the window makes one with "Read transcript"), from which the owner can continue
//! it. A tab without a conversation has nothing to show and is skipped.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

use crate::{Tab, TabKind, WindowState, reader_session, serialize, sibling, write_private};

/// One tab of the old hub's `state.json` (its `SavedTab`): an entry that does not read as this is dropped, as the old
/// hub drops it, and the old `selected` index counts only the entries that read.
#[derive(Deserialize, Default)]
#[serde(default)]
struct SavedTab {
    /// Read only so that an entry reads or not exactly as in the old hub (a tab of any kind becomes a reader).
    #[serde(rename = "kind")]
    _kind: String,
    #[serde(rename = "bg_id")]
    _bg_id: Option<String>,
    cwd: PathBuf,
    session_id: Option<String>,
    title: String,
    position: i32,
}

/// The result of [`convert`].
#[derive(Debug, PartialEq)]
pub struct Converted {
    pub state: WindowState,
    /// Old tabs that did not become rustam tabs: no conversation, or an entry that is not a tab.
    pub skipped_tabs: usize,
}

/// The old hub's section names, by the index of the section in [`WindowState::collapsed`] (the archived section, 3,
/// did not exist there).
const SECTIONS: [&str; 3] = ["Pinned", "Recent", "All projects"];

/// A positive finite width; anything else is none (the field keeps its default).
fn width(value: Option<&Value>) -> Option<f32> {
    #[allow(clippy::cast_possible_truncation)]
    value.and_then(Value::as_f64).map(|w| w as f32).filter(|w| w.is_finite() && *w > 0.0)
}

fn size(value: Option<&Value>) -> Option<u32> {
    value.and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()).filter(|v| *v > 0)
}

/// The old `state.json` as a rustam state. `program` is the program of the reader tabs (the window's `claude_bin`). A
/// value of an unknown kind or out of range leaves that field at its default; the error is only for a file that is not
/// a JSON object at all.
pub fn convert(bytes: &[u8], program: &str) -> Result<Converted, String> {
    let value: Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let Value::Object(old) = value else { return Err("it is not a JSON object".into()) };
    let mut state = WindowState::default();
    let entries = old.get("tabs").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let tabs: Vec<SavedTab> = entries.iter().filter_map(|v| SavedTab::deserialize(v).ok()).collect();
    let mut skipped_tabs = entries.len() - tabs.len();
    let conversation = |t: &SavedTab| t.session_id.clone().filter(|id| !id.is_empty());
    let mut order: Vec<(&SavedTab, String)> = Vec::new();
    for tab in &tabs {
        match conversation(tab) {
            Some(id) => order.push((tab, id)),
            None => skipped_tabs += 1,
        }
    }
    order.sort_by_key(|(tab, _)| tab.position);
    for (tab, id) in order {
        state.put_tab(Tab {
            session: reader_session(&id),
            project: tab.cwd.clone(),
            launch_name: tab.title.clone(),
            program: program.to_string(),
            claude_session_id: Some(id),
            kind: TabKind::Reader,
            position: 0,
        });
    }
    let selected = old.get("selected").and_then(Value::as_u64).and_then(|i| usize::try_from(i).ok());
    if let Some(tab) = selected.and_then(|i| tabs.get(i))
        && let Some(id) = conversation(tab)
    {
        state.selected_tab.insert(tab.cwd.clone(), reader_session(&id));
    }
    state.selected_project = old.get("current_project").and_then(Value::as_str).filter(|p| !p.is_empty()).map(PathBuf::from);
    if let (Some(w), Some(h)) = (size(old.get("width")), size(old.get("height"))) {
        state.window_size = Some([w, h]);
    }
    if let Some(w) = width(old.get("paned")) {
        state.project_width = w;
    }
    if let Some(w) = width(old.get("column_width")) {
        state.session_width = w;
    }
    let flag = |key: &str| old.get(key).and_then(Value::as_bool);
    state.project_folded = flag("sidebar_compact").unwrap_or(state.project_folded);
    state.session_folded = flag("column_compact").unwrap_or(state.session_folded);
    state.overview_active = flag("overview_active").unwrap_or(state.overview_active);
    if let Some(folded) = old.get("collapsed_sections").and_then(Value::as_array) {
        for (i, name) in SECTIONS.iter().enumerate() {
            state.collapsed[i] = folded.iter().any(|v| v.as_str() == Some(name));
        }
    }
    Ok(Converted { state, skipped_tabs })
}

/// Creates the state file at `path` with `state` only when there is no file there: a temporary file next to it
/// (`<name>.import-<pid>`, mode 0600, `fsync`) is hard-linked to the name, which never replaces an existing file, and
/// is then removed. Returns whether the file was created (false: a file was already there and is untouched).
pub fn create_new(path: &Path, state: &WindowState) -> io::Result<bool> {
    let bytes = serialize(state)?;
    let dir = match path.parent().filter(|d| !d.as_os_str().is_empty()) {
        Some(dir) => {
            fs::create_dir_all(dir)?;
            dir
        }
        None => Path::new("."),
    };
    let tmp = sibling(path, &format!(".import-{}", std::process::id()));
    let linked = write_private(&tmp, &bytes).and_then(|()| fs::hard_link(&tmp, path));
    // Our own temporary file with an exact name; whatever happened, it goes.
    let removed = fs::remove_file(&tmp);
    match linked {
        Ok(()) => {
            removed?;
            fs::File::open(dir)?.sync_all()?;
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;
    use crate::tests::dir;

    const OLD: &str = r#"{"tabs":[
        {"kind":"resume","cwd":"/p/a","session_id":"c-resume","bg_id":null,"title":"a-r1","position":2},
        {"kind":"new","cwd":"/p/a","session_id":null,"bg_id":null,"title":"fresh","position":0},
        {"kind":"reader","cwd":"/p/b","session_id":"c-reader","bg_id":null,"title":"b reading","position":1},
        {"kind":"fork","cwd":"/p/b","session_id":"c-fork","bg_id":null,"title":"b-r2","position":3},
        {"kind":"attach","cwd":"/p/c","session_id":"c-attach","bg_id":"bg1","title":"job","position":0},
        {"kind":"resume","cwd":"/p/c","session_id":"","title":"empty id","position":5},
        {"cwd":42}
    ],"selected":3,"width":1879,"height":994,"paned":185,"sidebar_compact":true,"current_project":"/p/b",
    "column_width":150,"column_compact":false,"overview_active":true,"collapsed_sections":["Pinned","All projects","Nope"]}"#;

    #[test]
    fn every_kind_with_a_conversation_becomes_a_reader_in_position_order() {
        let c = convert(OLD.as_bytes(), "/opt/claude").unwrap();
        let s = &c.state;
        let tabs: Vec<_> = s.tabs_in_order().iter().map(|t| (t.session.as_str(), t.project.to_str().unwrap(), t.launch_name.as_str(), t.position)).collect();
        assert_eq!(tabs, [
            ("reader-c-attach", "/p/c", "job", 0),
            ("reader-c-reader", "/p/b", "b reading", 1),
            ("reader-c-resume", "/p/a", "a-r1", 2),
            ("reader-c-fork", "/p/b", "b-r2", 3),
        ]);
        assert!(s.tabs.iter().all(|t| t.kind == TabKind::Reader && t.program == "/opt/claude"
            && t.claude_session_id.as_deref() == t.session.strip_prefix("reader-")));
        assert_eq!(c.skipped_tabs, 3, "no conversation, an empty one, and an entry that is not a tab");
        assert_eq!(s.selected_tab, [(PathBuf::from("/p/b"), "reader-c-fork".to_string())].into(), "the 4th entry that reads");
        assert_eq!(s.selected_project, Some(PathBuf::from("/p/b")));
        assert_eq!(s.window_size, Some([1879, 994]));
        assert_eq!((s.project_width, s.session_width), (185.0, 150.0));
        assert_eq!((s.project_folded, s.session_folded, s.overview_active), (true, false, true));
        assert_eq!(s.collapsed, [true, false, true, true], "the archived section keeps its default");
    }

    #[test]
    fn broken_values_keep_their_defaults_and_a_non_object_is_an_error() {
        let c = convert(br#"{"tabs":"x","selected":-1,"width":0,"height":994,"paned":"wide","column_width":-3,
            "sidebar_compact":1,"current_project":"","collapsed_sections":{"Pinned":true},"future":[1]}"#, "claude").unwrap();
        assert_eq!(c, Converted { state: WindowState::default(), skipped_tabs: 0 });
        let c = convert(br#"{"tabs":[{"session_id":"x"}],"selected":0}"#, "claude").unwrap();
        assert_eq!(c.state.selected_tab, [(PathBuf::new(), "reader-x".to_string())].into());
        assert!(convert(b"{ not json", "claude").is_err());
        assert!(convert(b"[1,2]", "claude").unwrap_err().contains("not a JSON object"));
    }

    #[test]
    fn a_selected_tab_without_a_conversation_selects_nothing() {
        let c = convert(br#"{"tabs":[{"cwd":"/p","session_id":null},{"cwd":"/p","session_id":"k"}],"selected":0}"#, "claude").unwrap();
        assert!(c.state.selected_tab.is_empty());
        assert_eq!(c.state.tabs.len(), 1);
    }

    #[test]
    fn create_new_writes_once_and_never_replaces() {
        let d = dir("create-new");
        let path = d.join("sub").join("window.json");
        let state = WindowState { window_size: Some([10, 20]), ..WindowState::default() };
        assert!(create_new(&path, &state).unwrap());
        let (store, err) = Store::open(path.clone());
        assert!(err.is_none());
        assert_eq!(store.state(), &state);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let before = fs::read(&path).unwrap();
        assert!(!create_new(&path, &WindowState::default()).unwrap(), "the file is there");
        assert_eq!(fs::read(&path).unwrap(), before);
        let leftovers = fs::read_dir(path.parent().unwrap()).unwrap().filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".import-")).count();
        assert_eq!(leftovers, 0);
    }
}
