//! Native TeamSpeak 3 client engine for Cadence.
//!
//! The engine connects directly to the voice port (never through the media proxy), keeps a
//! persistent identity, joins the configured channel, relays chat and presence events and
//! sends Opus voice packets.

pub mod audio;
pub mod backoff;
pub mod engine;
pub mod identity;
pub mod model;

pub use audio::VoiceSender;
pub use backoff::Backoff;
pub use engine::{BotEvent, EngineCommand, TsEngine};
pub use identity::IdentityStore;
pub use model::{ChannelInfo, ClientInfo, TsStatus};
