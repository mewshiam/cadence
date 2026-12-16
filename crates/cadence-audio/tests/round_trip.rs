//! The complete signal path (decode → resample → 20 ms frames → Opus encode → Opus decode)
//! must reproduce a tone with a high signal-to-noise ratio, and seeking must land on the
//! requested position.

mod common;

use std::io::Cursor;

use cadence_audio::{
    decode_all_to_48k, AudioReader, FrameSplitter, OpusStreamEncoder, FRAME_SAMPLES_TOTAL,
};
use common::{is_dominant_tone, snr_db, stereo_sine, wav_bytes};

#[test]
fn wav_to_opus_round_trip_preserves_the_signal() {
    let reference = stereo_sine(440.0, 0.5, 3.0, 48_000);
    let bytes = wav_bytes(48_000, 2, &reference);
    let decoded = decode_all_to_48k(Box::new(Cursor::new(bytes)), Some("wav")).unwrap();
    assert_eq!(decoded.len(), reference.len());

    let mut splitter = FrameSplitter::new();
    let mut encoder = OpusStreamEncoder::new(128_000, 5, false, false).unwrap();
    let mut decoder = rusty_opus::OpusDecoder::new(48_000, 2).unwrap();
    let mut reconstructed = Vec::new();
    for frame in splitter.push(&decoded) {
        let packet = encoder.encode_frame(&frame).unwrap();
        let mut output = vec![0f32; FRAME_SAMPLES_TOTAL];
        let samples = decoder.decode(&packet, 960, &mut output).unwrap();
        reconstructed.extend_from_slice(&output[..samples * 2]);
    }
    // Opus pre-skip: the decoder output is delayed by a few hundred samples.
    let snr = snr_db(&reference, &reconstructed, 2_000);
    eprintln!(
        "round-trip SNR {snr:.1} dB over {} frames",
        reconstructed.len() / 2
    );
    assert!(snr > 20.0, "SNR {snr} dB");
    assert!(is_dominant_tone(
        &reconstructed,
        48_000,
        440.0,
        &[880.0, 1_000.0, 2_000.0],
        20.0
    ));
}

#[test]
fn seeking_lands_on_the_requested_position() {
    // 440 Hz for the first second, 880 Hz for the second.
    let mut samples = stereo_sine(440.0, 0.5, 1.0, 48_000);
    samples.extend(stereo_sine(880.0, 0.5, 1.0, 48_000));
    let bytes = wav_bytes(48_000, 2, &samples);
    let mut reader = AudioReader::open(Box::new(Cursor::new(bytes)), Some("wav")).unwrap();
    assert_eq!(reader.duration_ms(), Some(2_000));

    reader.seek(1_200).unwrap();
    let mut tail = Vec::new();
    while tail.len() < 48_000 * 2 * 3 / 10 {
        tail.extend(reader.read().unwrap().unwrap().samples);
    }
    assert!(is_dominant_tone(
        &tail,
        48_000,
        880.0,
        &[440.0, 1_320.0],
        20.0
    ));

    reader.seek(100).unwrap();
    let mut head = Vec::new();
    while head.len() < 48_000 * 2 * 3 / 10 {
        head.extend(reader.read().unwrap().unwrap().samples);
    }
    assert!(is_dominant_tone(
        &head,
        48_000,
        440.0,
        &[880.0, 1_320.0],
        20.0
    ));
}

#[test]
fn unseekable_streams_report_their_limitation() {
    let bytes = wav_bytes(48_000, 2, &stereo_sine(440.0, 0.5, 0.5, 48_000));
    let mut reader = AudioReader::open(Box::new(NonSeekable::new(bytes)), Some("wav")).unwrap();
    assert!(!reader.info().seekable);
    assert!(reader.seek(100).is_err());
    let mut total = 0;
    while let Some(chunk) = reader.read().unwrap() {
        total += chunk.samples.len() / 2;
    }
    assert!((24_000 - 4_800..=24_000).contains(&total), "{total} frames");
}

/// A source that refuses to seek, like a live radio stream.
struct NonSeekable {
    data: Cursor<Vec<u8>>,
}

impl NonSeekable {
    fn new(data: Vec<u8>) -> Self {
        Self {
            data: Cursor::new(data),
        }
    }
}

impl std::io::Read for NonSeekable {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        self.data.read(out)
    }
}

impl std::io::Seek for NonSeekable {
    fn seek(&mut self, _: std::io::SeekFrom) -> std::io::Result<u64> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "cannot seek",
        ))
    }
}

impl symphonia::core::io::MediaSource for NonSeekable {
    fn is_seekable(&self) -> bool {
        false
    }

    fn byte_len(&self) -> Option<u64> {
        None
    }
}
