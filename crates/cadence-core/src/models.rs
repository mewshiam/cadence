//! Domain models shared between the engine, the REST API, the chat commands and the dashboard.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Identifier of the music source that can play a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    Youtube,
    Soundcloud,
    Direct,
    Radio,
    Soundboard,
    Tts,
}

impl ProviderKind {
    pub const ALL: [ProviderKind; 6] = [
        ProviderKind::Youtube,
        ProviderKind::Soundcloud,
        ProviderKind::Direct,
        ProviderKind::Radio,
        ProviderKind::Soundboard,
        ProviderKind::Tts,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ProviderKind::Youtube => "youtube",
            ProviderKind::Soundcloud => "soundcloud",
            ProviderKind::Direct => "direct",
            ProviderKind::Radio => "radio",
            ProviderKind::Soundboard => "soundboard",
            ProviderKind::Tts => "tts",
        }
    }

    pub fn parse(s: &str) -> Option<ProviderKind> {
        ProviderKind::ALL.iter().copied().find(|p| p.as_str() == s)
    }

    /// Human-readable name for the dashboard and chat.
    pub fn label(self) -> &'static str {
        match self {
            ProviderKind::Youtube => "YouTube",
            ProviderKind::Soundcloud => "SoundCloud",
            ProviderKind::Direct => "Direct URL",
            ProviderKind::Radio => "Radio",
            ProviderKind::Soundboard => "Soundboard",
            ProviderKind::Tts => "Text-to-Speech",
        }
    }
}

/// A playable item. Tracks are immutable descriptions; the playable stream is resolved
/// when the track starts (so expiring stream URLs are never stored).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    /// Stable id within the provider (`video_id`, numeric SoundCloud id, URL hash...).
    pub id: String,
    pub provider: ProviderKind,
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: Option<String>,
    /// Duration in milliseconds (0 for live radio).
    pub duration_ms: u64,
    /// Canonical page URL (what users see and what fallback matching uses).
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub artwork_url: Option<String>,
    /// Live stream (radio) flag.
    #[serde(default)]
    pub live: bool,
    /// Content type the link served when it was resolved (direct links), so the stored
    /// file keeps the right extension whatever the link says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
}

impl Track {
    /// Unique key used for duplicate detection and history.
    pub fn key(&self) -> String {
        format!("{}:{}", self.provider.as_str(), self.id)
    }

    pub fn display_title(&self) -> String {
        if self.artist.is_empty() {
            self.title.clone()
        } else {
            format!("{} — {}", self.artist, self.title)
        }
    }
}

/// One entry of the playback queue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueueEntry {
    pub id: i64,
    pub track: Track,
    /// TeamSpeak unique id or dashboard user name of the requester.
    #[serde(default)]
    pub requested_by: Option<String>,
    /// Display name of the requester.
    #[serde(default)]
    pub requested_by_name: Option<String>,
    pub added_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PlaybackStatus {
    #[default]
    Stopped,
    Playing,
    Paused,
    /// Resolving or buffering the next track.
    Buffering,
}

impl PlaybackStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            PlaybackStatus::Stopped => "stopped",
            PlaybackStatus::Playing => "playing",
            PlaybackStatus::Paused => "paused",
            PlaybackStatus::Buffering => "buffering",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum RepeatMode {
    #[default]
    Off,
    Track,
    Queue,
}

impl RepeatMode {
    pub fn as_str(self) -> &'static str {
        match self {
            RepeatMode::Off => "off",
            RepeatMode::Track => "track",
            RepeatMode::Queue => "queue",
        }
    }

    pub fn parse(s: &str) -> Option<RepeatMode> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "0" => Some(RepeatMode::Off),
            "track" | "song" | "1" => Some(RepeatMode::Track),
            "queue" | "all" | "list" => Some(RepeatMode::Queue),
            _ => None,
        }
    }

    pub fn cycle(self) -> RepeatMode {
        match self {
            RepeatMode::Off => RepeatMode::Track,
            RepeatMode::Track => RepeatMode::Queue,
            RepeatMode::Queue => RepeatMode::Off,
        }
    }
}

/// A saved internet radio station.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RadioStation {
    pub id: String,
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub genre: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub added_at: Option<DateTime<Utc>>,
}

/// A saved playlist (owned by a dashboard user or the administrator).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Playlist {
    pub id: i64,
    pub name: String,
    /// Owner user name; `None` = administrator-managed (shared).
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub updated_at: DateTime<Utc>,
    pub tracks: Vec<Track>,
}

/// A finished playback, used for the history view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: i64,
    pub track: Track,
    #[serde(default)]
    pub requested_by: Option<String>,
    pub played_at: DateTime<Utc>,
    /// Seconds actually played before the track ended or was skipped.
    pub played_seconds: f64,
}

/// A soundboard clip.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SoundClip {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub category: String,
    /// 0-150
    pub volume: u8,
    pub file_name: String,
    pub duration_ms: u64,
}

/// TeamSpeak connection state reported to the dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TsConnectionState {
    #[default]
    Disabled,
    Disconnected,
    Connecting,
    Connected,
    /// Temporarily lost; the library is reconnecting automatically.
    Reconnecting,
}

impl TsConnectionState {
    pub fn as_str(self) -> &'static str {
        match self {
            TsConnectionState::Disabled => "disabled",
            TsConnectionState::Disconnected => "disconnected",
            TsConnectionState::Connecting => "connecting",
            TsConnectionState::Connected => "connected",
            TsConnectionState::Reconnecting => "reconnecting",
        }
    }
}

/// Last error of a component, shown in the dashboard until it clears.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComponentStatus {
    pub ok: bool,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub detail: Option<String>,
    pub updated_at: DateTime<Utc>,
}

impl ComponentStatus {
    pub fn ok(message: impl Into<String>) -> Self {
        Self {
            ok: true,
            message: message.into(),
            detail: None,
            updated_at: Utc::now(),
        }
    }

    pub fn error(message: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            ok: false,
            message: message.into(),
            detail: Some(detail.into()),
            updated_at: Utc::now(),
        }
    }
}

/// State of the media proxy as seen by the media engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProxyStatus {
    pub enabled: bool,
    pub endpoint: String,
    pub protocol: String,
    pub ok: bool,
    #[serde(default)]
    pub message: String,
    pub latency_ms: Option<u64>,
    pub last_checked: Option<DateTime<Utc>>,
    pub consecutive_failures: u32,
}

/// A single line in the dashboard's activity feed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActivityEvent {
    pub at: DateTime<Utc>,
    pub kind: String,
    pub message: String,
}

/// Formats milliseconds as `m:ss` or `h:mm:ss`.
pub fn format_duration(ms: u64) -> String {
    let total_seconds = ms / 1000;
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    let seconds = total_seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// Parses a user supplied position such as `90`, `1:30`, `1h02m03s` or `45s` into milliseconds.
pub fn parse_position(input: &str) -> Option<u64> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    if let Ok(v) = input.parse::<u64>() {
        return Some(v * 1000);
    }
    let colon_parts: Vec<&str> = input.split(':').collect();
    if !input.contains(['h', 'm', 's']) {
        match colon_parts.as_slice() {
            [m, s] => return Some(m.parse::<u64>().ok()? * 60_000 + s.parse::<u64>().ok()? * 1000),
            [h, m, s] => {
                return Some(
                    h.parse::<u64>().ok()? * 3_600_000
                        + m.parse::<u64>().ok()? * 60_000
                        + s.parse::<u64>().ok()? * 1000,
                )
            }
            _ => {}
        }
    }
    // h / m / s suffix form
    let mut total = 0u64;
    let mut number = String::new();
    let mut any = false;
    for ch in input.chars() {
        if ch.is_ascii_digit() {
            number.push(ch);
        } else {
            let value: u64 = number.parse().ok()?;
            number.clear();
            match ch {
                'h' => total += value * 3_600_000,
                'm' => total += value * 60_000,
                's' => total += value * 1000,
                _ => return None,
            }
            any = true;
        }
    }
    if !number.is_empty() {
        return None;
    }
    any.then_some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_format() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(59_999), "0:59");
        assert_eq!(format_duration(61_000), "1:01");
        assert_eq!(format_duration(3_661_000), "1:01:01");
    }

    #[test]
    fn positions_parse() {
        assert_eq!(parse_position("90"), Some(90_000));
        assert_eq!(parse_position("1:30"), Some(90_000));
        assert_eq!(parse_position("1:02:03"), Some(3_723_000));
        assert_eq!(parse_position("2m"), Some(120_000));
        assert_eq!(parse_position("1h30m"), Some(5_400_000));
        assert_eq!(parse_position("abc"), None);
        assert_eq!(parse_position("1x"), None);
    }

    #[test]
    fn repeat_mode_cycles() {
        assert_eq!(RepeatMode::Off.cycle(), RepeatMode::Track);
        assert_eq!(RepeatMode::Track.cycle(), RepeatMode::Queue);
        assert_eq!(RepeatMode::Queue.cycle(), RepeatMode::Off);
    }
}
