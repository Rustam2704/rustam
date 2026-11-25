//! The microphone as a [`Capture`]: the system's default input, 16 kHz mono s16le (what the service is told it gets).
//!
//! The audio stream of `cpal` must stay on the thread that made it, so one thread per hold opens the device, reports
//! whether that worked, and then sleeps on a channel until [`Recording::stop`] (or the drop of the recording) wakes
//! it to close the device. Nothing is polled: audio arrives in the device's own callback.

use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::{Capture, ChunkFn, EndedFn, Recording};

const NO_DEVICE: &str = "No microphone is available. Check that an input device is connected and selected.";

/// The default input device of the system.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mic;

struct Running {
    /// Dropping the sender wakes the device thread, which closes the stream.
    stop: Option<mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Running {
    fn close(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Recording for Running {
    fn stop(mut self: Box<Self>) {
        self.close();
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.close();
    }
}

impl Capture for Mic {
    fn start(self: Box<Self>, chunk: ChunkFn, ended: EndedFn) -> Result<Box<dyn Recording>, String> {
        let (opened_tx, opened_rx) = mpsc::channel::<Result<(), String>>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let thread = std::thread::Builder::new()
            .name("rustam-voice-mic".into())
            .spawn(move || {
                let stream = match open(chunk, ended) {
                    Ok(stream) => stream,
                    Err(e) => {
                        let _ = opened_tx.send(Err(e));
                        return;
                    }
                };
                let _ = opened_tx.send(Ok(()));
                // Returns when the recording is stopped or dropped: the sender is gone.
                let _ = stop_rx.recv();
                drop(stream);
            })
            .map_err(|e| format!("Failed to start audio capture: {e}"))?;
        match opened_rx.recv() {
            Ok(Ok(())) => Ok(Box::new(Running { stop: Some(stop_tx), thread: Some(thread) })),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err("Failed to start audio capture. Check that your microphone is accessible.".to_string())
            }
        }
    }
}

fn open(mut chunk: ChunkFn, ended: EndedFn) -> Result<cpal::Stream, String> {
    let device = cpal::default_host().default_input_device().ok_or_else(|| NO_DEVICE.to_string())?;
    let config =
        cpal::StreamConfig { channels: 1, sample_rate: cpal::SampleRate(16_000), buffer_size: cpal::BufferSize::Default };
    let ended = Arc::new(Mutex::new(Some(ended)));
    let mut bytes = Vec::new();
    let stream = device
        .build_input_stream(
            &config,
            move |samples: &[i16], _: &cpal::InputCallbackInfo| {
                bytes.clear();
                bytes.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
                chunk(&bytes);
            },
            move |_error| {
                // The device went away: the capture is over, once.
                if let Some(ended) = ended.lock().unwrap_or_else(PoisonError::into_inner).take() {
                    ended();
                }
            },
            None,
        )
        .map_err(|e| format!("Failed to start audio capture: {e}"))?;
    stream.play().map_err(|e| format!("Failed to start audio capture: {e}"))?;
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// Needs a real input device: run with `--ignored`. Nothing is kept of what is heard.
    #[test]
    #[ignore]
    fn the_default_input_gives_sixteen_thousand_samples_a_second_and_stops() {
        let bytes = Arc::new(AtomicUsize::new(0));
        let counted = bytes.clone();
        let recording = Box::new(Mic)
            .start(Box::new(move |c| { counted.fetch_add(c.len(), Ordering::Relaxed); }), Box::new(|| {}))
            .expect("the microphone opens");
        std::thread::sleep(Duration::from_millis(1000));
        recording.stop();
        let at_stop = bytes.load(Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(bytes.load(Ordering::Relaxed), at_stop, "no chunk comes after stop");
        assert!((24_000..=34_000).contains(&at_stop), "about one second of 16 kHz s16le mono, got {at_stop} bytes");
    }
}
