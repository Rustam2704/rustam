//! Dictates a 16 kHz mono s16le file at recording pace with this user's Claude sign-in, prints the events and
//! releases the key at the end of the file.
//!
//! dictate_file <file.pcm> [project folder]

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use rustam_voice::{Breaker, Env, Event, Pcm};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let Some(file) = args.get(1) else {
        eprintln!("usage: dictate_file <file.pcm> [project folder]");
        std::process::exit(2);
    };
    let project = args.get(2).map(PathBuf::from);
    let bytes = match std::fs::read(file) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{file}: {e}");
            std::process::exit(2);
        }
    };
    // 32 bytes per millisecond; the last chunk is delivered 100 ms after its start.
    let length = Duration::from_millis(bytes.len() as u64 / 32 + 100);
    println!("audio: {:.1} s", bytes.len() as f64 / 32000.0);

    let (tx, rx) = mpsc::channel();
    let hold = rustam_voice::start(&Env::user(), project.as_deref(), &Breaker::default(), Box::new(Pcm::paced(bytes)), move |e| {
        let _ = tx.send(e);
    });
    let started = std::time::Instant::now();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(length);
            println!("[{:>6} ms] release", started.elapsed().as_millis());
            hold.release();
        });
        let mut peak = 0.0f32;
        for event in rx.iter() {
            let at = started.elapsed().as_millis();
            match event {
                Event::Level(l) => peak = peak.max(l),
                Event::Interim(text) => println!("[{at:>6} ms] interim: {text}"),
                Event::Done(text) => {
                    println!("[{at:>6} ms] done: {text:?} (peak level {peak:.2})");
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
