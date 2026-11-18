//! `stop_helpers` in a test process of its own: it signals every helper of the process, so it must not share one with
//! the other tests of `run_bounded`.
use std::os::unix::process::ExitStatusExt;
use std::process::Command;
use std::time::{Duration, Instant};
use rustam_data::sys::proc::{run_bounded, stop_helpers};

#[test]
fn a_leaving_process_takes_the_helpers_it_waits_for_with_their_groups() {
    let start = Instant::now();
    let worker = std::thread::spawn(|| {
        let mut helper = Command::new("sh");
        helper.args(["-c", "sleep 30 & wait"]);
        run_bounded(helper, None, Duration::from_secs(60), 1024)
    });
    // The helper is in the list once it has started; until then there is nothing to stop.
    while stop_helpers() == 0 {
        assert!(start.elapsed() < Duration::from_secs(10), "the helper never started");
        std::thread::yield_now();
    }
    let done = worker.join().unwrap().expect("the worker ends as after any helper");
    assert_eq!(done.status.signal(), Some(9));
    assert!(start.elapsed() < Duration::from_secs(20), "the group went at once, its child too (the pipes closed)");
    assert_eq!(stop_helpers(), 0, "a collected helper leaves the list");
}
