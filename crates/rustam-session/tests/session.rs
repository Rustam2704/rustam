//! Live tests of the session process: the binary cargo has just built, a real program in a pty, a view on the socket.

mod common;

use common::{Session, TempDir, journal_receiver, journal_started, session_command};
use rustam_proto::{
    Hello, ProgramState, Role,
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
    assert!(journal_started(&journal, "aaaaaaaaaaaa"), "the start record went elsewhere");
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
