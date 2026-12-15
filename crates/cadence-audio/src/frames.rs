//! Accumulation of interleaved 48 kHz stereo samples into 20 ms frames.

use crate::FRAME_SAMPLES_TOTAL;

/// One 20 ms frame: 960 interleaved stereo sample pairs.
pub type Frame = [f32; FRAME_SAMPLES_TOTAL];

#[derive(Default)]
pub struct FrameSplitter {
    pending: Vec<f32>,
}

impl FrameSplitter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append samples; returns every complete 20 ms frame they form.
    pub fn push(&mut self, samples: &[f32]) -> Vec<Frame> {
        self.pending.extend_from_slice(samples);
        let complete = self.pending.len() / FRAME_SAMPLES_TOTAL;
        let mut frames = Vec::with_capacity(complete);
        for chunk in self.pending.chunks_exact(FRAME_SAMPLES_TOTAL) {
            let mut frame = [0f32; FRAME_SAMPLES_TOTAL];
            frame.copy_from_slice(chunk);
            frames.push(frame);
        }
        self.pending.drain(..complete * FRAME_SAMPLES_TOTAL);
        frames
    }

    /// The partial frame left over at the end of a track, padded with silence.
    pub fn finish(mut self) -> Option<Frame> {
        if self.pending.is_empty() {
            return None;
        }
        self.pending.resize(FRAME_SAMPLES_TOTAL, 0.0);
        let mut frame = [0f32; FRAME_SAMPLES_TOTAL];
        frame.copy_from_slice(&self.pending);
        Some(frame)
    }

    /// Samples buffered but not yet forming a complete frame.
    pub fn pending_samples(&self) -> usize {
        self.pending.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_across_pushes() {
        let mut splitter = FrameSplitter::new();
        let first = splitter.push(&vec![0.5f32; FRAME_SAMPLES_TOTAL + 100]);
        assert_eq!(first.len(), 1);
        assert_eq!(splitter.pending_samples(), 100);
        let second = splitter.push(&vec![0.25f32; FRAME_SAMPLES_TOTAL * 2 - 100]);
        assert_eq!(second.len(), 2);
        assert_eq!(second[1][FRAME_SAMPLES_TOTAL - 1], 0.25);
        assert!(splitter.finish().is_none());
    }

    #[test]
    fn finish_pads_partial_frame() {
        let mut splitter = FrameSplitter::new();
        assert!(splitter.push(&vec![1.0f32; 10]).is_empty());
        let last = splitter.finish().unwrap();
        assert_eq!(last[..10], [1.0f32; 10]);
        assert_eq!(last[10..], [0.0f32; FRAME_SAMPLES_TOTAL - 10]);
    }
}
