//! Shared helpers for the audio integration tests: WAV writing, tone analysis, ffmpeg fixtures.

#![allow(dead_code)]

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use std::f64::consts::PI;

/// Minimal 16-bit PCM WAV writer.
pub fn wav_bytes(sample_rate: u32, channels: usize, samples: &[f32]) -> Vec<u8> {
    let data_len = samples.len() * 2;
    let mut out = Vec::with_capacity(44 + data_len);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(channels as u16).to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * channels as u32 * 2).to_le_bytes());
    out.extend_from_slice(&((channels * 2) as u16).to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_len as u32).to_le_bytes());
    for sample in samples {
        let value = (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

/// Stereo 48 kHz interleaved sine with the given amplitude.
pub fn stereo_sine(freq: f64, amplitude: f32, seconds: f64, rate: u32) -> Vec<f32> {
    let frames = (rate as f64 * seconds) as usize;
    (0..frames)
        .flat_map(|i| {
            let value = (i as f64 * freq * 2.0 * PI / rate as f64).sin() as f32 * amplitude;
            [value, value]
        })
        .collect()
}

/// Power of `freq` in interleaved audio (Goertzel over the left channel).
pub fn tone_power(samples: &[f32], rate: u32, freq: f64) -> f64 {
    let coeff = 2.0 * (2.0 * PI * freq / rate as f64).cos();
    let (mut s1, mut s2) = (0f64, 0f64);
    for &sample in samples.iter().step_by(2) {
        let s0 = sample as f64 + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    s1 * s1 + s2 * s2 - coeff * s1 * s2
}

/// True when `freq` carries at least `ratio` times more power than any other listed tone.
pub fn is_dominant_tone(samples: &[f32], rate: u32, freq: f64, others: &[f64], ratio: f64) -> bool {
    let power = tone_power(samples, rate, freq);
    others
        .iter()
        .all(|other| power > tone_power(samples, rate, *other) * ratio)
}

pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}

/// Signal-to-noise ratio of `actual` against `reference` after aligning both by the best lag
/// within `±max_lag` samples (codecs delay the signal by their encoder pre-skip).
pub fn snr_db(reference: &[f32], actual: &[f32], max_lag: usize) -> f64 {
    let best_lag = (0..=max_lag)
        .max_by(|a, b| {
            correlation(reference, actual, *a)
                .partial_cmp(&correlation(reference, actual, *b))
                .unwrap()
        })
        .unwrap_or(0);
    // Compare the middle of the signal, away from both the lag search window and the tail.
    // A positive lag means the codec delayed the signal by that many samples.
    let start = max_lag + 1_000;
    let end = reference
        .len()
        .min(actual.len().saturating_sub(best_lag))
        .saturating_sub(1_000);
    let mut signal = 0f64;
    let mut noise = 0f64;
    for n in start..end {
        let reference_sample = reference[n] as f64;
        let actual_sample = actual[n + best_lag] as f64;
        signal += reference_sample * reference_sample;
        noise += (reference_sample - actual_sample) * (reference_sample - actual_sample);
    }
    10.0 * (signal / noise.max(1e-20)).log10()
}

fn correlation(reference: &[f32], actual: &[f32], lag: usize) -> f64 {
    let mut sum = 0f64;
    for (n, reference) in reference
        .iter()
        .enumerate()
        .take(reference.len().saturating_sub(2_000))
        .skip(2_000)
    {
        if let Some(sample) = actual.get(n + lag) {
            sum += *reference as f64 * *sample as f64;
        }
    }
    sum
}

pub fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// Directory for generated fixtures (Cargo sets it for integration tests).
pub fn fixture_dir() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("audio-fixtures");
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Render a 2 s 440 Hz tone with ffmpeg. `codec_args` select the codec and container.
pub fn fixture(
    name: &str,
    extension: &str,
    rate: u32,
    channels: u32,
    codec_args: &[&str],
) -> PathBuf {
    let dir = fixture_dir();
    let path = dir.join(format!("{name}.{extension}"));
    if path.exists() {
        return path;
    }
    let mut args: Vec<String> = vec![
        "-y".into(),
        "-loglevel".into(),
        "error".into(),
        "-f".into(),
        "lavfi".into(),
        "-i".into(),
        format!("sine=frequency=440:duration=2:sample_rate={rate}"),
    ];
    // ffmpeg's sine source is mono; request the channel layout explicitly.
    args.push("-ac".into());
    args.push(channels.to_string());
    args.extend(codec_args.iter().map(|a| a.to_string()));
    args.push(path.to_string_lossy().into_owned());
    let output = Command::new("ffmpeg")
        .args(&args)
        .output()
        .expect("ffmpeg should be runnable");
    assert!(
        output.status.success(),
        "ffmpeg failed for {name}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        path.exists() && fs::metadata(&path).unwrap().len() > 100,
        "ffmpeg produced no {name} fixture"
    );
    path
}
