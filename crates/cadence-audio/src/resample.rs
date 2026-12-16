//! Resampling of arbitrary input rates to 48 kHz stereo using rubato's sinc FFT resampler.

use cadence_core::{Error, Result};
use rubato::{FftFixedInOut, Resampler as _};

use crate::{CHANNELS, SAMPLE_RATE};

/// Stateful converter: push interleaved input samples, receive interleaved 48 kHz stereo.
///
/// Sources that already are 48 kHz pass through untouched (no filter delay); mono is
/// duplicated to both channels, multichannel is folded down to its first two channels.
pub struct Resampler {
    /// `None` when the input already runs at 48 kHz.
    inner: Option<FftFixedInOut<f32>>,
    input_rate: u32,
    input_channels: usize,
    /// Interleaved stereo samples waiting for the next resampler chunk.
    pending: Vec<f32>,
    input_frames_next: usize,
}

impl Resampler {
    pub fn new(input_rate: u32, input_channels: usize) -> Result<Self> {
        if input_rate == 0 || !(1..=8).contains(&input_channels) {
            return Err(Error::Audio(format!(
                "unsupported audio format: {input_rate} Hz, {input_channels} channels"
            )));
        }
        let inner = if input_rate == SAMPLE_RATE {
            None
        } else {
            // 960 input frames per chunk is the smallest size that every common rate divides.
            let resampler =
                FftFixedInOut::<f32>::new(input_rate as usize, SAMPLE_RATE as usize, 960, CHANNELS)
                    .map_err(|e| {
                        Error::Audio(format!("cannot resample from {input_rate} Hz: {e}"))
                    })?;
            Some(resampler)
        };
        let input_frames_next = inner.as_ref().map(|r| r.input_frames_next()).unwrap_or(0);
        Ok(Self {
            inner,
            input_rate,
            input_channels,
            pending: Vec::new(),
            input_frames_next,
        })
    }

    pub fn input_rate(&self) -> u32 {
        self.input_rate
    }

    /// Drop buffered samples and filter state (after a seek).
    pub fn reset(&mut self) {
        self.pending.clear();
        if let Some(inner) = self.inner.as_mut() {
            inner.reset();
        }
    }

    /// Feed interleaved samples; returns whatever complete output chunks are available.
    pub fn push(&mut self, interleaved: &[f32]) -> Vec<f32> {
        match self.input_channels {
            1 => self
                .pending
                .extend(interleaved.iter().flat_map(|s| [*s, *s])),
            2 => self.pending.extend_from_slice(interleaved),
            _ => {
                // keep the first two channels of multichannel audio
                for frame in interleaved.chunks_exact(self.input_channels) {
                    self.pending.extend_from_slice(&frame[..2]);
                }
            }
        }
        self.pending
            .truncate(self.pending.len() - self.pending.len() % CHANNELS);
        let Some(inner) = self.inner.as_mut() else {
            return std::mem::take(&mut self.pending);
        };
        let chunk_frames = self.input_frames_next;
        let mut out = Vec::new();
        while self.pending.len() >= chunk_frames * CHANNELS {
            let chunk: Vec<f32> = self.pending.drain(..chunk_frames * CHANNELS).collect();
            let left: Vec<f32> = chunk.iter().step_by(2).copied().collect();
            let right: Vec<f32> = chunk.iter().skip(1).step_by(2).copied().collect();
            let resampled = inner
                .process(&[left.as_slice(), right.as_slice()], None)
                .unwrap_or_default();
            for n in 0..resampled[0].len() {
                out.push(resampled[0][n]);
                out.push(resampled.get(1).map(|r| r[n]).unwrap_or(resampled[0][n]));
            }
        }
        out
    }

    /// Resample whatever is buffered plus enough silence to flush the resampler's delay.
    pub fn flush(&mut self) -> Vec<f32> {
        let mut out = Vec::new();
        if !self.pending.is_empty() {
            let mut padded = std::mem::take(&mut self.pending);
            let needed = self.input_frames_next * CHANNELS;
            padded.resize(needed, 0.0);
            out.extend(self.push(&padded[..needed]));
        }
        // One extra chunk of silence flushes the filter's internal delay.
        let silence = vec![0f32; self.input_frames_next * CHANNELS];
        out.extend(self.push(&silence));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resamples_44100_to_48000() {
        let mut resampler = Resampler::new(44_100, 2).unwrap();
        let seconds = 2.0;
        let frames = (44_100.0 * seconds) as usize;
        let input: Vec<f32> = (0..frames)
            .flat_map(|i| {
                let t = i as f32 / 44_100.0;
                [
                    (t * 440.0 * std::f32::consts::TAU).sin() * 0.5,
                    (t * 880.0 * std::f32::consts::TAU).sin() * 0.5,
                ]
            })
            .collect();
        let mut out = resampler.push(&input);
        out.extend(resampler.flush());
        let expected = (frames as f64 * 48_000.0 / 44_100.0) as usize;
        assert!(
            (out.len() / 2) as i64 >= expected as i64 - 1,
            "got {} frames, expected about {expected}",
            out.len() / 2
        );
        // RMS of a 0.5 amplitude sine is ~0.354; resampling must preserve it.
        let rms = (out.iter().map(|s| s * s).sum::<f32>() / out.len() as f32).sqrt();
        assert!((rms - 0.3535).abs() < 0.02, "rms {rms}");
        assert!(out.iter().all(|s| s.abs() <= 1.0));
    }

    #[test]
    fn mono_is_duplicated() {
        let mut resampler = Resampler::new(48_000, 1).unwrap();
        let input: Vec<f32> = (0..960).map(|i| (i as f32 / 100.0).sin()).collect();
        let out = resampler.push(&input);
        assert_eq!(out.len(), 960 * 2);
        for pair in out.chunks_exact(2) {
            assert_eq!(pair[0], pair[1]);
        }
    }

    #[test]
    fn passthrough_at_48k() {
        let mut resampler = Resampler::new(48_000, 2).unwrap();
        let input: Vec<f32> = (0..1920).map(|i| i as f32 / 1920.0).collect();
        let out = resampler.push(&input);
        assert_eq!(out, input);
        assert!(resampler.flush().is_empty());
    }

    #[test]
    fn multichannel_folds_down_to_stereo() {
        let mut resampler = Resampler::new(48_000, 6).unwrap();
        let out = resampler.push(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        assert_eq!(out, vec![1.0, 2.0]);
    }
}
