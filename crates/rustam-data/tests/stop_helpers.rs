//! `stop_helpers` in a test process of its own: it signals every helper of the process, so it must not share one with
//! the other tests of `run_bounded`. One test function for the whole sequence: the list of helpers is process-global.
use std::os::unix::process::ExitStatusExt;
use std::process::Command;
use std::time::{Duration, Instant};
use rustam_data::sys::proc::{run_bounded, stop_helpers, GRACE};

/// Starts `script` as a helper on a worker thread. The script writes a marker file when its trap is set up (`wait_for`).
fn start(script: String) -> std::thread::JoinHandle<std::io::Result<rustam_data::sys::proc::Finished>> {
    std::thread::spawn(move || {
        let mut helper = Command::new("sh");
        helper.args(["-c", &script]);
        run_bounded(helper, None, Duration::from_secs(60), 1024)
    })
}

fn wait_for(path: &std::path::Path) {
    let start = Instant::now();
    while !path.exists() {
        assert!(start.elapsed() < Duration::from_secs(10), "the helper never started");
        std::thread::yield_now();
    }
}

#[test]
fn a_leaving_process_asks_its_helpers_first_and_kills_those_that_do_not_go() {
    let dir = std::env::temp_dir().join(format!("rustam-stop-helpers-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (ready, marker, ready2) = (dir.join("ready"), dir.join("marker"), dir.join("ready2"));

    // nothing runs: back at once, nobody told
    let begin = Instant::now();
    assert_eq!(stop_helpers(), 0);
    assert!(begin.elapsed() < Duration::from_millis(500));

    // a helper that cleans up on SIGTERM gets the chance, and `stop_helpers` does not wait out the grace for it
    let worker = start(format!("trap 'echo done > \"{}\"; exit 0' TERM; echo up > \"{}\"; sleep 30 & wait", marker.display(), ready.display()));
    wait_for(&ready);
    let begin = Instant::now();
    assert_eq!(stop_helpers(), 1);
    assert!(begin.elapsed() < GRACE, "waited the whole grace for a helper that left: {:?}", begin.elapsed());
    assert!(marker.exists(), "the helper's trap ran before the call returned");
    let done = worker.join().unwrap().expect("the worker ends as after any helper");
    assert_eq!(done.status.code(), Some(0));
    assert_eq!(stop_helpers(), 0, "a collected helper leaves the list");

    // a helper that ignores SIGTERM is killed when the grace is over
    let worker = start(format!("trap '' TERM; echo up > \"{}\"; while :; do sleep 0.2; done", ready2.display()));
    wait_for(&ready2);
    let begin = Instant::now();
    assert_eq!(stop_helpers(), 1);
    let took = begin.elapsed();
    assert!(took >= GRACE && took < GRACE + Duration::from_secs(2), "the kill came at the grace: {took:?}");
    let done = worker.join().unwrap().expect("the worker ends as after any helper");
    assert_eq!(done.status.signal(), Some(9));
    assert_eq!(stop_helpers(), 0);

    for file in [&ready, &marker, &ready2] { let _ = std::fs::remove_file(file); }
    let _ = std::fs::remove_dir(&dir);
}
