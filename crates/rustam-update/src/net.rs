//! The network behind [`Transport`]: HTTPS through `ureq` over rustls (the `ring` provider), and `file://` for a stand's
//! local feed and archive.
//!
//! Trust is the system's certificate store, which follows `SSL_CERT_FILE` and `SSL_CERT_DIR` as `curl` does. When that
//! store gives no certificate at all, the roots compiled into `ureq` are used instead. The proxy is the environment's
//! (`ureq`'s default); redirects are followed (GitHub sends a download through two hops), but from an `https://`
//! address never to `http://`. The clocks are the connect time, the time without a byte, and the budget of the whole
//! call that the caller names: a peer that drips a byte now and then ends at that budget.

use crate::feed::{Transport, Trouble};
use std::fs::File;
use std::io::{self, Read};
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
    /// Shortens every call's budget to this (tests only; the program leaves it empty).
    cap: Option<Duration>,
}

impl Default for Net {
    fn default() -> Self { Net::new() }
}

impl Net {
    /// An agent that trusts the system's certificates and uses the environment's proxy.
    pub fn new() -> Net { Net::with(READ_GAP, roots_of(&rustls_native_certs::load_native_certs().certs), true) }

    fn with(read_gap: Duration, roots: RootCerts, env_proxy: bool) -> Net {
        let tls = TlsConfig::builder().root_certs(roots).build();
        let mut config = ureq::Agent::config_builder()
            .user_agent(format!("rustam/{}", env!("CARGO_PKG_VERSION")))
            .tls_config(tls)
            .timeout_connect(Some(CONNECT))
            .timeout_per_read(Some(read_gap))
            .timeout_global(None);
        if !env_proxy { config = config.proxy(None) }
        Net { agent: config.build().into(), cap: None }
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
        Timeout(ureq::Timeout::Global) => offline("timed out"),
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

impl Transport for Net {
    fn get(&self, url: &str, limit: u64, within: Duration, sink: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<(), Trouble> {
        if let Some(path) = url.strip_prefix("file://") {
            let mut file = open_regular(path)?;
            return drain(&mut file, limit, sink, &|error| Trouble::Other(error.to_string()));
        }
        let within = self.cap.map_or(within, |cap| cap.min(within));
        let request = self.agent.get(url).config().timeout_global(Some(within)).https_only(url.starts_with("https://")).build();
        let mut response = request.call().map_err(|error| trouble_of(&error))?;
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
        /// Accepts, reads the request, says nothing for this long.
        Silent(Duration),
    }

    /// Answers `count` requests, one thread, one request per connection; returns the port.
    fn serve(count: usize, answer: impl Fn(&str) -> Reply + Send + 'static) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(count) {
                let Ok(mut stream) = stream else { continue };
                let path = read_request(&mut stream);
                let (status, body) = match answer(&path) {
                    Reply::Status(status) => (status, Vec::new()),
                    Reply::Body(body) => (200, body),
                    Reply::Silent(time) => {
                        std::thread::sleep(time);
                        continue;
                    }
                };
                let head = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                // the client may have gone already (a body over its limit): nothing to report
                let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(&body));
            }
        });
        port
    }

    /// The request's path; the headers are read to their end.
    fn read_request(stream: &mut TcpStream) -> String {
        let mut text = Vec::new();
        let mut byte = [0u8; 1];
        while !text.ends_with(b"\r\n\r\n") && stream.read(&mut byte).is_ok_and(|got| got == 1) { text.push(byte[0]) }
        let text = String::from_utf8_lossy(&text).into_owned();
        text.split(' ').nth(1).unwrap_or("").to_string()
    }

    fn plain(read_gap: Duration) -> Net { Net::with(read_gap, RootCerts::WebPki, false) }

    fn collect(net: &Net, url: &str, limit: u64) -> (Result<(), Trouble>, Vec<u8>) {
        let mut got = Vec::new();
        let result = net.get(url, limit, Duration::from_secs(60), &mut |chunk| {
            got.extend_from_slice(chunk);
            Ok(())
        });
        (result, got)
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
            read_request(&mut stream);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 65536\r\n\r\n");
            for _ in 0..30 {
                std::thread::sleep(Duration::from_secs(1));
                if stream.write_all(b" ").is_err() { return }
            }
        });
        let started = std::time::Instant::now();
        let net = plain(READ_GAP).capped(Duration::from_millis(1500));
        let (result, _) = collect(&net, &format!("http://127.0.0.1:{port}/feed"), 65536);
        assert_eq!(result, Err(Trouble::Offline("timed out".into())));
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        // and the caller's own budget counts when it is the shorter
        let net = plain(READ_GAP);
        let silent = serve(1, |_| Reply::Silent(Duration::from_secs(3)));
        let started = std::time::Instant::now();
        let mut ignore = |_: &[u8]| Ok(());
        let result = net.get(&format!("http://127.0.0.1:{silent}/"), 10, Duration::from_millis(400), &mut ignore);
        assert!(matches!(result, Err(Trouble::Offline(_))), "{result:?}");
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
