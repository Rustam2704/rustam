//! Live test of the session's rule for hook events: only a direct child of the program may send them.
//!
//! The sender must be a fresh binary as well, and cargo gives this package's tests no binary of `rustam-ctl`. So this
//! test runs without libtest (`harness = false`) and is its own sender: called as `<this test> --send-event NAME` it does
//! what `rustam-ctl event NAME` does (one `Hello` as `Role::Event`, one `HookEvent`, one answer) and exits 0, writing a
//! refusal to stderr as `rejected: <reason>`.

mod common;

use common::{Session, TempDir, journal_receiver, journal_started, session_command};
use rustam_proto::{
    End, EndMode, Hello, HookEvent, Role,
    frame::{FrameParser, Message, encode_frame},
    names,
};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

const NAME: &str = "event_sender_must_be_a_child_of_the_program";
const SEND: &str = "--send-event";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some(SEND) {
        let name = args.get(1).map(String::as_str).unwrap_or("");
        if let Err(reason) = deliver(name) {
            eprintln!("event {name}: {reason}");
        }
        return;
    }
    let Some(run) = selected(&args) else {
        println!("{NAME}: test");
        return;
    };
    if !run {
        println!("\nrunning 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out\n");
        return;
    }
    println!("\nrunning 1 test");
    let start = std::time::Instant::now();
    event_sender_must_be_a_child_of_the_program();
    println!(
        "test {NAME} ... ok\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in {:.2}s\n",
        start.elapsed().as_secs_f64()
    );
}

/// The libtest arguments cargo passes on (`cargo test -- …`): whether this test is chosen, `None` for `--list`.
fn selected(args: &[String]) -> Option<bool> {
    let (mut filters, mut skips, mut exact, mut ignored) = (Vec::new(), Vec::new(), false, false);
    let mut items = args.iter();
    while let Some(arg) = items.next() {
        match arg.as_str() {
            "--list" => return None,
            "--skip" => skips.extend(items.next().cloned()),
            "--exact" => exact = true,
            "--ignored" => ignored = true,
            "--test-threads" | "--color" | "--format" | "--logfile" | "-Z" => {
                items.next();
            }
            flag if flag.starts_with('-') => {}
            filter => filters.push(filter.to_owned()),
        }
    }
    let matches = |pattern: &String| if exact { NAME == pattern } else { NAME.contains(pattern.as_str()) };
    Some(!ignored && (filters.is_empty() || filters.iter().any(matches)) && !skips.iter().any(matches))
}

/// What `rustam-ctl event NAME` does: pass the JSON on stdin to the session named by the environment, read its answer.
fn deliver(name: &str) -> Result<(), String> {
    let id = std::env::var("RUSTAM_SESSION").map_err(|e| format!("RUSTAM_SESSION: {e}"))?;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or("no XDG_RUNTIME_DIR")?;
    let path = names::socket_path(Path::new(&runtime), &id).ok_or("RUSTAM_SESSION is not a session id")?;
    let mut input = Vec::new();
    std::io::stdin().read_to_end(&mut input).map_err(|e| format!("stdin: {e}"))?;
    let payload = serde_json::from_slice(&input).map_err(|e| format!("the event is not JSON: {e}"))?;
    let mut stream = UnixStream::connect(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    stream.set_read_timeout(Some(Duration::from_secs(1))).map_err(|e| e.to_string())?;
    let hello = Message::Hello(Hello {
        proto: rustam_proto::PROTO, role: Role::Event, cols: None, rows: None, cell_w: None, cell_h: None,
        colors: Default::default(), focused: false, take: false, build: None,
    });
    for message in [hello, Message::HookEvent(HookEvent { name: name.to_owned(), payload })] {
        stream.write_all(&encode_frame(&message).map_err(|e| format!("{e:?}"))?).map_err(|e| e.to_string())?;
    }
    let mut parser = FrameParser::default();
    let mut buffer = [0u8; 4096];
    loop {
        let size = stream.read(&mut buffer).map_err(|e| format!("no answer: {e}"))?;
        if size == 0 {
            return Err("the session closed without an answer".into());
        }
        if let Some(answer) = parser.push(&buffer[..size]).map_err(|e| format!("{e:?}"))?.into_iter().next() {
            return match answer {
                Message::Accepted => Ok(()),
                Message::Rejected(rejected) => Err(format!("rejected: {}", rejected.reason.replace('\n', " "))),
                other => Err(format!("unexpected answer {other:?}")),
            };
        }
    }
}

/// The program (a shell the launcher calls Claude Code, `--claude`) sends an event itself and through a grandchild.
/// Only the direct child is accepted; the observer sees one agent.
fn event_sender_must_be_a_child_of_the_program() {
    let id = "cccccccccccc";
    let tmp = TempDir::new("s7-events");
    let dir = tmp.path();
    let runtime = dir.join("rustam/s").join(id);
    // The program is Claude Code by the launcher's `--claude`, whatever it is called; a link to the shell is enough.
    let claude = dir.join("cc-wrapper");
    std::os::unix::fs::symlink("/bin/sh", &claude).unwrap();
    let sender = format!("{} {SEND}", std::env::current_exe().unwrap().display());
    let event = |agent: &str| {
        format!(
            "echo '{{\"session_id\":\"s\",\"agent_id\":\"{agent}\",\"agent_type\":\"x\"}}' | {sender} SubagentStart 2> {d}/{agent}.err; echo $? > {d}/{agent}.code",
            d = dir.display()
        )
    };
    // The second sender is started by an intermediate `sh`, so its parent is not the program.
    let script = format!(
        "{direct}; echo '{{\"agent_id\":\"grandchild\"}}' | sh -c '{sender} SubagentStart; exit 0' 2> {d}/grandchild.err; touch {d}/done; read line",
        direct = event("direct"),
        d = dir.display()
    );
    let journal = journal_receiver(&dir.join("journal"));
    let mut session = Session::spawn(
        session_command()
            .env("RUNTIME_DIRECTORY", &runtime)
            .env("XDG_RUNTIME_DIR", dir)
            .env("RUSTAM_SESSION", id)
            .env("RUSTAM_PROTO", "1")
            .arg("--journal")
            .arg(dir.join("journal"))
            .args(["--no-cgroup", "--claude", "--id", id, "--name", "probe", "--cols", "80", "--rows", "24",
                "--cell-w", "10", "--cell-h", "20", "--"])
            .arg(&claude)
            .args(["-c", &script]),
    );
    for _ in 0..250 {
        if dir.join("done").exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(dir.join("done").exists(), "the probe did not finish");
    let mut stream = UnixStream::connect(runtime.join("sock")).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let hello = Message::Hello(Hello {
        proto: rustam_proto::PROTO, role: Role::Observer, cols: None, rows: None, cell_w: None, cell_h: None,
        colors: Default::default(), focused: false, take: false, build: None,
    });
    stream.write_all(&encode_frame(&hello).unwrap()).unwrap();
    let mut parser = FrameParser::default();
    let mut buffer = [0u8; 4096];
    let welcome = loop {
        let size = stream.read(&mut buffer).unwrap();
        assert!(size > 0, "socket closed before Welcome");
        if let Some(Message::Welcome(w)) = parser.push(&buffer[..size]).unwrap().into_iter().next() {
            break w;
        }
    };
    let agents: Vec<_> = welcome.agents.by_id.keys().cloned().collect();
    let read = |name: &str| fs::read_to_string(dir.join(name)).unwrap();
    // Close the program so the session ends.
    stream.write_all(&encode_frame(&Message::End(End { mode: EndMode::Close })).unwrap()).unwrap();
    for _ in 0..250 {
        if session.exited() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(session.exited(), "the session did not end after End");
    assert_eq!(session.wait().code(), Some(0));
    assert_eq!(read("direct.code").trim(), "0");
    assert_eq!(read("direct.err"), "", "the direct child was refused");
    let grandchild = read("grandchild.err");
    assert!(grandchild.contains("rejected"), "the grandchild was not refused: {grandchild:?}");
    assert_eq!(agents, ["direct"]);
    assert!(journal_started(&journal, id), "the start record went elsewhere");
}
