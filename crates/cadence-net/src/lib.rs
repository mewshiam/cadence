//! Network layer for media playback.
//!
//! - [`proxy::MediaHttpClient`]: the only HTTP client used for providers, artwork, radio,
//!   playlists and updates. It routes every request through the configured proxy and fails
//!   loudly when the proxy is unreachable.
//! - [`ssrf`]: URL validation for anything typed by a user.
//! - [`hls`], [`dash`], [`icy`]: stream readers for the formats providers hand out.
//!
//! TeamSpeak networking deliberately does not live here; `cadence-ts3` owns its UDP transport.

pub mod dash;
pub mod hls;
pub mod icy;
pub mod proxy;
pub mod ssrf;

use std::pin::Pin;

pub use dash::{parse_mpd, stream as dash_stream, DashManifest, DashRepresentation};
pub use hls::{
    parse_m3u8, resolve as resolve_hls, select_variant, stream as hls_stream, HlsPlaylist,
    HlsSegment, VariantStream,
};
pub use icy::{
    parse_icy_headers, parse_metadata as parse_icy_metadata, IcyHeaders, IcyReader,
    ICY_REQUEST_HEADERS,
};
pub use proxy::{redact, MediaHttpClient, ProxyMonitor, PROBE_URL, USER_AGENT};

/// A byte stream produced by a provider; consumed by the audio engine's demuxer.
pub type ByteStream =
    Pin<Box<dyn futures::Stream<Item = cadence_core::Result<bytes::Bytes>> + Send>>;
