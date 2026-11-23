//! The system's window to choose a folder or a file: `org.freedesktop.portal.FileChooser.OpenFile` of the desktop portal
//! (the old hub had it from `gtk::FileDialog`, which goes through the same portal on Plasma).
//!
//! The call waits for as long as the owner chooses, so `choose` is for a worker thread: it subscribes to the `Response`
//! signal of the request object first (its path is known in advance from `handle_token`, as the portal's `Request`
//! interface asks), then calls `OpenFile`, then waits for that one signal. No polling.
//!
//! A request has one owner — what asked (`Owner`); the worker holds the other side (`Handle`). The owner gone, the
//! request is closed with the `Request` interface's `Close` and the wait ends with `Cancelled`.
use std::collections::HashMap;
use std::ffi::OsString;
use std::hash::{BuildHasher, Hasher};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use zbus::blocking::{fdo::DBusProxy, Connection, Proxy};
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

/// What closes one open request on the bus (`Request.Close`) and ends the wait for its answer.
pub type Closer = Box<dyn FnOnce() + Send>;

/// What the owner's side and the worker's side of one request share.
#[derive(Default)]
struct Link { closed: bool, closer: Option<Closer> }

/// The owner's side of one request to the chooser: the dialog (or the icon chooser) that asked holds it. Dropping it —
/// the dialog closed, or it asked again — closes the system's window (`Request.Close`) and the worker's wait ends with
/// `Cancelled`. The closing itself is a call on the bus, so it runs on a thread of its own: the window never waits.
pub struct Owner(Arc<Mutex<Link>>);
/// The worker's side of the same request.
#[derive(Clone)]
pub struct Handle(Arc<Mutex<Link>>);

/// A new request's two sides.
pub fn pair() -> (Owner, Handle) { let link = Arc::new(Mutex::new(Link::default())); (Owner(link.clone()), Handle(link)) }

fn lock(link: &Mutex<Link>) -> std::sync::MutexGuard<'_, Link> { link.lock().unwrap_or_else(std::sync::PoisonError::into_inner) }

impl Drop for Owner {
    fn drop(&mut self) {
        let closer = { let mut link = lock(&self.0); link.closed = true; link.closer.take() };
        if let Some(closer) = closer { std::thread::spawn(closer); }
    }
}
impl Handle {
    /// The owner gave the request up.
    pub fn is_closed(&self) -> bool { lock(&self.0).closed }
    /// The request is open on the bus and `closer` closes it. False when the owner gave it up meanwhile: then it is
    /// closed at once, here (the worker's thread).
    fn opened(&self, closer: Closer) -> bool {
        let closer = { let mut link = lock(&self.0); if !link.closed { link.closer = Some(closer); return true; } closer };
        closer();
        false
    }
}

/// The body of the `Response` signal: the response code and the results.
type Response = (u32, HashMap<String, OwnedValue>);
/// The two steps of a request on the bus: open the chooser (and say how to close it), then wait for its one answer
/// (`None`: the wait ended without one — the request was closed, or the portal went away).
trait Portal {
    fn open(&mut self, request: &Request) -> Result<Closer, String>;
    fn response(&mut self) -> Option<Result<Response, String>>;
}

/// One request from the start to its answer, as the owner's side allows: given up before it opened, it opens nothing;
/// given up while it is open, it is closed and the answer is `Cancelled`.
fn run(portal: &mut impl Portal, request: &Request, handle: &Handle) -> Result<Answer, String> {
    if handle.is_closed() { return Ok(Answer::Cancelled); }
    let closer = portal.open(request)?;
    if !handle.opened(closer) { return Ok(Answer::Cancelled); }
    let response = portal.response();
    // The wait is over: the request has nothing left for its owner to close.
    drop(lock(&handle.0).closer.take());
    match response {
        Some(Ok((response, results))) => Ok(answer(response, &results)),
        Some(Err(error)) => Err(error),
        None if handle.is_closed() => Ok(Answer::Cancelled),
        None => Err("the portal went away before it answered".into()),
    }
}

/// The desktop portal on the session bus: a connection of the request's own, so closing the request ends it.
struct Bus { connection: Connection, signals: Option<zbus::blocking::proxy::SignalIterator<'static>> }
fn e(e: impl std::fmt::Display) -> String { e.to_string() }
/// The request is over (answered, closed or failed): its connection goes, and the reader of the portal's name with it.
impl Drop for Bus { fn drop(&mut self) { let _ = self.connection.clone().close(); } }
impl Bus {
    fn listen(&self, path: &str) -> Result<zbus::blocking::proxy::SignalIterator<'static>, String> {
        let proxy = Proxy::new(&self.connection, DESKTOP, path.to_owned(), REQUEST).map_err(e)?;
        proxy.receive_signal("Response").map_err(e)
    }
}
impl Portal for Bus {
    fn open(&mut self, request: &Request) -> Result<Closer, String> {
        let token = token();
        let unique = self.connection.unique_name().ok_or("no name on the session bus")?.as_str().to_owned();
        let expected = request_path(&unique, &token);
        // Subscribed before the call: the answer cannot come before we listen, nor the portal's death before we hear it.
        let owners = DBusProxy::new(&self.connection).and_then(|bus| bus.receive_name_owner_changed_with_args(&[(0, DESKTOP)])).map_err(e)?;
        let mut signals = self.listen(&expected)?;
        // The portal dies without an answer: its name loses its owner and this request's connection closes, which ends
        // the wait. The reader ends with the connection (`Bus::drop` closes it when the request is over).
        let watched = self.connection.clone();
        std::thread::spawn(move || {
            for change in owners {
                if change.args().is_ok_and(|args| args.new_owner().is_none()) { let _ = watched.close(); return; }
            }
        });
        let chooser = Proxy::new(&self.connection, DESKTOP, DESKTOP_PATH, CHOOSER).map_err(e)?;
        let handle: OwnedObjectPath = chooser.call("OpenFile", &(request.parent_window.as_str(), request.title.as_str(), options(request, &token))).map_err(e)?;
        // An older portal names the request itself: listen there instead.
        if handle.as_str() != expected { signals = self.listen(handle.as_str())?; }
        self.signals = Some(signals);
        let (connection, path) = (self.connection.clone(), handle.as_str().to_owned());
        Ok(Box::new(move || {
            // The portal sends no `Response` to a closed request: the connection goes too, which ends the wait. A portal
            // that is gone answers the call with an error; the connection goes all the same.
            if let Ok(proxy) = Proxy::new(&connection, DESKTOP, path, REQUEST) { let _: Result<(), _> = proxy.call("Close", &()); }
            let _ = connection.close();
        }))
    }
    fn response(&mut self) -> Option<Result<Response, String>> {
        let message = self.signals.as_mut()?.next()?;
        Some(message.body().deserialize().map_err(e))
    }
}

/// Open the chooser and wait for the owner (blocking: call it from a worker thread). `handle` is the worker's side of
/// the request: when its owner gives it up, the chooser is closed and the answer is `Cancelled`.
pub fn choose(request: &Request, handle: &Handle) -> Answer {
    if handle.is_closed() { return Answer::Cancelled; }
    let mut bus = match Connection::session() { Ok(connection) => Bus { connection, signals: None }, Err(error) => return Answer::Failed(error.to_string()) };
    run(&mut bus, request, handle).unwrap_or_else(Answer::Failed)
}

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

    use std::sync::mpsc;
    use std::time::Duration;
    /// The portal replaced: `open` counts the openings, and its closer — the portal's `Close` — says so on `closed` and
    /// ends the wait, as closing the real request's connection does; `answer` is what the owner chooses, when it does.
    struct Fake { opened: usize, closed: mpsc::Sender<&'static str>, wait: Option<mpsc::Receiver<()>>, answer: Option<u32> }
    impl Portal for Fake {
        fn open(&mut self, _: &Request) -> Result<Closer, String> {
            self.opened += 1;
            let _ = self.closed.send("OpenFile");
            let (keep, wait) = mpsc::channel::<()>();
            self.wait = Some(wait);
            let closed = self.closed.clone();
            Ok(Box::new(move || { let _ = closed.send("Close"); drop(keep); }))
        }
        fn response(&mut self) -> Option<Result<Response, String>> {
            // The owner's answer when there is one; otherwise the wait lasts until the closer drops its end.
            if let Some(response) = self.answer.take() { return Some(Ok((response, HashMap::new()))); }
            self.wait.as_ref()?.recv().ok().map(|()| Ok((0, HashMap::new())))
        }
    }
    fn fake() -> (Fake, mpsc::Receiver<&'static str>) { let (closed, said) = mpsc::channel(); (Fake { opened: 0, closed, wait: None, answer: None }, said) }
    const WAIT: Duration = Duration::from_secs(10);

    #[test]
    fn the_owner_gone_while_the_chooser_is_open_closes_the_request_and_the_worker_ends_with_cancelled() {
        let (owner, handle) = pair();
        let (mut portal, said) = fake();
        let (done, result) = mpsc::channel();
        let worker = std::thread::spawn(move || { let answer = run(&mut portal, &Request::folder("t", None), &handle); let _ = done.send(portal.opened); answer });
        // The chooser is open and no answer comes; the dialog that asked closes (before or after the worker has put its
        // closer in: either way the request is closed).
        assert_eq!(said.recv_timeout(WAIT), Ok("OpenFile"));
        drop(owner);
        assert_eq!(said.recv_timeout(WAIT), Ok("Close"), "`Request.Close` is called");
        assert_eq!(worker.join().unwrap(), Ok(Answer::Cancelled), "the worker's wait ends with a cancel");
        assert_eq!(result.recv_timeout(WAIT), Ok(1));
        assert!(said.try_recv().is_err(), "closed once");
    }
    /// The worker has put its closer in the link: the request is open on the "bus".
    fn handle_opened(owner: &Owner) -> bool { lock(&owner.0).closer.is_some() }
    #[test]
    fn an_owner_gone_before_the_request_opened_opens_nothing_or_closes_it_at_once() {
        // Gone before the worker started: nothing is opened, the answer is a cancel.
        let (owner, handle) = pair();
        drop(owner);
        let (mut portal, said) = fake();
        assert_eq!(run(&mut portal, &Request::folder("t", None), &handle), Ok(Answer::Cancelled));
        assert_eq!(portal.opened, 0);
        assert!(choose(&Request::folder("t", None), &handle) == Answer::Cancelled, "the real call asks no bus for a given-up request");
        assert!(said.try_recv().is_err());
        // Gone while `OpenFile` was on its way: the worker closes what it has just opened, at once, itself.
        let (owner, handle) = pair();
        drop(owner);
        let (ran, seen) = mpsc::channel();
        assert!(!handle.opened(Box::new(move || { let _ = ran.send(()); })) && handle.is_closed());
        assert_eq!(seen.try_recv(), Ok(()));
    }
    /// A portal that takes the call and never answers it.
    struct Silent;
    #[zbus::interface(name = "org.freedesktop.portal.FileChooser")]
    impl Silent {
        fn open_file(&self, _parent: &str, _title: &str, _options: HashMap<String, OwnedValue>) -> OwnedObjectPath {
            OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/x/y").unwrap()
        }
    }
    /// The real portal client that says on `opened` when `OpenFile` was answered: the worker then waits for the signal.
    struct Watched { bus: Bus, opened: mpsc::Sender<()> }
    impl Portal for Watched {
        fn open(&mut self, request: &Request) -> Result<Closer, String> {
            let closer = self.bus.open(request)?;
            let _ = self.opened.send(());
            Ok(closer)
        }
        fn response(&mut self) -> Option<Result<Response, String>> { self.bus.response() }
    }
    #[test]
    fn a_portal_that_dies_without_answering_ends_the_wait_with_an_error() {
        let bus = crate::testbus::PrivateBus::start("portal-dies");
        let on = || zbus::blocking::connection::Builder::address(bus.address.as_str()).unwrap();
        let (opened, seen_open) = mpsc::channel();
        let portal = on().serve_at(DESKTOP_PATH, Silent).unwrap().name(DESKTOP).unwrap().build().unwrap();
        let (_owner, handle) = pair();
        let (done, result) = mpsc::channel();
        let connection = on().build().unwrap();
        let worker = std::thread::spawn(move || {
            let mut bus = Watched { bus: Bus { connection, signals: None }, opened };
            let answer = run(&mut bus, &Request::folder("t", None), &handle);
            let _ = done.send(answer);
        });
        // The chooser is open and unanswered (the portal's reply to `OpenFile` is in; the worker waits); then the portal
        // dies. `WAIT` only tells a stuck test.
        seen_open.recv_timeout(WAIT).expect("the worker never opened the chooser");
        drop(portal);
        let answer = result.recv_timeout(WAIT).expect("the wait never ended");
        assert_eq!(answer, Err("the portal went away before it answered".to_owned()));
        worker.join().unwrap();
    }
    #[test]
    fn an_answer_that_comes_ends_the_request_and_the_owner_gone_afterwards_closes_nothing() {
        let (owner, handle) = pair();
        let (mut portal, said) = fake();
        // The owner's "no" in the chooser: the portal's own cancel (1).
        portal.answer = Some(1);
        assert_eq!(run(&mut portal, &Request::folder("t", None), &handle), Ok(Answer::Cancelled));
        assert!(!handle_opened(&owner), "an answered request has nothing left to close");
        assert_eq!(said.try_recv(), Ok("OpenFile"));
        drop(owner);
        assert!(said.recv_timeout(Duration::from_millis(200)).is_err(), "no `Close` for an answered request");
    }
}
