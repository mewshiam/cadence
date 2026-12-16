//! Snapshots of the TeamSpeak state reported to the rest of the application.

use cadence_core::TsConnectionState;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientInfo {
    pub id: u16,
    pub name: String,
    /// TeamSpeak unique id (`client_uniqueidentifier`), the key for permissions.
    pub unique_id: Option<String>,
    pub server_groups: Vec<u64>,
    pub channel_id: u64,
    /// Server query connection (not a normal user).
    pub is_query: bool,
    pub away: bool,
    pub output_muted: bool,
    pub country: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChannelInfo {
    pub id: u64,
    pub name: String,
    /// 0 for top-level channels.
    pub parent_id: u64,
    pub has_password: bool,
    pub needed_talk_power: Option<i32>,
    pub is_default: bool,
    /// Clients currently in the channel.
    pub clients: Vec<u16>,
    pub subscribed: bool,
}

/// Everything the dashboard shows about the TeamSpeak connection.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TsStatus {
    pub state: TsConnectionState,
    pub nickname: String,
    pub unique_id: String,
    pub client_id: Option<u16>,
    pub server_name: String,
    pub channel_id: Option<u64>,
    pub channel_name: String,
    /// Channel path such as `Lobby/Music`.
    pub channel_path: String,
    /// Other clients in the bot's channel.
    pub listeners: u32,
    pub clients_online: u32,
    pub can_send_audio: bool,
    pub channels: Vec<ChannelInfo>,
    pub clients: Vec<ClientInfo>,
    pub last_error: Option<String>,
    /// Last connection event (connected, kicked, timed out…).
    pub last_event: Option<String>,
    pub reconnects: u32,
    pub connected_since: Option<DateTime<Utc>>,
    /// Fraction of voice packets the server reports as lost (0.0–1.0).
    pub packet_loss: f32,
}

/// The path of a channel: the names of its ancestors joined with `/`.
pub fn channel_path(channels: &[ChannelInfo], id: u64) -> String {
    let mut names: Vec<&str> = Vec::new();
    let mut current = id;
    // A cycle would loop forever; the depth of a channel tree is small.
    for _ in 0..64 {
        let Some(channel) = channels.iter().find(|c| c.id == current) else {
            break;
        };
        names.push(&channel.name);
        if channel.parent_id == 0 {
            break;
        }
        current = channel.parent_id;
    }
    names.reverse();
    names.join("/")
}

/// Finds a channel given a numeric id (`"12"`) or a path (`Lobby/Music`), ignoring case and
/// leading or trailing slashes.
pub fn find_channel(channels: &[ChannelInfo], spec: &str) -> Option<u64> {
    let spec = spec.trim();
    if let Ok(id) = spec.parse::<u64>() {
        return channels.iter().find(|c| c.id == id).map(|c| c.id);
    }
    let mut parent = 0u64;
    let mut found = None;
    for segment in spec.trim_matches('/').split('/') {
        let segment = segment.trim();
        if segment.is_empty() {
            return None;
        }
        let id = channels
            .iter()
            .find(|c| c.parent_id == parent && c.name.eq_ignore_ascii_case(segment))
            .map(|c| c.id)?;
        found = Some(id);
        parent = id;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> Vec<ChannelInfo> {
        let channel = |id: u64, name: &str, parent_id: u64| ChannelInfo {
            id,
            name: name.to_string(),
            parent_id,
            has_password: false,
            needed_talk_power: None,
            is_default: id == 1,
            clients: Vec::new(),
            subscribed: true,
        };
        vec![
            channel(1, "Lobby", 0),
            channel(2, "Music", 1),
            channel(3, "AFK", 0),
            channel(4, "Deep", 2),
        ]
    }

    #[test]
    fn paths_are_built_from_the_ancestors() {
        let channels = tree();
        assert_eq!(channel_path(&channels, 4), "Lobby/Music/Deep");
        assert_eq!(channel_path(&channels, 3), "AFK");
        assert_eq!(channel_path(&channels, 99), "");
    }

    #[test]
    fn channels_are_found_by_id_or_path() {
        let channels = tree();
        assert_eq!(find_channel(&channels, "4"), Some(4));
        assert_eq!(find_channel(&channels, "lobby/music"), Some(2));
        assert_eq!(find_channel(&channels, "/Lobby/Music/"), Some(2));
        assert_eq!(find_channel(&channels, "Lobby/Music/Deep"), Some(4));
        assert_eq!(
            find_channel(&channels, "Music"),
            None,
            "a name alone only matches at the top level"
        );
        assert_eq!(find_channel(&channels, "Lobby/Nope"), None);
        assert_eq!(find_channel(&channels, "99"), None);
    }
}
