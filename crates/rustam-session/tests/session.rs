//! Live tests of the session process: the binary cargo has just built, a real program in a pty, a view on the socket.

mod common;

use common::{Session, TempDir, journal_receiver, journal_started, session_command};
use rustam_proto::{
    Hello, ProgramState, Resize, Role,
    frame::{FrameParser, Message, encode_frame},
};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

fn view_hello() -> Message {
    Message::Hello(Hello {
        proto: rustam_proto::PROTO,
        role: Role::View,
        cols: Some(80),
        rows: Some(24),
        cell_w: Some(10),
        cell_h: Some(20),
        colors: Default::default(),
        focused: true,
        take: false,
        build: None,
    })
}

/// Everything the session sends up to and including `Closing`.
fn read_until_closing(stream: &mut UnixStream) -> Vec<Message> {
    let mut parser = FrameParser::default();
    let mut received = Vec::new();
    let mut buffer = [0u8; 4096];
    while !received.iter().any(|m| matches!(m, Message::Closing)) {
        let size = stream.read(&mut buffer).unwrap();
        assert!(size > 0, "socket closed before Closing");
        received.extend(parser.push(&buffer[..size]).unwrap());
    }
    received
}

/// A test that panics while its session waits for a view leaves neither the process nor its directory behind.
#[test]
fn a_failed_test_leaves_no_session_and_no_directory() {
    let (pid, path) = std::sync::mpsc::channel();
    let failed = std::panic::catch_unwind(move || {
        let dir = TempDir::new("s2-guard");
        let session = Session::spawn(
            session_command()
                .env("RUNTIME_DIRECTORY", dir.path().join("run"))
                .arg("--journal")
                .arg(dir.path().join("journal"))
                .args(["--no-cgroup", "--id", "dddddddddddd", "--name", "guard", "--cols", "80", "--rows", "24",
                    "--cell-w", "10", "--cell-h", "20", "--", "sh", "-c", "exit 0"]),
        );
        pid.send((session.0.id(), dir.path().to_owned())).unwrap();
        panic!("the test fails while the session waits for a view");
    });
    assert!(failed.is_err());
    let (pid, path) = path.recv().unwrap();
    assert!(!Path::new(&format!("/proc/{pid}")).exists(), "rustam-session {pid} outlived the test");
    assert!(!path.exists(), "{} outlived the test", path.display());
}

#[test]
fn no_cgroup_waits_for_late_view() {
    let dir = TempDir::new("s2-smoke");
    let runtime = dir.path().join("run");
    let journal_path = dir.path().join("journal");
    let journal = journal_receiver(&journal_path);
    let mut session = Session::spawn(
        session_command()
            .env("RUNTIME_DIRECTORY", &runtime)
            .arg("--journal")
            .arg(&journal_path)
            .args([
                "--no-cgroup",
                "--id",
                "aaaaaaaaaaaa",
                "--name",
                "launch label",
                "--cols",
                "80",
                "--rows",
                "24",
                "--cell-w",
                "10",
                "--cell-h",
                "20",
                "--",
                "sh",
                "-c",
                "echo готово; exit 3",
            ]),
    );
    std::thread::sleep(Duration::from_millis(150));
    assert!(!session.exited(), "session exited before a view connected");
    let mut stream = UnixStream::connect(runtime.join("sock")).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    stream.write_all(&encode_frame(&view_hello()).unwrap()).unwrap();
    let received = read_until_closing(&mut stream);
    let welcome = received
        .iter()
        .find_map(|m| match m {
            Message::Welcome(w) => Some(w),
            _ => None,
        })
        .unwrap();
    assert_eq!(welcome.program_name.as_deref(), Some("sh"));
    assert_eq!(welcome.state, Some(ProgramState::Exited { code: Some(3), signal: None }));
    assert!(received.iter().any(|m| matches!(m, Message::SnapshotEnd)));
    assert_eq!(session.wait().code(), Some(0));
    assert!(!runtime.join("sock").exists(), "the session without a cgroup left its socket behind");
    assert!(!runtime.exists(), "the session without a cgroup left the runtime directory it made");
    assert!(journal_started(&journal, "aaaaaaaaaaaa"), "the start record went elsewhere");
}

/// Under `--no-cgroup` the session removes the runtime directory it made, folders above it included, also when it
/// fails while making it (here a folder name is too long for the file system: the folders made before it go).
#[test]
fn an_error_after_the_runtime_directory_is_made_removes_it() {
    let dir = TempDir::new("w96-rundir-error");
    let top = dir.path().join("made");
    let runtime = top.join("x".repeat(300));
    let mut session = Session::spawn(
        session_command()
            .env("RUNTIME_DIRECTORY", &runtime)
            .arg("--journal")
            .arg(dir.path().join("journal"))
            .args(["--no-cgroup", "--id", "cdcdcdcdcdcd", "--name", "w96", "--cols", "80", "--rows", "24",
                "--cell-w", "10", "--cell-h", "20", "--", "sh", "-c", "exit 0"]),
    );
    assert_eq!(session.wait().code(), Some(1), "making a folder with a too long name did not fail");
    assert!(!top.exists(), "the failed session left the runtime directory it made");
}

/// A runtime directory that was there before the session is not the session's: it stays, only the socket goes.
#[test]
fn a_runtime_directory_made_by_someone_else_stays() {
    let dir = TempDir::new("w96-rundir-given");
    let runtime = dir.path().join("run");
    fs::create_dir(&runtime).unwrap();
    let mut session = Session::spawn(
        session_command()
            .env("RUNTIME_DIRECTORY", &runtime)
            .arg("--journal")
            .arg(dir.path().join("journal"))
            .args(["--no-cgroup", "--id", "dcdcdcdcdcdc", "--name", "w96", "--cols", "80", "--rows", "24",
                "--cell-w", "10", "--cell-h", "20", "--", "sh", "-c", "exit 0"]),
    );
    let mut stream = connect(&dir);
    stream.write_all(&encode_frame(&view_hello()).unwrap()).unwrap();
    read_until_closing(&mut stream);
    assert_eq!(session.wait().code(), Some(0));
    assert!(!runtime.join("sock").exists(), "the session left its socket behind");
    assert!(runtime.is_dir(), "the session removed a runtime directory it did not make");
}

#[test]
fn program_receives_three_replies_in_order() {
    let dir = TempDir::new("s3-replies");
    let runtime = dir.path().join("run");
    let out = dir.path().join("read.bin");
    let script = format!(
        "stty raw -echo; printf '\\033]7501;?\\007\\033[c\\033[>0q'; timeout --foreground 1 cat > {}",
        out.display()
    );
    let journal_path = dir.path().join("journal");
    let journal = journal_receiver(&journal_path);
    let mut session = Session::spawn(
        session_command()
            .env("RUNTIME_DIRECTORY", &runtime)
            .arg("--journal")
            .arg(&journal_path)
            .args(["--no-cgroup", "--id", "bbbbbbbbbbbb", "--name", "probe", "--cols", "80",
                "--rows", "24", "--cell-w", "10", "--cell-h", "20", "--", "sh", "-c", &script]),
    );
    let mut connected = None;
    for _ in 0..50 {
        if let Ok(s) = UnixStream::connect(runtime.join("sock")) {
            connected = Some(s);
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut stream = connected.expect("session socket");
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    stream.write_all(&encode_frame(&view_hello()).unwrap()).unwrap();
    read_until_closing(&mut stream);
    assert_eq!(session.wait().code(), Some(0));
    let got = fs::read(&out).unwrap();
    let text = String::from_utf8_lossy(&got).into_owned();
    let at = |needle: &str| text.find(needle).unwrap_or_else(|| panic!("no {needle:?} in {text:?}"));
    let (status, da1, version) = (at("\x1b]7501;?\x07"), at("\x1b[?"), at("\x1bP>|rustam"));
    assert!(status < da1 && da1 < version, "wrong order: {text:?}");
    assert!(journal_started(&journal, "bbbbbbbbbbbb"), "the start record went elsewhere");
}

/// A session of `cols` columns and the given history, journal and socket in `dir`.
fn spawn_session(dir: &TempDir, id: &str, cols: &str, scrollback: &str, program: &[&str]) -> Session {
    Session::spawn(
        session_command()
            .env("RUNTIME_DIRECTORY", dir.path().join("run"))
            .arg("--journal")
            .arg(dir.path().join("journal"))
            .args(["--no-cgroup", "--id", id, "--name", "w52", "--cols", cols, "--rows", "24", "--cell-w", "10",
                "--cell-h", "20", "--scrollback", scrollback, "--"])
            .args(program),
    )
}

/// Blocks until the session journals a record of `event` that contains `text`.
fn wait_for_record(journal: &std::os::unix::net::UnixDatagram, event: &str, text: &str) {
    journal.set_nonblocking(false).unwrap();
    journal.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let mut buffer = vec![0u8; 65536];
    loop {
        let size = journal.recv(&mut buffer).unwrap_or_else(|e| panic!("no {event} record in time: {e}"));
        let record = String::from_utf8_lossy(&buffer[..size]);
        if record.contains(&format!("RUSTAM_EVENT={event}\n")) && record.contains(text) {
            return;
        }
    }
}

/// A view that reads nothing until the session has decided to end: by then the whole snapshot is queued for it
/// (the end comes right after the snapshot, `SnapshotAndClose`).
fn hello_and_read_after_the_end(dir: &TempDir, journal: &std::os::unix::net::UnixDatagram, cols: u16) -> Vec<Message> {
    let mut stream = connect(dir);
    wait_for_record(journal, "state", "Exited");
    stream.write_all(&encode_frame(&view_hello_cols(cols)).unwrap()).unwrap();
    wait_for_record(journal, "end", "ViewedAfterExit");
    read_until_eof(&mut stream)
}

fn connect(dir: &TempDir) -> UnixStream {
    for _ in 0..100 {
        if let Ok(stream) = UnixStream::connect(dir.path().join("run").join("sock")) {
            stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            return stream;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("no session socket");
}

fn view_hello_cols(cols: u16) -> Message {
    let Message::Hello(hello) = view_hello() else { unreachable!() };
    Message::Hello(Hello { cols: Some(cols), ..hello })
}

/// Everything the session sends until it closes the socket.
fn read_until_eof(stream: &mut UnixStream) -> Vec<Message> {
    let mut parser = FrameParser::default();
    let mut received = Vec::new();
    let mut buffer = vec![0u8; 65536];
    loop {
        let size = stream.read(&mut buffer).expect("the session neither sent nor closed in time");
        if size == 0 {
            return received;
        }
        received.extend(parser.push(&buffer[..size]).unwrap());
    }
}

fn snapshot_bytes(received: &[Message]) -> Vec<u8> {
    received.iter().filter_map(|m| match m { Message::Snapshot(piece) => Some(piece.as_slice()), _ => None })
        .flatten().copied().collect()
}

/// The program ended while no view was connected; the view that opens it later gets the whole screen and history,
/// not the part the socket buffer held when the process went away.
#[test]
fn a_view_of_an_ended_session_gets_the_whole_snapshot() {
    let dir = TempDir::new("w52-ended");
    let journal = journal_receiver(&dir.path().join("journal"));
    let mut session = spawn_session(&dir, "cccccccccccc", "20", "100000", &["sh", "-c", "seq 1 100000; exit 3"]);
    let received = hello_and_read_after_the_end(&dir, &journal, 20);
    let welcome = received.iter().find_map(|m| match m { Message::Welcome(w) => Some(w), _ => None }).unwrap();
    assert_eq!(welcome.state, Some(ProgramState::Exited { code: Some(3), signal: None }));
    let snapshot = snapshot_bytes(&received);
    assert!(snapshot.len() > 512 * 1024, "the snapshot ({} bytes) must outgrow the socket buffer", snapshot.len());
    assert!(snapshot.windows(6).any(|w| w == b"100000"), "the last line is missing from the snapshot");
    assert!(received.iter().any(|m| matches!(m, Message::SnapshotEnd)), "no SnapshotEnd");
    assert!(matches!(received.last(), Some(Message::Closing)), "the session must end with Closing");
    assert_eq!(session.wait().code(), Some(0));
}

/// A view that does not read at once and a snapshot bigger than the slow-view limit: the limit guards the live
/// stream, the snapshot is handed over whole.
#[test]
fn a_snapshot_bigger_than_the_slow_view_limit_still_opens() {
    let dir = TempDir::new("w52-big");
    let journal = journal_receiver(&dir.path().join("journal"));
    let mut session = spawn_session(&dir, "eeeeeeeeeeee", "8", "600000", &["sh", "-c", "seq 1 600000; exit 3"]);
    let received = hello_and_read_after_the_end(&dir, &journal, 8);
    assert!(!received.iter().any(|m| matches!(m, Message::TooSlow)), "the snapshot was cut by the slow-view limit");
    let snapshot = snapshot_bytes(&received);
    assert!(snapshot.len() > 4 * 1024 * 1024, "the snapshot ({} bytes) must outgrow the limit", snapshot.len());
    assert!(snapshot.windows(6).any(|w| w == b"600000"), "the last line is missing from the snapshot");
    assert!(received.iter().any(|m| matches!(m, Message::SnapshotEnd)), "no SnapshotEnd");
    assert_eq!(session.wait().code(), Some(0));
}

/// A view that never reads holds the ended session while its queue waits; the stop of the unit (SIGTERM) ends the
/// process at once, without the queue.
#[test]
fn sigterm_ends_an_ended_session_that_waits_for_a_reader() {
    let dir = TempDir::new("w52-term");
    let journal = journal_receiver(&dir.path().join("journal"));
    let mut session = spawn_session(&dir, "abababababab", "20", "100000", &["sh", "-c", "seq 1 100000; exit 3"]);
    let mut stream = connect(&dir);
    wait_for_record(&journal, "state", "Exited");
    stream.write_all(&encode_frame(&view_hello_cols(20)).unwrap()).unwrap();
    wait_for_record(&journal, "end", "ViewedAfterExit");
    std::thread::sleep(Duration::from_millis(200));
    assert!(!session.exited(), "the session went away with the view's queue unwritten");
    let pid = session.0.id().to_string();
    assert!(std::process::Command::new("kill").args(["-TERM", &pid]).status().unwrap().success());
    for _ in 0..100 {
        if session.exited() {
            assert!(!dir.path().join("run").join("sock").exists(), "SIGTERM left the socket behind");
            assert!(!dir.path().join("run").exists(), "SIGTERM left the runtime directory behind");
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("SIGTERM did not end the session that waits for its reader");
}

/// The same state without SIGTERM: the session gives the queue of a client that does not read a term (`DRAIN`, 5 s)
/// and then ends itself, neither at once nor never.
#[test]
fn an_ended_session_does_not_wait_for_a_reader_for_ever() {
    let dir = TempDir::new("s1b-drain");
    let journal = journal_receiver(&dir.path().join("journal"));
    let mut session = spawn_session(&dir, "bcbcbcbcbcbc", "20", "100000", &["sh", "-c", "seq 1 100000; exit 3"]);
    let mut stream = connect(&dir);
    wait_for_record(&journal, "state", "Exited");
    stream.write_all(&encode_frame(&view_hello_cols(20)).unwrap()).unwrap();
    wait_for_record(&journal, "end", "ViewedAfterExit");
    let ended = std::time::Instant::now();
    std::thread::sleep(Duration::from_millis(200));
    assert!(!session.exited(), "the session went away with the view's queue unwritten");
    while ended.elapsed() < Duration::from_secs(9) {
        if session.exited() {
            assert!(ended.elapsed() >= Duration::from_secs(3), "the client was dropped without its term: {:?}", ended.elapsed());
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("the session still waits for a client that does not read");
}

/// A zero size from a view is that connection's error: it is closed, the session and its program live on.
#[test]
fn a_zero_resize_closes_the_connection_not_the_session() {
    let dir = TempDir::new("w52-resize");
    let mut session = spawn_session(&dir, "ffffffffffff", "80", "1000", &["cat"]);
    let mut stream = connect(&dir);
    stream.write_all(&encode_frame(&view_hello()).unwrap()).unwrap();
    let mut parser = FrameParser::default();
    let mut buffer = [0u8; 4096];
    let mut received = Vec::new();
    while !received.iter().any(|m| matches!(m, Message::SnapshotEnd)) {
        let size = stream.read(&mut buffer).unwrap();
        assert!(size > 0, "socket closed before SnapshotEnd");
        received.extend(parser.push(&buffer[..size]).unwrap());
    }
    let zero = Message::Resize(Resize { cols: 0, rows: 0, cell_w: 10, cell_h: 20 });
    stream.write_all(&encode_frame(&zero).unwrap()).unwrap();
    read_until_eof(&mut stream);
    std::thread::sleep(Duration::from_millis(200));
    assert!(!session.exited(), "the session died of one connection's bad size");
    // The session still serves: a new view gets its Welcome.
    let mut again = connect(&dir);
    again.write_all(&encode_frame(&view_hello()).unwrap()).unwrap();
    let size = again.read(&mut buffer).unwrap();
    assert!(parser_first_is_welcome(&buffer[..size]), "the session did not answer a new view");
}

fn parser_first_is_welcome(bytes: &[u8]) -> bool {
    matches!(FrameParser::default().push(bytes).unwrap().first(), Some(Message::Welcome(_)))
}

/// A session directory whose socket path is over the 108 bytes `sun_path` holds: the session binds it and a client
/// connects to it, by the shared helper (RU-67).
#[test]
fn a_session_in_a_long_directory_takes_a_view() {
    let dir = TempDir::new("ru67-long");
    let runtime = dir.path().join("a".repeat(60)).join("b".repeat(60)).join("c".repeat(60));
    let socket = runtime.join("sock");
    assert!(socket.as_os_str().len() > 150);
    let mut session = Session::spawn(
        session_command()
            .env("RUNTIME_DIRECTORY", &runtime)
            .arg("--journal")
            .arg(dir.path().join("journal"))
            .args(["--no-cgroup", "--id", "eeeeeeeeeeee", "--name", "ru67", "--cols", "80", "--rows", "24",
                "--cell-w", "10", "--cell-h", "20", "--", "sh", "-c", "echo long; exit 0"]),
    );
    let mut connected = None;
    for _ in 0..100 {
        match rustam_proto::sock::connect_socket(&socket) {
            Ok(s) => { connected = Some(s); break; }
            Err(_) if !session.exited() => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => panic!("the session exited without a socket: {e}"),
        }
    }
    let mut stream = connected.expect("session socket");
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    stream.write_all(&encode_frame(&view_hello()).unwrap()).unwrap();
    let received = read_until_closing(&mut stream);
    assert!(received.iter().any(|m| matches!(m, Message::Welcome(_))));
    assert_eq!(session.wait().code(), Some(0));
    assert!(!socket.exists(), "the session left its socket behind");
}

/// A variable whose value is not UTF-8 reaches the program through `--env-hex` as the bytes it was (RU-54), and the
/// session's own environment is not changed by it.
#[test]
fn env_hex_reaches_the_program_as_bytes() {
    let dir = TempDir::new("ru54-env");
    let out = dir.path().join("env.txt");
    let script = format!("printf %s \"$RU54_NAME\" | od -An -tx1 > {}; test -z \"$RU54_UNSET\"", out.display());
    let mut session = Session::spawn(
        session_command()
            .env("RUNTIME_DIRECTORY", dir.path().join("run"))
            .arg("--journal")
            .arg(dir.path().join("journal"))
            .args(["--no-cgroup", "--id", "ffffffffffff", "--name", "ru54", "--cols", "80", "--rows", "24",
                "--cell-w", "10", "--cell-h", "20",
                // hex("RU54_NAME") = value bytes 61 ff 62 80; the second pair has a non-UTF-8 name.
                "--env-hex", "525535345f4e414d45=61ff6280", "--env-hex", "52553534ff=31", "--", "sh", "-c", &script]),
    );
    let mut stream = connect(&dir);
    stream.write_all(&encode_frame(&view_hello()).unwrap()).unwrap();
    read_until_closing(&mut stream);
    assert_eq!(session.wait().code(), Some(0));
    assert_eq!(fs::read_to_string(&out).unwrap().trim(), "61 ff 62 80");
}

/// What systemd tells the session's unit about itself (its runtime directory, its notify socket …) is not handed on to
/// the program: a `rustam-ctl run` from inside a session carried the caller session's `RUNTIME_DIRECTORY` into the new
/// unit, and the new session tried to bind the caller's socket ("Address already in use").
#[test]
fn the_program_does_not_see_what_systemd_told_the_unit_about_itself() {
    let dir = TempDir::new("unit-only-env");
    let out = dir.path().join("env.txt");
    let script = format!("printf '%s|%s|%s|%s' \"${{RUNTIME_DIRECTORY-none}}\" \"${{JOURNAL_STREAM-none}}\" \"${{INVOCATION_ID-none}}\" \"$KEPT\" > {}", out.display());
    let mut session = Session::spawn(
        session_command()
            .env("RUNTIME_DIRECTORY", dir.path().join("run"))
            .env("JOURNAL_STREAM", "8:12345")
            .env("INVOCATION_ID", "0123456789abcdef")
            .env("KEPT", "kept")
            .arg("--journal")
            .arg(dir.path().join("journal"))
            .args(["--no-cgroup", "--id", "eeeeeeeeeeee", "--name", "unit-only", "--cols", "80", "--rows", "24",
                "--cell-w", "10", "--cell-h", "20", "--", "sh", "-c", &script]),
    );
    let mut stream = connect(&dir);
    stream.write_all(&encode_frame(&view_hello()).unwrap()).unwrap();
    read_until_closing(&mut stream);
    assert_eq!(session.wait().code(), Some(0));
    assert_eq!(fs::read_to_string(&out).unwrap(), "none|none|none|kept");
}

/// `--env-file`: the values come from the file `env` of the runtime directory, as bytes; the file is gone once the
/// program runs, and the session's command line (readable by every user) has no value (RU-54).
#[test]
fn env_file_reaches_the_program_as_bytes_and_is_taken() {
    let dir = TempDir::new("ru54-envfile");
    let out = dir.path().join("env.txt");
    let run = dir.path().join("run");
    fs::create_dir(&run).unwrap();
    fs::write(run.join("env"), "525535345f4e414d45=61ff6280\n52553534ff=31\n").unwrap();
    // The program waits for the file `go`, so the session is alive while its command line is read.
    let script = format!("printf %s \"$RU54_NAME\" | od -An -tx1 > {out}; test ! -e {env}; while test ! -e {go}; do :; done",
        out = out.display(), env = run.join("env").display(), go = dir.path().join("go").display());
    let session = Session::spawn(
        session_command()
            .env("RUNTIME_DIRECTORY", &run)
            .arg("--journal")
            .arg(dir.path().join("journal"))
            .args(["--no-cgroup", "--id", "eeeeeeeeeeee", "--name", "ru54", "--cols", "80", "--rows", "24",
                "--cell-w", "10", "--cell-h", "20", "--env-file", "--", "sh", "-c", &script]),
    );
    let mut stream = connect(&dir);
    stream.write_all(&encode_frame(&view_hello()).unwrap()).unwrap();
    wait_for_file(&out);
    let cmdline = fs::read(format!("/proc/{}/cmdline", session.0.id())).unwrap();
    let cmdline = String::from_utf8_lossy(&cmdline);
    assert!(cmdline.contains("--env-file") && !cmdline.contains("61ff62") && !cmdline.contains("--env-hex"), "{cmdline:?}");
    assert!(!run.join("env").exists(), "the env file was left behind");
    fs::write(dir.path().join("go"), "").unwrap();
    let mut session = session;
    read_until_closing(&mut stream);
    assert_eq!(session.wait().code(), Some(0));
    assert_eq!(fs::read_to_string(&out).unwrap().trim(), "61 ff 62 80");
}

/// `--env-credential`: the values come from the unit's credential in `$CREDENTIALS_DIRECTORY`, as bytes; the program
/// does not see that folder, the credential is left to systemd (it is the unit's), and the session's command line has
/// no value. No folder, no credential or a line that is no variable is a failed start.
#[test]
fn env_credential_reaches_the_program_as_bytes() {
    let dir = TempDir::new("env-credential");
    let out = dir.path().join("env.txt");
    let run = dir.path().join("run");
    let credentials = dir.path().join("credentials");
    fs::create_dir(&run).unwrap();
    fs::create_dir(&credentials).unwrap();
    let credential = credentials.join(rustam_proto::names::ENV_CREDENTIAL);
    fs::write(&credential, "525535345f4e414d45=61ff6280\n52553534ff=31\n").unwrap();
    let script = format!("printf '%s|%s' \"${{CREDENTIALS_DIRECTORY-none}}\" \"$RU54_NAME\" | od -An -c > {out}; while test ! -e {go}; do :; done",
        out = out.display(), go = dir.path().join("go").display());
    let session = Session::spawn(
        session_command()
            .env("RUNTIME_DIRECTORY", &run)
            .env("CREDENTIALS_DIRECTORY", &credentials)
            .arg("--journal")
            .arg(dir.path().join("journal"))
            .args(["--no-cgroup", "--id", "ffffffffffff", "--name", "cred", "--cols", "80", "--rows", "24",
                "--cell-w", "10", "--cell-h", "20", "--env-credential", "--", "sh", "-c", &script]),
    );
    let mut stream = connect(&dir);
    stream.write_all(&encode_frame(&view_hello()).unwrap()).unwrap();
    wait_for_file(&out);
    let cmdline = fs::read(format!("/proc/{}/cmdline", session.0.id())).unwrap();
    let cmdline = String::from_utf8_lossy(&cmdline);
    assert!(cmdline.contains("--env-credential") && !cmdline.contains("61ff62") && !cmdline.contains("--env-hex"), "{cmdline:?}");
    fs::write(dir.path().join("go"), "").unwrap();
    let mut session = session;
    read_until_closing(&mut stream);
    assert_eq!(session.wait().code(), Some(0));
    let seen: String = fs::read_to_string(&out).unwrap().split_whitespace().collect();
    assert_eq!(seen, "none|a377b200", "the program got the folder or other bytes");
    assert!(credential.is_file(), "the session removed the unit's credential");
    for (id, content) in [("aaaaaaaaaaab", None), ("aaaaaaaaaaac", Some("zz=41\n"))] {
        let dir = TempDir::new("env-credential-bad");
        let (run, credentials) = (dir.path().join("run"), dir.path().join("credentials"));
        fs::create_dir(&run).unwrap();
        fs::create_dir(&credentials).unwrap();
        if let Some(content) = content { fs::write(credentials.join(rustam_proto::names::ENV_CREDENTIAL), content).unwrap(); }
        let mut session = Session::spawn(
            session_command()
                .env("RUNTIME_DIRECTORY", &run)
                .env("CREDENTIALS_DIRECTORY", &credentials)
                .arg("--journal")
                .arg(dir.path().join("journal"))
                .args(["--no-cgroup", "--id", id, "--name", "cred", "--cols", "80", "--rows", "24",
                    "--cell-w", "10", "--cell-h", "20", "--env-credential", "--", "sh", "-c", "exit 0"]),
        );
        assert_ne!(session.wait().code(), Some(0), "the session started without its credential");
        assert!(!run.join("sock").exists());
    }
}

/// `--env-file` with no file (or a line that is no variable) is a failed start with a text, not a program without
/// its variables.
#[test]
fn env_file_missing_or_broken_fails_the_start() {
    for (id, content) in [("cccccccccccc", None), ("dddddddddddd", Some("zz=41\n"))] {
        let dir = TempDir::new("ru54-envfile-bad");
        let run = dir.path().join("run");
        fs::create_dir(&run).unwrap();
        if let Some(content) = content { fs::write(run.join("env"), content).unwrap(); }
        let mut session = Session::spawn(
            session_command()
                .env("RUNTIME_DIRECTORY", &run)
                .arg("--journal")
                .arg(dir.path().join("journal"))
                .args(["--no-cgroup", "--id", id, "--name", "ru54", "--cols", "80", "--rows", "24",
                    "--cell-w", "10", "--cell-h", "20", "--env-file", "--", "sh", "-c", "exit 0"]),
        );
        let status = session.wait();
        assert_ne!(status.code(), Some(0), "the session started without its env file");
        assert!(!run.join("sock").exists());
    }
}

/// What a client sent before it closed its sending end is still done: the hello and the input come in one write, the
/// end of its stream right after it, and the program gets the input. (A client that is gone altogether is dropped at
/// the first answer that cannot be written to it.)
#[test]
fn a_request_followed_by_the_end_of_the_stream_is_served() {
    let dir = TempDir::new("eof-req");
    let out = dir.path().join("out");
    let mut session = spawn_session(&dir, "abababababab", "80", "100", &["sh"]);
    let mut bytes = encode_frame(&view_hello()).unwrap();
    bytes.extend(encode_frame(&Message::Input(format!("echo served > {}\n", out.display()).into_bytes())).unwrap());
    let mut stream = connect(&dir);
    stream.write_all(&bytes).unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    wait_for_file(&out);
    assert!(out.exists(), "the input sent before the end of the stream was dropped");
    drop(stream);
    assert!(!session.exited(), "the session went with its client");
}

/// The program has the terminal as its standard descriptors only: no end of the pty under another number.
#[test]
fn the_program_gets_no_spare_descriptor_of_the_terminal() {
    let dir = TempDir::new("pty-fds");
    let out = dir.path().join("fds");
    // Output to the file and errors to nowhere: descriptor 0 is then the only one that may name the terminal.
    let script = format!("ls -l /proc/self/fd 2>/dev/null > {0}.part; mv {0}.part {0}", out.display());
    let mut session = spawn_session(&dir, "bababababab0", "80", "100", &["sh", "-c", &script]);
    wait_for_file(&out);
    let listing = fs::read_to_string(&out).unwrap();
    let terminals = listing.lines().filter(|line| line.contains("/dev/pts/") || line.contains("ptmx")).count();
    assert_eq!(terminals, 1, "{listing}");
    drop(session.0.kill());
    session.wait();
}

fn observer_hello() -> Message {
    let Message::Hello(hello) = view_hello() else { unreachable!() };
    Message::Hello(Hello { role: Role::Observer, cols: None, rows: None, cell_w: None, cell_h: None, focused: false, ..hello })
}

fn wait_for_file(path: &Path) {
    for _ in 0..500 {
        if path.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("{} did not appear", path.display());
}

/// "End all" sends the program SIGTERM first (RU-35): a program that cleans up on it does, and the session ends
/// without waiting for the grace period.
#[test]
fn end_all_terms_first_and_the_program_cleans_up() {
    let dir = TempDir::new("ru35-term");
    let journal = journal_receiver(&dir.path().join("journal"));
    let (ready, bye) = (dir.path().join("ready"), dir.path().join("bye"));
    let script = format!(
        "trap 'echo bye > {}; exit 0' TERM; : > {}; while :; do sleep 0.1; done",
        bye.display(),
        ready.display()
    );
    let mut session = spawn_session(&dir, "cdcdcdcdcdcd", "80", "100", &["sh", "-c", &script]);
    let mut stream = connect(&dir);
    stream.write_all(&encode_frame(&observer_hello()).unwrap()).unwrap();
    wait_for_file(&ready);
    stream.write_all(&encode_frame(&Message::End(rustam_proto::End { mode: rustam_proto::EndMode::All })).unwrap()).unwrap();
    let received = read_until_closing(&mut stream);
    wait_for_record(&journal, "end", "KilledAll");
    assert!(received.iter().any(|message| matches!(message, Message::ProgramState(ProgramState::Exited { code: Some(0), signal: None }))), "the program must exit from its TERM handler without KILL: {received:?}");
    assert_eq!(fs::read_to_string(&bye).unwrap().trim(), "bye", "SIGTERM did not reach the program");
    assert_eq!(session.wait().code(), Some(0));
}

/// A program that ignores SIGTERM is killed when the grace period (3 s) is over, and not before.
#[test]
fn end_all_kills_a_program_that_ignores_term_after_the_grace_period() {
    let dir = TempDir::new("ru35-kill");
    let journal = journal_receiver(&dir.path().join("journal"));
    let ready = dir.path().join("ready");
    let script = format!("trap '' TERM; : > {}; while :; do sleep 0.1; done", ready.display());
    let mut session = spawn_session(&dir, "dededededede", "80", "100", &["sh", "-c", &script]);
    let mut stream = connect(&dir);
    stream.write_all(&encode_frame(&observer_hello()).unwrap()).unwrap();
    wait_for_file(&ready);
    let started = std::time::Instant::now();
    stream.write_all(&encode_frame(&Message::End(rustam_proto::End { mode: rustam_proto::EndMode::All })).unwrap()).unwrap();
    wait_for_record(&journal, "end", "KilledAll");
    assert!(started.elapsed() >= Duration::from_millis(2900), "killed before the grace period was over: {:?}", started.elapsed());
    session.wait();
}

/// The next `end` record the session journals, whole (bytes, not text).
fn end_record(journal: &std::os::unix::net::UnixDatagram) -> Vec<u8> {
    journal.set_nonblocking(false).unwrap();
    journal.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let mut buffer = vec![0u8; 262144];
    loop {
        let size = journal.recv(&mut buffer).expect("no end record in time");
        if buffer[..size].windows(b"RUSTAM_EVENT=end\n".len()).any(|w| w == b"RUSTAM_EVENT=end\n") {
            return buffer[..size].to_vec();
        }
    }
}

fn has(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// RU-45 / RU-33: the program prints a coloured line and exits while a view is connected; the record of the end
/// carries the last screen, with the colour escape and the text, and its size.
#[test]
fn the_end_record_carries_the_last_screen() {
    let dir = TempDir::new("ru45-screen");
    let journal = journal_receiver(&dir.path().join("journal"));
    let script = "sleep 1; printf '\\033[31mLASTLINE идея\\033[0m\\n'";
    let mut session = spawn_session(&dir, "efefefefefef", "80", "100", &["sh", "-c", script]);
    let mut stream = connect(&dir);
    stream.write_all(&encode_frame(&view_hello()).unwrap()).unwrap();
    let record = end_record(&journal);
    assert!(has(&record, b"RUSTAM_SCREEN_SIZE=80x24\n"), "no size field");
    assert!(has(&record, b"RUSTAM_SCREEN\n"), "the screen field is not in the binary form");
    assert!(has(&record, "\x1b[0;31mLASTLINE идея".as_bytes()), "no coloured last line in the record");
    read_until_closing(&mut stream);
    session.wait();
}

/// The session command with the arguments `spawn_session` gives, for tests that must set the launcher's own state.
fn session_command_in(dir: &TempDir, id: &str, program: &[&str]) -> std::process::Command {
    let mut command = session_command();
    command
        .env("RUNTIME_DIRECTORY", dir.path().join("run"))
        .arg("--journal")
        .arg(dir.path().join("journal"))
        .args(["--no-cgroup", "--id", id, "--name", "sig", "--cols", "80", "--rows", "24", "--cell-w", "10",
            "--cell-h", "20", "--scrollback", "100", "--"])
        .args(program);
    command
}

/// A launcher that ignores SIGHUP, SIGINT and glibc's own signals 32 and 33 and blocks SIGUSR1 (as under `nohup`) does not pass that on: the program
/// starts with default handlers and an empty mask, so the hangup of "End" still ends it.
#[test]
fn the_program_gets_default_signal_handling_whatever_the_launcher_had() {
    use std::os::unix::process::CommandExt;
    let dir = TempDir::new("s1b-sig");
    let out = dir.path().join("sig");
    let done = dir.path().join("done");
    let script = format!(
        "grep -E '^Sig(Ign|Blk)' /proc/self/status > {}; touch {}; read line",
        out.display(),
        done.display()
    );
    let mut command = session_command_in(&dir, "a1a1a1a1a1a1", &["sh", "-c", &script]);
    // SAFETY: the closure only calls async-signal-safe libc functions.
    unsafe {
        command.pre_exec(|| {
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
            libc::signal(libc::SIGINT, libc::SIG_IGN);
            // Signals 32 and 33 are glibc's own, so `signal` refuses them; the kernel's call ignores them, as the glibc
            // `posix_spawn` of the launcher (`cargo test` on Debian 12) does with 32. The test makes this itself, so it
            // does not depend on what the launcher it runs from does.
            for signal in [32, 33] {
                let ignore = [1u64, 0, 0, 0];
                libc::syscall(libc::SYS_rt_sigaction, signal, ignore.as_ptr(), std::ptr::null::<u8>(), 8usize);
            }
            let mut set = std::mem::zeroed::<libc::sigset_t>();
            libc::sigemptyset(&mut set);
            libc::sigaddset(&mut set, libc::SIGUSR1);
            libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
            Ok(())
        });
    }
    let mut session = Session::spawn(&mut command);
    let mut stream = connect(&dir);
    stream.write_all(&encode_frame(&observer_hello()).unwrap()).unwrap();
    wait_for_file(&done);
    let status = fs::read_to_string(&out).unwrap();
    for line in status.lines() {
        let value = line.split_once(':').map(|(_, v)| v.trim()).unwrap_or("");
        assert_eq!(value, "0000000000000000", "the program inherited signal state: {status}");
    }
    assert_eq!(status.lines().count(), 2, "{status}");
    stream.write_all(&encode_frame(&Message::End(rustam_proto::End { mode: rustam_proto::EndMode::Close })).unwrap()).unwrap();
    for _ in 0..250 {
        if let Some(code) = session.0.try_wait().unwrap() {
            assert_eq!(code.code(), Some(0));
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("the session did not end after End(Close)");
}

/// Running out of descriptors on accept drops the client that cannot be taken; the session and its program live on.
#[test]
fn running_out_of_descriptors_on_accept_does_not_end_the_session() {
    use std::os::unix::process::CommandExt;
    let dir = TempDir::new("s1b-emfile");
    let mut command = session_command_in(&dir, "b2b2b2b2b2b2", &["sh", "-c", "read line"]);
    // SAFETY: the closure only calls the async-signal-safe setrlimit.
    unsafe {
        command.pre_exec(|| {
            let limit = libc::rlimit { rlim_cur: 48, rlim_max: 48 };
            if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut session = Session::spawn(&mut command);
    let mut probe = connect(&dir);
    drop(probe.write_all(&[]));
    drop(probe);
    let socket = dir.path().join("run").join("sock");
    let held: Vec<UnixStream> = (0..80).filter_map(|_| UnixStream::connect(&socket).ok()).collect();
    assert!(held.len() > 48, "only {} connections were made", held.len());
    std::thread::sleep(Duration::from_millis(300));
    assert!(!session.exited(), "the session ended when it ran out of descriptors");
    drop(held);
    // The session lets the closed clients go as it sees them close; a client that comes meanwhile may still be
    // dropped, so the observer tries again until the descriptors are free.
    let mut buffer = [0u8; 4096];
    for _ in 0..250 {
        let mut observer = connect(&dir);
        if observer.write_all(&encode_frame(&observer_hello()).unwrap()).is_ok()
            && let Ok(size) = observer.read(&mut buffer)
            && parser_first_is_welcome(&buffer[..size])
        {
            assert!(!session.exited(), "the session ended");
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let open = fs::read_dir(format!("/proc/{}/fd", session.0.id())).unwrap().map(|d| format!("{:?}", fs::read_link(d.unwrap().path()))).collect::<Vec<_>>().join(" ");
    let state = fs::read_to_string(format!("/proc/{}/stat", session.0.id())).unwrap_or_default();
    let wchan = fs::read_to_string(format!("/proc/{}/wchan", session.0.id())).unwrap_or_default();
    panic!("the session did not answer a new observer after the clients had gone ({} descriptors open; stat {}; wchan {wchan})", open.matches("socket").count(), &state[..state.len().min(120)]);
}

/// A screen stream over the limit is left out; the end record still goes.
#[test]
fn an_oversized_last_screen_is_left_out_of_the_end_record() {
    let dir = TempDir::new("ru45-big");
    let journal = journal_receiver(&dir.path().join("journal"));
    let script = "sleep 1; awk 'BEGIN{for(i=0;i<1920;i++) printf \"\\033[38;2;%d;%d;%dm\\033[48;2;%d;%d;%dmx\", i%256,(i*7)%256,(i*13)%256,(i*3)%256,(i*5)%256,(i*11)%256}'";
    let mut session = spawn_session(&dir, "f0f0f0f0f0f0", "80", "100", &["sh", "-c", script]);
    let mut stream = connect(&dir);
    stream.write_all(&encode_frame(&view_hello()).unwrap()).unwrap();
    let record = end_record(&journal);
    assert!(has(&record, b"RUSTAM_REASON="), "no reason");
    assert!(!has(&record, b"RUSTAM_SCREEN"), "an oversized screen was written");
    read_until_closing(&mut stream);
    session.wait();
}

/// What a view that reads `chunk` bytes per `pause_ms` got from a program that writes `total` bytes, a marker line and
/// ends.
struct Slow { output: usize, tail: bool, closing: bool, too_slow: bool, program_state: bool }

fn slow_reader(total: usize, chunk: usize, pause_ms: u64, tag: &str) -> Slow {
    let dir = TempDir::new(tag);
    let _journal = journal_receiver(&dir.path().join("journal"));
    let script = format!("yes abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ | head -c {total}; echo; echo TAILMARK; exit 3");
    let mut session = spawn_session(&dir, "f1f1f1f1f1f1", "80", "100", &["sh", "-c", &script]);
    let mut stream = connect(&dir);
    stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    stream.write_all(&encode_frame(&view_hello()).unwrap()).unwrap();
    let mut parser = FrameParser::default();
    let mut buf = vec![0u8; chunk];
    let mut got = Slow { output: 0, tail: false, closing: false, too_slow: false, program_state: false };
    let mut last = Vec::new();
    loop {
        let size = stream.read(&mut buf).expect("the session neither sent nor closed in time");
        if size == 0 {
            break;
        }
        for message in parser.push(&buf[..size]).unwrap() {
            match message {
                Message::Output(bytes) => {
                    got.output += bytes.len();
                    last.extend_from_slice(&bytes);
                    let keep = last.len().saturating_sub(64);
                    last.drain(..keep);
                    got.tail |= last.windows(8).any(|w| w == b"TAILMARK");
                }
                Message::Closing => got.closing = true,
                Message::TooSlow => got.too_slow = true,
                Message::ProgramState(ProgramState::Exited { .. }) => got.program_state = true,
                _ => (),
            }
        }
        std::thread::sleep(Duration::from_millis(pause_ms));
    }
    session.wait();
    got
}

/// A client that reads slowly but steadily is waited for as long as it progresses: the term after the end of the
/// program counts from its last byte taken, not from the end. 3 MB at 320 KiB/s is ~10 s, twice the term.
#[test]
fn a_slow_but_steady_reader_gets_the_tail_and_the_end() {
    let got = slow_reader(3_000_000, 64 * 1024, 200, "qf7-slow3");
    assert!(got.tail && got.closing && got.program_state && !got.too_slow,
        "output {} tail {} closing {} state {} too_slow {}", got.output, got.tail, got.closing, got.program_state, got.too_slow);
}

/// The quick case of the same table: well inside the term, as before.
#[test]
fn a_moderately_slow_reader_gets_the_tail_and_the_end() {
    let got = slow_reader(3_000_000, 64 * 1024, 25, "qf7-slow3fast");
    assert!(got.tail && got.closing && got.program_state, "output {} tail {} closing {}", got.output, got.tail, got.closing);
}

/// A FIFO at `path` opened for reading and writing: the open never blocks, a writer of the other end never blocks on
/// its open either, and the program's `read` waits for a line written here.
fn fifo(path: &Path) -> fs::File {
    let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: `name` is a valid NUL-terminated path for the duration of the call.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo {}", path.display());
    fs::OpenOptions::new().read(true).write(true).open(path).unwrap()
}

/// The events of the records that have reached the receiver since the last call (reads what is queued, does not wait).
fn new_records(journal: &std::os::unix::net::UnixDatagram) -> Vec<String> {
    journal.set_nonblocking(true).unwrap();
    let mut buffer = vec![0u8; 65536];
    let mut events = Vec::new();
    while let Ok(size) = journal.recv(&mut buffer) {
        let record = String::from_utf8_lossy(&buffer[..size]).into_owned();
        events.extend(record.lines().find_map(|l| l.strip_prefix("RUSTAM_EVENT=")).map(str::to_owned));
    }
    events
}

/// A client that falls behind the live stream by more than the limit is told `TooSlow`, and gets nothing after it: the
/// end does not turn that into a bare close.
///
/// The order is set by events, not by the speed of the machine: the program begins its 1.5 MB (three times the limit of
/// 512 KiB this session is given, `--view-limit`, and more than that and the socket buffer) once the view has its
/// snapshot, so all of it is live stream; the view reads nothing until the
/// session records that it told the view `TooSlow`, then takes its queue a little at a time — so it keeps progressing
/// and its queue is not empty — until the end is recorded, and the rest after it. A view that took its whole queue
/// before the program ended would be gone with no view left, and the session would rightly wait for the next view for
/// ever. (With the default 4 MiB limit the test needed 5 MB of output, which a debug build under load did not get
/// through its terminal in the 60 s a record is waited for.)
#[test]
fn a_reader_over_the_limit_is_still_told_too_slow() {
    let dir = TempDir::new("qf7-slow30");
    let journal = journal_receiver(&dir.path().join("journal"));
    let go_path = dir.path().join("go");
    let mut go = fifo(&go_path);
    let script = format!(
        "read _ < '{}'; yes abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ | head -c 1500000; echo; \
         echo TAILMARK; exit 3",
        go_path.display());
    let mut session = Session::spawn(
        session_command()
            .env("RUNTIME_DIRECTORY", dir.path().join("run"))
            .arg("--journal")
            .arg(dir.path().join("journal"))
            .args(["--no-cgroup", "--id", "f1f1f1f1f1f1", "--name", "w52", "--cols", "80", "--rows", "24", "--cell-w", "10",
                "--cell-h", "20", "--scrollback", "100", "--view-limit", "524288", "--", "sh", "-c", &script]),
    );
    let mut stream = connect(&dir);
    stream.write_all(&encode_frame(&view_hello()).unwrap()).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let mut parser = FrameParser::default();
    let mut received = Vec::new();
    let mut buf = vec![0u8; 32 * 1024];
    while !received.iter().any(|m| matches!(m, Message::SnapshotEnd)) {
        let size = stream.read(&mut buf).expect("no snapshot in time");
        assert!(size > 0, "the session closed before the snapshot");
        received.extend(parser.push(&buf[..size]).unwrap());
    }
    go.write_all(b"\n").unwrap();
    wait_for_record(&journal, "too-slow", "");
    let mut events = Vec::new();
    let released = std::time::Instant::now();
    loop {
        events.extend(new_records(&journal));
        let ended = events.iter().any(|e| e == "end");
        let size = stream.read(&mut buf).expect("the session neither sent nor closed in time");
        if size == 0 {
            break;
        }
        received.extend(parser.push(&buf[..size]).unwrap());
        if !ended {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    let output: Vec<u8> = received.iter().filter_map(|m| match m { Message::Output(b) => Some(b.as_slice()), _ => None })
        .flatten().copied().collect();
    let tail = output.windows(8).any(|w| w == b"TAILMARK");
    let too_slow = matches!(received.last(), Some(Message::TooSlow));
    let seen = format!("output {} tail {tail} too_slow {too_slow}, {:?} after the release, records {events:?}",
        output.len(), released.elapsed());
    assert!(events.iter().any(|e| e == "end"), "the view's queue ran out before the end: {seen}");
    assert!(too_slow && !tail, "{seen}");
    session.wait();
}

/// A view that takes nothing is left once the term after the end has run out, and only it: an observer that reads has
/// the program's state and `Closing` by then, and the session ends when the view is gone.
#[test]
fn a_client_that_takes_nothing_is_left_and_the_reader_beside_it_is_not() {
    let dir = TempDir::new("qf7-drain");
    let journal = journal_receiver(&dir.path().join("journal"));
    let mut session = spawn_session(&dir, "f2f2f2f2f2f2", "20", "100000", &["sh", "-c", "seq 1 100000; exit 3"]);
    let mut observer = connect(&dir);
    observer.write_all(&encode_frame(&observer_hello()).unwrap()).unwrap();
    let reader = std::thread::spawn(move || read_until_eof(&mut observer));
    let mut stuck = connect(&dir);
    wait_for_record(&journal, "state", "Exited");
    stuck.write_all(&encode_frame(&view_hello_cols(20)).unwrap()).unwrap();
    wait_for_record(&journal, "end", "ViewedAfterExit");
    let ended = std::time::Instant::now();
    let seen = reader.join().unwrap();
    assert!(seen.iter().any(|m| matches!(m, Message::ProgramState(ProgramState::Exited { .. }))), "the reader lost the state");
    assert!(seen.iter().any(|m| matches!(m, Message::Closing)), "the reader lost Closing");
    assert!(ended.elapsed() < Duration::from_secs(4), "the reader waited for the stuck client");
    assert!(!session.exited(), "the session went away with the stuck client's queue unwritten");
    while ended.elapsed() < Duration::from_secs(12) {
        if session.exited() {
            assert!(ended.elapsed() >= Duration::from_secs(4), "the client was left before its term: {:?}", ended.elapsed());
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("the session still waits for a client that takes nothing");
}

/// The next `Activity` an observer gets, within ten seconds.
fn next_activity(stream: &mut UnixStream, parser: &mut FrameParser) -> bool { next_activity_of(stream, parser).working }
/// `next_activity`, the whole message: the command a shell runs too.
fn next_activity_of(stream: &mut UnixStream, parser: &mut FrameParser) -> rustam_proto::Activity {
    let mut buffer = [0u8; 4096];
    loop {
        let size = stream.read(&mut buffer).expect("no activity in time");
        assert!(size > 0, "socket closed before an activity");
        if let Some(activity) = parser.push(&buffer[..size]).unwrap().into_iter().find_map(|m| match m { Message::Activity(a) => Some(a), _ => None }) {
            return activity;
        }
    }
}

/// An observer's view of a session's activity: every `Activity` frame in order, none lost when several come in one read.
struct Watch { stream: UnixStream, parser: FrameParser, queue: std::collections::VecDeque<rustam_proto::Activity>, frames: usize }
impl Watch {
    /// Connect as an observer: the welcome's activity, and the watch.
    fn open(dir: &TempDir) -> (Option<rustam_proto::Activity>, Self) {
        let mut stream = connect(dir);
        stream.write_all(&encode_frame(&observer_hello()).unwrap()).unwrap();
        let mut watch = Self { stream, parser: FrameParser::default(), queue: Default::default(), frames: 0 };
        let mut buffer = [0u8; 4096];
        loop {
            let size = watch.stream.read(&mut buffer).unwrap();
            assert!(size > 0, "socket closed before the welcome");
            let mut welcome = None;
            for message in watch.parser.push(&buffer[..size]).unwrap() {
                match message {
                    Message::Welcome(w) => welcome = Some(w.activity),
                    Message::Activity(a) if welcome.is_some() => watch.queue.push_back(a),
                    _ => (),
                }
            }
            if let Some(activity) = welcome { watch.frames = watch.queue.len(); return (activity, watch); }
        }
    }
    /// The next frame, within the socket's ten seconds.
    fn next(&mut self) -> rustam_proto::Activity {
        let mut buffer = [0u8; 4096];
        while self.queue.is_empty() {
            let size = self.stream.read(&mut buffer).expect("no activity in time");
            assert!(size > 0, "socket closed before an activity");
            for message in self.parser.push(&buffer[..size]).unwrap() {
                if let Message::Activity(a) = message { self.frames += 1; self.queue.push_back(a); }
            }
        }
        self.queue.pop_front().unwrap()
    }
    /// Frames until one that `done` takes; the ones before it, for asserting on.
    fn until(&mut self, done: impl Fn(&rustam_proto::Activity) -> bool) -> Vec<rustam_proto::Activity> {
        let mut before = Vec::new();
        loop {
            let a = self.next();
            if done(&a) { return before; }
            before.push(a);
        }
    }
    /// A shell's first prompt is its own output, not work (w12-dot3): no frame comes for it. A welcome at work (output
    /// read before the shell had its terminal) is waited out.
    fn settle(&mut self, welcome: &rustam_proto::Activity) {
        if welcome.working { self.until(|a| !a.working); }
    }
}
fn shell_session(dir: &TempDir, id: &str) -> (Session, UnixStream, Watch) {
    let session = spawn_session(dir, id, "80", "100", &["bash", "--norc", "--noprofile", "-i"]);
    let mut view = connect(dir);
    view.write_all(&encode_frame(&view_hello()).unwrap()).unwrap();
    let (welcome, mut watch) = Watch::open(dir);
    watch.settle(&welcome.expect("a shell tells its activity"));
    // The first prompt gives no frame: a pause lets bash reach its line editor, so the first line is typed at the prompt
    // as the owner types it, not ahead (a line typed ahead has its prompt and echo written after readline let the
    // terminal go back to canonical mode: the shell runs it). It only paces the input; nothing is asserted on time.
    std::thread::sleep(Duration::from_millis(500));
    (session, view, watch)
}
fn type_line(view: &mut UnixStream, line: &str) { view.write_all(&encode_frame(&Message::Input(format!("{line}\r").into_bytes())).unwrap()).unwrap(); }

/// Lead w10-dot2 (hour-crit-05 A1): a command that waits for input (`cat`) is named but at rest, also through the echo
/// of its line; a stream of output is work. All by the order of events, no times.
#[test]
fn a_shell_names_its_command_and_works_only_while_it_writes() {
    let dir = TempDir::new("w10-dot2-cat");
    let _journal = journal_receiver(&dir.path().join("journal"));
    let (mut session, mut view, mut watch) = shell_session(&dir, "w10d000000a1");
    type_line(&mut view, "cat");
    let before = watch.until(|a| a.command.as_deref() == Some("cat"));
    assert!(before.iter().all(|a| !a.working), "the echo of the line is not work: {before:?}");
    // cat waits: the next news is the end of it, when the owner ends its input — the shell's prompt, then rest.
    view.write_all(&encode_frame(&Message::Input(b"\x04".to_vec())).unwrap()).unwrap();
    // p-crit4 B3: the prompt bash writes after it is not work: "at the prompt" at once, no frame of work.
    assert_eq!(watch.next(), rustam_proto::Activity { working: false, command: None }, "the prompt after cat");
    // `yes | head -c 1M`: a stream of output is work, one spell of it.
    type_line(&mut view, "yes | head -c 1000000");
    let frames = watch.frames;
    let spell = watch.until(|a| !a.working);
    assert!(spell.iter().all(|a| a.working) && !spell.is_empty(), "work, then rest: {spell:?}");
    assert!(watch.frames - frames <= 4, "one spell of work: {} frames", watch.frames - frames);
    type_line(&mut view, "exit");
    session.wait();
}

/// Lead w10-dot2 (hour-crit-05 A2: 44 frames in 6 s): a loop of short commands that write is one spell of work.
#[test]
fn a_loop_of_short_commands_does_not_blink() {
    let dir = TempDir::new("w10-dot2-loop");
    let _journal = journal_receiver(&dir.path().join("journal"));
    let (mut session, mut view, mut watch) = shell_session(&dir, "w10d000000b2");
    let frames = watch.frames;
    type_line(&mut view, "for i in $(seq 100); do /bin/echo x; /bin/sleep 0.02; done");
    let spell = watch.until(|a| !a.working);
    let count = watch.frames - frames;
    eprintln!("loop: {count} activity frames: {spell:?}");
    assert!(spell.iter().all(|a| a.working), "no rest inside the loop: {spell:?}");
    assert!(count <= 4, "the loop blinks: {count} frames");
    assert!((1..=2).contains(&spell.len()), "one or two frames of work: {spell:?}");
    type_line(&mut view, "exit");
    session.wait();
}

/// hour-crit-06 A1: the owner's bash, no OSC 133, `PS1='[\u@\h \W]\$ '`: an empty Enter, Backspace, Ctrl+U and Tab Tab
/// at the prompt are no work, and a quiet `sleep 1` is at rest all along and gives its name back at its end, with no work
/// after it.
#[test]
fn the_owners_keys_at_the_prompt_are_not_work() {
    let dir = TempDir::new("w12-dot3-keys");
    let _journal = journal_receiver(&dir.path().join("journal"));
    let (mut session, mut view, mut watch) = shell_session(&dir, "w12d000000b2");
    let key = |view: &mut UnixStream, bytes: &[u8]| {
        // Paced as the owner types (see `the_prompt_after_a_command_is_not_work`); nothing is asserted on time.
        std::thread::sleep(Duration::from_millis(300));
        view.write_all(&encode_frame(&Message::Input(bytes.to_vec())).unwrap()).unwrap();
    };
    key(&mut view, b"PS1='[\\u@\\h \\W]\\$ '\r");
    for bytes in [b"\r".as_slice(), b"\r", b"ab\x7f\x7f", b"echo some words\x15", b"ec\t\t", b"\x15", b"sleep 1\r"] { key(&mut view, bytes); }
    let before = watch.until(|a| a.command.as_deref() == Some("sleep"));
    assert!(before.iter().all(|a| !a.working), "the keys at the prompt are no work: {before:?}");
    assert_eq!(watch.next(), rustam_proto::Activity { working: false, command: None }, "sleep ends: at the prompt at once, no work");
    key(&mut view, b"cat\r");
    let after = watch.until(|a| a.command.as_deref() == Some("cat"));
    assert!(after.iter().all(|a| !a.working), "no work after sleep: {after:?}");
    key(&mut view, b"\x04");
    type_line(&mut view, "exit");
    session.wait();
}

/// p-crit4 B3 (lead w12-dot3): the prompt bash writes after a command (with its bracketed-paste codes, longer than any
/// echo room) is the shell's own output in its line editor: not one frame of work, before or after `cat` waits.
#[test]
fn the_prompt_after_a_command_is_not_work() {
    let dir = TempDir::new("w12-dot3-prompt");
    let _journal = journal_receiver(&dir.path().join("journal"));
    let (mut session, mut view, mut watch) = shell_session(&dir, "w12d000000a1");
    // Typed as the owner types, a line at a time at the prompt: a line typed ahead is read by readline at once, and its
    // prompt and echo come after the terminal is back in canonical mode (the shell runs it): that is not this case. The
    // pause only paces the input; nothing is asserted on time.
    for line in ["/bin/true", "cd /", "/bin/true", "cat"] {
        std::thread::sleep(Duration::from_millis(300));
        type_line(&mut view, line);
    }
    let before = watch.until(|a| a.command.as_deref() == Some("cat"));
    assert!(before.iter().all(|a| !a.working), "three prompts and the echo of four lines, no work: {before:?}");
    view.write_all(&encode_frame(&Message::Input(b"\x04".to_vec())).unwrap()).unwrap();
    assert_eq!(watch.next(), rustam_proto::Activity { working: false, command: None }, "the prompt after cat: no work");
    type_line(&mut view, "exit");
    session.wait();
}

/// Lead w9-dot: a program that tells nothing (here `timeout`, not a shell) is at work while it writes and at rest
/// once it has been quiet for the session's quiet spell (2 s), before it ends.
#[test]
fn a_program_that_tells_nothing_rests_after_its_output_stops() {
    let dir = TempDir::new("w9-dot-quiet");
    let _journal = journal_receiver(&dir.path().join("journal"));
    let ready = dir.path().join("ready");
    let script = format!("while [ ! -e {} ]; do sleep 0.05; done; echo working; sleep 4", ready.display());
    let mut session = spawn_session(&dir, "w9d0000000b2", "80", "100", &["timeout", "8", "sh", "-c", &script]);
    let mut observer = connect(&dir);
    observer.write_all(&encode_frame(&observer_hello()).unwrap()).unwrap();
    let mut parser = FrameParser::default();
    let mut buffer = [0u8; 4096];
    let welcome = loop {
        let size = observer.read(&mut buffer).unwrap();
        if let Some(Message::Welcome(w)) = parser.push(&buffer[..size]).unwrap().into_iter().find(|m| matches!(m, Message::Welcome(_))) { break w; }
    };
    assert_eq!(welcome.activity, Some(rustam_proto::Activity { working: false, command: None }), "nothing written yet");
    fs::write(&ready, "").unwrap();
    assert!(next_activity(&mut observer, &mut parser), "its output is work");
    let wrote = std::time::Instant::now();
    assert!(!next_activity(&mut observer, &mut parser), "its quiet is rest");
    let quiet = wrote.elapsed();
    assert!(quiet >= Duration::from_millis(1900) && quiet < Duration::from_millis(3500), "after the quiet spell, before the end: {quiet:?}");
    drop(session.0.kill());
    session.wait();
}

/// hour-crit-05 B3: a program run by hand in a shell tells its status (OSC 7501) and ends; once the shell has its
/// terminal back, the session clears that word, so the window reads the shell's own work again.
#[test]
fn the_status_of_a_command_ends_when_its_shell_has_the_terminal_back() {
    let dir = TempDir::new("w10-dot2-b3");
    let _journal = journal_receiver(&dir.path().join("journal"));
    let (mut session, mut view, mut watch) = shell_session(&dir, "w10d000000c3");
    type_line(&mut view, r"/usr/bin/printf '\033]7501;state=idle:app=claude-code\007'; /bin/sleep 1");
    let mut buffer = [0u8; 4096];
    let mut states = Vec::new();
    while !states.contains(&rustam_proto::osc7501::StreamState::Clear) {
        let size = watch.stream.read(&mut buffer).expect("no clear in time");
        assert!(size > 0, "socket closed");
        for message in watch.parser.push(&buffer[..size]).unwrap() {
            if let Message::StreamStatus(s) = message { states.push(s.state); }
        }
    }
    assert_eq!(states, [rustam_proto::osc7501::StreamState::Idle, rustam_proto::osc7501::StreamState::Clear], "told, then cleared when the shell had its terminal back");
    type_line(&mut view, "exit");
    session.wait();
}

/// A session whose program is `program`, told to go on by a file once its observer is in: the observer and the welcome.
fn session_told_to_go(dir: &TempDir, id: &str, program: &[&str]) -> (Session, Watch) {
    let session = spawn_session(dir, id, "80", "100", program);
    let (welcome, watch) = Watch::open(dir);
    assert_eq!(welcome, Some(rustam_proto::Activity { working: false, command: None }), "nothing written yet");
    fs::write(dir.path().join("go"), "").unwrap();
    (session, watch)
}
/// The script that waits for the file `go` of `dir`, then runs `then`.
fn when_told(dir: &TempDir, then: &str) -> String { format!("while [ ! -e {} ]; do sleep 0.05; done; {then}", dir.path().join("go").display()) }

/// hc-07 B1 (RU-114 (8)): a shell without job control (`sh -c …`) runs its commands in its own group and waits for them;
/// their output is work and they are named, also when the terminal is out of canonical mode (it read as the shell's own
/// line editor: never work, "at the prompt").
#[test]
fn the_commands_of_a_shell_without_job_control_work_and_are_named() {
    for (id, raw) in [("s312000000a1", ""), ("s312000000a2", "stty -icanon; ")] {
        let dir = TempDir::new("s312-sh-c");
        let _journal = journal_receiver(&dir.path().join("journal"));
        let script = when_told(&dir, &format!("{raw}yes | head -c 1000000; sleep 3"));
        let (mut session, mut watch) = session_told_to_go(&dir, id, &["sh", "-c", &script]);
        let first = watch.next();
        assert!(first.working, "{raw}yes | head: its output is work: {first:?}");
        assert!(matches!(first.command.as_deref(), Some("yes" | "head")), "named by its command: {first:?}");
        drop(session.0.kill());
        session.wait();
    }
    // hc-07's own measure: the shell itself writes, out of canonical mode, between its commands.
    let dir = TempDir::new("s312-sh-c");
    let _journal = journal_receiver(&dir.path().join("journal"));
    let script = when_told(&dir, "stty -icanon; for i in 1 2 3 4 5 6 7 8 9 10; do echo line $i; sleep 0.2; done; sleep 3");
    let (mut session, mut watch) = session_told_to_go(&dir, "s312000000a3", &["sh", "-c", &script]);
    assert!(watch.next().working, "the lines a shell without job control writes itself are work");
    drop(session.0.kill());
    session.wait();
}

/// hc-07 B1: `bash script.sh` with output — its builtins' lines and an external command's — is work.
#[test]
fn a_script_run_by_bash_that_writes_is_work() {
    let dir = TempDir::new("s312-script");
    let _journal = journal_receiver(&dir.path().join("journal"));
    let script = dir.path().join("script.sh");
    fs::write(&script, when_told(&dir, "for i in $(seq 300); do echo line $i; done; ls -la /; sleep 3\n")).unwrap();
    let (mut session, mut watch) = session_told_to_go(&dir, "s312000000b1", &["bash", script.to_str().unwrap()]);
    assert!(watch.next().working, "the script's output is work");
    drop(session.0.kill());
    session.wait();
}

/// hc-07 B2 (RU-114 (9)): `seq … | less` once `seq` has ended: the terminal is held by `less`, named so, not "at the
/// prompt"; the page less draws on the owner's Enter is its answer, not work.
#[test]
fn a_pipeline_whose_first_command_ended_is_named_by_the_one_left() {
    let dir = TempDir::new("s312-less");
    let _journal = journal_receiver(&dir.path().join("journal"));
    let (mut session, mut view, mut watch) = shell_session(&dir, "s312000000c1");
    type_line(&mut view, "seq 1 50 | TERM=xterm LESS= less");
    let before = watch.until(|a| a.command.as_deref() == Some("less"));
    // While `seq` lives the group bears its name (the leader names a pipeline, `cat f | less` reads "cat").
    assert!(before.iter().all(|a| !a.working && matches!(a.command.as_deref(), None | Some("seq"))), "{before:?}");
    view.write_all(&encode_frame(&Message::Input(b"q".to_vec())).unwrap()).unwrap();
    assert_eq!(watch.next(), rustam_proto::Activity { working: false, command: None }, "less ends: the prompt, no work");
    type_line(&mut view, "exit");
    session.wait();
}

/// hc-07 B3, B4 (RU-114 (10)): keys in a shell run inside the shell, and `PROMPT_COMMAND` in both: no frame of work.
#[test]
fn keys_in_a_shell_inside_the_shell_and_its_prompt_command_are_not_work() {
    let dir = TempDir::new("s312-nested");
    let _journal = journal_receiver(&dir.path().join("journal"));
    let (mut session, mut view, mut watch) = shell_session(&dir, "s312000000d1");
    let key = |view: &mut UnixStream, bytes: &[u8]| {
        // Paced as the owner types (see `the_prompt_after_a_command_is_not_work`); nothing is asserted on time.
        std::thread::sleep(Duration::from_millis(300));
        view.write_all(&encode_frame(&Message::Input(bytes.to_vec())).unwrap()).unwrap();
    };
    // The owner's bash sets its title by lines before readline takes the terminal (`/etc/bash.bashrc`).
    const TITLE: &[u8] = b"PROMPT_COMMAND='printf \"\\033]0;%s@%s:%s\\007\" \"$USER\" \"${HOSTNAME%%.*}\" \"${PWD/#$HOME/\\~}\"'\r";
    key(&mut view, TITLE);
    // Each line at the prompt, not typed ahead while a command runs (see `the_prompt_after_a_command_is_not_work`).
    for bytes in [b"/bin/true\r".as_slice(), b"true\r", b"cd /\r", b"/bin/sleep 0.1\r"] { key(&mut view, bytes); }
    key(&mut view, b"bash --norc --noprofile -i\r");
    let outer = watch.until(|a| a.command.as_deref() == Some("bash"));
    assert!(outer.iter().all(|a| !a.working), "PROMPT_COMMAND after each command of the outer bash: {outer:?}");
    key(&mut view, TITLE);
    for bytes in [b"\r".as_slice(), b"ab\x7f\x7f", b"true\r", b"/bin/true\r", b"cd /tmp\r", b"cat\r"] { key(&mut view, bytes); }
    let inner = watch.until(|a| a.command.as_deref() == Some("cat"));
    assert!(inner.iter().all(|a| !a.working), "keys and PROMPT_COMMAND of the inner bash: {inner:?}");
    key(&mut view, b"\x04");
    assert_eq!(watch.next(), rustam_proto::Activity { working: false, command: Some("bash".into()) }, "cat ends: the inner bash, no work");
    key(&mut view, b"exit\r");
    assert_eq!(watch.next(), rustam_proto::Activity { working: false, command: None }, "the inner bash ends: no work");
    type_line(&mut view, "exit");
    session.wait();
}
