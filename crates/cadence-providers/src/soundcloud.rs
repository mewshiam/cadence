//! SoundCloud through the public API v2 that its web player uses.
//!
//! The API needs a client id. It is not a secret: the web player publishes it in its JavaScript
//! bundles, so it is read from there at run time (or taken from `providers.soundcloud_client_id`)
//! and refreshed when the API stops accepting it. Every request goes through the media client.
//!
//! SoundCloud serves audio as HLS: an init segment followed by fMP4 media fragments. For a
//! normal track that is a finite list of files, so the provider hands the list to the cache,
//! which writes it into one cached file that plays again without downloading.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use cadence_core::{Error, ProviderKind, ProviderSettings, Result, Track};
use cadence_net::{redact, MediaHttpClient};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;
use url::Url;

use crate::{Delivery, MusicProvider, StreamSource};

const API: &str = "https://api-v2.soundcloud.com";
const HOME: &str = "https://soundcloud.com/";
/// How long a discovered client id is reused before the web player is asked again.
const CLIENT_ID_LIFETIME: Duration = Duration::from_secs(6 * 3600);
/// Upper bound for playlists: the API pages, the bot takes the first page(s) up to this many.
const MAX_PLAYLIST_TRACKS: usize = 500;

fn script_urls() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"https://a-v2\.sndcdn\.com/assets/[^"'\\\s]+\.js"#).expect("valid regex")
    })
}

fn client_id_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"client_id\s*[:=]\s*["']([A-Za-z0-9]{16,64})["']"#).expect("valid regex")
    })
}

pub struct SoundcloudProvider {
    client: Arc<MediaHttpClient>,
    /// Client id from the settings (used as is); the web player is only asked when it is empty.
    configured_client_id: String,
    /// Client id read from the web player, with the time it was read.
    discovered: tokio::sync::RwLock<Option<(String, Instant)>>,
}

/// Pull the API client id out of a web player bundle.
pub fn extract_client_id(script: &str) -> Option<String> {
    client_id_pattern()
        .captures(script)
        .map(|c| c[1].to_string())
}

/// Script bundles the web player page loads.
pub fn script_links(page: &str) -> Vec<Url> {
    script_urls()
        .find_iter(page)
        .filter_map(|m| Url::parse(m.as_str()).ok())
        .collect()
}

fn with_query(base: &str, path: &str, query: &[(&str, &str)], client_id: &str) -> Result<Url> {
    let mut url = Url::parse(&format!("{base}{path}")).map_err(|e| Error::Provider {
        provider: "soundcloud".into(),
        message: format!("bad API address: {e}"),
    })?;
    {
        let mut pairs = url.query_pairs_mut();
        for (name, value) in query {
            pairs.append_pair(name, value);
        }
        pairs.append_pair("client_id", client_id);
    }
    Ok(url)
}

/// Rank a transcoding: lower is better. Progressive files are simplest, then fMP4 HLS (which
/// the cache can assemble), then anything else.
fn transcoding_rank(transcoding: &Value) -> (u8, u32) {
    let format = &transcoding["format"];
    let protocol = format["protocol"].as_str().unwrap_or("");
    let mime = format["mime_type"].as_str().unwrap_or("");
    let preset = transcoding["preset"].as_str().unwrap_or("");
    // "aac_160k", "opus_64k", "mp3_128"...: the number is the bit rate in kbit/s.
    let kbps = preset
        .rsplit('_')
        .next()
        .and_then(|tail| {
            tail.trim_end_matches(|c: char| !c.is_ascii_digit())
                .parse()
                .ok()
        })
        .unwrap_or(0);
    let class = match (protocol, mime) {
        ("progressive", _) => 0,
        ("hls", m) if m.starts_with("audio/mp4") => 1,
        ("hls", _) => 3,
        _ => 4,
    };
    (class, 1_000 - kbps.min(999))
}

/// The transcoding to play, or `None` when the track has none.
pub fn pick_transcoding(media: &Value) -> Option<&Value> {
    media["transcodings"]
        .as_array()?
        .iter()
        .filter(|t| t["url"].as_str().is_some() && !t["snipped"].as_bool().unwrap_or(false))
        .min_by_key(|t| transcoding_rank(t))
}

/// Build a track from an API track object.
pub fn parse_track(value: &Value) -> Option<Track> {
    let id = value["id"].as_u64()?;
    let duration = value["full_duration"]
        .as_u64()
        .or_else(|| value["duration"].as_u64())
        .unwrap_or(0);
    Some(Track {
        id: id.to_string(),
        provider: ProviderKind::Soundcloud,
        title: value["title"].as_str().unwrap_or("").trim().to_string(),
        artist: value["user"]["username"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_string(),
        album: None,
        duration_ms: duration,
        url: value["permalink_url"].as_str().unwrap_or("").to_string(),
        artwork_url: value["artwork_url"]
            .as_str()
            .map(|a| a.replace("-large.", "-t500x500.")),
        live: false,
        content_type: None,
    })
}

/// Whether an API track object can be played in full.
pub fn is_playable(value: &Value) -> bool {
    value["streamable"].as_bool().unwrap_or(false)
        && value["policy"].as_str().is_none_or(|p| p == "ALLOW")
}

impl SoundcloudProvider {
    pub fn new(client: Arc<MediaHttpClient>, settings: &ProviderSettings) -> Self {
        Self {
            client,
            configured_client_id: settings.soundcloud_client_id.trim().to_string(),
            discovered: tokio::sync::RwLock::new(None),
        }
    }

    async fn discover_client_id(&self) -> Result<String> {
        let home = Url::parse(HOME).expect("constant URL");
        let page = self.client.bytes(&home, &[]).await?;
        let scripts = script_links(&String::from_utf8_lossy(&page));
        if scripts.is_empty() {
            return Err(Error::Provider {
                provider: "soundcloud".into(),
                message: "the SoundCloud page did not list its web player scripts".into(),
            });
        }
        for script in &scripts {
            let body = match self.client.bytes(script, &[]).await {
                Ok(body) => body,
                Err(error) => {
                    tracing::debug!(target: "cadence::providers", "cannot read {}: {error}", redact(script.as_str()));
                    continue;
                }
            };
            if let Some(id) = extract_client_id(&String::from_utf8_lossy(&body)) {
                return Ok(id);
            }
        }
        Err(Error::Provider {
            provider: "soundcloud".into(),
            message: "the SoundCloud web player did not reveal its API client id".into(),
        })
    }

    async fn client_id(&self) -> Result<String> {
        if !self.configured_client_id.is_empty() {
            return Ok(self.configured_client_id.clone());
        }
        if let Some((id, at)) = self.discovered.read().await.as_ref() {
            if at.elapsed() < CLIENT_ID_LIFETIME {
                return Ok(id.clone());
            }
        }
        let id = self.discover_client_id().await?;
        *self.discovered.write().await = Some((id.clone(), Instant::now()));
        Ok(id)
    }

    /// Call the API and parse its JSON answer. A rejected client id is replaced once.
    async fn api(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        let mut refreshed = false;
        loop {
            let client_id = self.client_id().await?;
            let url = with_query(API, path, query, &client_id)?;
            let response = self.client.get(&url).await?;
            let status = response.status();
            if matches!(status.as_u16(), 401 | 403) && !refreshed {
                tracing::debug!(target: "cadence::providers", "SoundCloud rejected the client id, reading a new one");
                *self.discovered.write().await = None;
                refreshed = true;
                continue;
            }
            if !status.is_success() {
                return Err(Error::Provider {
                    provider: "soundcloud".into(),
                    message: format!("{} responded {status}", redact(url.as_ref())),
                });
            }
            let body = response.bytes().await.map_err(|e| {
                Error::Network(format!("the SoundCloud API answer could not be read: {e}"))
            })?;
            return serde_json::from_slice(&body).map_err(|e| Error::Provider {
                provider: "soundcloud".into(),
                message: format!("the SoundCloud API sent something that is not JSON: {e}"),
            });
        }
    }

    /// A track by its numeric id.
    pub async fn track(&self, id: &str) -> Result<Track> {
        let value = self.api(&format!("/tracks/{id}"), &[]).await?;
        parse_track(&value).ok_or_else(|| Error::Provider {
            provider: "soundcloud".into(),
            message: format!("track {id} was not found"),
        })
    }

    /// Location of a transcoding: the signed playlist (HLS) or file (progressive) URL.
    async fn transcoding_location(&self, transcoding: &Value, client_id: &str) -> Result<Url> {
        let base = transcoding["url"].as_str().ok_or_else(|| Error::Provider {
            provider: "soundcloud".into(),
            message: "the track has no stream address".into(),
        })?;
        let mut request = Url::parse(base).map_err(|e| Error::Provider {
            provider: "soundcloud".into(),
            message: format!("bad stream address: {e}"),
        })?;
        request
            .query_pairs_mut()
            .append_pair("client_id", client_id);
        let response = self.client.get(&request).await?;
        let status = response.status();
        if !status.is_success() {
            return Err(Error::Provider {
                provider: "soundcloud".into(),
                message: format!("the stream address request responded {status}"),
            });
        }
        let body = response.bytes().await.map_err(|e| {
            Error::Network(format!("the stream address answer could not be read: {e}"))
        })?;
        let value: Value = serde_json::from_slice(&body).map_err(|e| Error::Provider {
            provider: "soundcloud".into(),
            message: format!("the stream address answer is not JSON: {e}"),
        })?;
        Url::parse(value["url"].as_str().ok_or_else(|| Error::Provider {
            provider: "soundcloud".into(),
            message: "the track has no stream".into(),
        })?)
        .map_err(|e| Error::Provider {
            provider: "soundcloud".into(),
            message: format!("bad stream URL: {e}"),
        })
    }

    /// Load a playlist and decide how it is delivered.
    async fn hls_delivery(&self, playlist_url: &Url) -> Result<Delivery> {
        let mut current = playlist_url.clone();
        loop {
            let text = self.client.bytes(&current, &[]).await?;
            let playlist = cadence_net::parse_m3u8(&String::from_utf8_lossy(&text), &current)?;
            if playlist.is_master {
                // A master playlist names variants; follow the best one and read that instead.
                let variant =
                    cadence_net::select_variant(&playlist).ok_or_else(|| Error::Provider {
                        provider: "soundcloud".into(),
                        message: "the HLS master playlist has no streams".into(),
                    })?;
                current = variant.uri.clone();
                continue;
            }
            return match (playlist.init_uri.clone(), playlist.end_list) {
                (Some(init), true) if !playlist.segments.is_empty() => {
                    let mut urls = Vec::with_capacity(playlist.segments.len() + 1);
                    urls.push(init);
                    urls.extend(playlist.segments.into_iter().map(|s| s.uri));
                    Ok(Delivery::Segments(urls))
                }
                _ => Ok(Delivery::Hls),
            };
        }
    }
}

#[async_trait]
impl MusicProvider for SoundcloudProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Soundcloud
    }

    fn matches_url(&self, url: &Url) -> bool {
        matches!(crate::detect(url), Some(ProviderKind::Soundcloud))
    }

    async fn resolve_url(&self, url: &Url) -> Result<Vec<Track>> {
        let value = self.api("/resolve", &[("url", url.as_str())]).await?;
        match value["kind"].as_str() {
            Some("track") => {
                let track = parse_track(&value).ok_or_else(|| Error::Provider {
                    provider: "soundcloud".into(),
                    message: "SoundCloud sent an incomplete track".into(),
                })?;
                if !is_playable(&value) {
                    return Err(Error::Provider {
                        provider: "soundcloud".into(),
                        message: format!("\"{}\" is not available for streaming", track.title),
                    });
                }
                Ok(vec![track])
            }
            Some("playlist" | "system-playlist" | "album") => {
                let tracks = value["tracks"].as_array().ok_or_else(|| Error::Provider {
                    provider: "soundcloud".into(),
                    message: "the playlist holds no tracks".into(),
                })?;
                let mut out = Vec::new();
                for entry in tracks.iter().take(MAX_PLAYLIST_TRACKS) {
                    // Playlist entries may be abbreviated; the full object has the artist.
                    let full = match entry.get("user") {
                        Some(_) => entry.clone(),
                        None => match entry["id"].as_u64() {
                            Some(id) => self
                                .api(&format!("/tracks/{id}"), &[])
                                .await
                                .unwrap_or_else(|_| entry.clone()),
                            None => entry.clone(),
                        },
                    };
                    if let Some(track) = parse_track(&full).filter(|_| is_playable(&full)) {
                        out.push(track);
                    }
                }
                if out.is_empty() {
                    return Err(Error::Provider {
                        provider: "soundcloud".into(),
                        message: "the playlist holds no playable tracks".into(),
                    });
                }
                Ok(out)
            }
            _ => Err(Error::Provider {
                provider: "soundcloud".into(),
                message: "this is not a SoundCloud track or playlist link".into(),
            }),
        }
    }

    async fn search(&self, query: &str, limit: usize) -> Result<Vec<Track>> {
        let value = self
            .api(
                "/search/tracks",
                &[
                    ("q", query),
                    ("limit", &limit.to_string()),
                    ("offset", "0"),
                    ("linked_partitioning", "1"),
                ],
            )
            .await?;
        let collection = value["collection"].as_array().cloned().unwrap_or_default();
        Ok(collection
            .iter()
            .filter(|v| is_playable(v))
            .filter_map(parse_track)
            .take(limit)
            .collect())
    }

    async fn stream(&self, track: &Track) -> Result<StreamSource> {
        let client_id = self.client_id().await?;
        let details = self.api(&format!("/tracks/{}", track.id), &[]).await?;
        let media = &details["media"];
        let transcoding = pick_transcoding(media).ok_or_else(|| Error::Provider {
            provider: "soundcloud".into(),
            message: format!("\"{}\" has no audio stream", track.title),
        })?;
        let preset = transcoding["preset"]
            .as_str()
            .unwrap_or("audio")
            .to_string();
        let location = self.transcoding_location(transcoding, &client_id).await?;
        let (delivery, extension) = if location.path().ends_with(".m3u8") {
            let delivery = self.hls_delivery(&location).await?;
            let extension = if matches!(delivery, Delivery::Segments(_)) {
                "mp4"
            } else {
                "m3u8"
            };
            (delivery, extension)
        } else {
            (Delivery::File, "mp3")
        };
        let cacheable = matches!(delivery, Delivery::File | Delivery::Segments(_));
        Ok(StreamSource {
            url: location,
            headers: vec![],
            extension: extension.into(),
            cache_key: format!("soundcloud:{}:{preset}", track.id),
            cacheable,
            delivery,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_client_id_is_read_from_a_bundle() {
        let script = r#"...,client_id:"7TU25ksePHAUljYcNwlDpH2HcSuW6ILQ",device_id:..."#;
        assert_eq!(
            extract_client_id(script).as_deref(),
            Some("7TU25ksePHAUljYcNwlDpH2HcSuW6ILQ")
        );
        assert_eq!(
            extract_client_id(r#"client_id = 'abcdefghijklmnopqrstuv'"#).as_deref(),
            Some("abcdefghijklmnopqrstuv")
        );
        assert_eq!(extract_client_id("client_id:12345"), None);
        assert_eq!(extract_client_id("&client_id=abcdefghijklmnop"), None);
    }

    #[test]
    fn script_links_are_collected_from_the_page() {
        let page = r#"<script crossorigin src="https://a-v2.sndcdn.com/assets/57-13e95d26.js"></script><script src="https://other.example/x.js"></script>"#;
        let links = script_links(page);
        assert_eq!(
            links,
            vec![Url::parse("https://a-v2.sndcdn.com/assets/57-13e95d26.js").unwrap()]
        );
    }

    #[test]
    fn the_best_transcoding_wins() {
        let media = json!({"transcodings": [
            {"url": "https://api-v2.soundcloud.com/media/x/a/stream/hls", "preset": "abr_sq", "snipped": false, "format": {"protocol": "hls", "mime_type": "audio/mpegurl"}},
            {"url": "https://api-v2.soundcloud.com/media/x/b/stream/hls", "preset": "aac_96k", "snipped": false, "format": {"protocol": "hls", "mime_type": r#"audio/mp4; codecs="mp4a.40.2""#}},
            {"url": "https://api-v2.soundcloud.com/media/x/c/stream/hls", "preset": "aac_160k", "snipped": false, "format": {"protocol": "hls", "mime_type": r#"audio/mp4; codecs="mp4a.40.2""#}}
        ]});
        assert_eq!(pick_transcoding(&media).unwrap()["preset"], "aac_160k");
        let progressive = json!({"transcodings": [
            {"url": "https://api-v2.soundcloud.com/media/x/d/stream/progressive", "preset": "mp3_128", "format": {"protocol": "progressive", "mime_type": "audio/mpeg"}},
            {"url": "https://api-v2.soundcloud.com/media/x/e/stream/hls", "preset": "aac_160k", "format": {"protocol": "hls", "mime_type": "audio/mp4"}}
        ]});
        assert_eq!(pick_transcoding(&progressive).unwrap()["preset"], "mp3_128");
        let snipped = json!({"transcodings": [{"url": "https://x/y", "preset": "aac_160k", "snipped": true, "format": {"protocol": "hls", "mime_type": "audio/mp4"}}]});
        assert!(pick_transcoding(&snipped).is_none());
        assert!(pick_transcoding(&json!({})).is_none());
    }

    #[test]
    fn tracks_follow_the_api_objects() {
        let value = json!({"id": 293, "title": " Flickermood ", "full_duration": 213890, "duration": 213886, "user": {"username": "Forss"}, "permalink_url": "https://soundcloud.com/forss/flickermood", "artwork_url": "https://i1.sndcdn.com/artworks-000000-large.jpg", "streamable": true, "policy": "ALLOW"});
        let track = parse_track(&value).unwrap();
        assert_eq!(track.id, "293");
        assert_eq!(track.title, "Flickermood");
        assert_eq!(track.artist, "Forss");
        assert_eq!(track.duration_ms, 213890);
        assert_eq!(track.provider, ProviderKind::Soundcloud);
        assert_eq!(
            track.artwork_url.as_deref(),
            Some("https://i1.sndcdn.com/artworks-000000-t500x500.jpg")
        );
        assert!(is_playable(&value));
        assert!(!is_playable(&json!({"streamable": false})));
        assert!(!is_playable(&json!({"streamable": true, "policy": "SNIP"})));
        assert!(parse_track(&json!({"kind": "track"})).is_none());
    }

    #[test]
    fn api_addresses_carry_the_client_id() {
        let url = with_query(
            API,
            "/resolve",
            &[("url", "https://soundcloud.com/forss/flickermood")],
            "abc",
        )
        .unwrap();
        assert_eq!(url.as_str(), "https://api-v2.soundcloud.com/resolve?url=https%3A%2F%2Fsoundcloud.com%2Fforss%2Fflickermood&client_id=abc");
    }
}
