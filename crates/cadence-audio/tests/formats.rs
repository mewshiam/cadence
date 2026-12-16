//! Every container/codec the specification lists is rendered with ffmpeg and decoded through
//! the same `AudioReader` the player uses. Each file must come out as a ~2 s 440 Hz tone.

mod common;

use std::fs;
use std::io::Cursor;

use cadence_audio::decode_all_to_48k;
use common::{ffmpeg_available, fixture, is_dominant_tone, rms};

/// name, extension, sample rate, channels, ffmpeg codec arguments
const FORMATS: &[(&str, &str, u32, u32, &[&str])] = &[
    (
        "mp3_44100_stereo",
        "mp3",
        44_100,
        2,
        &["-c:a", "libmp3lame", "-b:a", "192k"],
    ),
    (
        "mp3_48000_mono",
        "mp3",
        48_000,
        1,
        &["-c:a", "libmp3lame", "-b:a", "128k"],
    ),
    (
        "m4a_44100",
        "m4a",
        44_100,
        2,
        &["-c:a", "aac", "-b:a", "192k", "-movflags", "+faststart"],
    ),
    (
        "aac_adts_48000",
        "aac",
        48_000,
        2,
        &["-c:a", "aac", "-b:a", "128k", "-f", "adts"],
    ),
    (
        "ogg_vorbis_44100",
        "ogg",
        44_100,
        2,
        &["-c:a", "libvorbis", "-q:a", "5"],
    ),
    (
        "opus_48000",
        "opus",
        48_000,
        2,
        &["-c:a", "libopus", "-b:a", "128k"],
    ),
    ("wav_44100_stereo", "wav", 44_100, 2, &["-c:a", "pcm_s16le"]),
    ("wav_48000_mono", "wav", 48_000, 1, &["-c:a", "pcm_s16le"]),
    ("flac_44100", "flac", 44_100, 2, &["-c:a", "flac"]),
    (
        "webm_opus_48000",
        "webm",
        48_000,
        2,
        &["-c:a", "libopus", "-b:a", "128k", "-f", "webm"],
    ),
];

const OTHERS: &[f64] = &[110.0, 220.0, 330.0, 550.0, 880.0, 1_320.0, 3_000.0];

#[test]
fn every_format_decodes_the_reference_tone() {
    if !ffmpeg_available() {
        eprintln!("SKIP: ffmpeg is not installed; format fixtures cannot be rendered");
        return;
    }
    for (name, extension, rate, channels, args) in FORMATS {
        let path = fixture(name, extension, *rate, *channels, args);
        let bytes = fs::read(&path).unwrap();
        let decoded = decode_all_to_48k(Box::new(Cursor::new(bytes)), Some(extension))
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let frames = decoded.len() / 2;
        // Codec priming/padding may add a few thousand frames on either side of the 2 s tone.
        assert!(
            (86_000..=110_000).contains(&frames),
            "{name}: {} frames decoded",
            frames
        );
        let level = rms(&decoded);
        assert!(level > 0.02 && level < 0.71, "{name}: rms {level}");
        assert!(
            is_dominant_tone(&decoded[4_800..], 48_000, 440.0, OTHERS, 20.0),
            "{name}: 440 Hz is not dominant"
        );
        eprintln!(
            "{name}: {} frames, rms {level:.3}, {} bytes",
            frames,
            fs::metadata(&path).unwrap().len()
        );
    }
}
