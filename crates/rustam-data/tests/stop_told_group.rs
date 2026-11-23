//! `stop_helpers` follows a group it has told to stop to the end of its grace by the group, not by its leader: a leader
//! that leaves on SIGTERM while a member of its group ignores SIGTERM must not leave that member alive. A test process of
//! its own (the list of helpers is process-global and `stop_helpers` signals all of it).
use std::process::Command;
use std::time::{Duration, Instant};
use rustam_data::sys::proc::{alive, run_bounded, stop_helpers};

#[test]
fn a_member_that_ignores_sigterm_does_not_outlive_its_told_leader() {
    let dir = std::env::temp_dir().join(format!("rustam-told-group-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (note, ready) = (dir.join("member"), dir.join("ready"));
    // the member ignores TERM (the disposition survives exec); the leader leaves on TERM
    let script = format!("(trap '' TERM; exec sleep 30) & echo $! > '{}'; trap 'exit 0' TERM; echo up > '{}'; wait", note.display(), ready.display());
    let worker = std::thread::spawn(move || {
        let mut helper = Command::new("sh");
        helper.args(["-c", &script]);
        run_bounded(helper, None, Duration::from_secs(60), 1024)
    });
    let begin = Instant::now();
    while !ready.exists() {
        assert!(begin.elapsed() < Duration::from_secs(10), "the helper never started");
        std::thread::yield_now();
    }
    let member: u32 = std::fs::read_to_string(&note).unwrap().trim().parse().unwrap();
    assert!(alive(member, None));
    assert_eq!(stop_helpers(), 1);
    let done = worker.join().unwrap().expect("the worker ends as after any helper");
    assert_eq!(done.status.code(), Some(0), "the leader left on SIGTERM");
    // the kill was sent before `stop_helpers` returned; the process leaves a moment later (a zombie counts as gone)
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive(member, None) {
        assert!(Instant::now() < deadline, "the member that ignores SIGTERM outlived `stop_helpers`");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(stop_helpers(), 0, "nothing is left in the list");
    let _ = std::fs::remove_file(&note);
    let _ = std::fs::remove_file(&ready);
    let _ = std::fs::remove_dir(&dir);
}
