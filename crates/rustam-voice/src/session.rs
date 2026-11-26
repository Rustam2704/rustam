//! One key hold: the session class (`M`) of `useVoice` in Claude Code 2.1.322, "hold" mode only.
//!
//! The worker thread runs one event loop: commands from the hold and the capture, the connection, the pending
//! connect and the retry timer are raced; nothing is polled.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};
use async_io::Timer;
use futures_lite::future::or;

use crate::breaker::{Breaker, Gate};
use crate::stream::{self, Conn, ConnectFail, Reason, Up, maybe};
use crate::{Capture, Emit, Env, Event, auth, keyterms};

/// The delay before the one retry of an early error, and before the silent-drop replay.
const RETRY_DELAY: Duration = Duration::from_millis(250);
/// A hold longer than this that produced no text reports why.
const SHORT_HOLD: Duration = Duration::from_millis(2000);
/// A chunk louder than this means the microphone delivers sound.
const SIGNAL: f32 = 0.01;

const CAPTURE_FAILED: &str = "Failed to start audio capture. Check that your microphone is accessible.";
const CONNECTION_FAILED: &str = "Voice connection failed. Check your network and try again.";

pub(crate) enum Cmd {
    Chunk(Vec<u8>),
    Ended,
    Release,
    Cancel,
}

type Connecting = Pin<Box<dyn Future<Output = Result<Conn, ConnectFail>>>>;

/// The level of a chunk of s16le audio, 0..=1 (`U`).
fn level(chunk: &[u8]) -> f32 {
    let n = chunk.len() / 2;
    if n == 0 {
        return 0.0;
    }
    let (pairs, _) = chunk.as_chunks::<2>();
    let sum: f64 = pairs
        .iter()
        .map(|p| {
            let s = f64::from(i16::from_le_bytes(*p));
            s * s
        })
        .sum();
    let rms = (sum / n as f64).sqrt();
    (rms / 2000.0).min(1.0).sqrt() as f32
}

/// Why a long hold gave no text (`Y`).
fn no_result(had_signal: bool, ws_connected: bool) -> &'static str {
    if !had_signal {
        "No audio detected from microphone. Check that the correct input device is selected and that rustam has \
         microphone access."
    } else if !ws_connected {
        CONNECTION_FAILED
    } else {
        "No speech detected."
    }
}

/// Runs `f` unless the hold is cancelled first (other commands are dropped meanwhile).
async fn or_cancel<T>(rx: &Receiver<Cmd>, f: impl Future<Output = T>) -> Option<T> {
    let cancelled = async {
        loop {
            match rx.recv().await {
                Ok(Cmd::Cancel) | Err(_) => return None,
                Ok(_) => {}
            }
        }
    };
    or(async { Some(f.await) }, cancelled).await
}

/// How the recording part of a hold ended.
enum Stop {
    Finish,
    Cancel,
    Fail(String, Option<String>),
}

enum Wake {
    Cmd(Option<Cmd>),
    Conn(stream::Wake),
    Connected(Box<Result<Conn, ConnectFail>>),
    Retry,
}

struct Session {
    env: Env,
    project: Option<PathBuf>,
    breaker: Breaker,
    emit: Arc<Emit>,
    rx: Receiver<Cmd>,
    language: &'static str,
    terms: Vec<String>,
    /// The connection once ready (`#s`).
    conn: Option<Conn>,
    connecting: Option<Connecting>,
    retry: Option<Timer>,
    /// Finished phrases joined with spaces (`#o`).
    acc: String,
    /// The last `Interim` sent (`voiceInterimTranscript`).
    shown: String,
    /// Every chunk of the hold, for the silent-drop replay (`#f`).
    replay: Vec<Vec<u8>>,
    /// Chunks waiting for the socket (`h`).
    buffered: Vec<Vec<u8>>,
    got_chunk: bool,
    /// `#k`
    had_signal: bool,
    /// `#B`
    ws_connected: bool,
    /// `#F`
    retried: bool,
    /// `v`
    got_transcript: bool,
    /// `#R`
    silent_retried: bool,
}

pub(crate) fn run(
    env: Env,
    project: Option<PathBuf>,
    breaker: Breaker,
    capture: Box<dyn Capture>,
    tx: Sender<Cmd>,
    rx: Receiver<Cmd>,
    emit: Arc<Emit>,
) {
    match breaker.check() {
        Gate::Open => {}
        Gate::Paused(Some(message)) => return emit.send(Event::Failed { message, salvaged: None }),
        Gate::Paused(None) => return emit.send(Event::Done(None)),
    }
    let started = Instant::now();
    let chunk_tx = tx.clone();
    let recording = capture.start(
        Box::new(move |b: &[u8]| {
            let _ = chunk_tx.try_send(Cmd::Chunk(b.to_vec()));
        }),
        Box::new(move || {
            let _ = tx.try_send(Cmd::Ended);
        }),
    );
    let recording = match recording {
        Ok(r) => r,
        Err(hint) => {
            breaker.record(None);
            let message = if hint.is_empty() { CAPTURE_FAILED.to_string() } else { hint };
            return emit.send(Event::Failed { message, salvaged: None });
        }
    };
    let mut s = Session {
        language: auth::language(&env.settings, env.locale.as_deref()),
        terms: keyterms::collect(project.as_deref()),
        env,
        project,
        breaker,
        emit,
        rx,
        conn: None,
        connecting: None,
        retry: None,
        acc: String::new(),
        shown: String::new(),
        replay: Vec::new(),
        buffered: Vec::new(),
        got_chunk: false,
        had_signal: false,
        ws_connected: false,
        retried: false,
        got_transcript: false,
        silent_retried: false,
    };
    async_io::block_on(async move {
        s.connecting = Some(s.connect());
        let stop = s.record().await;
        recording.stop();
        match stop {
            Stop::Cancel => s.close_conn().await,
            Stop::Fail(message, salvaged) => {
                s.close_conn().await;
                s.emit.send(Event::Failed { message, salvaged });
            }
            Stop::Finish => s.finish(started).await,
        }
    });
}

impl Session {
    fn connect(&self) -> Connecting {
        Box::pin(stream::connect(self.env.clone(), self.language, self.terms.clone()))
    }

    async fn close_conn(&mut self) {
        if let Some(c) = self.conn.take() {
            c.close().await;
        }
    }

    /// While the key is held.
    async fn record(&mut self) -> Stop {
        loop {
            let wake = {
                let Session { rx, conn, connecting, retry, .. } = self;
                let cmd = async { Wake::Cmd(rx.recv().await.ok()) };
                let up = maybe(conn.as_mut().map(|c| async move { Wake::Conn(c.wake().await) }));
                let connected = maybe(connecting.as_mut().map(|f| async move { Wake::Connected(Box::new(f.await)) }));
                let retried = maybe(retry.as_mut().map(|t| async move {
                    t.await;
                    Wake::Retry
                }));
                or(or(cmd, up), or(connected, retried)).await
            };
            match wake {
                Wake::Cmd(None | Some(Cmd::Cancel)) => return Stop::Cancel,
                Wake::Cmd(Some(Cmd::Chunk(b))) => self.on_chunk(b, true).await,
                Wake::Cmd(Some(Cmd::Ended)) => {
                    if !self.got_chunk {
                        self.breaker.record(None);
                    }
                    return Stop::Finish;
                }
                Wake::Cmd(Some(Cmd::Release)) => return Stop::Finish,
                Wake::Conn(w) => {
                    let mut ups = Vec::new();
                    if let Some(c) = self.conn.as_mut() {
                        c.handle(w, &mut ups).await;
                    }
                    for up in ups {
                        match up {
                            Up::Transcript(text, fin) => self.on_transcript(&text, fin),
                            Up::Error(msg) => {
                                if let Some(stop) = self.on_error(msg, false).await {
                                    return stop;
                                }
                                // Retrying: the rest came from the closed connection.
                                break;
                            }
                            Up::Resolved(_) => {}
                        }
                    }
                }
                Wake::Connected(result) => {
                    self.connecting = None;
                    match *result {
                        Ok(c) => self.on_ready(c).await,
                        Err(fail) => {
                            if let Some(stop) = self.on_connect_fail(fail).await {
                                return stop;
                            }
                        }
                    }
                }
                Wake::Retry => {
                    self.retry = None;
                    self.connecting = Some(self.connect());
                }
            }
        }
    }

    async fn on_chunk(&mut self, bytes: Vec<u8>, show: bool) {
        self.got_chunk = true;
        let lvl = level(&bytes);
        if lvl > SIGNAL {
            self.had_signal = true;
        }
        self.replay.push(bytes.clone());
        match self.conn.as_mut() {
            Some(c) => c.send_audio(bytes).await,
            None => self.buffered.push(bytes),
        }
        if show {
            self.emit.send(Event::Level(lvl));
        }
    }

    /// `onReady`: the buffered audio goes out in frames of at most 32000 bytes.
    async fn on_ready(&mut self, mut conn: Conn) {
        self.ws_connected = true;
        let buffered = std::mem::take(&mut self.buffered);
        for frame in stream::coalesce(&buffered) {
            conn.send_audio(frame).await;
        }
        self.conn = Some(conn);
    }

    fn show(&mut self, text: String) {
        if text != self.shown {
            self.shown = text.clone();
            self.emit.send(Event::Interim(text));
        }
    }

    /// `onTranscript`.
    fn on_transcript(&mut self, text: &str, fin: bool) {
        self.got_transcript = true;
        self.breaker.clear();
        let text = text.trim();
        if fin {
            if !text.is_empty() {
                if !self.acc.is_empty() {
                    self.acc.push(' ');
                }
                self.acc.push_str(text);
                self.show(self.acc.clone());
            }
        } else {
            let all = match (self.acc.is_empty(), text.is_empty()) {
                (true, _) => text.to_string(),
                (false, true) => self.acc.clone(),
                (false, false) => format!("{} {text}", self.acc),
            };
            self.show(all);
        }
    }

    /// `onError` while recording: one retry of a non-fatal error before any text, otherwise the end of the hold.
    async fn on_error(&mut self, msg: String, fatal: bool) -> Option<Stop> {
        if !fatal && !self.got_transcript && !self.retried {
            self.retried = true;
            self.close_conn().await;
            self.retry = Some(Timer::after(RETRY_DELAY));
            return None;
        }
        if !self.got_transcript {
            self.breaker.record(None);
        }
        let salvaged = self.acc.trim();
        let salvaged = (!salvaged.is_empty()).then(|| salvaged.to_string());
        Some(Stop::Fail(format!("Voice stream error: {msg}"), salvaged))
    }

    async fn on_connect_fail(&mut self, fail: ConnectFail) -> Option<Stop> {
        match fail {
            ConnectFail::Auth(text) => Some(Stop::Fail(text.to_string(), None)),
            ConnectFail::Rejected(code) => {
                self.on_error(format!("WebSocket upgrade rejected with HTTP {code}"), (400..500).contains(&code)).await
            }
            ConnectFail::Error(e) => self.on_error(format!("Voice stream connection error: {e}"), false).await,
            ConnectFail::Exception => {
                self.breaker.record(None);
                Some(Stop::Fail(CONNECTION_FAILED.to_string(), None))
            }
        }
    }

    /// `finishRecording` (`#g`): finalize, the silent-drop replay, the result.
    async fn finish(mut self, started: Instant) {
        let held = started.elapsed();
        // Chunks the capture delivered before it stopped still go out before `CloseStream`.
        while let Ok(cmd) = self.rx.try_recv() {
            match cmd {
                Cmd::Chunk(b) => self.on_chunk(b, false).await,
                Cmd::Cancel => return self.close_conn().await,
                Cmd::Ended | Cmd::Release => {}
            }
        }
        self.connecting = None;
        self.retry = None;
        let reason = match self.conn.take() {
            Some(conn) => match self.finalize(conn).await {
                Some(r) => Some(r),
                None => return,
            },
            None => None,
        };
        if reason == Some(Reason::NoData)
            && self.had_signal
            && self.ws_connected
            && self.acc.trim().is_empty()
            && !self.silent_retried
            && !self.replay.is_empty()
        {
            self.silent_retried = true;
            self.close_conn().await;
            if or_cancel(&self.rx, Timer::after(RETRY_DELAY)).await.is_none() {
                return;
            }
            self.language = auth::language(&self.env.settings, self.env.locale.as_deref());
            self.terms = keyterms::collect(self.project.as_deref());
            if !self.replay_all().await {
                return;
            }
        }
        self.replay.clear();
        self.close_conn().await;
        let text = self.acc.trim().to_string();
        let event = if !text.is_empty() {
            Event::Done(Some(text))
        } else if held > SHORT_HOLD {
            Event::Failed { message: no_result(self.had_signal, self.ws_connected).to_string(), salvaged: None }
        } else {
            Event::Done(None)
        };
        self.emit.send(event);
    }

    /// Finalizes the connection; it stays in `self.conn` afterwards. `None`: cancelled (connection closed).
    async fn finalize(&mut self, mut conn: Conn) -> Option<Reason> {
        let mut ups = Vec::new();
        conn.begin_finalize(&mut ups).await;
        loop {
            let mut resolved = None;
            for up in ups.drain(..) {
                match up {
                    Up::Transcript(text, fin) => self.on_transcript(&text, fin),
                    // Errors after release belong to a finished attempt (`#T` moved on).
                    Up::Error(_) => {}
                    Up::Resolved(r) => resolved = resolved.or(Some(r)),
                }
            }
            if resolved.is_some() {
                self.conn = Some(conn);
                return resolved;
            }
            match or_cancel(&self.rx, conn.wake()).await {
                Some(w) => conn.handle(w, &mut ups).await,
                None => {
                    conn.close().await;
                    return None;
                }
            }
        }
    }

    /// The silent-drop replay: every chunk again on a fresh connection, finals only. `false`: cancelled.
    async fn replay_all(&mut self) -> bool {
        let connect = stream::connect(self.env.clone(), self.language, self.terms.clone());
        let Some(result) = or_cancel(&self.rx, connect).await else { return false };
        let Ok(mut conn) = result else { return true };
        for frame in stream::coalesce(&self.replay) {
            conn.send_audio(frame).await;
        }
        let mut ups = Vec::new();
        conn.begin_finalize(&mut ups).await;
        loop {
            let mut done = false;
            for up in ups.drain(..) {
                match up {
                    Up::Transcript(text, true) => {
                        let text = text.trim();
                        if !text.is_empty() {
                            if !self.acc.is_empty() {
                                self.acc.push(' ');
                            }
                            self.acc.push_str(text);
                        }
                    }
                    Up::Transcript(_, false) => {}
                    Up::Error(_) | Up::Resolved(_) => done = true,
                }
            }
            if done {
                conn.close().await;
                return true;
            }
            match or_cancel(&self.rx, conn.wake()).await {
                Some(w) => conn.handle(w, &mut ups).await,
                None => {
                    conn.close().await;
                    return false;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_table() {
        let samples = |v: &[i16]| v.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<u8>>();
        assert_eq!(level(&[]), 0.0);
        assert_eq!(level(&[1]), 0.0);
        assert_eq!(level(&samples(&[0, 0, 0])), 0.0);
        assert!((level(&samples(&[2000, -2000])) - 1.0).abs() < 1e-6);
        assert!((level(&samples(&[500, -500])) - 0.5).abs() < 1e-6);
        assert_eq!(level(&samples(&[i16::MAX, i16::MIN])), 1.0);
    }
}
