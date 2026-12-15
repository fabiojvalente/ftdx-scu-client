//! Real-time playback of a prepared voice message onto the TX audio stream.
//!
//! Mirrors [`crate::input::MicInput`] but instead of capturing from a device it
//! emits 10 ms packets from an in-memory clip at wall-clock pace, followed by a
//! configurable tail of silence so the transmitter can be unkeyed cleanly after
//! the last syllable.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::clip::PreparedClip;
use crate::input::TxAudioSink;
use crate::{encode_tx, AUDIO_FRAMES_PER_PACKET};

struct Control {
    stop: AtomicBool,
    done: AtomicBool,
    /// Frames emitted so far (audio + tail).
    progress: AtomicU64,
    gain_bits: AtomicU32,
}

impl Control {
    fn gain(&self) -> f32 {
        f32::from_bits(self.gain_bits.load(Ordering::Relaxed))
    }
}

/// A running (or finished) voice-message transmission. Dropping it stops the
/// worker promptly.
pub struct FileTx {
    control: Arc<Control>,
    worker: Option<JoinHandle<()>>,
    audio_frames: u64,
    total_frames: u64,
}

impl FileTx {
    /// Start emitting `clip` at 16 kHz with a `tail_ms` silence tail.
    pub fn start(clip: PreparedClip, gain: f32, tail_ms: u32, sink: TxAudioSink) -> Self {
        let audio_frames = clip.frames() as u64;
        let audio_packets = clip.packet_count();
        let tail_packets = tail_ms.div_ceil(10) as usize;
        let total_packets = audio_packets + tail_packets;
        let control = Arc::new(Control {
            stop: AtomicBool::new(false),
            done: AtomicBool::new(false),
            progress: AtomicU64::new(0),
            gain_bits: AtomicU32::new(gain.clamp(0.0, 16.0).to_bits()),
        });
        let worker_control = Arc::clone(&control);
        let total_frames = total_packets as u64 * AUDIO_FRAMES_PER_PACKET as u64;
        let worker = match std::thread::Builder::new()
            .name("scu-voice-tx".into())
            .spawn(move || worker_loop(clip, audio_packets, total_packets, worker_control, sink))
        {
            Ok(worker) => Some(worker),
            Err(e) => {
                // Never leave the caller waiting for a worker that never ran.
                tracing::error!(%e, "voice TX worker spawn failed");
                control.done.store(true, Ordering::Relaxed);
                None
            }
        };
        Self {
            control,
            worker,
            audio_frames,
            total_frames,
        }
    }

    /// Frames of actual clip audio (excludes the silence tail).
    pub fn audio_frames(&self) -> u64 {
        self.audio_frames
    }

    /// Frames emitted so far.
    pub fn progress_frames(&self) -> u64 {
        self.control.progress.load(Ordering::Relaxed)
    }

    /// Fraction of the clip audio emitted so far, clamped to 0..=1.
    pub fn progress_fraction(&self) -> f32 {
        if self.audio_frames == 0 {
            return 1.0;
        }
        (self.progress_frames() as f32 / self.audio_frames as f32).min(1.0)
    }

    /// `true` once the clip and the tail have been fully emitted.
    pub fn done(&self) -> bool {
        self.control.done.load(Ordering::Relaxed)
    }

    /// Total frames the worker will emit including the tail.
    pub fn total_frames(&self) -> u64 {
        self.total_frames
    }

    /// Adjust playback gain while running.
    pub fn set_gain(&self, gain: f32) {
        self.control
            .gain_bits
            .store(gain.clamp(0.0, 16.0).to_bits(), Ordering::Relaxed);
    }

    /// Ask the worker to stop and wait for it to exit.
    pub fn stop(&mut self) {
        self.control.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for FileTx {
    fn drop(&mut self) {
        self.stop();
    }
}

fn worker_loop(
    clip: PreparedClip,
    audio_packets: usize,
    total_packets: usize,
    control: Arc<Control>,
    sink: TxAudioSink,
) {
    let mut seq: u8 = 0;
    let start = Instant::now();
    let mut deadline = start;
    for packet in 0..total_packets {
        if control.stop.load(Ordering::Relaxed) {
            break;
        }
        // Sleep until this packet's 10 ms slot (absolute deadlines avoid drift).
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline - now;
            if remaining > Duration::from_millis(2) {
                std::thread::sleep(remaining - Duration::from_millis(1));
            } else {
                std::thread::sleep(remaining);
            }
        }
        if control.stop.load(Ordering::Relaxed) {
            break;
        }
        let stereo = if packet < audio_packets {
            clip.packet(packet, control.gain())
        } else {
            [0i16; AUDIO_FRAMES_PER_PACKET * 2]
        };
        let body = encode_tx(seq, &stereo);
        seq = seq.wrapping_add(1);
        sink(&body);
        control.progress.store(
            (packet as u64 + 1) * AUDIO_FRAMES_PER_PACKET as u64,
            Ordering::Relaxed,
        );
        deadline += Duration::from_millis(10);
        // If the thread fell far behind (system stall), resync instead of
        // bursting stale packets at the radio.
        let now = Instant::now();
        if now > deadline + Duration::from_millis(50) {
            deadline = now;
        }
    }
    control.done.store(true, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn clip_of_ms(ms: usize) -> PreparedClip {
        let frames = ms * 16;
        PreparedClip {
            samples: vec![0.25; frames],
        }
    }

    #[test]
    fn emits_audio_packets_plus_tail() {
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let sink_bodies = Arc::clone(&bodies);
        let sink: TxAudioSink = Box::new(move |body: &[u8]| {
            sink_bodies.lock().unwrap().push(body.to_vec());
        });
        let tx = FileTx::start(clip_of_ms(30), 1.0, 20, sink);
        let deadline = Instant::now() + Duration::from_secs(3);
        while !tx.done() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(tx.done());
        let bodies = bodies.lock().unwrap();
        // 30 ms = 3 audio packets, 20 ms tail = 2 silence packets.
        assert_eq!(bodies.len(), 5);
        // Tail packets are all zero PCM.
        let tail = &bodies[4];
        assert!(tail[24..].iter().all(|&b| b == 0));
        assert_eq!(tx.progress_fraction(), 1.0);
    }

    #[test]
    fn stop_ends_playback_early() {
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let sink_bodies = Arc::clone(&bodies);
        let sink: TxAudioSink = Box::new(move |body: &[u8]| {
            sink_bodies.lock().unwrap().push(body.len());
        });
        let mut tx = FileTx::start(clip_of_ms(2000), 1.0, 0, sink);
        std::thread::sleep(Duration::from_millis(30));
        tx.stop();
        let count = bodies.lock().unwrap().len();
        assert!(count < 50, "emitted {count} packets before stop");
    }
}
