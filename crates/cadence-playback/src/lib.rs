//! Cadence playback engine: persistent queue, decode-to-Opus pipeline, 20 ms pacing,
//! radio Auto-DJ, history and the TeamSpeak chat commands.
//!
//! [`Player`] is the core: it resolves tracks through the provider registry, reads them
//! through the audio cache, encodes them as Opus frames and hands the frames to a
//! [`VoiceSink`] (the TeamSpeak engine) in real time. [`CommandHandler`] runs the `!`
//! chat commands with permission checks and [`MusicBot`] wires both to the TeamSpeak
//! engine.

pub mod bot;
pub mod commands;
pub mod greetings;
pub mod player;
pub mod pump;
pub mod queue;
pub mod sink;

pub use bot::{BotSettings, MusicBot};
pub use commands::{ChatCommand, CommandHandler, VolumeChange};
pub use player::{
    AddOutcome, ClipState, EndReason, Player, PlayerCommand, PlayerDeps, PlayerEvent,
    PlayerSettings, PlayerState, Source,
};
pub use queue::{QueueError, QueueManager};
pub use sink::{RecordingSink, VoiceSink};
