//! Dictation through Anthropic's speech-to-text service, signed in with the Claude subscription the way Claude Code is.
//!
//! A translation of Claude Code 2.1.322: the `voice_stream` module (the connection: address, headers, `KeepAlive`,
//! `CloseStream`, message parsing, `finalize`) and the `useVoice` session class in its "hold" mode (audio buffered until
//! the socket is ready, finals joined with spaces, one retry of an early error, the "silent drop" replay, the error
//! texts, the early-failure breaker). Not translated: the key auto-repeat and release timers (the window has a real
//! release event), the focus and tap modes, telemetry.
//!
//! One key hold is one [`Hold`]: [`start`] begins capturing audio and connecting, [`Hold::release`] finishes and
//! delivers the text, dropping the [`Hold`] discards everything. Audio is 16 kHz mono s16le from a [`Capture`]:
//! [`Mic`] is the system's default input, [`Pcm`] is ready bytes (tests, the file example).
//! Each hold runs on its own worker thread with an event loop (`async-io`); events reach the caller's sink.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

mod auth;
mod breaker;
mod keyterms;
mod lang;
mod mic;
mod pcm;
mod session;
mod stream;

pub use breaker::Breaker;
pub use lang::{dictation_language, language_code, message_locale};
pub use mic::Mic;
pub use pcm::Pcm;

/// Where the sign-in, the language and the version come from, and where the service is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Env {
    /// Claude Code's credentials file (`claudeAiOauth.accessToken`, `claudeAiOauth.expiresAt`); only read.
    pub credentials: PathBuf,
    /// Claude Code's settings file (`language`).
    pub settings: PathBuf,
    /// The system's message locale (`ru_RU.UTF-8`): the dictation language when the settings name none.
    pub locale: Option<String>,
    /// The `claude` launcher link; the name of the file it points to is the version in `User-Agent`.
    pub claude: PathBuf,
    /// The API base (`https://…` or `http://…`; the connection uses `wss://` / `ws://`).
    pub base_url: String,
}

impl Env {
    /// The real files and the locale of this user.
    pub fn user() -> Env {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        Env {
            credentials: home.join(".claude/.credentials.json"),
            settings: home.join(".claude/settings.json"),
            locale: lang::message_locale(|name| std::env::var(name).ok()),
            claude: home.join(".local/bin/claude"),
            base_url: "https://api.anthropic.com".to_string(),
        }
    }
}

/// A source of audio for one hold.
pub trait Capture: Send {
    /// Starts capturing: `chunk` gets every piece of 16 kHz mono s16le audio, `ended` is called if the capture
    /// stops by itself. An error is the text to show.
    fn start(self: Box<Self>, chunk: ChunkFn, ended: EndedFn) -> Result<Box<dyn Recording>, String>;
}

/// Receives each chunk of captured audio.
pub type ChunkFn = Box<dyn FnMut(&[u8]) + Send>;
/// Called once when a capture ends by itself.
pub type EndedFn = Box<dyn FnOnce() + Send>;
type Sink = Arc<dyn Fn(Event) + Send + Sync>;

/// A running capture.
pub trait Recording: Send {
    /// Stops it; no chunks come after this returns.
    fn stop(self: Box<Self>);
}

/// What a hold reports. After `Done` or `Failed` nothing more comes.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The level of the latest audio chunk, 0..=1.
    Level(f32),
    /// All text of the hold so far (finished phrases and the current one).
    Interim(String),
    /// The text to insert; `None` when there is nothing (a short press, silence).
    Done(Option<String>),
    /// An error to show. `salvaged` is text recognised before a mid-stream error, still to be inserted.
    Failed { message: String, salvaged: Option<String> },
}

/// Delivers events to the caller's sink until the hold is cancelled.
/// The lock only guards taking the sink: it is called outside it, so a slow sink never holds up `cancel` (the
/// window's thread) and a sink that touches the hold cannot deadlock. An event being delivered while `cancel` runs may
/// still arrive after it returns; none is sent after that.
pub(crate) struct Emit(Mutex<Option<Sink>>);

impl Emit {
    pub(crate) fn send(&self, event: Event) {
        let sink = self.0.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(sink) = sink {
            sink(event);
        }
    }

    fn cancel(&self) {
        let sink = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        drop(sink);
    }
}

/// One key hold. Dropping it is [`Hold::cancel`].
pub struct Hold {
    tx: async_channel::Sender<session::Cmd>,
    emit: Arc<Emit>,
}

impl fmt::Debug for Hold {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Hold").field("finished", &self.tx.is_closed()).finish()
    }
}

impl Hold {
    /// The key was released: stop capturing, finish the stream, deliver `Done` or `Failed`.
    pub fn release(&self) {
        let _ = self.tx.try_send(session::Cmd::Release);
    }

    /// Discard the hold: capturing and the connection stop; at most an event already on its way comes after this
    /// returns (a caller that starts holds again tells them apart, as the window does by number).
    pub fn cancel(self) {
        drop(self);
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.emit.cancel();
        let _ = self.tx.try_send(session::Cmd::Cancel);
    }
}

/// Starts one hold: checks the breaker, starts `capture`, connects. `project` (the session's folder) adds its name
/// and git branch words to the recognition hints. `breaker` is kept by the caller between holds. The sink is called
/// from the hold's worker thread, with no lock of the hold held.
pub fn start(
    env: &Env,
    project: Option<&Path>,
    breaker: &Breaker,
    capture: Box<dyn Capture>,
    sink: impl Fn(Event) + Send + Sync + 'static,
) -> Hold {
    let (tx, rx) = async_channel::unbounded();
    let emit = Arc::new(Emit(Mutex::new(Some(Arc::new(sink)))));
    let hold = Hold { tx: tx.clone(), emit: emit.clone() };
    let (env, project, breaker) = (env.clone(), project.map(Path::to_path_buf), breaker.clone());
    let worker_emit = emit.clone();
    let spawned = std::thread::Builder::new().name("rustam-voice".into()).spawn(move || {
        session::run(env, project, breaker, capture, tx, rx, worker_emit);
    });
    if let Err(e) = spawned {
        emit.send(Event::Failed { message: format!("Voice input could not start: {e}"), salvaged: None });
    }
    hold
}

/// Inserts dictated text where the key was held: returns the new text and the caret (a byte offset, after the
/// inserted words). A space goes before when `before` is not empty and does not end in whitespace, and after when
/// `after` is not empty and does not start with whitespace; empty `said` inserts nothing.
pub fn splice(before: &str, after: &str, said: &str) -> (String, usize) {
    if said.is_empty() {
        return (format!("{before}{after}"), before.len());
    }
    let lead = if !before.is_empty() && !before.ends_with(char::is_whitespace) { " " } else { "" };
    let tail = if !after.is_empty() && !after.starts_with(char::is_whitespace) { " " } else { "" };
    let caret = before.len() + lead.len() + said.len();
    (format!("{before}{lead}{said}{tail}{after}"), caret)
}

#[cfg(test)]
mod tests {
    use super::splice;

    /// The sink is called outside the lock: a sink that ends the hold from inside (the window cancelling in its handler)
    /// does not deadlock, and nothing is delivered after the cancel.
    #[test]
    fn a_sink_that_cancels_the_hold_from_inside_does_not_deadlock() {
        use super::{Emit, Event};
        use std::sync::{Arc, Mutex, Weak};
        let emit = Arc::new_cyclic(|me: &Weak<Emit>| {
            let me = me.clone();
            Emit(Mutex::new(Some(Arc::new(move |_event: Event| {
                if let Some(emit) = me.upgrade() { emit.cancel(); }
            }))))
        });
        emit.send(Event::Done(None));
        assert!(emit.0.lock().unwrap().is_none(), "the hold was cancelled by its sink");
        emit.send(Event::Done(None));
    }

    #[test]
    fn splice_table() {
        let cases: &[(&str, &str, &str, &str, usize)] = &[
            ("", "", "hello", "hello", 5),
            ("abc", "", "hello", "abc hello", 9),
            ("abc ", "", "hello", "abc hello", 9),
            ("abc\n", "", "hello", "abc\nhello", 9),
            ("", "xyz", "hello", "hello xyz", 5),
            ("", " xyz", "hello", "hello xyz", 5),
            ("abc", "xyz", "hello", "abc hello xyz", 9),
            ("abc", "xyz", "", "abcxyz", 3),
            ("", "", "", "", 0),
            ("привет", "", "мир", "привет мир", 19),
        ];
        for (before, after, said, text, caret) in cases {
            assert_eq!(splice(before, after, said), (text.to_string(), *caret), "{before:?} {after:?} {said:?}");
        }
    }
}
