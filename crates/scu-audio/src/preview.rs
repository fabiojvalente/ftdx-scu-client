//! Local monitoring playback of a prepared voice message through the normal
//! RX audio output, without keying the transmitter.
//!
//! Opens its own [`AudioOutput`] on the configured output device so it can
//! play alongside (or instead of) incoming RX audio, and feeds paced 10 ms
//! frames at wall-clock speed.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::clip::PreparedClip;
use crate::output::{AudioOutput, AudioSink, OutputError};
use crate::{AudioFrame, AUDIO_FRAMES_PER_PACKET, AUDIO_SAMPLE_RATE};

struct Control {
    stop: AtomicBool,
    done: AtomicBool,
    /// Frames emitted so far.
    progress: AtomicU64,
    gain_bits: AtomicU32,
}

impl Control {
    fn gain(&self) -> f32 {
        f32::from_bits(self.gain_bits.load(Ordering::Relaxed))
    }
}

/// A running local preview. Dropping it stops playback promptly.
pub struct Preview {
    control: Arc<Control>,
    worker: Option<JoinHandle<()>>,
    output: AudioOutput,
    audio_frames: u64,
}

impl Preview {
    /// Start monitoring `clip` locally on `device` (or the default output).
    pub fn start(
        clip: PreparedClip,
        gain: f32,
        volume: f32,
        device: Option<String>,
    ) -> Result<Self, OutputError> {
        let output = AudioOutput::with_device(device)?;
        output.set_enabled(true);
        output.set_volume(volume);
        output.set_stereo(false);
        let sink = output.sink();
        let audio_frames = clip.frames() as u64;
        let packet_count = clip.packet_count();
        let control = Arc::new(Control {
            stop: AtomicBool::new(false),
            done: AtomicBool::new(false),
            progress: AtomicU64::new(0),
            gain_bits: AtomicU32::new(gain.clamp(0.0, 16.0).to_bits()),
        });
        let worker_control = Arc::clone(&control);
        let worker = match std::thread::Builder::new()
            .name("scu-voice-preview".into())
            .spawn(move || worker_loop(clip, packet_count, worker_control, sink))
        {
            Ok(worker) => worker,
            Err(e) => return Err(OutputError::Build(e.to_string())),
        };
        Ok(Self {
            control,
            worker: Some(worker),
            output,
            audio_frames,
        })
    }

    /// Frames of clip audio.
    pub fn audio_frames(&self) -> u64 {
        self.audio_frames
    }

    /// Duration of the clip in milliseconds.
    pub fn duration_ms(&self) -> u64 {
        self.audio_frames * 1000 / AUDIO_SAMPLE_RATE as u64
    }

    /// Fraction of the clip emitted so far, clamped to 0..=1.
    pub fn progress_fraction(&self) -> f32 {
        if self.audio_frames == 0 {
            return 1.0;
        }
        (self.control.progress.load(Ordering::Relaxed) as f32 / self.audio_frames as f32).min(1.0)
    }

    /// `true` once the clip has played out (including output buffer drain).
    pub fn done(&self) -> bool {
        self.control.done.load(Ordering::Relaxed)
    }

    pub fn set_gain(&self, gain: f32) {
        self.control
            .gain_bits
            .store(gain.clamp(0.0, 16.0).to_bits(), Ordering::Relaxed);
    }

    pub fn set_volume(&self, volume: f32) {
        self.output.set_volume(volume);
    }

    /// Ask the worker to stop and wait for it to exit.
    pub fn stop(&mut self) {
        self.control.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.stop();
    }
}

fn worker_loop(clip: PreparedClip, packet_count: usize, control: Arc<Control>, sink: AudioSink) {
    let start = Instant::now();
    let mut deadline = start;
    for packet in 0..packet_count {
        if control.stop.load(Ordering::Relaxed) {
            break;
        }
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
        let samples = clip.frame_f32(packet, control.gain()).to_vec();
        sink.push(AudioFrame {
            seq: packet as u8,
            format: 1,
            channels: 1,
            sample_rate: AUDIO_SAMPLE_RATE,
            payload_bytes: (AUDIO_FRAMES_PER_PACKET * 2) as u16,
            samples,
        });
        control.progress.store(
            (packet as u64 + 1) * AUDIO_FRAMES_PER_PACKET as u64,
            Ordering::Relaxed,
        );
        deadline += Duration::from_millis(10);
        let now = Instant::now();
        if now > deadline + Duration::from_millis(50) {
            deadline = now;
        }
    }

    // Let the output ring (target ~50 ms) drain before signalling completion so
    // the caller doesn't drop the output stream and clip the final syllable.
    if !control.stop.load(Ordering::Relaxed) {
        let drain_until = Instant::now() + Duration::from_millis(180);
        while !control.stop.load(Ordering::Relaxed) && Instant::now() < drain_until {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    control.done.store(true, Ordering::Relaxed);
}
