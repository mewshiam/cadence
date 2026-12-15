//! Audio engine.
//!
//! Every track travels the same path: bytes from the network layer → a demuxer/decoder
//! ([`decode`], [`webm`]) → resampling to 48 kHz stereo ([`resample`]) → loudness and volume
//! ([`loudness`]) → 20 ms frames ([`frames`]) → pure-Rust Opus encoding ([`encode`]). The
//! resulting packets are exactly what TeamSpeak's `OpusMusic` codec expects.
//!
//! Decoding is synchronous (Symphonia and the Opus decoder are blocking); callers run an
//! [`decode::AudioReader`] on a blocking thread and hand the frames to the async player.

pub mod decode;
pub mod encode;
pub mod frames;
pub mod loudness;
pub mod resample;
pub mod source;
pub mod webm;

/// Output sample rate: TeamSpeak music codec and the encoder both run at 48 kHz.
pub const SAMPLE_RATE: u32 = 48_000;
/// Samples per channel in one 20 ms frame.
pub const FRAME_SAMPLES: usize = 960;
/// Interleaved stereo samples in one 20 ms frame.
pub const FRAME_SAMPLES_TOTAL: usize = FRAME_SAMPLES * 2;
/// Channels sent to TeamSpeak.
pub const CHANNELS: usize = 2;

pub use decode::{decode_all_to_48k, AudioReader, DecodedAudio, StereoDecoder, TrackInfo};
pub use encode::OpusStreamEncoder;
pub use frames::FrameSplitter;
pub use loudness::{FrameProcessor, LoudnessMeter};
pub use resample::Resampler;
pub use source::{HttpRangeSource, StreamMediaSource};
