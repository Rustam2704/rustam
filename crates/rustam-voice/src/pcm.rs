//! Audio from memory: a stand-in microphone for tests and file dictation.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::{Capture, ChunkFn, EndedFn, Recording};

/// 100 ms of 16 kHz mono s16le.
const CHUNK: usize = 3200;
const CHUNK_TIME: Duration = Duration::from_millis(100);

/// Ready audio bytes, delivered in 100 ms chunks either at recording pace or all at once.
#[derive(Clone, Debug)]
pub struct Pcm {
    bytes: Vec<u8>,
    paced: bool,
    ends: bool,
}

impl Pcm {
    /// One chunk every 100 ms, like a microphone.
    pub fn paced(bytes: Vec<u8>) -> Pcm {
        Pcm { bytes, paced: true, ends: false }
    }

    /// All chunks at once, before `start` returns.
    pub fn instant(bytes: Vec<u8>) -> Pcm {
        Pcm { bytes, paced: false, ends: false }
    }

    /// Report the end of the data as the capture ending by itself.
    pub fn ending(mut self) -> Pcm {
        self.ends = true;
        self
    }
}

struct Instantly;

impl Recording for Instantly {
    fn stop(self: Box<Self>) {}
}

struct Paced {
    stop: mpsc::Sender<()>,
    thread: std::thread::JoinHandle<()>,
}

impl Recording for Paced {
    fn stop(self: Box<Self>) {
        drop(self.stop);
        let _ = self.thread.join();
    }
}

impl Capture for Pcm {
    fn start(self: Box<Self>, mut chunk: ChunkFn, ended: EndedFn) -> Result<Box<dyn Recording>, String> {
        let Pcm { bytes, paced, ends } = *self;
        if !paced {
            bytes.chunks(CHUNK).for_each(&mut chunk);
            if ends {
                ended();
            }
            return Ok(Box::new(Instantly));
        }
        let (stop, stopped) = mpsc::channel::<()>();
        let thread = std::thread::Builder::new()
            .name("rustam-voice-pcm".into())
            .spawn(move || {
                let t0 = Instant::now();
                for (i, piece) in bytes.chunks(CHUNK).enumerate() {
                    // The pace of a microphone: the chunk is ready when its 100 ms have been "recorded".
                    let due = t0 + CHUNK_TIME * (i as u32 + 1);
                    match stopped.recv_timeout(due.saturating_duration_since(Instant::now())) {
                        Err(mpsc::RecvTimeoutError::Timeout) => chunk(piece),
                        _ => return,
                    }
                }
                if ends {
                    ended();
                }
            })
            .map_err(|e| format!("Failed to start audio capture: {e}"))?;
        Ok(Box::new(Paced { stop, thread }))
    }
}
