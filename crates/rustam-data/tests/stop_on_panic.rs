//! The guard of the helpers' owner: a panic that unwinds through it ends the helpers, and the ordered way out (the one
//! that writes state) is not run. A test process of its own: `stop_helpers` signals every helper of the process.
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::os::unix::process::ExitStatusExt;
use std::process::Command;
use std::time::{Duration, Instant};
use rustam_data::sys::proc::{run_bounded, StopHelpersOnDrop};

/// Stands in for the window: `leave` is the ordered way out that writes the state.
struct Owner { _helpers: StopHelpersOnDrop, left: std::rc::Rc<std::cell::Cell<bool>> }
impl Owner { fn leave(self) { self.left.set(true); } }

#[test]
fn a_panic_in_the_owner_ends_the_helpers_and_writes_nothing() {
    let dir = std::env::temp_dir().join(format!("rustam-stop-on-panic-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ready = dir.join("ready");
    let script = format!("echo up > '{}'; sleep 30", ready.display());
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
    let left = std::rc::Rc::new(std::cell::Cell::new(false));
    let owner = Owner { _helpers: StopHelpersOnDrop, left: left.clone() };
    let outcome = catch_unwind(AssertUnwindSafe(move || { let _owner = owner; panic!("a broken pass"); }));
    assert!(outcome.is_err());
    assert!(!left.get(), "the ordered way out (state written) must not run from a broken pass");
    let done = worker.join().unwrap().expect("the worker ends as after any helper");
    assert_eq!(done.status.signal(), Some(15), "the helper was told to stop by the unwinding");
    // the normal way out does the same through the same guard
    let calm = Owner { _helpers: StopHelpersOnDrop, left: left.clone() };
    calm.leave();
    assert!(left.get());
    let _ = std::fs::remove_file(&ready);
    let _ = std::fs::remove_dir(&dir);
}
