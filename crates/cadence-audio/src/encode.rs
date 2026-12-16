//! Pure-Rust Opus encoding of 20 ms frames for TeamSpeak's music codec.

use cadence_core::{Error, Result};
use rusty_opus::{Application, Bandwidth, OpusEncoder, SignalType};

use crate::{CHANNELS, FRAME_SAMPLES, FRAME_SAMPLES_TOTAL, SAMPLE_RATE};

/// Maximum size of one encoded 20 ms packet (1275 bytes for a full band stereo frame).
const MAX_PACKET: usize = 4_000;

pub struct OpusStreamEncoder {
    encoder: OpusEncoder,
    mono: bool,
    bitrate_bps: u32,
}

impl OpusStreamEncoder {
    /// `bitrate_bps` is the target bitrate (VBR when `cbr` is false); `complexity` 0-10.
    pub fn new(bitrate_bps: u32, complexity: u8, mono: bool, cbr: bool) -> Result<Self> {
        let channels = if mono { 1 } else { CHANNELS };
        let mut encoder = OpusEncoder::new(SAMPLE_RATE as i32, channels, Application::Audio)
            .map_err(|e| Error::Audio(format!("cannot create the Opus encoder: {e}")))?;
        encoder.bitrate_bps = bitrate_bps.clamp(16_000, 320_000) as i32;
        encoder.complexity = complexity.min(10) as i32;
        encoder.use_cbr = cbr;
        // Music at full band; never restrict the bandwidth to save a few kbit/s.
        encoder.force_bandwidth = Some(Bandwidth::Fullband);
        encoder.signal_type = Some(SignalType::Music);
        Ok(Self {
            encoder,
            mono,
            bitrate_bps: bitrate_bps.clamp(16_000, 320_000),
        })
    }

    pub fn bitrate_bps(&self) -> u32 {
        self.bitrate_bps
    }

    /// Encode one 20 ms frame. The slice must hold 960 samples per channel (1920 for stereo).
    pub fn encode_frame(&mut self, frame: &[f32]) -> Result<Vec<u8>> {
        let expected = if self.mono {
            FRAME_SAMPLES
        } else {
            FRAME_SAMPLES_TOTAL
        };
        if frame.len() != expected {
            return Err(Error::Audio(format!(
                "Opus frame must have {expected} samples, got {}",
                frame.len()
            )));
        }
        let mut output = vec![0u8; MAX_PACKET];
        let written = self
            .encoder
            .encode(frame, FRAME_SAMPLES, &mut output)
            .map_err(|e| Error::Audio(format!("Opus encoding failed: {e}")))?;
        output.truncate(written);
        Ok(output)
    }

    /// An encoded frame of digital silence (used to keep the stream alive while paused).
    pub fn encode_silence(&mut self) -> Result<Vec<u8>> {
        let silence = vec![
            0f32;
            if self.mono {
                FRAME_SAMPLES
            } else {
                FRAME_SAMPLES_TOTAL
            }
        ];
        self.encode_frame(&silence)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_stereo_frames() {
        let mut encoder = OpusStreamEncoder::new(128_000, 5, false, false).unwrap();
        let frame: Vec<f32> = (0..FRAME_SAMPLES_TOTAL)
            .map(|i| ((i / 2) as f32 / 48.0).sin() * 0.5)
            .collect();
        let packet = encoder.encode_frame(&frame).unwrap();
        assert!((2..=MAX_PACKET).contains(&packet.len()));
        assert!(encoder.encode_frame(&frame[..100]).is_err());
        let silence = encoder.encode_silence().unwrap();
        assert!(!silence.is_empty());
    }

    #[test]
    fn mono_frames_are_accepted() {
        let mut encoder = OpusStreamEncoder::new(64_000, 5, true, false).unwrap();
        let frame = vec![0.1f32; FRAME_SAMPLES];
        assert!(!encoder.encode_frame(&frame).unwrap().is_empty());
    }
}
