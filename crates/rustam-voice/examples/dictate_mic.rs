//! Dictates from the microphone with this user's Claude sign-in: records for the given number of seconds (5 by
//! default), then releases the key and prints the text.
//!
//! dictate_mic [seconds] [project folder]

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use rustam_voice::{Breaker, Env, Event, Mic};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let seconds: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(5);
    let project = args.get(2).map(PathBuf::from);
    let (tx, rx) = mpsc::channel();
    let hold = rustam_voice::start(&Env::user(), project.as_deref(), &Breaker::default(), Box::new(Mic), move |e| {
        let _ = tx.send(e);
    });
    println!("speak for {seconds} s");
    let started = std::time::Instant::now();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_secs(seconds));
            hold.release();
        });
        for event in rx.iter() {
            let at = started.elapsed().as_millis();
            match event {
                Event::Level(_) => {}
                Event::Interim(text) => println!("[{at:>6} ms] {text}"),
                Event::Done(text) => {
                    println!("[{at:>6} ms] done: {text:?}");
                    break;
                }
                Event::Failed { message, salvaged } => {
                    println!("[{at:>6} ms] failed: {message} (salvaged {salvaged:?})");
                    break;
                }
            }
        }
    });
}
