//! The network behind [`Transport`]: HTTPS through `ureq` over rustls (the `ring` provider), and `file://` for a stand's
//! local feed and archive.
//!
//! Trust is the system's certificate store, which follows `SSL_CERT_FILE` and `SSL_CERT_DIR` as `curl` does. When that
//! store gives no certificate at all, the roots compiled into `ureq` are used instead. The proxy is the environment's
//! (`ureq`'s default); redirects are followed (GitHub sends a download through two hops), but from an `https://`
//! address never to `http://`. The clocks are the connect time, the time without a byte, and the budget of the whole
//! call that the caller names: a peer that drips a byte now and then ends at that budget. A cut download is continued
//! with a `Range` request; the body tells where it really begins (a server that ignores ranges sends the whole file).

use crate::feed::{Transport, Trouble};
use std::fs::File;
use std::fmt;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::time::Duration;
use ureq::tls::{Certificate, RootCerts, TlsConfig};

/// A connection must be made within this.
const CONNECT: Duration = Duration::from_secs(15);
/// A transfer in which no byte arrives for this long has stalled.
const READ_GAP: Duration = Duration::from_secs(30);

/// The transport of the program.
pub struct Net {
    agent: ureq::Agent,
    headers: Option<OriginHeaders>,
    /// Shortens every call's budget to this (tests only; the program leaves it empty).
    cap: Option<Duration>,
}

struct OriginHeaders {
    origin: String,
    headers: Vec<(String, String)>,
}

impl fmt::Debug for OriginHeaders {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OriginHeaders")
            .field("origin", &self.origin)
            .field("names", &self.headers.iter().map(|(name, _)| name).collect::<Vec<_>>())
            .finish()
    }
}

impl fmt::Debug for Net {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Net").field("headers", &self.headers).field("cap", &self.cap).finish()
    }
}

/// The header names `Net::with_headers` takes: the one a redirect never carries on, and one that holds no secret.
const HEADER_NAMES: [&str; 2] = ["Authorization", "Accept"];

/// A complete origin prefix: only HTTPS, with a local HTTP exception for tests.
fn valid_origin(origin: &str, local_http: bool) -> bool {
    let host = if let Some(host) = origin.strip_prefix("https://") {
        host
    } else if local_http {
        let Some(host) = origin.strip_prefix("http://127.0.0.1:") else { return false };
        let Some(port) = host.strip_suffix('/') else { return false };
        return !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok_and(|port| port > 0);
    } else {
        return false;
    };
    let Some(host) = host.strip_suffix('/') else { return false };
    if host.is_empty() || host.contains(['/', '@', '?', '#']) || host.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control()) {
        return false;
    }
    let uri = format!("https://{host}/");
    uri.parse::<ureq::http::Uri>().is_ok_and(|uri| uri.authority().is_some_and(|authority| authority.as_str() == host))
}

impl Net {
    /// An agent that trusts the system's certificates and uses the environment's proxy.
    pub fn new(agent: &str) -> Net { Net::with(READ_GAP, roots_of(&rustls_native_certs::load_native_certs().certs), true, agent) }

    fn with(read_gap: Duration, roots: RootCerts, env_proxy: bool, agent: &str) -> Net {
        let tls = TlsConfig::builder().root_certs(roots).build();
        let mut config = ureq::Agent::config_builder()
            .user_agent(agent)
            // Never forwards Authorization, including a redirect to another origin.
            .redirect_auth_headers(ureq::config::RedirectAuthHeaders::Never)
            .tls_config(tls)
            .timeout_connect(Some(CONNECT))
            .timeout_per_read(Some(read_gap))
            .timeout_global(None);
        if !env_proxy { config = config.proxy(None) }
        Net { agent: config.build().into(), headers: None, cap: None }
    }

    /// Adds request headers for ONE origin (`https://<host>/`): a request carries them exactly when its URL starts
    /// with that origin. Only two names are taken, and any other is an error here, because of what a redirect does:
    /// `Authorization` — the one place for a secret: the agent never sends it on after a redirect, to any origin
    /// (`RedirectAuthHeaders::Never`), so a download that GitHub's API redirects to its storage host arrives there
    /// without it; `Accept` — not a secret, and it IS sent on after a redirect, as every other header would be:
    /// that is why a key under any other name (`X-Api-Key`, `Private-Token`, …) is refused instead of leaked.
    pub fn with_headers(mut self, origin: &str, headers: &[(&str, &str)]) -> Result<Net, String> {
        if !valid_origin(origin, cfg!(test)) { return Err("The header origin must be a complete HTTPS origin ending in /".into()) }
        if let Some((name, _)) = headers.iter().find(|(name, _)| !HEADER_NAMES.iter().any(|known| name.eq_ignore_ascii_case(known))) {
            // a name is not a secret; the value is never shown
            let shown: String = name.chars().filter(|c| c.is_ascii_graphic()).take(40).collect();
            return Err(format!("The request header {shown:?} is not one that may be set (only {})", HEADER_NAMES.join(" and ")));
        }
        if headers.iter().any(|(name, value)| name.chars().any(char::is_control) || value.chars().any(char::is_control)) {
            return Err("A request header name or value contains a control character".into());
        }
        if headers.iter().any(|(name, value)| {
            ureq::http::HeaderName::from_bytes(name.as_bytes()).is_err() || ureq::http::HeaderValue::from_str(value).is_err()
        }) {
            return Err("A request header name or value is invalid".into());
        }
        self.headers = Some(OriginHeaders {
            origin: origin.to_string(),
            headers: headers.iter().map(|(name, value)| ((*name).to_string(), (*value).to_string())).collect(),
        });
        Ok(self)
    }

    /// The same, with every call's budget cut to `cap` at most: a test does not wait 30 s for a verdict.
    #[cfg(test)]
    fn capped(mut self, cap: Duration) -> Net {
        self.cap = Some(cap);
        self
    }
}

/// A local file for reading: opened without blocking (a pipe nobody writes to would block `open` for ever) and only
/// when it is a regular file.
fn open_regular(path: &str) -> Result<File, Trouble> {
    let other = |error: &dyn std::fmt::Display| Trouble::Other(format!("{path}: {error}"));
    let file = std::fs::OpenOptions::new().read(true).custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32).open(path).map_err(|e| other(&e))?;
    let kind = file.metadata().map_err(|e| other(&e))?.file_type();
    if kind.is_file() { Ok(file) } else {
        let what = if kind.is_dir() { "a folder" } else if kind.is_fifo() { "a pipe" } else { "not a regular file" };
        Err(other(&format!("{what}, not a file")))
    }
}

/// The system's certificates as the trust store; none at all means `ureq`'s own roots.
fn roots_of<C: AsRef<[u8]>>(certs: &[C]) -> RootCerts {
    if certs.is_empty() { return RootCerts::WebPki }
    let certs: Vec<Certificate<'static>> = certs.iter().map(|der| Certificate::from_der(der.as_ref()).to_owned()).collect();
    RootCerts::new_with_certs(&certs)
}

fn offline(why: impl ToString) -> Trouble { Trouble::Offline(why.to_string()) }

/// What an `io::Error` of the connection means for the user.
fn io_trouble(error: &io::Error) -> Trouble {
    use io::ErrorKind::*;
    match error.kind() {
        // rustls reports a certificate it does not accept as invalid data
        InvalidData => Trouble::Untrusted(error.to_string()),
        ConnectionRefused | ConnectionReset | ConnectionAborted | NotConnected | TimedOut | HostUnreachable
        | NetworkUnreachable | NetworkDown | UnexpectedEof | BrokenPipe | AddrNotAvailable => offline(error),
        // a failed name lookup has no kind of its own
        _ if error.to_string().contains("lookup address") => offline(error),
        _ => Trouble::Other(error.to_string()),
    }
}

fn trouble_of(error: &ureq::Error) -> Trouble {
    use ureq::Error::*;
    match error {
        StatusCode(status) => Trouble::Refused(*status),
        Timeout(ureq::Timeout::Global) => Trouble::Slow,
        Timeout(_)| HostNotFound | ConnectionFailed | BodyStalled => offline(error),
        BodyExceedsLimit(_) => Trouble::TooBig,
        Io(error) => io_trouble(error),
        Rustls(_) => Trouble::Untrusted(error.to_string()),
        other => Trouble::Other(other.to_string()),
    }
}

/// An error read from the body: `ureq` wraps its own error in an `io::Error`.
fn read_trouble(error: &io::Error) -> Trouble {
    match error.get_ref().and_then(|inner| inner.downcast_ref::<ureq::Error>()) {
        Some(inner) => trouble_of(inner),
        None => io_trouble(error),
    }
}

type Sink<'a> = &'a mut dyn FnMut(&[u8]) -> io::Result<()>;

/// Reads `reader` to its end into `sink`; `limit` bytes are the most the sink is given.
fn drain(reader: &mut dyn Read, limit: u64, sink: Sink, on_error: &dyn Fn(&io::Error) -> Trouble) -> Result<(), Trouble> {
    let (mut total, mut buffer) = (0u64, vec![0u8; 32 * 1024]);
    loop {
        let got = match reader.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(got) => got,
            Err(error) => return Err(on_error(&error)),
        };
        let room = limit - total;
        let kept = (got as u64).min(room) as usize;
        sink(&buffer[..kept]).map_err(|error| Trouble::Other(error.to_string()))?;
        if kept < got { return Err(Trouble::TooBig) }
        total += got as u64;
    }
}

fn wrong_range(why: &str) -> Trouble { Trouble::Other(format!("the server answered the range wrongly ({why})")) }

/// The first number of a `Content-Range: bytes 100-199/200`; `None` for any other form (`bytes */200`).
fn range_start(value: &str) -> Option<u64> { value.trim().strip_prefix("bytes ")?.split('-').next()?.trim().parse().ok() }

impl Transport for Net {
    fn get(&self, url: &str, limit: u64, within: Duration, sink: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<(), Trouble> {
        self.get_from(url, 0, limit, within, &mut |_| Ok(()), sink)
    }

    fn get_from(
        &self,
        url: &str,
        from: u64,
        limit: u64,
        within: Duration,
        start: &mut dyn FnMut(u64) -> io::Result<()>,
        sink: &mut dyn FnMut(&[u8]) -> io::Result<()>,
    ) -> Result<(), Trouble> {
        let started = |at: u64, start: &mut dyn FnMut(u64) -> io::Result<()>| start(at).map_err(|error| Trouble::Other(error.to_string()));
        // a body that begins at 0 is the whole file: `from` bytes more than the tail that was asked for
        let whole = limit.saturating_add(from);
        if let Some(path) = url.strip_prefix("file://") {
            let mut file = open_regular(path)?;
            let length = file.metadata().map_err(|e| Trouble::Other(format!("{path}: {e}")))?.len();
            let at = if from > 0 && from <= length { from } else { 0 };
            if at > 0 { file.seek(SeekFrom::Start(at)).map_err(|e| Trouble::Other(format!("{path}: {e}")))?; }
            started(at, start)?;
            return drain(&mut file, if at == 0 { whole } else { limit }, sink, &|error| Trouble::Other(error.to_string()));
        }
        let within = self.cap.map_or(within, |cap| cap.min(within));
        let mut builder = self.agent.get(url);
        if let Some(headers) = self.headers.as_ref().filter(|headers| url.starts_with(&headers.origin)) {
            for (name, value) in &headers.headers { builder = builder.header(name.as_str(), value.as_str()); }
        }
        if from > 0 { builder = builder.header("Range", format!("bytes={from}-")) }
        let request = builder.config().timeout_global(Some(within)).https_only(url.starts_with("https://")).build();
        let mut response = request.call().map_err(|error| match error {
            ureq::Error::StatusCode(416) if from > 0 => wrong_range("the part is beyond the file"),
            error => trouble_of(&error),
        })?;
        let at = if response.status().as_u16() == 206 {
            let first = response.headers().get("content-range").and_then(|value| value.to_str().ok()).and_then(range_start);
            match first {
                Some(first) if from > 0 && first == from => from,
                _ => return Err(wrong_range("it began somewhere else")),
            }
        } else {
            0
        };
        started(at, start)?;
        let limit = if at == 0 { whole } else { limit };
        let mut reader = response.body_mut().with_config().limit(limit).reader();
        drain(&mut reader, limit, sink, &read_trouble)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustam_testdir::TestDir;
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};

    /// What the test server answers to one request.
    enum Reply {
        Status(u16),
        Body(Vec<u8>),
        Redirect(String),
        /// Accepts, reads the request, says nothing for this long.
        Silent(Duration),
    }

    /// Answers `count` requests, one thread, one request per connection; returns the port.
    fn serve(count: usize, answer: impl Fn(&str) -> Reply + Send + 'static) -> u16 {
        serve_request(count, move |request| answer(&request.path))
    }

    struct Request {
        path: String,
        headers: Vec<(String, String)>,
    }

    fn serve_request(count: usize, answer: impl Fn(&Request) -> Reply + Send + 'static) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(count) {
                let Ok(mut stream) = stream else { continue };
                let request = read_request(&mut stream);
                let (status, body, location) = match answer(&request) {
                    Reply::Status(status) => (status, Vec::new(), None),
                    Reply::Body(body) => (200, body, None),
                    Reply::Redirect(location) => (302, Vec::new(), Some(location)),
                    Reply::Silent(time) => {
                        std::thread::sleep(time);
                        continue;
                    }
                };
                let location = location.map_or(String::new(), |url| format!("Location: {url}\r\n"));
                let head = format!("HTTP/1.1 {status} X\r\n{location}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                // the client may have gone already (a body over its limit): nothing to report
                let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(&body));
            }
        });
        port
    }

    /// The request's path and headers.
    fn read_request(stream: &mut TcpStream) -> Request {
        let mut text = Vec::new();
        let mut byte = [0u8; 1];
        while !text.ends_with(b"\r\n\r\n") && stream.read(&mut byte).is_ok_and(|got| got == 1) { text.push(byte[0]) }
        let text = String::from_utf8_lossy(&text).into_owned();
        let mut lines = text.lines();
        let path = lines.next().unwrap_or("").split(' ').nth(1).unwrap_or("").to_string();
        let headers = lines.filter_map(|line| line.split_once(':').map(|(name, value)| (name.to_string(), value.trim().to_string()))).collect();
        Request { path, headers }
    }

    fn plain(read_gap: Duration) -> Net { Net::with(read_gap, RootCerts::WebPki, false, &format!("rustam/{}", env!("CARGO_PKG_VERSION"))) }

    fn collect(net: &Net, url: &str, limit: u64) -> (Result<(), Trouble>, Vec<u8>) {
        let mut got = Vec::new();
        let result = net.get(url, limit, Duration::from_secs(60), &mut |chunk| {
            got.extend_from_slice(chunk);
            Ok(())
        });
        (result, got)
    }

    /// The server is told exactly the agent text the caller gave; rustam's is `rustam/<the workspace's version>`.
    #[test]
    fn the_user_agent_sent_is_the_one_given() {
        let agent = crate::app::RUSTAM.user_agent(&rustam_build::Build::own());
        assert_eq!(agent, format!("rustam/{}", env!("CARGO_PKG_VERSION")));
        let (sent, received) = std::sync::mpsc::channel();
        let port = serve_request(1, move |request| {
            sent.send(request.headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("user-agent")).map(|(_, value)| value.clone())).unwrap();
            Reply::Body(b"ok".to_vec())
        });
        let net = Net::with(READ_GAP, RootCerts::WebPki, false, &agent);
        assert_eq!(collect(&net, &format!("http://127.0.0.1:{port}/"), 10).0, Ok(()));
        assert_eq!(received.recv().unwrap(), Some(agent));
    }

    #[test]
    fn unchanged_request_header_names() {
        let (sent, received) = std::sync::mpsc::channel();
        let port = serve_request(1, move |request| {
            sent.send(request.headers.iter().map(|(name, _)| name.to_ascii_lowercase()).collect::<Vec<_>>()).unwrap();
            Reply::Body(b"ok".to_vec())
        });
        let (result, body) = collect(&plain(READ_GAP), &format!("http://127.0.0.1:{port}/"), 10);
        assert_eq!(result, Ok(()));
        assert_eq!(body, b"ok");
        let mut names = received.recv().unwrap();
        names.sort();
        assert_eq!(names, ["accept", "host", "user-agent"]);
    }

    #[test]
    fn headers_go_only_to_the_named_origin_on_direct_requests() {
        const SECRET: &str = "token-value-secret";
        let (sent, received) = std::sync::mpsc::channel();
        let first = sent.clone();
        let origin_port = serve_request(1, move |request| {
            first.send(request.headers.iter().any(|(name, value)| name.eq_ignore_ascii_case("authorization") && value == SECRET)).unwrap();
            Reply::Body(b"first".to_vec())
        });
        let other_port = serve_request(1, move |request| {
            sent.send(request.headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("authorization"))).unwrap();
            Reply::Body(b"second".to_vec())
        });
        let origin = format!("http://127.0.0.1:{origin_port}/");
        let net = plain(READ_GAP).with_headers(&origin, &[("Authorization", SECRET)]).unwrap();
        assert!(!format!("{net:?}").contains(SECRET));
        let (result, body) = collect(&net, &format!("{origin}first"), 10);
        assert!(!format!("{result:?}").contains(SECRET));
        assert_eq!((result, body), (Ok(()), b"first".to_vec()));
        let (result, body) = collect(&net, &format!("http://127.0.0.1:{other_port}/second"), 10);
        assert!(!format!("{result:?}").contains(SECRET));
        assert_eq!((result, body), (Ok(()), b"second".to_vec()));
        assert!(received.recv().unwrap());
        assert!(!received.recv().unwrap());
    }

    #[test]
    fn authorization_does_not_cross_a_redirect_to_another_origin() {
        const SECRET: &str = "token-value-secret";
        let (sent, received) = std::sync::mpsc::channel();
        let destination = serve_request(1, move |request| {
            sent.send(request.headers.clone()).unwrap();
            Reply::Body(b"redirected".to_vec())
        });
        let source = serve(1, move |_| Reply::Redirect(format!("http://127.0.0.1:{destination}/final")));
        let origin = format!("http://127.0.0.1:{source}/");
        let net = plain(READ_GAP).with_headers(&origin, &[("Authorization", SECRET), ("Accept", "application/octet-stream")]).unwrap();
        assert!(!format!("{net:?}").contains(SECRET));
        let (result, body) = collect(&net, &format!("{origin}start"), 50);
        assert!(!format!("{result:?}").contains(SECRET));
        assert_eq!((result, body), (Ok(()), b"redirected".to_vec()));
        let headers = received.recv().unwrap();
        assert!(!headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("authorization")));
        // what is not a secret does cross: this is why no other name is taken
        assert!(headers.iter().any(|(name, value)| name.eq_ignore_ascii_case("accept") && value == "application/octet-stream"));
        for name in ["X-Api-Key", "Private-Token", "Proxy-Authorization", "Cookie", "X-Extra"] {
            let error = plain(READ_GAP).with_headers(&origin, &[(name, SECRET)]).unwrap_err();
            assert!(error.contains(name) && !error.contains(SECRET), "{error}");
        }
    }

    #[test]
    fn invalid_origins_and_control_characters_are_refused_without_leaking_values() {
        const SECRET: &str = "token-value-secret";
        assert!(!valid_origin("http://example.test/", false));
        for origin in ["https://example.test/path/", "https://example.test", "https://example.test//"] {
            assert!(!valid_origin(origin, true));
            let error = plain(READ_GAP).with_headers(origin, &[("Authorization", SECRET)]).unwrap_err();
            assert!(!error.contains(SECRET));
        }
        assert!(valid_origin("http://127.0.0.1:1234/", true));
        let error = plain(READ_GAP).with_headers("https://example.test/", &[("Authorization", "token-value-secret\n")]).unwrap_err();
        assert!(!error.contains(SECRET));
        let error = plain(READ_GAP).with_headers("https://example.test/", &[("Bad\nName", SECRET)]).unwrap_err();
        assert!(!error.contains(SECRET));
    }

    #[test]
    fn a_body_arrives_whole_and_a_status_is_told() {
        let body: Vec<u8> = (0..100_000u32).map(|n| (n % 251) as u8).collect();
        let sent = body.clone();
        let port = serve(2, move |path| if path == "/there" { Reply::Body(sent.clone()) } else { Reply::Status(404) });
        let net = plain(READ_GAP);
        let (result, got) = collect(&net, &format!("http://127.0.0.1:{port}/there"), 100_000);
        assert_eq!(result, Ok(()));
        assert_eq!(got, body);
        let (result, got) = collect(&net, &format!("http://127.0.0.1:{port}/missing"), 100_000);
        assert_eq!(result, Err(Trouble::Refused(404)));
        assert!(got.is_empty());
    }

    #[test]
    fn a_body_over_the_limit_stops_at_the_limit() {
        let port = serve(1, |_| Reply::Body(vec![7u8; 100_000]));
        let (result, got) = collect(&plain(READ_GAP), &format!("http://127.0.0.1:{port}/big"), 40_000);
        assert_eq!(result, Err(Trouble::TooBig));
        assert!(got.len() <= 40_000, "the sink got {} bytes", got.len());
    }

    #[test]
    fn a_body_exactly_the_limit_passes() {
        let port = serve(1, |_| Reply::Body(vec![7u8; 40_000]));
        let (result, got) = collect(&plain(READ_GAP), &format!("http://127.0.0.1:{port}/exact"), 40_000);
        assert_eq!((result, got.len()), (Ok(()), 40_000));
    }

    #[test]
    fn a_port_nobody_listens_on_is_offline() {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (result, got) = collect(&plain(READ_GAP), &format!("http://127.0.0.1:{port}/"), 10);
        assert!(matches!(result, Err(Trouble::Offline(_))), "{result:?}");
        assert!(got.is_empty());
    }

    #[test]
    fn a_server_that_says_nothing_is_offline_after_the_read_gap() {
        let port = serve(1, |_| Reply::Silent(Duration::from_secs(2)));
        let started = std::time::Instant::now();
        let (result, _) = collect(&plain(Duration::from_millis(300)), &format!("http://127.0.0.1:{port}/"), 10);
        assert!(matches!(result, Err(Trouble::Offline(_))), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_peer_that_drips_a_byte_a_second_ends_at_the_budget() {
        // P5 of the security review: the gap between bytes is fine, the whole call is not
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else { return };
            let _ = read_request(&mut stream);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 65536\r\n\r\n");
            for _ in 0..30 {
                std::thread::sleep(Duration::from_secs(1));
                if stream.write_all(b" ").is_err() { return }
            }
        });
        let started = std::time::Instant::now();
        let net = plain(READ_GAP).capped(Duration::from_millis(1500));
        let (result, _) = collect(&net, &format!("http://127.0.0.1:{port}/feed"), 65536);
        assert_eq!(result, Err(Trouble::Slow));
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        // and the caller's own budget counts when it is the shorter
        let net = plain(READ_GAP);
        let silent = serve(1, |_| Reply::Silent(Duration::from_secs(3)));
        let started = std::time::Instant::now();
        let mut ignore = |_: &[u8]| Ok(());
        let result = net.get(&format!("http://127.0.0.1:{silent}/"), 10, Duration::from_millis(400), &mut ignore);
        assert!(matches!(result, Err(Trouble::Slow | Trouble::Offline(_))), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_pipe_and_a_folder_are_not_files() {
        let dir = TestDir::new("net", "special");
        let fifo = dir.join("pipe");
        rustix::fs::mknodat(rustix::fs::CWD, &fifo, rustix::fs::FileType::Fifo, rustix::fs::Mode::from_raw_mode(0o600), 0).unwrap();
        let net = plain(READ_GAP);
        let started = std::time::Instant::now();
        let (result, _) = collect(&net, &format!("file://{}", fifo.display()), 10);
        assert!(matches!(result, Err(Trouble::Other(_))), "{result:?}");
        let (result, _) = collect(&net, &format!("file://{}", dir.path().display()), 10);
        assert!(matches!(result, Err(Trouble::Other(_))), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_failing_sink_is_other() {
        let port = serve(1, |_| Reply::Body(vec![1; 10]));
        let result = plain(READ_GAP).get(&format!("http://127.0.0.1:{port}/"), 100, Duration::from_secs(60), &mut |_| Err(io::Error::other("disk full")));
        assert_eq!(result, Err(Trouble::Other("disk full".into())));
    }

    #[test]
    fn a_local_file_is_read_with_the_same_limit() {
        let dir = TestDir::new("net", "file");
        std::fs::write(dir.join("a"), vec![9u8; 5000]).unwrap();
        let url = format!("file://{}", dir.join("a").display());
        let net = plain(READ_GAP);
        let (result, got) = collect(&net, &url, 5000);
        assert_eq!((result, got.len()), (Ok(()), 5000));
        let (result, got) = collect(&net, &url, 4999);
        assert_eq!(result, Err(Trouble::TooBig));
        assert_eq!(got.len(), 4999);
        let (result, _) = collect(&net, &format!("file://{}", dir.join("nothing").display()), 10);
        assert!(matches!(result, Err(Trouble::Other(_))), "{result:?}");
    }

    /// How the range server answers a `Range` request.
    #[derive(Clone, Copy)]
    enum Ranges {
        /// 206 with the right `Content-Range`.
        Honour,
        /// 200 with the whole body.
        Ignore,
        /// 206 that begins one byte after what was asked.
        Wrong,
    }

    /// Serves `body` to one request as `ranges` says; the second value is the `Range` header the request carried.
    fn serve_range(body: Vec<u8>, ranges: Ranges) -> (u16, std::sync::mpsc::Receiver<Option<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (seen, heard) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else { return };
            let mut text = Vec::new();
            let mut byte = [0u8; 1];
            while !text.ends_with(b"\r\n\r\n") && stream.read(&mut byte).is_ok_and(|got| got == 1) { text.push(byte[0]) }
            let text = String::from_utf8_lossy(&text).into_owned();
            let range = text.lines().find_map(|line| line.to_ascii_lowercase().strip_prefix("range:").map(|value| value.trim().to_string()));
            let _ = seen.send(range.clone());
            let total = body.len();
            let first: usize = range.as_deref().and_then(|r| r.strip_prefix("bytes=")?.strip_suffix('-')?.parse().ok()).unwrap_or(0);
            let (head, tail) = match (ranges, range.is_some()) {
                (Ranges::Honour, true) => (format!("HTTP/1.1 206 X\r\nContent-Range: bytes {first}-{}/{total}\r\n", total - 1), &body[first..]),
                (Ranges::Wrong, true) => (format!("HTTP/1.1 206 X\r\nContent-Range: bytes {}-{}/{total}\r\n", first + 1, total - 1), &body[first + 1..]),
                _ => ("HTTP/1.1 200 X\r\n".to_string(), &body[..]),
            };
            let head = format!("{head}Content-Length: {}\r\nConnection: close\r\n\r\n", tail.len());
            let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(tail));
        });
        (port, heard)
    }

    /// What `get_from` gave: its result, the offsets `start` was told (it must be once), the bytes.
    fn collect_from(net: &Net, url: &str, from: u64, limit: u64) -> (Result<(), Trouble>, Vec<u64>, Vec<u8>) {
        let (mut starts, mut got) = (Vec::new(), Vec::new());
        let result = net.get_from(url, from, limit, Duration::from_secs(60), &mut |at| {
            starts.push(at);
            Ok(())
        }, &mut |chunk| {
            got.extend_from_slice(chunk);
            Ok(())
        });
        (result, starts, got)
    }

    fn pattern(len: u32) -> Vec<u8> { (0..len).map(|n| (n % 251) as u8).collect() }

    #[test]
    fn a_range_answered_206_gives_the_tail_from_where_it_was_asked() {
        let body = pattern(10_000);
        let (port, heard) = serve_range(body.clone(), Ranges::Honour);
        let (result, starts, got) = collect_from(&plain(READ_GAP), &format!("http://127.0.0.1:{port}/a"), 4000, 6000);
        assert_eq!(result, Ok(()));
        assert_eq!(starts, [4000]);
        assert_eq!(got, body[4000..]);
        assert_eq!(heard.recv().unwrap().as_deref(), Some("bytes=4000-"));
    }

    #[test]
    fn a_server_without_ranges_sends_the_whole_body_and_start_says_zero() {
        let body = pattern(10_000);
        let (port, heard) = serve_range(body.clone(), Ranges::Ignore);
        // 6000 bytes were wanted after 4000: the whole file of 10 000 is within that
        let (result, starts, got) = collect_from(&plain(READ_GAP), &format!("http://127.0.0.1:{port}/a"), 4000, 6000);
        assert_eq!(result, Ok(()));
        assert_eq!(starts, [0]);
        assert_eq!(got, body);
        assert_eq!(heard.recv().unwrap().as_deref(), Some("bytes=4000-"));
        // and a body longer than that is still too big
        let (port, _) = serve_range(pattern(10_001), Ranges::Ignore);
        let (result, _, got) = collect_from(&plain(READ_GAP), &format!("http://127.0.0.1:{port}/a"), 4000, 6000);
        assert_eq!(result, Err(Trouble::TooBig));
        assert!(got.len() <= 10_000);
    }

    #[test]
    fn a_range_that_begins_elsewhere_or_is_refused_is_an_error_and_nothing_starts() {
        let (port, _) = serve_range(pattern(10_000), Ranges::Wrong);
        let (result, starts, got) = collect_from(&plain(READ_GAP), &format!("http://127.0.0.1:{port}/a"), 4000, 6000);
        assert!(matches!(&result, Err(Trouble::Other(why)) if why.contains("wrongly")), "{result:?}");
        assert!(starts.is_empty() && got.is_empty());
        let port = serve(1, |_| Reply::Status(416));
        let (result, starts, _) = collect_from(&plain(READ_GAP), &format!("http://127.0.0.1:{port}/a"), 4000, 6000);
        assert!(matches!(&result, Err(Trouble::Other(why)) if why.contains("wrongly")), "{result:?}");
        assert!(starts.is_empty());
        // without `from` there is no Range header, and the plain body is the answer
        let (port, heard) = serve_range(pattern(100), Ranges::Honour);
        let (result, starts, got) = collect_from(&plain(READ_GAP), &format!("http://127.0.0.1:{port}/a"), 0, 100);
        assert_eq!((result, starts, got.len()), (Ok(()), vec![0], 100));
        assert_eq!(heard.recv().unwrap(), None);
    }

    #[test]
    fn a_local_file_is_read_from_an_offset_or_from_the_start_when_the_offset_is_past_its_end() {
        let dir = TestDir::new("net", "file-from");
        let body = pattern(5000);
        std::fs::write(dir.join("a"), &body).unwrap();
        let url = format!("file://{}", dir.join("a").display());
        let net = plain(READ_GAP);
        let (result, starts, got) = collect_from(&net, &url, 3000, 2000);
        assert_eq!((result, starts), (Ok(()), vec![3000]));
        assert_eq!(got, body[3000..]);
        // the whole length is nothing left to read
        let (result, starts, got) = collect_from(&net, &url, 5000, 0);
        assert_eq!((result, starts, got.len()), (Ok(()), vec![5000], 0));
        // past the end: the file is read again from its start
        let (result, starts, got) = collect_from(&net, &url, 6000, 100);
        assert_eq!((result, starts), (Ok(()), vec![0]));
        assert_eq!(got, body);
    }

    #[test]
    fn the_system_store_or_the_built_in_roots() {
        assert!(matches!(roots_of::<Vec<u8>>(&[]), RootCerts::WebPki));
        assert!(!matches!(roots_of(&[b"not a certificate".to_vec()]), RootCerts::WebPki));
    }

    #[test]
    fn errors_are_sorted_for_the_user() {
        let kind = |kind| io_trouble(&io::Error::new(kind, "x"));
        assert!(matches!(kind(io::ErrorKind::InvalidData), Trouble::Untrusted(_)));
        assert!(matches!(kind(io::ErrorKind::ConnectionRefused), Trouble::Offline(_)));
        assert!(matches!(kind(io::ErrorKind::NetworkUnreachable), Trouble::Offline(_)));
        assert!(matches!(kind(io::ErrorKind::PermissionDenied), Trouble::Other(_)));
        let lookup = io::Error::other("failed to lookup address information: Name or service not known");
        assert!(matches!(io_trouble(&lookup), Trouble::Offline(_)));
        assert_eq!(trouble_of(&ureq::Error::StatusCode(503)), Trouble::Refused(503));
        assert!(matches!(trouble_of(&ureq::Error::HostNotFound), Trouble::Offline(_)));
        assert!(matches!(trouble_of(&ureq::Error::Timeout(ureq::Timeout::Connect)), Trouble::Offline(_)));
        assert_eq!(trouble_of(&ureq::Error::BodyExceedsLimit(5)), Trouble::TooBig);
    }
}
