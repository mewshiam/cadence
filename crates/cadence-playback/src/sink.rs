//! Where encoded Opus frames go once they are paced: the TeamSpeak engine in the
//! application, or a recorder in tests.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use cadence_core::TsConnectionState;
use cadence_ts3::{EngineCommand, TsEngine};

pub trait VoiceSink: Send + Sync + 'static {
    /// Hand over one encoded 20 ms frame.
    fn send_frame(&self, frame: Vec<u8>);
    /// Tell the server that the transmission is over (an empty voice packet).
    fn end_transmission(&self);
    /// False while nobody could hear the bot (not connected, no voice permission).
    fn is_ready(&self) -> bool;
}

impl VoiceSink for TsEngine {
    fn send_frame(&self, frame: Vec<u8>) {
        let _ = self.try_send(EngineCommand::SendVoice(frame));
    }

    fn end_transmission(&self) {
        let _ = self.try_send(EngineCommand::EndVoice);
    }

    fn is_ready(&self) -> bool {
        let status = self.status();
        status.state == TsConnectionState::Connected && status.can_send_audio
    }
}

/// Keeps the frames it receives so tests can count them and time them.
#[derive(Default)]
pub struct RecordingSink {
    frames: Mutex<Vec<(std::time::Instant, Vec<u8>)>>,
    ends: AtomicUsize,
    ready: AtomicBool,
}

impl RecordingSink {
    pub fn new(ready: bool) -> Self {
        Self {
            ready: AtomicBool::new(ready),
            ..Self::default()
        }
    }

    pub fn frame_count(&self) -> usize {
        self.frames
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    pub fn end_count(&self) -> usize {
        self.ends.load(Ordering::SeqCst)
    }

    /// Total length of the audio sent, in 20 ms frames per millisecond.
    pub fn audio_ms(&self) -> u64 {
        self.frame_count() as u64 * 20
    }

    /// When each frame arrived, relative to the first one.
    pub fn arrival_times(&self) -> Vec<std::time::Duration> {
        let frames = self
            .frames
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let first = match frames.first() {
            Some((at, _)) => *at,
            None => return Vec::new(),
        };
        frames.iter().map(|(at, _)| *at - first).collect()
    }

    pub fn max_frame_size(&self) -> usize {
        self.frames
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .map(|(_, frame)| frame.len())
            .max()
            .unwrap_or(0)
    }

    pub fn set_ready(&self, ready: bool) {
        self.ready.store(ready, Ordering::SeqCst);
    }
}

impl VoiceSink for RecordingSink {
    fn send_frame(&self, frame: Vec<u8>) {
        self.frames
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((std::time::Instant::now(), frame));
    }

    fn end_transmission(&self) {
        self.ends.fetch_add(1, Ordering::SeqCst);
    }

    fn is_ready(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
    }
}
