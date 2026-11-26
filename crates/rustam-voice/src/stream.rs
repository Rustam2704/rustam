//! One connection to the speech-to-text service: translation of the `voice_stream` module of Claude Code 2.1.322.
//!
//! The JavaScript version reacts to socket callbacks; here the owner of a [`Conn`] awaits [`Conn::wake`] and feeds the
//! result to [`Conn::handle`], which reports what the callbacks of the original would have reported as [`Up`] values.

use std::future::Future;
use std::io;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_io::{Async, Timer};
use async_tungstenite::WebSocketStream;
use async_tungstenite::tungstenite::client::IntoClientRequest;
use async_tungstenite::tungstenite::http::HeaderValue;
use async_tungstenite::tungstenite::{self, Message};
use futures_lite::future::{self, or};
use futures_lite::io::{AsyncRead, AsyncWrite};
use futures_lite::StreamExt;

use crate::{Env, auth, keyterms};

const KEEP_ALIVE: &str = r#"{"type":"KeepAlive"}"#;
const CLOSE_STREAM: &str = r#"{"type":"CloseStream"}"#;
const PATH: &str = "/api/ws/speech_to_text/voice_stream";
const KEEP_ALIVE_EVERY: Duration = Duration::from_millis(8000);
const SAFETY: Duration = Duration::from_millis(5000);
const NO_DATA: Duration = Duration::from_millis(1500);
/// Audio sent in one go is cut into frames of at most this many bytes.
pub(crate) const MAX_FRAME: usize = 32000;

trait IoStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> IoStream for T {}
type Ws = WebSocketStream<Box<dyn IoStream>>;

/// Why a connection could not be opened.
#[derive(Debug)]
pub(crate) enum ConnectFail {
    /// No usable sign-in: the text to show.
    Auth(&'static str),
    /// The service refused the upgrade with this HTTP status.
    Rejected(u16),
    /// Name lookup, TCP, TLS or handshake failed.
    Error(String),
    /// The request could not even be built.
    Exception,
}

/// How a `finalize` ended (the strings of the original, for logs and tests).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    Endpoint,
    NoData,
    Safety,
    WsClose,
    AlreadyClosed,
}

/// What the connection reports to its owner (the `onTranscript` / `onError` callbacks and the finalize promise).
#[derive(Debug)]
pub(crate) enum Up {
    Transcript(String, bool),
    Error(String),
    Resolved(Reason),
}

/// What woke the connection.
pub(crate) enum Wake {
    Msg(Option<Result<Message, tungstenite::Error>>),
    KeepAlive,
    Safety,
    NoData,
}

/// An open (or server-closed) connection.
pub(crate) struct Conn {
    ws: Ws,
    /// The socket is open (`readyState === OPEN`).
    open: bool,
    /// `CloseStream` was sent or the client closed (`S`).
    closing: bool,
    /// `finalize` was called (`g`).
    finalizing: bool,
    /// A `finalize` waits for its resolution (`_` is set).
    resolving: bool,
    /// The text of the current phrase not yet reported as final (`l`).
    pending: String,
    keep_alive: Option<Timer>,
    safety: Option<Timer>,
    no_data: Option<Timer>,
}

fn tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
            let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .expect("ring supports the default TLS versions")
                .with_root_certificates(roots)
                .with_no_client_auth();
            Arc::new(config)
        })
        .clone()
}

/// The service address: `https://` becomes `wss://`, `http://` becomes `ws://`.
fn ws_base(base: &str) -> String {
    base.replacen("https://", "wss://", 1).replacen("http://", "ws://", 1)
}

/// Name lookup on its own short thread, so the event loop of the dictation is not blocked.
async fn resolve(host: String, port: u16) -> io::Result<Vec<SocketAddr>> {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::Builder::new().name("rustam-voice-dns".into()).spawn(move || {
        let _ = tx.send_blocking((host.as_str(), port).to_socket_addrs().map(|a| a.collect::<Vec<_>>()));
    })?;
    rx.recv().await.unwrap_or_else(|_| Err(io::Error::other("name lookup ended without an answer")))
}

async fn tcp(addrs: Vec<SocketAddr>) -> io::Result<Async<TcpStream>> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no address for the host");
    for addr in addrs {
        match Async::<TcpStream>::connect(addr).await {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Opens a connection (`Z9o`): reads the sign-in, builds the address and headers, connects, sends the first
/// `KeepAlive` and starts the periodic one.
///
/// The original adds `forward_interims=typed` only behind a feature gate that is off unless Anthropic turns it on
/// (`tengu_brick_follow`, or `CLAUDE_CODE_VOICE_FORWARD_INTERIMS_TYPED` set), so it is not sent: with it the service
/// would give the current phrase as `TranscriptInterim` rather than `TranscriptText`, and both are read alike here
/// and there.
pub(crate) async fn connect(env: Env, language: &'static str, terms: Vec<String>) -> Result<Conn, ConnectFail> {
    let token = auth::read_token(&env.credentials).map_err(ConnectFail::Auth)?;
    let url = format!(
        "{}{PATH}?encoding=linear16&sample_rate=16000&channels=1&endpointing_ms=300&utterance_end_ms=1000\
         &language={language}&use_conversation_engine=true",
        ws_base(&env.base_url)
    );
    let mut req = url.as_str().into_client_request().map_err(|_| ConnectFail::Exception)?;
    let headers = req.headers_mut();
    headers.insert("Authorization", HeaderValue::from_str(&token.bearer()).map_err(|_| ConnectFail::Exception)?);
    let agent = format!("claude-cli/{} (external, cli)", auth::version(&env.claude));
    headers.insert("User-Agent", HeaderValue::from_str(&agent).map_err(|_| ConnectFail::Exception)?);
    headers.insert("x-app", HeaderValue::from_static("cli"));
    headers.insert("anthropic-client-platform", HeaderValue::from_static("claude_code_cli"));
    if !terms.is_empty() {
        let value = keyterms::header(&terms);
        if !value.is_empty() {
            headers.insert("x-config-keyterms", HeaderValue::from_str(&value).map_err(|_| ConnectFail::Exception)?);
        }
    }
    drop(token);

    let uri = req.uri().clone();
    let tls = uri.scheme_str() == Some("wss");
    let host = uri.host().ok_or(ConnectFail::Exception)?.trim_start_matches('[').trim_end_matches(']').to_string();
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let fail = |e: io::Error| ConnectFail::Error(e.to_string());
    let addrs = resolve(host.clone(), port).await.map_err(fail)?;
    let stream = tcp(addrs).await.map_err(fail)?;
    let io: Box<dyn IoStream> = if tls {
        let name = rustls::pki_types::ServerName::try_from(host).map_err(|_| ConnectFail::Exception)?;
        Box::new(futures_rustls::TlsConnector::from(tls_config()).connect(name, stream).await.map_err(fail)?)
    } else {
        Box::new(stream)
    };
    let ws = match async_tungstenite::client_async(req, io).await {
        Ok((ws, _)) => ws,
        Err(tungstenite::Error::Http(resp)) => return Err(ConnectFail::Rejected(resp.status().as_u16())),
        Err(e) => return Err(ConnectFail::Error(e.to_string())),
    };
    let mut conn = Conn {
        ws,
        open: true,
        closing: false,
        finalizing: false,
        resolving: false,
        pending: String::new(),
        keep_alive: Some(Timer::interval(KEEP_ALIVE_EVERY)),
        safety: None,
        no_data: None,
    };
    conn.send_text(KEEP_ALIVE).await;
    Ok(conn)
}

pub(crate) async fn maybe<F: Future>(f: Option<F>) -> F::Output {
    match f {
        Some(f) => f.await,
        None => future::pending().await,
    }
}

impl Conn {
    async fn send_text(&mut self, text: &'static str) {
        if self.open {
            let _ = self.ws.send(Message::text(text)).await;
        }
    }

    /// Sends one audio frame (`send`); dropped when the socket is not open or `CloseStream` was sent.
    pub(crate) async fn send_audio(&mut self, bytes: Vec<u8>) {
        if self.open && !self.closing {
            let _ = self.ws.send(Message::binary(bytes)).await;
        }
    }

    /// Waits for the next message or timer of this connection.
    pub(crate) async fn wake(&mut self) -> Wake {
        let Conn { ws, open, keep_alive, safety, no_data, .. } = self;
        let msg = maybe(open.then_some(async move { Wake::Msg(ws.next().await) }));
        let tick = maybe(keep_alive.as_mut().map(|t| async move {
            t.next().await;
            Wake::KeepAlive
        }));
        let safe = maybe(safety.as_mut().map(|t| async move {
            t.await;
            Wake::Safety
        }));
        let nodata = maybe(no_data.as_mut().map(|t| async move {
            t.await;
            Wake::NoData
        }));
        or(or(msg, tick), or(safe, nodata)).await
    }

    /// Acts on what woke the connection; what the original's callbacks would report goes to `out`.
    pub(crate) async fn handle(&mut self, wake: Wake, out: &mut Vec<Up>) {
        match wake {
            Wake::Msg(Some(Ok(Message::Text(text)))) => self.on_text(text.as_str(), out),
            Wake::Msg(Some(Ok(Message::Close(frame)))) => {
                let (code, reason) = frame.map_or((1005, String::new()), |f| (u16::from(f.code), f.reason.to_string()));
                self.on_close(code, &reason, out);
            }
            Wake::Msg(Some(Ok(_))) => {}
            Wake::Msg(Some(Err(e))) => {
                self.promote(out);
                if !self.finalizing {
                    out.push(Up::Error(format!("Voice stream connection error: {e}")));
                }
                self.on_close(1006, "", out);
            }
            Wake::Msg(None) => self.on_close(1006, "", out),
            Wake::KeepAlive => self.send_text(KEEP_ALIVE).await,
            Wake::Safety => self.resolve(Reason::Safety, out),
            Wake::NoData => self.resolve(Reason::NoData, out),
        }
    }

    /// Reports the unreported phrase as final (`A`).
    fn promote(&mut self, out: &mut Vec<Up>) {
        if !self.pending.is_empty() {
            out.push(Up::Transcript(std::mem::take(&mut self.pending), true));
        }
    }

    /// Resolves a waiting `finalize` once (`_`).
    fn resolve(&mut self, reason: Reason, out: &mut Vec<Up>) {
        if !self.resolving {
            return;
        }
        self.resolving = false;
        self.safety = None;
        self.no_data = None;
        self.promote(out);
        out.push(Up::Resolved(reason));
    }

    fn on_text(&mut self, text: &str, out: &mut Vec<Up>) {
        let Ok(msg) = serde_json::from_str::<serde_json::Value>(text) else { return };
        match msg["type"].as_str() {
            Some("TranscriptInterim" | "TranscriptText") => {
                if self.closing {
                    self.no_data = None;
                }
                if let Some(data) = msg["data"].as_str().filter(|d| !d.is_empty()) {
                    self.pending = data.to_string();
                    out.push(Up::Transcript(data.to_string(), false));
                }
            }
            Some("TranscriptEndpoint") => {
                self.promote(out);
                if self.closing {
                    self.resolve(Reason::Endpoint, out);
                }
            }
            Some("TranscriptError") => {
                let text = msg["description"]
                    .as_str()
                    .or_else(|| msg["error_code"].as_str())
                    .unwrap_or("unknown transcription error")
                    .to_string();
                self.promote(out);
                if !self.finalizing {
                    out.push(Up::Error(text));
                }
            }
            Some("error") => {
                let text = msg["message"].as_str().map(str::to_string).unwrap_or_else(|| {
                    let keys: Vec<&str> = msg.as_object().map(|o| o.keys().map(String::as_str).collect()).unwrap_or_default();
                    format!("unstructured error frame (keys: {})", keys.join(", "))
                });
                self.promote(out);
                if !self.finalizing {
                    out.push(Up::Error(text));
                }
            }
            _ => {}
        }
    }

    fn on_close(&mut self, code: u16, reason: &str, out: &mut Vec<Up>) {
        self.open = false;
        self.keep_alive = None;
        self.promote(out);
        self.resolve(Reason::WsClose, out);
        if !self.finalizing && code != 1000 && code != 1005 {
            let reason = if reason.is_empty() { String::new() } else { format!(" \u{2014} {reason}") };
            out.push(Up::Error(format!("Connection closed: code {code}{reason}")));
        }
    }

    /// Starts `finalize`: arms the safety and no-data timers and sends `CloseStream`. The end comes as
    /// `Up::Resolved` (immediately when the connection is already finalizing or closed).
    pub(crate) async fn begin_finalize(&mut self, out: &mut Vec<Up>) {
        if self.finalizing || self.closing {
            out.push(Up::Resolved(Reason::AlreadyClosed));
            return;
        }
        self.finalizing = true;
        self.resolving = true;
        self.safety = Some(Timer::after(SAFETY));
        self.no_data = Some(Timer::after(NO_DATA));
        if !self.open {
            self.resolve(Reason::AlreadyClosed, out);
            return;
        }
        self.closing = true;
        self.send_text(CLOSE_STREAM).await;
    }

    /// Closes from this side (`close`).
    pub(crate) async fn close(mut self) {
        self.closing = true;
        self.keep_alive = None;
        if self.open {
            self.open = false;
            let _ = self.ws.close(None).await;
        }
    }
}

/// Joins chunks into frames of at most [`MAX_FRAME`] bytes (a single larger chunk stays whole), as the original does
/// for audio buffered before the socket was ready.
pub(crate) fn coalesce(chunks: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut frames: Vec<Vec<u8>> = Vec::new();
    let mut size = 0;
    for c in chunks {
        if frames.is_empty() || (size > 0 && size + c.len() > MAX_FRAME) {
            frames.push(Vec::with_capacity(MAX_FRAME.max(c.len())));
            size = 0;
        }
        if let Some(last) = frames.last_mut() {
            last.extend_from_slice(c);
        }
        size += c.len();
    }
    frames
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesce_table() {
        let sizes = |chunks: &[usize]| {
            let v: Vec<Vec<u8>> = chunks.iter().map(|n| vec![0u8; *n]).collect();
            coalesce(&v).iter().map(Vec::len).collect::<Vec<_>>()
        };
        assert_eq!(sizes(&[]), Vec::<usize>::new());
        assert_eq!(sizes(&[3200; 10]), vec![32000]);
        assert_eq!(sizes(&[3200; 11]), vec![32000, 3200]);
        assert_eq!(sizes(&[40000, 100]), vec![40000, 100]);
        assert_eq!(sizes(&[100, 40000, 100]), vec![100, 40000, 100]);
    }

    #[test]
    fn base_table() {
        assert_eq!(ws_base("https://api.anthropic.com"), "wss://api.anthropic.com");
        assert_eq!(ws_base("http://127.0.0.1:9"), "ws://127.0.0.1:9");
    }
}
