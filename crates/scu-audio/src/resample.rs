//! A tiny streaming resampler shared by the playback (RX), capture (TX) and
//! file-message paths.
//!
//! Downsampling (`step > 1`) runs the input through a short windowed-sinc
//! low-pass filter first so content above the output Nyquist frequency does
//! not fold back into the passband; linear interpolation then advances along
//! the filtered stream. Upsampling keeps the plain linear interpolator. Both
//! paths carry their state across calls, so arbitrarily chunked streams have
//! no seams.

/// Number of FIR taps used to band-limit downsampled audio.
const LOWPASS_TAPS: usize = 65;

/// Windowed-sinc low-pass FIR with persistent history.
struct LowPass {
    taps: Vec<f32>,
    /// Last `taps.len() - 1` input samples, oldest first.
    history: Vec<f32>,
}

impl LowPass {
    /// Build a low-pass for downsampling by `step`, with the cutoff just below
    /// the output Nyquist frequency.
    fn new(step: f64) -> Self {
        // Cutoff in cycles per input sample. Output Nyquist is 0.5 / step.
        let fc = 0.5 / step;
        let mid = (LOWPASS_TAPS - 1) as f64 / 2.0;
        let mut taps = Vec::with_capacity(LOWPASS_TAPS);
        let mut sum = 0.0f64;
        for k in 0..LOWPASS_TAPS {
            let x = k as f64 - mid;
            // Ideal sinc low-pass * Hamming window.
            let sinc = if x.abs() < 1e-12 {
                2.0 * fc
            } else {
                (2.0 * std::f64::consts::PI * fc * x).sin() / (std::f64::consts::PI * x)
            };
            let window = 0.54
                - 0.46 * (2.0 * std::f64::consts::PI * k as f64 / (LOWPASS_TAPS - 1) as f64).cos();
            let tap = sinc * window;
            sum += tap;
            taps.push(tap as f32);
        }
        // Unity DC gain.
        let scale = (1.0 / sum) as f32;
        for tap in &mut taps {
            *tap *= scale;
        }
        Self {
            taps,
            history: vec![0.0; LOWPASS_TAPS - 1],
        }
    }

    /// Filter one block, returning the band-limited samples.
    fn process(&mut self, input: &[f32]) -> Vec<f32> {
        let n = self.taps.len();
        let mut out = Vec::with_capacity(input.len());
        let hist = n - 1;
        for i in 0..input.len() {
            let mut acc = 0.0f32;
            for (k, &tap) in self.taps.iter().enumerate() {
                // Sample `i - k` in the extended stream `history ++ input`.
                let ext = hist + i;
                let idx = ext as isize - k as isize;
                let sample = if idx < hist as isize {
                    self.history[idx as usize]
                } else {
                    input[(idx as usize) - hist]
                };
                acc += tap * sample;
            }
            out.push(acc);
        }
        // Keep the last `n - 1` raw input samples for the next block.
        if input.len() >= hist {
            self.history.copy_from_slice(&input[input.len() - hist..]);
        } else if hist > 0 {
            let keep = hist - input.len();
            self.history.copy_within(input.len().., 0);
            self.history[keep..].copy_from_slice(input);
        }
        out
    }
}

/// Ratios within this margin of 1.0 are treated as identity (rate drift on a
/// matched-rate stream); only real downsampling engages the anti-alias filter.
const DOWNSAMPLE_MARGIN: f64 = 0.01;

fn needs_lowpass(step: f64) -> bool {
    step > 1.0 + DOWNSAMPLE_MARGIN
}

/// Mono linear resampler. `step` is `input_rate / output_rate`.
pub(crate) struct ChannelResampler {
    prev: f32,
    pos: f64,
    step: f64,
    lowpass: Option<LowPass>,
}

impl ChannelResampler {
    pub(crate) fn new(step: f64) -> Self {
        Self {
            prev: 0.0,
            pos: 1.0,
            step,
            lowpass: needs_lowpass(step).then(|| LowPass::new(step)),
        }
    }

    /// Adjust the resampling ratio, e.g. for slow clock-drift correction.
    pub(crate) fn set_step(&mut self, step: f64) {
        let needs_filter = needs_lowpass(step);
        match (&mut self.lowpass, needs_filter) {
            (Some(lp), true) if (self.step - step).abs() > 1e-6 => {
                // Ratio changed enough to move the cutoff; rebuild the taps
                // while keeping the history.
                let mut fresh = LowPass::new(step);
                fresh.history = std::mem::take(&mut lp.history);
                *lp = fresh;
            }
            (None, true) => self.lowpass = Some(LowPass::new(step)),
            (Some(_), false) => self.lowpass = None,
            _ => {}
        }
        self.step = step;
    }

    /// Push resampled output for a new block of mono input samples.
    pub(crate) fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let n = input.len();
        if n == 0 {
            return;
        }
        let filtered = match &mut self.lowpass {
            Some(lp) => lp.process(input),
            None => input.to_vec(),
        };
        let n = filtered.len();
        while self.pos < n as f64 {
            let i = self.pos.floor() as usize;
            let frac = (self.pos - i as f64) as f32;
            let a = if i == 0 { self.prev } else { filtered[i - 1] };
            let b = filtered[i];
            out.push(a + (b - a) * frac);
            self.pos += self.step;
        }
        self.pos -= n as f64;
        self.prev = filtered[n - 1];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_resampler(step: f64, blocks: &[Vec<f32>]) -> Vec<f32> {
        let mut r = ChannelResampler::new(step);
        let mut all = Vec::new();
        for b in blocks {
            r.process(b, &mut all);
        }
        all
    }

    #[test]
    fn lowpass_only_engages_for_real_downsampling() {
        assert!(!needs_lowpass(0.5));
        assert!(!needs_lowpass(1.0));
        // Tiny clock-drift corrections around a matched rate must not toggle
        // the anti-alias filter on and off.
        assert!(!needs_lowpass(1.0005));
        assert!(needs_lowpass(3.0));
    }

    #[test]
    fn identity_rate_preserves_values() {
        let blocks = vec![vec![1.0, 2.0, 3.0, 4.0], vec![5.0, 6.0, 7.0, 8.0]];
        let out = run_resampler(1.0, &blocks);
        // One sample of pipeline latency: N inputs -> N-1 outputs overall.
        assert_eq!(out.len(), 7);
        assert!((out[0] - 1.0).abs() < 1e-6);
        assert!((out[6] - 7.0).abs() < 1e-6);
    }

    #[test]
    fn upsampling_triples_throughput() {
        let blocks = vec![vec![0.0f32, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0]];
        let out = run_resampler(1.0 / 3.0, &blocks);
        assert!(out.len() >= 21 && out.len() <= 24, "got {}", out.len());
    }

    #[test]
    fn interpolation_is_monotonic_for_ramp() {
        let blocks = vec![(0..100).map(|i| i as f32).collect::<Vec<_>>()];
        let out = run_resampler(0.5, &blocks);
        for w in out.windows(2) {
            assert!(w[1] >= w[0] - 1e-3);
        }
    }

    #[test]
    fn downsampling_rejects_out_of_band_tones() {
        // 48 kHz -> 16 kHz (step 3). A 12 kHz tone is above the 8 kHz output
        // Nyquist and must be strongly attenuated instead of folding to 4 kHz.
        let step = 3.0;
        let n = 48_000;
        let input: Vec<f32> = (0..n)
            .map(|i| (2.0 * std::f32::consts::PI * 12_000.0 * i as f32 / 48_000.0).sin())
            .collect();
        let out = run_resampler(step, &[input]);
        // Skip the filter warm-up region.
        let start = out.len() / 4;
        let peak = out[start..].iter().fold(0.0f32, |acc, s| acc.max(s.abs()));
        assert!(peak < 0.05, "aliased tone peak {peak}");
    }

    #[test]
    fn downsampling_preserves_in_band_audio() {
        // A 1 kHz voice-band tone survives 48k -> 16k at full amplitude.
        let step = 3.0;
        let n = 48_000;
        let input: Vec<f32> = (0..n)
            .map(|i| (2.0 * std::f32::consts::PI * 1_000.0 * i as f32 / 48_000.0).sin())
            .collect();
        let out = run_resampler(step, &[input]);
        let start = out.len() / 4;
        let peak = out[start..].iter().fold(0.0f32, |acc, s| acc.max(s.abs()));
        assert!(peak > 0.85 && peak <= 1.05, "in-band peak {peak}");
    }

    #[test]
    fn streaming_blocks_match_single_block() {
        let step = 3.0;
        let input: Vec<f32> = (0..4800)
            .map(|i| (2.0 * std::f32::consts::PI * 700.0 * i as f32 / 48_000.0).sin())
            .collect();
        let whole = run_resampler(step, std::slice::from_ref(&input));
        // Feed the same signal in awkward 37-sample chunks.
        let chunks: Vec<Vec<f32>> = input.chunks(37).map(|c| c.to_vec()).collect();
        let chunked = run_resampler(step, &chunks);
        assert_eq!(whole.len(), chunked.len());
        for (a, b) in whole.iter().zip(&chunked) {
            assert!((a - b).abs() < 1e-4, "{a} vs {b}");
        }
    }
}
