//! Capture a voice message from an input device and write it as a 16 kHz mono
//! 16-bit PCM WAV file, matching the transmit audio path.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};
use ringbuf::traits::{Consumer, Split};
use ringbuf::HeapRb;

use crate::input::{build_input_stream, find_input_device, InputError, InputInfo};
use crate::resample::ChannelResampler;
use crate::AUDIO_SAMPLE_RATE;

type RecordResult = Result<(), String>;

struct Control {
    stop: AtomicBool,
    /// Most recent input peak, scaled to 0..=32767.
    level: AtomicU16,
    /// Frames written to the WAV file (16 kHz mono).
    frames: AtomicU64,
}

/// A live recording. Call [`Recorder::stop`] to finalize and keep the file;
/// dropping it finalizes the file too, so callers that want to discard a
/// partial recording should use [`Recorder::cancel`].
pub struct Recorder {
    control: Arc<Control>,
    info: InputInfo,
    path: PathBuf,
    worker: Option<JoinHandle<RecordResult>>,
    _stream: Stream,
}

impl Recorder {
    /// Open `device` (or the system default) and start recording to `path`.
    pub fn start(device: Option<String>, path: impl AsRef<Path>) -> Result<Self, InputError> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                InputError::Config(format!("cannot create {}: {e}", parent.display()))
            })?;
        }
        let host = cpal::default_host();
        let device = match &device {
            Some(name) => find_input_device(&host, name)?,
            None => host.default_input_device().ok_or(InputError::NoDevice)?,
        };
        let device_name = device.name().unwrap_or_else(|_| "unknown".into());
        let supported = device
            .default_input_config()
            .map_err(|e| InputError::Config(e.to_string()))?;
        let sample_format = supported.sample_format();
        let stream_config: StreamConfig = supported.into();
        let channels = stream_config.channels;
        let rate = stream_config.sample_rate.0;

        let capacity = ((rate as usize * channels as usize) / 2).max(1);
        let (producer, consumer) = HeapRb::<f32>::new(capacity).split();

        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: AUDIO_SAMPLE_RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let writer = hound::WavWriter::create(&path, spec)
            .map_err(|e| InputError::Config(format!("cannot write {}: {e}", path.display())))?;

        let control = Arc::new(Control {
            stop: AtomicBool::new(false),
            level: AtomicU16::new(0),
            frames: AtomicU64::new(0),
        });

        let err_fn = |err| tracing::error!(%err, "recorder stream error");
        let stream = match sample_format {
            SampleFormat::F32 => {
                build_input_stream::<f32, _>(&device, &stream_config, producer, err_fn)
            }
            SampleFormat::I16 => {
                build_input_stream::<i16, _>(&device, &stream_config, producer, err_fn)
            }
            SampleFormat::U16 => {
                build_input_stream::<u16, _>(&device, &stream_config, producer, err_fn)
            }
            other => {
                let _ = std::fs::remove_file(&path);
                return Err(InputError::SampleFormat(other));
            }
        }?;
        if let Err(e) = stream.play() {
            let _ = std::fs::remove_file(&path);
            return Err(InputError::Build(e.to_string()));
        }

        let worker_control = Arc::clone(&control);
        let worker = match std::thread::Builder::new()
            .name("scu-audio-record".into())
            .spawn(move || worker_loop(consumer, channels as usize, rate, worker_control, writer))
        {
            Ok(w) => w,
            Err(e) => {
                let _ = std::fs::remove_file(&path);
                return Err(InputError::Build(e.to_string()));
            }
        };

        Ok(Self {
            control,
            info: InputInfo {
                device_name,
                sample_rate: rate,
                channels,
            },
            path,
            worker: Some(worker),
            _stream: stream,
        })
    }

    pub fn info(&self) -> &InputInfo {
        &self.info
    }

    /// Current input peak (0..=32767).
    pub fn level(&self) -> u16 {
        self.control.level.load(Ordering::Relaxed)
    }

    /// Recorded duration so far, in milliseconds.
    pub fn elapsed_ms(&self) -> u64 {
        self.control.frames.load(Ordering::Relaxed) * 1000 / AUDIO_SAMPLE_RATE as u64
    }

    /// Target file path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Stop recording, finalize the WAV file and return its path.
    pub fn stop(mut self) -> Result<PathBuf, String> {
        self.finish()?;
        Ok(self.path.clone())
    }

    /// Stop recording and delete the partial file.
    pub fn cancel(mut self) {
        let _ = self.finish();
        let _ = std::fs::remove_file(&self.path);
    }

    fn finish(&mut self) -> Result<(), String> {
        self.control.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            match worker.join() {
                Ok(result) => result?,
                Err(_) => return Err("recorder thread panicked".into()),
            }
        }
        Ok(())
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

fn worker_loop<C: Consumer<Item = f32>>(
    mut consumer: C,
    src_channels: usize,
    src_rate: u32,
    control: Arc<Control>,
    mut writer: hound::WavWriter<std::io::BufWriter<std::fs::File>>,
) -> RecordResult {
    let src_channels = src_channels.max(1);
    let src_rate = if src_rate == 0 {
        AUDIO_SAMPLE_RATE
    } else {
        src_rate
    };
    let mut resampler = ChannelResampler::new(src_rate as f64 / AUDIO_SAMPLE_RATE as f64);

    let mut scratch = vec![0f32; 16_384];
    let mut raw: Vec<f32> = Vec::new();
    let mut pending: Vec<f32> = Vec::with_capacity(1024);
    let mut last_sample = Instant::now();
    let mut write_error: Option<String> = None;

    loop {
        if control.stop.load(Ordering::Relaxed) {
            break;
        }
        let n = consumer.pop_slice(&mut scratch);
        if n == 0 {
            if last_sample.elapsed() >= Duration::from_millis(500) {
                control.level.store(0, Ordering::Relaxed);
            }
            std::thread::sleep(Duration::from_millis(2));
            continue;
        }
        last_sample = Instant::now();
        let peak = scratch[..n]
            .iter()
            .fold(0.0f32, |acc, sample| acc.max(sample.abs()));
        control
            .level
            .store((peak.clamp(0.0, 1.0) * 32767.0) as u16, Ordering::Relaxed);

        raw.extend_from_slice(&scratch[..n]);
        let frames = raw.len() / src_channels;
        if frames == 0 {
            continue;
        }
        let mut mono = Vec::with_capacity(frames);
        for i in 0..frames {
            let base = i * src_channels;
            let mut sum = 0.0f32;
            for c in 0..src_channels {
                sum += raw[base + c];
            }
            mono.push(sum / src_channels as f32);
        }
        raw.drain(0..frames * src_channels);

        pending.clear();
        resampler.process(&mono, &mut pending);
        for &sample in &pending {
            let pcm = (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            if let Err(e) = writer.write_sample(pcm) {
                write_error = Some(format!("WAV write failed: {e}"));
                break;
            }
        }
        control
            .frames
            .fetch_add(pending.len() as u64, Ordering::Relaxed);
        if write_error.is_some() {
            break;
        }
    }

    let finalize_error = writer
        .finalize()
        .err()
        .map(|e| format!("WAV finalize failed: {e}"));
    match write_error.or(finalize_error) {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ringbuf::traits::Producer;

    #[test]
    fn worker_writes_16k_wav_from_48k_source() {
        // Feed 48 kHz mono chunks through the worker's downmix + resample
        // pipeline by simulating the ring consumer.
        let dir = std::env::temp_dir().join(format!("scu-record-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("out.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let writer = hound::WavWriter::create(&path, spec).unwrap();
        let control = Arc::new(Control {
            stop: AtomicBool::new(false),
            level: AtomicU16::new(0),
            frames: AtomicU64::new(0),
        });
        let (mut producer, consumer) = HeapRb::<f32>::new(1024).split();
        // 4800 samples at 48 kHz = 100 ms -> 1600 samples at 16 kHz.
        let input: Vec<f32> = (0..4800)
            .map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin() * 0.5)
            .collect();
        let mut pos = 0;
        let control_worker = Arc::clone(&control);
        let handle = std::thread::spawn(move || {
            let mut done_input = false;
            let mut idle = 0;
            loop {
                if pos < input.len() {
                    let n = (input.len() - pos).min(256);
                    let pushed = producer.push_slice(&input[pos..pos + n]);
                    pos += pushed;
                } else {
                    done_input = true;
                }
                if done_input {
                    idle += 1;
                    if idle > 50 {
                        control_worker.stop.store(true, Ordering::Relaxed);
                    }
                }
                if control_worker.stop.load(Ordering::Relaxed) && idle > 0 && pos >= input.len() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        let result = worker_loop(consumer, 1, 48_000, Arc::clone(&control), writer);
        handle.join().unwrap();
        result.unwrap();
        let frames = control.frames.load(Ordering::Relaxed);
        assert!((frames as i64 - 1600).abs() < 16, "wrote {frames} frames");
        let reader = hound::WavReader::open(&path).unwrap();
        assert_eq!(reader.spec().sample_rate, 16_000);
        assert_eq!(reader.spec().channels, 1);
        assert_eq!(reader.spec().bits_per_sample, 16);
        assert!(reader.duration() > 1500);
        let _ = std::fs::remove_file(&path);
    }
}
