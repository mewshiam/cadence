//! ITU-R BS.1770-4 loudness measurement and the per-frame gain stage.
//!
//! Every 20 ms frame passes through [`FrameProcessor`]: the K-weighted loudness meter follows
//! the track, the gain moves toward `target_lufs` with a bounded slew, the user volume is
//! applied, and a peak limiter guarantees that no sample leaves the [-1, 1] range.

use std::collections::VecDeque;

use crate::CHANNELS;

/// One hop is 100 ms at 48 kHz; a 400 ms block spans four hops (BS.1770-4 Annex).
const HOP: usize = 4_800;
const BLOCK_HOPS: usize = 4;
/// The short-term window is 3 s = 30 hops.
const SHORT_TERM_BLOCKS: usize = 30;
/// Blocks kept for the integrated loudness (10 minutes; older ones are dropped).
const MAX_BLOCKS: usize = 6_000;
/// Below this level the input is treated as silence and the gain drifts back to unity.
const SILENCE_LUFS: f64 = -50.0;
/// Normalisation range and speed: at most +12 dB boost / -24 dB cut, 0.5 dB per 20 ms frame.
const MAX_GAIN_DB: f64 = 12.0;
const MIN_GAIN_DB: f64 = -24.0;
const SLEW_DB: f64 = 0.5;
/// Limiter release: 0.4 dB per 20 ms frame (20 dB per second).
const LIMITER_RELEASE_DB: f64 = 0.4;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoudnessReading {
    pub momentary_lufs: Option<f64>,
    pub short_term_lufs: Option<f64>,
    pub integrated_lufs: Option<f64>,
    /// Current linear gain in dB (normalisation only, volume excluded).
    pub gain_db: f64,
}

/// Transposed direct form II biquad.
#[derive(Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    s1: f64,
    s2: f64,
}

impl Biquad {
    const fn new(b: [f64; 3], a: [f64; 2]) -> Self {
        Self {
            b,
            a,
            s1: 0.0,
            s2: 0.0,
        }
    }

    fn process(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.s1;
        self.s1 = self.b[1] * x - self.a[0] * y + self.s2;
        self.s2 = self.b[2] * x - self.a[1] * y;
        y
    }
}

// K-weighting coefficients at 48 kHz from ITU-R BS.1770-4, Annex 1, Table 1.
const SHELF: Biquad = Biquad::new(
    [1.53512485958697, -2.69169618940638, 1.19839281085285],
    [-1.69065929318241, 0.73248077421585],
);
const HIGHPASS: Biquad = Biquad::new([1.0, -2.0, 1.0], [-1.99004745483398, 0.99007225036621]);

fn loudness(mean_square: f64) -> f64 {
    -0.691 + 10.0 * mean_square.max(1e-12).log10()
}

/// Integrated loudness with the absolute (-70 LUFS) and relative (-10 LU) gates.
fn gated_loudness(blocks: &[f64]) -> Option<f64> {
    let gated: Vec<f64> = blocks
        .iter()
        .copied()
        .filter(|z| loudness(*z) > -70.0)
        .collect();
    if gated.is_empty() {
        return None;
    }
    let threshold = loudness(gated.iter().sum::<f64>() / gated.len() as f64) - 10.0;
    let kept: Vec<f64> = gated
        .into_iter()
        .filter(|z| loudness(*z) > threshold)
        .collect();
    if kept.is_empty() {
        return None;
    }
    Some(loudness(kept.iter().sum::<f64>() / kept.len() as f64))
}

/// BS.1770 loudness meter for 48 kHz stereo audio.
#[derive(Clone)]
pub struct LoudnessMeter {
    shelf: [Biquad; CHANNELS],
    highpass: [Biquad; CHANNELS],
    hop_sum: [f64; CHANNELS],
    hop_len: usize,
    /// Completed hops (sum of squares per channel), newest last.
    hops: VecDeque<[f64; CHANNELS]>,
    /// Sum of the per-channel mean squares of every completed 400 ms block.
    blocks: VecDeque<f64>,
}

impl Default for LoudnessMeter {
    fn default() -> Self {
        Self::new()
    }
}

impl LoudnessMeter {
    pub fn new() -> Self {
        Self {
            shelf: [SHELF; CHANNELS],
            highpass: [HIGHPASS; CHANNELS],
            hop_sum: [0.0; CHANNELS],
            hop_len: 0,
            hops: VecDeque::with_capacity(BLOCK_HOPS),
            blocks: VecDeque::with_capacity(SHORT_TERM_BLOCKS),
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Feed interleaved stereo samples (any length).
    pub fn process(&mut self, samples: &[f32]) {
        for frame in samples.chunks_exact(CHANNELS) {
            for (channel, sample) in frame.iter().enumerate().take(CHANNELS) {
                let weighted =
                    self.highpass[channel].process(self.shelf[channel].process(*sample as f64));
                self.hop_sum[channel] += weighted * weighted;
            }
            self.hop_len += 1;
            if self.hop_len == HOP {
                self.hop_len = 0;
                self.hops.push_back(self.hop_sum);
                self.hop_sum = [0.0; CHANNELS];
                if self.hops.len() >= BLOCK_HOPS {
                    let sum: f64 = self
                        .hops
                        .iter()
                        .rev()
                        .take(BLOCK_HOPS)
                        .map(|hop| hop.iter().sum::<f64>())
                        .sum();
                    self.blocks.push_back(sum / (BLOCK_HOPS * HOP) as f64);
                    if self.blocks.len() > MAX_BLOCKS {
                        self.blocks.pop_front();
                    }
                }
            }
        }
    }

    pub fn momentary_lufs(&self) -> Option<f64> {
        self.blocks.back().map(|z| loudness(*z))
    }

    pub fn short_term_lufs(&self) -> Option<f64> {
        if self.blocks.len() < BLOCK_HOPS {
            return None;
        }
        let taken = self.blocks.len().min(SHORT_TERM_BLOCKS);
        let sum: f64 = self.blocks.iter().rev().take(taken).sum();
        Some(loudness(sum / taken as f64))
    }

    pub fn integrated_lufs(&self) -> Option<f64> {
        gated_loudness(&self.blocks.iter().copied().collect::<Vec<_>>())
    }
}

/// Gain stage applied to every 20 ms frame.
pub struct FrameProcessor {
    meter: LoudnessMeter,
    enabled: bool,
    target_lufs: f64,
    volume: f32,
    gain_db: f64,
    limiter_gain: f64,
}

impl FrameProcessor {
    pub fn new(enabled: bool, target_lufs: f64, volume: f32) -> Self {
        Self {
            meter: LoudnessMeter::new(),
            enabled,
            target_lufs: target_lufs.clamp(-40.0, 0.0),
            volume: volume.clamp(0.0, 1.5),
            gain_db: 0.0,
            limiter_gain: f64::INFINITY,
        }
    }

    /// Forget the measurement of the previous track and restart at unity gain.
    pub fn reset(&mut self) {
        self.meter.reset();
        self.gain_db = 0.0;
        self.limiter_gain = f64::INFINITY;
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        self.gain_db = 0.0;
    }

    pub fn set_target(&mut self, target_lufs: f64) {
        self.target_lufs = target_lufs.clamp(-40.0, 0.0);
    }

    pub fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.5);
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    pub fn reading(&self) -> LoudnessReading {
        LoudnessReading {
            momentary_lufs: self.meter.momentary_lufs(),
            short_term_lufs: self.meter.short_term_lufs(),
            integrated_lufs: self.meter.integrated_lufs(),
            gain_db: self.gain_db,
        }
    }

    /// Apply normalisation, volume and limiting in place.
    pub fn process(&mut self, frame: &mut [f32]) {
        if self.enabled {
            self.meter.process(frame);
            let measured = self
                .meter
                .short_term_lufs()
                .or_else(|| self.meter.momentary_lufs())
                .filter(|lufs| *lufs > SILENCE_LUFS);
            let wanted = match measured {
                Some(measured) => (self.target_lufs - measured).clamp(MIN_GAIN_DB, MAX_GAIN_DB),
                None => 0.0,
            };
            self.gain_db += (wanted - self.gain_db).clamp(-SLEW_DB, SLEW_DB);
        }
        self.limiter_gain =
            (self.limiter_gain * 10f64.powf(LIMITER_RELEASE_DB / 20.0)).min(f64::INFINITY);
        let gain = (10f64.powf(self.gain_db / 20.0) * self.volume as f64).min(self.limiter_gain);
        let peak = frame
            .iter()
            .fold(0f32, |peak, sample| peak.max(sample.abs())) as f64
            * gain;
        if peak > 1.0 {
            self.limiter_gain = 0.98 * gain / peak;
        }
        let gain = gain.min(self.limiter_gain) as f32;
        for sample in frame.iter_mut() {
            *sample = (*sample * gain).clamp(-1.0, 1.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(amplitude: f32, seconds: f64) -> Vec<f32> {
        let frames = (48_000.0 * seconds) as usize;
        (0..frames)
            .flat_map(|i| {
                let value =
                    (i as f32 * 1000.0 * std::f32::consts::TAU / 48_000.0).sin() * amplitude;
                [value, value]
            })
            .collect()
    }

    #[test]
    fn meter_matches_bs1770_reference() {
        // A 1 kHz sine at -20 dBFS peak reads -23.01 LUFS in one channel; the same sine in
        // both channels sums 3 dB higher (BS.1770 sums the channel powers).
        let mut meter = LoudnessMeter::new();
        meter.process(&sine(0.1, 4.0));
        let integrated = meter.integrated_lufs().unwrap();
        assert!((integrated - -20.0).abs() < 0.5, "integrated {integrated}");
        assert!((meter.momentary_lufs().unwrap() - -20.0).abs() < 0.5);
        assert!(meter.short_term_lufs().is_some());
        let mut silent = LoudnessMeter::new();
        silent.process(&vec![0.0; 48_000 * 2]);
        assert!(silent.integrated_lufs().is_none());
    }

    #[test]
    fn normalisation_reaches_the_target_without_clipping() {
        let mut processor = FrameProcessor::new(true, -14.0, 1.0);
        let input = sine(0.1, 6.0);
        let mut output = Vec::new();
        for frame in input.chunks(1920) {
            let mut frame = frame.to_vec();
            processor.process(&mut frame);
            output.extend(frame);
        }
        let reading = processor.reading();
        // The input measures -20 LUFS, so the -14 LUFS target needs about +6 dB.
        assert!(reading.gain_db > 4.5, "gain {} dB", reading.gain_db);
        let tail_rms = (output[48_000 * 2..].iter().map(|s| s * s).sum::<f32>()
            / (output.len() - 48_000 * 2 * 2) as f32)
            .sqrt();
        let input_rms = 0.1 / 2f32.sqrt();
        assert!(
            ((tail_rms / input_rms) as f64 - 10f64.powf(6.0 / 20.0)).abs() < 0.4,
            "tail rms {tail_rms}"
        );
        assert!(output.iter().all(|s| s.abs() <= 1.0));
    }

    #[test]
    fn limiter_keeps_hot_signals_in_range() {
        let mut processor = FrameProcessor::new(false, -14.0, 1.5);
        let input = sine(0.9, 2.0);
        let mut peak = 0f32;
        for frame in input.chunks(1920) {
            let mut frame = frame.to_vec();
            processor.process(&mut frame);
            peak = peak.max(frame.iter().fold(0f32, |p, s| p.max(s.abs())));
        }
        assert!(peak <= 1.0, "peak {peak}");
        assert!(peak > 0.9);
    }

    #[test]
    fn volume_zero_mutes() {
        let mut processor = FrameProcessor::new(true, -14.0, 0.0);
        let mut frame = sine(0.5, 0.02);
        processor.process(&mut frame);
        assert!(frame.iter().all(|s| *s == 0.0));
    }
}
