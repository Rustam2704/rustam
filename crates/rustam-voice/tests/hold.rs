//! Holds against a local WebSocket server that plays the speech service.

use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustam_voice::{Breaker, Env, Event, Hold, Pcm};
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::protocol::CloseFrame;
use tungstenite::{Message, WebSocket};

const TOKEN: &str = "tok-SECRET-4242";
const WAIT: Duration = Duration::from_secs(12);

/// What one connection saw.
#[derive(Clone, Debug, Default)]
struct Log {
    uri: String,
    headers: Vec<(String, String)>,
    texts: Vec<String>,
    frames: Vec<usize>,
}

impl Log {
    fn bytes(&self) -> usize {
        self.frames.iter().sum()
    }
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

enum In<'a> {
    Open,
    /// The n-th binary frame (from 1).
    Bin(usize),
    Text(&'a str),
}

enum Out {
    Send(String),
    Close,
}

fn interim(s: &str) -> Out {
    Out::Send(format!(r#"{{"type":"TranscriptInterim","data":"{s}"}}"#))
}
fn text(s: &str) -> Out {
    Out::Send(format!(r#"{{"type":"TranscriptText","data":"{s}"}}"#))
}
fn endpoint() -> Out {
    Out::Send(r#"{"type":"TranscriptEndpoint"}"#.to_string())
}
fn error(s: &str) -> Out {
    Out::Send(format!(r#"{{"type":"error","message":"{s}"}}"#))
}
fn is_close_stream(t: &str) -> bool {
    t == r#"{"type":"CloseStream"}"#
}

struct Srv {
    base: String,
    log: Arc<Mutex<Vec<Log>>>,
    notes: mpsc::Receiver<()>,
}

impl Srv {
    fn logs(&self) -> Vec<Log> {
        self.log.lock().unwrap().clone()
    }
    /// Waits until the server's log satisfies `cond`.
    fn wait(&self, cond: impl Fn(&[Log]) -> bool) {
        let deadline = Instant::now() + WAIT;
        while !cond(&self.logs()) {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "server did not reach the expected state: {:?}", self.logs());
            let _ = self.notes.recv_timeout(left);
        }
    }
}

fn run_outs(ws: &mut WebSocket<TcpStream>, outs: Vec<Out>) {
    for o in outs {
        match o {
            Out::Send(t) => {
                let _ = ws.send(Message::text(t));
            }
            Out::Close => {
                let _ = ws.close(Some(CloseFrame { code: 1000.into(), reason: "".into() }));
            }
        }
    }
}

/// Serves connections one after another; `reject` refuses the upgrade with that status.
// The callback's error type is fixed by tungstenite's `Callback` trait.
#[allow(clippy::result_large_err)]
fn serve(reject: Option<u16>, mut react: impl FnMut(usize, In<'_>) -> Vec<Out> + Send + 'static) -> Srv {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Vec::<Log>::new()));
    let (note, notes) = mpsc::channel();
    let server_log = log.clone();
    std::thread::spawn(move || {
        for (i, stream) in listener.incoming().enumerate() {
            let Ok(stream) = stream else { return };
            let entry_log = server_log.clone();
            let callback = move |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
                let headers = req
                    .headers()
                    .iter()
                    .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
                    .collect();
                entry_log.lock().unwrap().push(Log { uri: req.uri().to_string(), headers, ..Log::default() });
                match reject {
                    Some(code) => Err(tungstenite::http::Response::builder().status(code).body(None).unwrap()),
                    None => Ok(resp),
                }
            };
            let accepted = tungstenite::accept_hdr(stream, callback);
            let _ = note.send(());
            let Ok(mut ws) = accepted else { continue };
            run_outs(&mut ws, react(i, In::Open));
            let mut bins = 0;
            loop {
                match ws.read() {
                    Ok(Message::Binary(b)) => {
                        server_log.lock().unwrap()[i].frames.push(b.len());
                        bins += 1;
                        run_outs(&mut ws, react(i, In::Bin(bins)));
                    }
                    Ok(Message::Text(t)) => {
                        server_log.lock().unwrap()[i].texts.push(t.to_string());
                        run_outs(&mut ws, react(i, In::Text(t.as_str())));
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
                let _ = note.send(());
            }
            let _ = note.send(());
        }
    });
    Srv { base, log, notes }
}

/// A test's own files: sign-in (expiring `expires_in_ms` from now; `None`: no file), settings, launcher link.
struct Files {
    dir: PathBuf,
    env: Env,
}

impl Files {
    fn new(tag: &str, base: &str, expires_in_ms: Option<i64>) -> Files {
        let dir = std::env::temp_dir().join(format!("rustam-voice-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("versions")).unwrap();
        let credentials = dir.join("credentials.json");
        if let Some(ms) = expires_in_ms {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64;
            let json = format!(r#"{{"claudeAiOauth":{{"accessToken":"{TOKEN}","expiresAt":{}}}}}"#, now + ms);
            std::fs::write(&credentials, json).unwrap();
        }
        let settings = dir.join("settings.json");
        std::fs::write(&settings, r#"{"language":"Russian"}"#).unwrap();
        std::fs::write(dir.join("versions/9.8.7"), "").unwrap();
        let claude = dir.join("claude");
        std::os::unix::fs::symlink(dir.join("versions/9.8.7"), &claude).unwrap();
        // The setting names Russian: it wins over the locale.
        let env = Env { credentials, settings, locale: Some("en_US.UTF-8".into()), claude, base_url: base.to_string() };
        Files { dir, env }
    }

    /// A project folder `myproj` on branch `feature/voiceInput`.
    fn project(&self) -> PathBuf {
        let p = self.dir.join("myproj");
        std::fs::create_dir_all(p.join(".git")).unwrap();
        std::fs::write(p.join(".git/HEAD"), "ref: refs/heads/feature/voiceInput\n").unwrap();
        p
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A 440 Hz tone, `len` bytes of s16le.
fn tone(len: usize) -> Vec<u8> {
    (0..len / 2)
        .flat_map(|i| ((3000.0 * (i as f64 * 440.0 * std::f64::consts::TAU / 16000.0).sin()) as i16).to_le_bytes())
        .collect()
}

fn hold(env: &Env, project: Option<&Path>, pcm: Pcm) -> (Hold, mpsc::Receiver<Event>) {
    let (tx, rx) = mpsc::channel();
    let h = rustam_voice::start(env, project, &Breaker::default(), Box::new(pcm), move |e| {
        let _ = tx.send(e);
    });
    (h, rx)
}

/// Reads events until `stop` matches one (included).
fn until(rx: &mpsc::Receiver<Event>, stop: impl Fn(&Event) -> bool) -> Vec<Event> {
    let mut seen = Vec::new();
    loop {
        let e = rx.recv_timeout(WAIT).unwrap_or_else(|_| panic!("no event in time; seen {seen:?}"));
        let last = stop(&e);
        seen.push(e);
        if last {
            return seen;
        }
    }
}

fn is_end(e: &Event) -> bool {
    matches!(e, Event::Done(_) | Event::Failed { .. })
}

fn interims(events: &[Event]) -> Vec<String> {
    events.iter().filter_map(|e| if let Event::Interim(t) = e { Some(t.clone()) } else { None }).collect()
}

fn done(text: &str) -> Event {
    Event::Done(Some(text.to_string()))
}

#[test]
fn address_headers_buffered_frames_and_result() {
    let srv = serve(None, |_, msg| match msg {
        In::Text(t) if is_close_stream(t) => vec![text("hello world"), endpoint(), Out::Close],
        _ => vec![],
    });
    let files = Files::new("headers", &srv.base, Some(3_600_000));
    let project = files.project();
    let (h, rx) = hold(&files.env, Some(&project), Pcm::instant(tone(100_000)));
    srv.wait(|l| l.first().is_some_and(|c| c.bytes() == 100_000));
    h.release();
    let events = until(&rx, is_end);
    assert_eq!(events.last(), Some(&done("hello world")));

    let log = &srv.logs()[0];
    assert_eq!(
        log.uri,
        "/api/ws/speech_to_text/voice_stream?encoding=linear16&sample_rate=16000&channels=1&endpointing_ms=300\
         &utterance_end_ms=1000&language=ru&use_conversation_engine=true"
    );
    assert_eq!(log.header("authorization"), Some(format!("Bearer {TOKEN}").as_str()));
    assert_eq!(log.header("user-agent"), Some("claude-cli/9.8.7 (external, cli)"));
    assert_eq!(log.header("x-app"), Some("cli"));
    assert_eq!(log.header("anthropic-client-platform"), Some("claude_code_cli"));
    assert_eq!(
        log.header("x-config-keyterms"),
        Some(
            "MCP,symlink,grep,regex,localhost,codebase,TypeScript,JSON,OAuth,webhook,gRPC,dotfiles,subagent,worktree,\
             myproj,feature,voice,Input"
        )
    );
    assert_eq!(log.frames, vec![32000, 32000, 32000, 4000]);
    assert_eq!(log.texts.first().map(String::as_str), Some(r#"{"type":"KeepAlive"}"#));
    assert!(log.texts.last().is_some_and(|t| is_close_stream(t)));

    let shown = format!("{:?} {:?} {:?} {:?} {:?}", files.env, h, events, Breaker::default(), Pcm::instant(vec![1]));
    assert!(!shown.contains(TOKEN), "{shown}");
}

#[test]
fn without_a_language_setting_the_locale_names_it_and_a_worktree_gives_its_branch() {
    let srv = serve(None, |_, msg| match msg {
        In::Text(t) if is_close_stream(t) => vec![text("привіт"), endpoint(), Out::Close],
        _ => vec![],
    });
    let mut files = Files::new("locale", &srv.base, Some(3_600_000));
    std::fs::write(&files.env.settings, r#"{"theme":"dark"}"#).unwrap();
    files.env.locale = Some("uk_UA.UTF-8".into());
    // A worktree: `.git` is a file naming the folder that holds its HEAD.
    let project = files.dir.join("tree");
    std::fs::create_dir_all(files.dir.join("main/.git/worktrees/tree")).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join(".git"), "gitdir: ../main/.git/worktrees/tree\n").unwrap();
    std::fs::write(files.dir.join("main/.git/worktrees/tree/HEAD"), "ref: refs/heads/night/dictLevel\n").unwrap();
    let (h, rx) = hold(&files.env, Some(&project), Pcm::instant(tone(3200)));
    srv.wait(|l| l.first().is_some_and(|c| c.bytes() == 3200));
    h.release();
    assert_eq!(until(&rx, is_end).last(), Some(&done("привіт")));
    let log = &srv.logs()[0];
    assert!(log.uri.contains("&language=uk&"), "{}", log.uri);
    assert!(log.header("x-config-keyterms").is_some_and(|k| k.ends_with(",worktree,tree,night,dict,Level")), "{log:?}");
}

#[test]
fn finals_join_with_space_and_interim_accumulates() {
    let srv = serve(None, |_, msg| match msg {
        In::Bin(1) => vec![text("one"), endpoint(), interim("tw"), text("two"), endpoint()],
        In::Text(t) if is_close_stream(t) => vec![endpoint(), Out::Close],
        _ => vec![],
    });
    let files = Files::new("join", &srv.base, Some(3_600_000));
    let (h, rx) = hold(&files.env, None, Pcm::paced(tone(320_000)));
    let mut events = until(&rx, |e| *e == Event::Interim("one two".into()));
    h.release();
    events.extend(until(&rx, is_end));
    assert_eq!(interims(&events), vec!["one", "one tw", "one two"]);
    assert_eq!(events.last(), Some(&done("one two")));
    assert!(events.iter().any(|e| matches!(e, Event::Level(l) if *l > 0.5)));
}

#[test]
fn no_data_timeout_promotes_the_unreported_phrase() {
    let srv = serve(None, |_, msg| match msg {
        In::Bin(1) => vec![interim("pending words")],
        _ => vec![],
    });
    let files = Files::new("nodata", &srv.base, Some(3_600_000));
    let (h, rx) = hold(&files.env, None, Pcm::paced(tone(320_000)));
    until(&rx, |e| *e == Event::Interim("pending words".into()));
    let released = Instant::now();
    h.release();
    let events = until(&rx, is_end);
    let took = released.elapsed();
    assert_eq!(events.last(), Some(&done("pending words")));
    assert!(took >= Duration::from_millis(1400) && took < Duration::from_millis(4000), "{took:?}");
}

#[test]
fn safety_timeout_when_text_keeps_the_stream_open() {
    let srv = serve(None, |_, msg| match msg {
        In::Text(t) if is_close_stream(t) => vec![interim("still")],
        _ => vec![],
    });
    let files = Files::new("safety", &srv.base, Some(3_600_000));
    let (h, rx) = hold(&files.env, None, Pcm::paced(tone(320_000)));
    srv.wait(|l| l.first().is_some_and(|c| c.bytes() > 0));
    let released = Instant::now();
    h.release();
    let events = until(&rx, is_end);
    let took = released.elapsed();
    assert_eq!(events.last(), Some(&done("still")));
    assert!(took >= Duration::from_millis(4900) && took < Duration::from_millis(7000), "{took:?}");
}

#[test]
fn server_close_resolves_and_promotes() {
    let srv = serve(None, |_, msg| match msg {
        In::Bin(1) => vec![interim("bye")],
        In::Text(t) if is_close_stream(t) => vec![Out::Close],
        _ => vec![],
    });
    let files = Files::new("close", &srv.base, Some(3_600_000));
    let (h, rx) = hold(&files.env, None, Pcm::paced(tone(320_000)));
    until(&rx, |e| *e == Event::Interim("bye".into()));
    let released = Instant::now();
    h.release();
    let events = until(&rx, is_end);
    assert_eq!(events.last(), Some(&done("bye")));
    assert!(released.elapsed() < Duration::from_millis(1400));
}

#[test]
fn early_error_is_retried_once_on_a_new_connection() {
    let srv = serve(None, |i, msg| match (i, msg) {
        (0, In::Open) => vec![error("boom")],
        (1, In::Text(t)) if is_close_stream(t) => vec![text("again"), endpoint(), Out::Close],
        _ => vec![],
    });
    let files = Files::new("retry", &srv.base, Some(3_600_000));
    let (h, rx) = hold(&files.env, None, Pcm::paced(tone(320_000)));
    srv.wait(|l| l.get(1).is_some_and(|c| c.bytes() > 0));
    h.release();
    let events = until(&rx, is_end);
    assert_eq!(events.last(), Some(&done("again")));
    assert_eq!(srv.logs().len(), 2);
}

#[test]
fn second_early_error_ends_the_hold() {
    let srv = serve(None, |_, msg| match msg {
        In::Open => vec![error("boom")],
        _ => vec![],
    });
    let files = Files::new("retry2", &srv.base, Some(3_600_000));
    let (_h, rx) = hold(&files.env, None, Pcm::paced(tone(320_000)));
    let events = until(&rx, is_end);
    assert_eq!(
        events.last(),
        Some(&Event::Failed { message: "Voice stream error: boom".into(), salvaged: None })
    );
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(srv.logs().len(), 2);
}

#[test]
fn silent_drop_replays_every_chunk_on_a_new_connection() {
    let srv = serve(None, |i, msg| match (i, msg) {
        (1, In::Text(t)) if is_close_stream(t) => vec![text("replayed"), endpoint(), Out::Close],
        _ => vec![],
    });
    let files = Files::new("silent", &srv.base, Some(3_600_000));
    let (h, rx) = hold(&files.env, None, Pcm::instant(tone(64_000)));
    srv.wait(|l| l.first().is_some_and(|c| c.bytes() == 64_000));
    h.release();
    let events = until(&rx, is_end);
    assert_eq!(events.last(), Some(&done("replayed")));
    let logs = srv.logs();
    assert_eq!(logs.len(), 2);
    assert_eq!(logs[1].frames, vec![32000, 32000]);
}

#[test]
fn rejected_upgrade_401_fails_without_retry() {
    let srv = serve(Some(401), |_, _| vec![]);
    let files = Files::new("reject", &srv.base, Some(3_600_000));
    let (_h, rx) = hold(&files.env, None, Pcm::paced(tone(320_000)));
    let events = until(&rx, is_end);
    assert_eq!(
        events.last(),
        Some(&Event::Failed { message: "Voice stream error: WebSocket upgrade rejected with HTTP 401".into(), salvaged: None })
    );
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(srv.logs().len(), 1);
}

#[test]
fn expired_and_missing_sign_in() {
    let srv = serve(None, |_, _| vec![]);
    let expired = Files::new("expired", &srv.base, Some(-1000));
    let (_h, rx) = hold(&expired.env, None, Pcm::paced(tone(320_000)));
    let events = until(&rx, is_end);
    let message = "Claude sign-in has expired: send a message in any Claude Code session (it renews the sign-in), then \
                   hold Space again"
        .to_string();
    assert_eq!(events.last(), Some(&Event::Failed { message, salvaged: None }));

    let missing = Files::new("missing", &srv.base, None);
    let (_h, rx) = hold(&missing.env, None, Pcm::paced(tone(320_000)));
    let events = until(&rx, is_end);
    let message = "Claude sign-in not found: run /login in Claude Code".to_string();
    assert_eq!(events.last(), Some(&Event::Failed { message, salvaged: None }));
    assert!(srv.logs().is_empty());
}

#[test]
fn cancel_gives_no_events() {
    let srv = serve(None, |_, msg| match msg {
        In::Bin(_) => vec![interim("words")],
        In::Text(t) if is_close_stream(t) => vec![text("words"), endpoint(), Out::Close],
        _ => vec![],
    });
    let files = Files::new("cancel", &srv.base, Some(3_600_000));
    let cancelled = Arc::new(AtomicBool::new(false));
    let late = Arc::new(Mutex::new(Vec::new()));
    let (flag, sink_late) = (cancelled.clone(), late.clone());
    let h = rustam_voice::start(&files.env, None, &Breaker::default(), Box::new(Pcm::paced(tone(320_000))), move |e| {
        if flag.load(Ordering::SeqCst) {
            sink_late.lock().unwrap().push(e);
        }
    });
    srv.wait(|l| l.first().is_some_and(|c| c.bytes() > 0));
    h.cancel();
    cancelled.store(true, Ordering::SeqCst);
    // The connection is closed by the cancelled hold.
    srv.wait(|l| l.len() == 1);
    std::thread::sleep(Duration::from_millis(2000));
    // At most the event that was on its way when the hold was cancelled.
    assert!(late.lock().unwrap().len() <= 1, "{:?}", late.lock().unwrap());
    assert!(srv.logs()[0].texts.iter().all(|t| !is_close_stream(t)));
}

#[test]
fn a_sink_that_is_slow_does_not_hold_up_cancel() {
    let srv = serve(None, |_, _| vec![]);
    let files = Files::new("slow", &srv.base, Some(3_600_000));
    let (entered_tx, entered) = mpsc::channel::<()>();
    let (go, go_rx) = mpsc::channel::<()>();
    let go_rx = Mutex::new(go_rx);
    let h = rustam_voice::start(&files.env, None, &Breaker::default(), Box::new(Pcm::paced(tone(320_000))), move |_| {
        let _ = entered_tx.send(());
        // The first event waits until the test lets it go.
        let _ = go_rx.lock().unwrap().recv();
    });
    entered.recv_timeout(WAIT).expect("an event reaches the sink");
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::spawn(move || {
        h.cancel();
        let _ = done_tx.send(());
    });
    let returned = done_rx.recv_timeout(Duration::from_secs(3)).is_ok();
    drop(go);
    assert!(returned, "cancel waited for the sink");
}

#[test]
fn capture_that_ends_by_itself_finishes_the_hold() {
    let srv = serve(None, |_, msg| match msg {
        In::Text(t) if is_close_stream(t) => vec![text("the end"), endpoint(), Out::Close],
        _ => vec![],
    });
    let files = Files::new("ended", &srv.base, Some(3_600_000));
    let (_h, rx) = hold(&files.env, None, Pcm::paced(tone(16_000)).ending());
    let events = until(&rx, is_end);
    assert_eq!(events.last(), Some(&done("the end")));
}
