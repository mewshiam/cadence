//! Decoding and Opus encoding of one track, on a blocking thread.
//!
//! The pump turns the bytes of a track (a cache entry, a download in progress or a live
//! stream) into encoded 20 ms frames and pushes them into a bounded channel. The pacer in
//! the player drains that channel at real-time speed, so the channel filling up is the
//! back-pressure that slows the decoder down while playback is paused.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use cadence_audio::{
    FrameProcessor, FrameSplitter, OpusStreamEncoder, StereoDecoder, StreamMediaSource,
    FRAME_SAMPLES,
};
use cadence_cache::CachedMedia;
use cadence_core::{AudioSettings, Result};
use symphonia::core::io::MediaSource;
use tokio::sync::{mpsc, oneshot, watch};

/// Where the decoder reads from. `Cached` also keeps the cache entry marked as in use, so
/// the size limit cannot delete the file of the track that is playing.
pub enum PumpSource {
    Cached(CachedMedia),
    Live(StreamMediaSource),
    /// A local file (a soundboard clip); nothing to keep in use.
    File {
        source: Box<dyn MediaSource>,
        extension: String,
    },
}

/// Opus encoder settings; the volume is shared so it changes without restarting the track.
#[derive(Debug, Clone)]
pub struct EncoderSettings {
    pub bitrate_bps: u32,
    pub complexity: u8,
    pub mono: bool,
    pub normalize: bool,
    pub target_lufs: f64,
    pub volume: Arc<AtomicU8>,
}

impl EncoderSettings {
    pub fn from_settings(settings: &AudioSettings, volume: Arc<AtomicU8>) -> Self {
        Self {
            bitrate_bps: settings.bitrate_bps,
            complexity: settings.complexity,
            mono: settings.mono,
            normalize: settings.normalize,
            target_lufs: settings.target_lufs,
            volume,
        }
    }
}

/// Frames buffered between the decoder and the pacer (5 seconds): enough to absorb a slow
/// disk or a short network stall, small enough to stop or seek without a long wait.
pub const BUFFER_FRAMES: usize = 250;

pub struct Pump {
    pub frames: mpsc::Receiver<Vec<u8>>,
    pub done: oneshot::Receiver<Result<u64>>,
    pub handle: tokio::task::JoinHandle<()>,
}

/// Start decoding. The task ends when the track is over, when `alive` turns false, or when
/// the receiver of `frames` is dropped.
pub fn spawn_pump(
    source: PumpSource,
    extension: Option<String>,
    start_ms: u64,
    settings: EncoderSettings,
    alive: watch::Receiver<bool>,
) -> Pump {
    let (frames_tx, frames_rx) = mpsc::channel::<Vec<u8>>(BUFFER_FRAMES);
    let (done_tx, done_rx) = oneshot::channel();
    let handle = tokio::task::spawn_blocking(move || {
        let result = encode(
            source,
            extension.as_deref(),
            start_ms,
            settings,
            alive,
            frames_tx,
        );
        let _ = done_tx.send(result);
    });
    Pump {
        frames: frames_rx,
        done: done_rx,
        handle,
    }
}

fn encode(
    source: PumpSource,
    extension: Option<&str>,
    start_ms: u64,
    settings: EncoderSettings,
    alive: watch::Receiver<bool>,
    frames: mpsc::Sender<Vec<u8>>,
) -> Result<u64> {
    let mut cached = match source {
        PumpSource::Cached(media) => Some(media),
        PumpSource::File { source, extension } => {
            let mut decoder = StereoDecoder::open(source, Some(&extension))?;
            return run(&mut decoder, 0, settings, alive, frames);
        }
        PumpSource::Live(live) => {
            let mut decoder = StereoDecoder::open(Box::new(live), extension)?;
            return run(&mut decoder, 0, settings, alive, frames);
        }
    };
    let media = cached.as_mut().expect("cached media was just created");
    let extension = extension
        .map(str::to_string)
        .or_else(|| Some(media.info.extension.clone()));
    // The decoder owns the byte source; the entry stays in use through the guard left behind.
    let placeholder: Box<dyn MediaSource> = Box::new(std::io::Cursor::new(Vec::<u8>::new()));
    let real = std::mem::replace(&mut media.source, placeholder);
    let mut decoder = StereoDecoder::open(real, extension.as_deref())?;
    let sent = run(&mut decoder, start_ms, settings, alive, frames);
    drop(cached);
    sent
}

fn run(
    decoder: &mut StereoDecoder,
    start_ms: u64,
    settings: EncoderSettings,
    alive: watch::Receiver<bool>,
    frames: mpsc::Sender<Vec<u8>>,
) -> Result<u64> {
    if start_ms > 0 {
        decoder.seek(start_ms)?;
    }
    let mut splitter = FrameSplitter::new();
    let mut encoder = OpusStreamEncoder::new(
        settings.bitrate_bps,
        settings.complexity,
        settings.mono,
        false,
    )?;
    let mut processor = FrameProcessor::new(
        settings.normalize,
        settings.target_lufs,
        volume_of(&settings.volume),
    );
    let mut mono = Vec::with_capacity(FRAME_SAMPLES);
    let mut count = 0u64;

    let mut emit = |frame: cadence_audio::frames::Frame,
                    encoder: &mut OpusStreamEncoder,
                    processor: &mut FrameProcessor|
     -> Result<bool> {
        let mut frame = frame;
        processor.set_volume(volume_of(&settings.volume));
        processor.process(&mut frame);
        let encoded = if settings.mono {
            mono.clear();
            mono.extend(frame.chunks_exact(2).map(|pair| (pair[0] + pair[1]) * 0.5));
            encoder.encode_frame(&mono)?
        } else {
            encoder.encode_frame(&frame)?
        };
        // A closed channel means the pacer is gone (stop, skip, seek): stop decoding at once.
        Ok(frames.blocking_send(encoded).is_ok())
    };

    loop {
        if !*alive.borrow() {
            return Ok(count);
        }
        let Some(chunk) = decoder.read()? else { break };
        for frame in splitter.push(&chunk) {
            if !emit(frame, &mut encoder, &mut processor)? {
                return Ok(count);
            }
            count += 1;
        }
    }
    for frame in splitter.push(&decoder.finish()) {
        if !emit(frame, &mut encoder, &mut processor)? {
            return Ok(count);
        }
        count += 1;
    }
    if let Some(frame) = splitter.finish() {
        if emit(frame, &mut encoder, &mut processor)? {
            count += 1;
        }
    }
    Ok(count)
}

fn volume_of(volume: &AtomicU8) -> f32 {
    volume.load(Ordering::Relaxed) as f32 / 100.0
}
