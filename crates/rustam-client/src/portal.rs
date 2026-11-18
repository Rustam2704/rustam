//! The system's window to choose a folder or a file: `org.freedesktop.portal.FileChooser.OpenFile` of the desktop portal
//! (the old hub had it from `gtk::FileDialog`, which goes through the same portal on Plasma).
//!
//! The call waits for as long as the owner chooses, so `choose` is for a worker thread: it subscribes to the `Response`
//! signal of the request object first (its path is known in advance from `handle_token`, as the portal's `Request`
//! interface asks), then calls `OpenFile`, then waits for that one signal. No polling.
use std::collections::HashMap;
use std::ffi::OsString;
use std::hash::{BuildHasher, Hasher};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const DESKTOP_PATH: &str = "/org/freedesktop/portal/desktop";
const CHOOSER: &str = "org.freedesktop.portal.FileChooser";
const REQUEST: &str = "org.freedesktop.portal.Request";

/// One pattern of a filter: a glob (`*.png`, kind 0) or a MIME type (`image/*`, kind 1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pattern { Glob(String), Mime(String) }

/// A filter the owner may pick in the chooser: its visible name and its patterns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filter { pub name: String, pub patterns: Vec<Pattern> }

/// What to ask the portal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub title: String,
    /// A folder is chosen (option `directory`), not a file.
    pub folder: bool,
    /// Where the chooser starts (option `current_folder`); the portal may ignore it.
    pub current_folder: Option<PathBuf>,
    /// For a file: the filters (option `filters`); empty: none.
    pub filters: Vec<Filter>,
    /// The window the chooser belongs to (`wayland:<handle>` of xdg-foreign); empty: none known.
    pub parent_window: String,
}
impl Request {
    pub fn folder(title: &str, current_folder: Option<PathBuf>) -> Self {
        Self { title: title.to_owned(), folder: true, current_folder, filters: Vec::new(), parent_window: String::new() }
    }
    pub fn file(title: &str, current_folder: Option<PathBuf>, filters: Vec<Filter>) -> Self {
        Self { title: title.to_owned(), folder: false, current_folder, filters, parent_window: String::new() }
    }
}

/// How the choice ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer { Chosen(PathBuf), Cancelled, Failed(String) }

/// The `parent_window` of a Wayland window exported with xdg-foreign (see the portal's "window identifiers").
pub fn wayland_parent(handle: &str) -> String { format!("wayland:{handle}") }

/// A token for `handle_token`: an object path element, not guessable (`RandomState` is seeded from the system).
fn token() -> String {
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    format!("rustam_{:016x}", hasher.finish())
}

/// The path of the request object the portal makes for `token`: `/org/freedesktop/portal/desktop/request/SENDER/TOKEN`,
/// SENDER the caller's unique name without `:` and with `.` as `_`.
pub fn request_path(unique_name: &str, token: &str) -> String {
    format!("{DESKTOP_PATH}/request/{}/{token}", unique_name.trim_start_matches(':').replace('.', "_"))
}

/// The options of `OpenFile` (`a{sv}`), as the interface describes them.
pub fn options(request: &Request, token: &str) -> HashMap<&'static str, Value<'static>> {
    let mut options = HashMap::from([("handle_token", Value::from(token.to_owned()))]);
    if request.folder { options.insert("directory", Value::from(true)); }
    if let Some(dir) = &request.current_folder {
        // `ay`: the path in the file system's encoding, ending with a nul byte.
        let mut bytes = dir.as_os_str().as_bytes().to_vec();
        bytes.push(0);
        options.insert("current_folder", Value::from(bytes));
    }
    if !request.filters.is_empty() {
        // `a(sa(us))`
        let filters: Vec<(String, Vec<(u32, String)>)> = request.filters.iter().map(|f| (f.name.clone(), f.patterns.iter().map(|p| match p {
            Pattern::Glob(g) => (0, g.clone()),
            Pattern::Mime(m) => (1, m.clone()),
        }).collect())).collect();
        options.insert("filters", Value::from(filters));
    }
    options
}

/// A `file://` URI as a path (percent-encoded bytes decoded; a host part such as `localhost` dropped).
pub fn path_of_uri(uri: &str) -> Result<PathBuf, String> {
    let rest = uri.strip_prefix("file://").ok_or_else(|| format!("not a file URI: {uri}"))?;
    let rest = &rest[rest.find('/').ok_or_else(|| format!("no path in {uri}"))?..];
    let raw = rest.as_bytes();
    let mut bytes = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match (raw[i], raw.get(i + 1).copied().and_then(hex), raw.get(i + 2).copied().and_then(hex)) {
            (b'%', Some(hi), Some(lo)) => { bytes.push((hi * 16 + lo) as u8); i += 3; }
            (b, _, _) => { bytes.push(b); i += 1; }
        }
    }
    Ok(PathBuf::from(OsString::from_vec(bytes)))
}

/// The `Response` signal as an answer: 0 is a choice (its first URI), anything else the owner's "no".
pub fn answer(response: u32, results: &HashMap<String, OwnedValue>) -> Answer {
    if response != 0 { return Answer::Cancelled; }
    let first = results.get("uris").and_then(|v| match &**v {
        Value::Array(list) => list.iter().find_map(|u| if let Value::Str(s) = u { Some(s.as_str().to_owned()) } else { None }),
        _ => None,
    });
    match first.map(|uri| path_of_uri(&uri)) {
        Some(Ok(path)) => Answer::Chosen(path),
        Some(Err(error)) => Answer::Failed(error),
        None => Answer::Failed("the portal answered without a file".into()),
    }
}

fn wait(request: &Request) -> Result<Answer, String> {
    let e = |e: zbus::Error| e.to_string();
    let connection = Connection::session().map_err(e)?;
    let token = token();
    let unique = connection.unique_name().ok_or("no name on the session bus")?.as_str().to_owned();
    let expected = request_path(&unique, &token);
    // Subscribed before the call: the answer cannot come before we listen.
    let listen = |path: &str| -> Result<_, String> {
        let proxy = Proxy::new(&connection, DESKTOP, path.to_owned(), REQUEST).map_err(e)?;
        proxy.receive_signal("Response").map_err(e)
    };
    let mut signals = listen(&expected)?;
    let chooser = Proxy::new(&connection, DESKTOP, DESKTOP_PATH, CHOOSER).map_err(e)?;
    let handle: OwnedObjectPath = chooser.call("OpenFile", &(request.parent_window.as_str(), request.title.as_str(), options(request, &token))).map_err(e)?;
    // An older portal names the request itself: listen there instead.
    if handle.as_str() != expected { signals = listen(handle.as_str())?; }
    let message = signals.next().ok_or("the portal went away before it answered")?;
    let (response, results): (u32, HashMap<String, OwnedValue>) = message.body().deserialize().map_err(e)?;
    Ok(answer(response, &results))
}

/// Open the chooser and wait for the owner (blocking: call it from a worker thread).
pub fn choose(request: &Request) -> Answer { wait(request).unwrap_or_else(Answer::Failed) }

/// The folder the chooser should start in: `dir` when it is one.
pub fn start_in(dir: &Path) -> Option<PathBuf> { dir.is_dir().then(|| dir.to_path_buf()) }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_request_carries_directory_title_current_folder_and_the_token() {
        let request = Request::folder("Choose the session folder", Some(PathBuf::from("/tmp/a b")));
        let options = options(&request, "rustam_00ff");
        assert_eq!(options["handle_token"], Value::from("rustam_00ff"));
        assert_eq!(options["directory"], Value::from(true));
        let folder = &options["current_folder"];
        assert_eq!(folder.value_signature().to_string(), "ay");
        assert_eq!(Vec::<u8>::try_from(folder.try_clone().unwrap()).unwrap(), b"/tmp/a b\0".to_vec(), "the path's bytes and a nul");
        assert!(!options.contains_key("filters"));
        assert_eq!(request.title, "Choose the session folder", "the title is the call's own argument, not an option");
        let none = super::options(&Request::folder("t", None), "x");
        assert_eq!(none.len(), 2, "no start folder: only the token and `directory`");
    }
    #[test]
    fn a_file_request_has_no_directory_and_its_filters_are_typed_as_the_interface_says() {
        let request = Request::file("Choose icon", None, vec![Filter { name: "Images".into(), patterns: vec![Pattern::Mime("image/*".into()), Pattern::Glob("*.ico".into())] }]);
        let options = options(&request, "t");
        assert!(!options.contains_key("directory") && !options.contains_key("current_folder"));
        let filters = &options["filters"];
        assert_eq!(filters.value_signature().to_string(), "a(sa(us))");
        let back: Vec<(String, Vec<(u32, String)>)> = filters.try_clone().unwrap().try_into().unwrap();
        assert_eq!(back, vec![("Images".to_string(), vec![(1, "image/*".to_string()), (0, "*.ico".to_string())])]);
    }
    #[test]
    fn the_request_path_comes_from_the_sender_and_the_token_and_tokens_differ() {
        assert_eq!(request_path(":1.42", "rustam_1"), "/org/freedesktop/portal/desktop/request/1_42/rustam_1");
        let (a, b) = (token(), token());
        assert!(a != b && a.starts_with("rustam_") && a.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        assert_eq!(wayland_parent("abc"), "wayland:abc");
    }
    #[test]
    fn uris_become_paths() {
        assert_eq!(path_of_uri("file:///tmp/a%20b"), Ok(PathBuf::from("/tmp/a b")));
        assert_eq!(path_of_uri("file://localhost/home/x%2Fy"), Ok(PathBuf::from("/home/x/y")));
        assert_eq!(path_of_uri("file:///tmp/%D0%BF%"), Ok(PathBuf::from("/tmp/п%")), "UTF-8 bytes; a stray % stays");
        assert!(path_of_uri("https://example.org/a").is_err());
    }
    #[test]
    fn the_response_is_a_path_a_refusal_or_an_error() {
        let uris = |list: Vec<&str>| HashMap::from([("uris".to_string(), OwnedValue::try_from(Value::from(list.into_iter().map(str::to_owned).collect::<Vec<_>>())).unwrap())]);
        assert_eq!(answer(0, &uris(vec!["file:///tmp/a%20b"])), Answer::Chosen(PathBuf::from("/tmp/a b")));
        assert_eq!(answer(1, &uris(vec!["file:///tmp/x"])), Answer::Cancelled);
        assert_eq!(answer(2, &HashMap::new()), Answer::Cancelled);
        assert!(matches!(answer(0, &HashMap::new()), Answer::Failed(_)));
        assert!(matches!(answer(0, &uris(vec!["sftp://h/x"])), Answer::Failed(_)));
    }
}
