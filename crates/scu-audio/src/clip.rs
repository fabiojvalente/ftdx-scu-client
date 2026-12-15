//! Decoding recorded voice messages (WAV / FLAC) and preparing them for the
//! 16 kHz TX audio path.
//!
//! Files are decoded in full to mono `f32` at their native rate, then
//! resampled to the network rate (16 kHz) with the shared band-limited
//! resampler. The prepared clip is sliced into 160-frame packets matching the
//! wire format (`encode_tx`).

use std::path::Path;

use thiserror::Error;

use crate::resample::ChannelResampler;
use crate::AUDIO_FRAMES_PER_PACKET;

pub const TX_SAMPLE_RATE: u32 = crate::AUDIO_SAMPLE_RATE;

#[derive(Debug, Error)]
pub enum ClipError {
    #[error("cannot read {0}: {1}")]
    Io(String, #[source] std::io::Error),
    #[error("unsupported audio file: {0}")]
    Unsupported(String),
    #[error("invalid audio data: {0}")]
    Decode(String),
    #[error("file contains no audio")]
    Empty,
}

/// A decoded mono clip at its original sample rate.
#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

/// A mono clip resampled to the 16 kHz network TX rate.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedClip {
    pub samples: Vec<f32>,
}

impl Clip {
    /// Duration of the clip in milliseconds.
    pub fn duration_ms(&self) -> u64 {
        if self.sample_rate == 0 {
            return 0;
        }
        self.samples.len() as u64 * 1000 / self.sample_rate as u64
    }

    /// Resample to the 16 kHz TX rate with the band-limited resampler.
    pub fn into_prepared(self) -> PreparedClip {
        let samples = if self.sample_rate == TX_SAMPLE_RATE || self.sample_rate == 0 {
            self.samples
        } else {
            let mut resampler =
                ChannelResampler::new(self.sample_rate as f64 / TX_SAMPLE_RATE as f64);
            let mut out = Vec::with_capacity(
                (self.samples.len() as f64 * TX_SAMPLE_RATE as f64 / self.sample_rate as f64)
                    as usize,
            );
            resampler.process(&self.samples, &mut out);
            out
        };
        PreparedClip { samples }
    }
}

impl PreparedClip {
    /// Number of 16 kHz mono frames.
    pub fn frames(&self) -> usize {
        self.samples.len()
    }

    /// Duration in milliseconds at 16 kHz.
    pub fn duration_ms(&self) -> u64 {
        self.samples.len() as u64 * 1000 / TX_SAMPLE_RATE as u64
    }

    /// Number of 10 ms packets needed, including the final partial one.
    pub fn packet_count(&self) -> usize {
        self.samples.len().div_ceil(AUDIO_FRAMES_PER_PACKET)
    }

    /// Build one 10 ms mono frame of normalized samples for local monitoring,
    /// scaling by `gain` and padding the final partial packet with silence.
    pub fn frame_f32(&self, index: usize, gain: f32) -> [f32; AUDIO_FRAMES_PER_PACKET] {
        let mut out = [0.0f32; AUDIO_FRAMES_PER_PACKET];
        let start = index * AUDIO_FRAMES_PER_PACKET;
        for (i, slot) in out.iter_mut().enumerate() {
            let Some(&sample) = self.samples.get(start + i) else {
                break;
            };
            *slot = (sample * gain).clamp(-1.0, 1.0);
        }
        out
    }

    /// Build one 10 ms stereo packet (interleaved L/R), scaling by `gain` and
    /// padding the final partial packet with silence.
    pub fn packet(&self, index: usize, gain: f32) -> [i16; AUDIO_FRAMES_PER_PACKET * 2] {
        let mut stereo = [0i16; AUDIO_FRAMES_PER_PACKET * 2];
        let start = index * AUDIO_FRAMES_PER_PACKET;
        for i in 0..AUDIO_FRAMES_PER_PACKET {
            let Some(&sample) = self.samples.get(start + i) else {
                break;
            };
            let value = (sample * gain).clamp(-1.0, 1.0);
            let pcm = (value * 32767.0).round() as i16;
            stereo[i * 2] = pcm;
            stereo[i * 2 + 1] = pcm;
        }
        stereo
    }
}

/// Decode a WAV or FLAC file into a mono clip.
pub fn decode_file(path: &Path) -> Result<Clip, ClipError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "wav" | "wave" => decode_wav(path),
        "flac" => decode_flac(path),
        _ => decode_by_magic(path),
    }
}

fn decode_by_magic(path: &Path) -> Result<Clip, ClipError> {
    let mut file =
        std::fs::File::open(path).map_err(|e| ClipError::Io(path.display().to_string(), e))?;
    let mut magic = [0u8; 4];
    use std::io::Read;
    file.read_exact(&mut magic)
        .map_err(|e| ClipError::Io(path.display().to_string(), e))?;
    match &magic {
        b"RIFF" => decode_wav(path),
        b"fLaC" => decode_flac(path),
        _ => Err(ClipError::Unsupported(path.display().to_string())),
    }
}

fn decode_wav(path: &Path) -> Result<Clip, ClipError> {
    let reader = hound::WavReader::open(path)
        .map_err(|e| ClipError::Decode(format!("{}: {e}", path.display())))?;
    let spec = reader.spec();
    if spec.channels == 0 || spec.sample_rate == 0 {
        return Err(ClipError::Decode("invalid WAV header".into()));
    }
    let samples: Vec<f32> = match (spec.sample_format, spec.bits_per_sample) {
        (hound::SampleFormat::Float, 32) => read_wav_samples::<f32>(reader, |v| v)?,
        (hound::SampleFormat::Int, 8) => read_wav_samples::<i8>(reader, |v| v as f32 / 128.0)?,
        (hound::SampleFormat::Int, 16) => read_wav_samples::<i16>(reader, |v| v as f32 / 32768.0)?,
        (hound::SampleFormat::Int, 24) => {
            read_wav_samples::<i32>(reader, |v| v as f32 / 8_388_608.0)?
        }
        (hound::SampleFormat::Int, 32) => {
            read_wav_samples::<i32>(reader, |v| v as f32 / 2_147_483_648.0)?
        }
        (format, bits) => return Err(ClipError::Unsupported(format!("WAV {format:?} {bits}-bit"))),
    };
    downmix(samples, spec.channels as usize, spec.sample_rate)
}

fn read_wav_samples<S>(
    mut reader: hound::WavReader<std::io::BufReader<std::fs::File>>,
    convert: impl Fn(S) -> f32,
) -> Result<Vec<f32>, ClipError>
where
    S: hound::Sample,
{
    let mut out = Vec::new();
    for sample in reader.samples::<S>() {
        let sample = sample.map_err(|e| ClipError::Decode(e.to_string()))?;
        out.push(convert(sample));
    }
    Ok(out)
}

fn decode_flac(path: &Path) -> Result<Clip, ClipError> {
    let mut reader = claxon::FlacReader::open(path)
        .map_err(|e| ClipError::Decode(format!("{}: {e}", path.display())))?;
    let info = reader.streaminfo();
    if info.channels == 0 || info.sample_rate == 0 {
        return Err(ClipError::Decode("invalid FLAC header".into()));
    }
    let scale = 1.0f32 / (1u64 << (info.bits_per_sample.saturating_sub(1))) as f32;
    let mut samples = Vec::new();
    for sample in reader.samples() {
        let sample = sample.map_err(|e| ClipError::Decode(e.to_string()))?;
        samples.push(sample as f32 * scale);
    }
    downmix(samples, info.channels as usize, info.sample_rate)
}

/// Average interleaved channels down to mono.
fn downmix(samples: Vec<f32>, channels: usize, sample_rate: u32) -> Result<Clip, ClipError> {
    if samples.is_empty() {
        return Err(ClipError::Empty);
    }
    let frames = samples.len() / channels;
    if frames == 0 {
        return Err(ClipError::Empty);
    }
    let mono: Vec<f32> = if channels == 1 {
        samples
    } else {
        let inv = 1.0 / channels as f32;
        samples
            .chunks_exact(channels)
            .map(|frame| frame.iter().sum::<f32>() * inv)
            .collect()
    };
    Ok(Clip {
        samples: mono,
        sample_rate,
    })
}

/// Read just the duration from a WAV/FLAC header without decoding every sample.
pub fn probe_duration_ms(path: &Path) -> Option<u64> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "wav" | "wave" => {
            let reader = hound::WavReader::open(path).ok()?;
            let spec = reader.spec();
            if spec.sample_rate == 0 {
                return None;
            }
            Some(reader.duration() as u64 * 1000 / spec.sample_rate as u64)
        }
        "flac" => {
            let reader = claxon::FlacReader::open(path).ok()?;
            let info = reader.streaminfo();
            if info.sample_rate == 0 {
                return None;
            }
            info.samples
                .map(|samples| samples * 1000 / info.sample_rate as u64)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_path(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "scu-audio-clip-test-{}-{}",
            std::process::id(),
            name
        ));
        let _ = std::fs::create_dir_all(&dir);
        dir.join(name)
    }

    fn write_wav(path: &Path, rate: u32, channels: u16, bits: u16, data: &[i16]) {
        let spec = hound::WavSpec {
            channels,
            sample_rate: rate,
            bits_per_sample: bits,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for &v in data {
            writer.write_sample(v).unwrap();
        }
        writer.finalize().unwrap();
    }

    #[test]
    fn decodes_wav_mono_and_stereo() {
        let path = temp_path("mono.wav");
        write_wav(&path, 16_000, 1, 16, &[0, 16384, -16384, 32767]);
        let clip = decode_file(&path).unwrap();
        assert_eq!(clip.sample_rate, 16_000);
        assert_eq!(clip.samples.len(), 4);
        assert!((clip.samples[1] - 0.5).abs() < 1e-3);
        assert!((clip.samples[2] + 0.5).abs() < 1e-3);

        let path = temp_path("stereo.wav");
        // L = 1.0, R = 0.0 on the first frame, both zero afterwards.
        write_wav(&path, 8_000, 2, 16, &[16384, 0, 0, 0]);
        let clip = decode_file(&path).unwrap();
        assert_eq!(clip.samples.len(), 2);
        assert!((clip.samples[0] - 0.25).abs() < 1e-3);
        assert_eq!(clip.samples[1], 0.0);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn rejects_unknown_file() {
        let path = temp_path("junk.wav");
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(b"not audio at all").unwrap();
        drop(file);
        assert!(decode_file(&path).is_err());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn prepares_packets_with_padding() {
        // 200 frames at 16 kHz -> two 160-frame packets, the second padded.
        let clip = Clip {
            samples: (0..200).map(|i| (i as f32 / 400.0) - 0.25).collect(),
            sample_rate: 16_000,
        };
        let frames = clip.samples.len();
        let prepared = clip.into_prepared();
        assert_eq!(prepared.frames(), frames);
        assert_eq!(prepared.packet_count(), 2);
        let first = prepared.packet(0, 1.0);
        assert_eq!(first.len(), 320);
        assert_eq!(first[0], first[1]);
        let second = prepared.packet(1, 1.0);
        // Frames 40..159 of packet 2 are padding zeros.
        assert_eq!(second[40 * 2], 0);
        assert_eq!(second[319], 0);
    }

    #[test]
    fn resamples_44k_to_16k() {
        let path = temp_path("rate.wav");
        let n = 44_100;
        let data: Vec<i16> = (0..n)
            .map(|i| {
                ((2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 44_100.0).sin() * 16000.0) as i16
            })
            .collect();
        write_wav(&path, 44_100, 1, 16, &data);
        let clip = decode_file(&path).unwrap();
        assert_eq!(clip.sample_rate, 44_100);
        let prepared = clip.into_prepared();
        // ~1 second at 16 kHz (resampler has one sample of pipeline latency).
        assert!(
            (prepared.frames() as i64 - 16_000).abs() < 8,
            "frames {}",
            prepared.frames()
        );
        assert_eq!(probe_duration_ms(&path), Some(1000));
        let _ = std::fs::remove_file(&path);
    }
}
