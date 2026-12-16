//! Direct links to audio files and to radio streams.
//!
//! A link is opened once with a plain GET (carrying the ICY headers so radio servers announce
//! themselves); the response tells whether it is a file, a live stream or an HLS playlist. The
//! body is dropped, so nothing is downloaded twice: the player's later request goes through the
//! cache, which keeps the file for later plays.

use std::sync::Arc;

use async_trait::async_trait;
use cadence_core::{Error, ProviderKind, Result, Track};
use cadence_net::{parse_icy_headers, MediaHttpClient, ICY_REQUEST_HEADERS};
use sha2::{Digest, Sha256};
use url::Url;

use crate::{Delivery, MusicProvider, StreamSource};

/// File extensions that hold audio the decoder can read (plus playlists that point at it).
const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "m4a", "aac", "ogg", "oga", "opus", "flac", "wav", "webm", "mkv", "mp4", "m4b", "wma",
    "aiff", "aif", "alac", "m3u8", "m3u", "pls",
];

/// What a server said about a link when it was opened.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Probe {
    pub content_type: Option<String>,
    pub content_length: Option<u64>,
    pub icy_name: Option<String>,
    pub icy_genre: Option<String>,
    pub playlist: bool,
}

/// True for a live stream: radio servers announce themselves with ICY headers, playlists are
/// assembled from segments, and an audio response without a length never ends.
impl Probe {
    pub fn is_live(&self) -> bool {
        self.icy_name.is_some()
            || self.playlist
            || (self
                .content_type
                .as_deref()
                .is_some_and(|t| t.starts_with("audio/"))
                && self.content_length.is_none())
    }
}

/// File extension for a MIME type, when it holds audio or a playlist.
pub fn extension_from_mime(mime: &str) -> Option<&'static str> {
    let mime = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    Some(match mime.as_str() {
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/mp4" | "audio/x-m4a" | "audio/m4a" => "m4a",
        "audio/aac" | "audio/aacp" => "aac",
        "audio/ogg" | "application/ogg" => "ogg",
        "audio/opus" => "opus",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/wav" | "audio/x-wav" | "audio/wave" | "audio/vnd.wave" => "wav",
        "video/webm" => "webm",
        "video/mp4" => "mp4",
        "audio/x-ms-wma" => "wma",
        "audio/aiff" | "audio/x-aiff" => "aiff",
        "audio/x-matroska" | "video/x-matroska" => "mkv",
        "application/vnd.apple.mpegurl"
        | "audio/mpegurl"
        | "audio/x-mpegurl"
        | "application/x-mpegurl"
        | "vnd.apple.mpegurl" => "m3u8",
        "application/x-scpls" | "audio/x-scpls" | "application/pls+xml" => "pls",
        _ => return None,
    })
}

fn is_playlist_mime(mime: &str) -> bool {
    matches!(extension_from_mime(mime), Some("m3u8" | "pls"))
}

fn is_web_page(mime: &str) -> bool {
    let mime = mime.split(';').next().unwrap_or("").trim();
    mime.eq_ignore_ascii_case("text/html") || mime.eq_ignore_ascii_case("application/xhtml+xml")
}

/// Extension for a link: from the content type, else from the path when it names a known format.
pub fn extension_for(content_type: Option<&str>, url: &Url) -> &'static str {
    if let Some(extension) = content_type.and_then(extension_from_mime) {
        return extension;
    }
    let from_path = url
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, extension)| extension.to_ascii_lowercase());
    AUDIO_EXTENSIONS
        .iter()
        .find(|known| Some(**known) == from_path.as_deref())
        .copied()
        .unwrap_or("bin")
}

/// Stable id for a link: a digest of its canonical form, so the same file always maps to the
/// same cache entry whatever the query string says.
pub fn link_id(url: &Url) -> String {
    let mut canonical = url.clone();
    canonical.set_fragment(None);
    hex::encode(Sha256::digest(canonical.as_str().as_bytes()))[..32].to_string()
}

/// Title for a link without ICY metadata: the file name without its extension.
pub fn title_from_url(url: &Url) -> String {
    let name = url
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .unwrap_or("");
    let decoded = urlencoding::decode(name)
        .map(|c| c.into_owned())
        .unwrap_or_else(|_| name.to_string());
    let stem = decoded
        .rsplit_once('.')
        .map(|(stem, _)| stem.to_string())
        .unwrap_or(decoded);
    if stem.is_empty() {
        url.host_str().unwrap_or("audio stream").to_string()
    } else {
        stem
    }
}

/// Open the link and read the response headers.
pub async fn probe(client: &MediaHttpClient, url: &Url) -> Result<Probe> {
    let response = client.get_with_headers(url, &ICY_REQUEST_HEADERS).await?;
    let status = response.status();
    if !status.is_success() {
        return Err(Error::Provider {
            provider: "direct".into(),
            message: format!("{} responded {status}", cadence_net::redact(url.as_str())),
        });
    }
    let icy = parse_icy_headers(&response);
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_string());
    let content_length = response.content_length();
    drop(response);

    let extension = extension_for(content_type.as_deref(), url);
    let playlist = content_type.as_deref().is_some_and(is_playlist_mime)
        || matches!(extension, "m3u8" | "m3u" | "pls");
    Ok(Probe {
        content_type,
        content_length,
        icy_name: icy.name,
        icy_genre: icy.genre,
        playlist,
    })
}

/// Build the track for a probed link. `live` decides whether it is filed as radio.
pub fn track_from_probe(url: &Url, probe: &Probe, live: bool) -> Track {
    let provider = if live {
        ProviderKind::Radio
    } else {
        ProviderKind::Direct
    };
    let title = probe
        .icy_name
        .clone()
        .unwrap_or_else(|| title_from_url(url));
    let artist = if live {
        probe.icy_genre.clone().unwrap_or_default()
    } else {
        String::new()
    };
    Track {
        id: link_id(url),
        provider,
        title,
        artist,
        album: None,
        duration_ms: 0,
        url: url.to_string(),
        artwork_url: None,
        live,
        content_type: probe.content_type.clone(),
    }
}

/// How a direct track is delivered, decided from its URL alone (no request).
pub fn delivery_for(track: &Track) -> Delivery {
    match extension_for(
        None,
        &Url::parse(&track.url).unwrap_or_else(|_| Url::parse("http://invalid/").unwrap()),
    ) {
        "m3u8" | "m3u" | "pls" => Delivery::Hls,
        _ if track.live => Delivery::Stream,
        _ => Delivery::File,
    }
}

/// The stream description for a direct or radio track: the link itself.
pub fn stream_source(track: &Track) -> StreamSource {
    let url = Url::parse(&track.url).unwrap_or_else(|_| Url::parse("http://invalid/").unwrap());
    let extension = extension_for(track.content_type.as_deref(), &url).to_string();
    let delivery = delivery_for(track);
    StreamSource {
        url,
        headers: vec![],
        extension,
        cache_key: track.key(),
        cacheable: delivery == Delivery::File,
        delivery,
    }
}

/// Files hosted anywhere: `https://example.com/album/01.mp3`, an Icecast server, an HLS radio.
pub struct DirectProvider {
    client: Arc<MediaHttpClient>,
}

impl DirectProvider {
    pub fn new(client: Arc<MediaHttpClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl MusicProvider for DirectProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Direct
    }

    fn matches_url(&self, url: &Url) -> bool {
        matches!(url.scheme(), "http" | "https")
    }

    async fn resolve_url(&self, url: &Url) -> Result<Vec<Track>> {
        let probe = probe(&self.client, url).await?;
        if probe.content_type.as_deref().is_some_and(is_web_page) {
            return Err(Error::Provider {
                provider: "direct".into(),
                message: format!(
                    "{} is a web page, not an audio file; use the link of the audio file itself",
                    cadence_net::redact(url.as_str())
                ),
            });
        }
        let live = probe.is_live();
        Ok(vec![track_from_probe(url, &probe, live)])
    }

    /// Direct links are addresses, not names; there is nothing to search.
    async fn search(&self, _query: &str, _limit: usize) -> Result<Vec<Track>> {
        Ok(vec![])
    }

    async fn stream(&self, track: &Track) -> Result<StreamSource> {
        Ok(stream_source(track))
    }
}

/// Radio streams: endless, never cached, delivered as a plain stream or an HLS playlist.
pub struct RadioProvider {
    client: Arc<MediaHttpClient>,
}

impl RadioProvider {
    pub fn new(client: Arc<MediaHttpClient>) -> Self {
        Self { client }
    }

    /// A saved station as a playable track.
    pub fn station_track(station: &cadence_core::RadioStation) -> Track {
        Track {
            id: station.id.clone(),
            provider: ProviderKind::Radio,
            title: station.name.clone(),
            artist: station.genre.clone(),
            album: None,
            duration_ms: 0,
            url: station.url.clone(),
            artwork_url: None,
            live: true,
            content_type: None,
        }
    }
}

#[async_trait]
impl MusicProvider for RadioProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Radio
    }

    /// Radio links are the same as direct ones; the registry picks the direct provider and the
    /// probe tells whether the link is a live stream.
    fn matches_url(&self, _url: &Url) -> bool {
        false
    }

    /// Treat a link as a radio station whatever it announces (stations added by URL).
    async fn resolve_url(&self, url: &Url) -> Result<Vec<Track>> {
        let probe = probe(&self.client, url).await?;
        if probe.content_type.as_deref().is_some_and(is_web_page) {
            return Err(Error::Provider {
                provider: "radio".into(),
                message: format!(
                    "{} is a web page, not a radio stream",
                    cadence_net::redact(url.as_str())
                ),
            });
        }
        Ok(vec![track_from_probe(url, &probe, true)])
    }

    async fn search(&self, _query: &str, _limit: usize) -> Result<Vec<Track>> {
        Ok(vec![])
    }

    async fn stream(&self, track: &Track) -> Result<StreamSource> {
        Ok(stream_source(track))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_types_map_to_extensions() {
        assert_eq!(extension_from_mime("audio/mpeg"), Some("mp3"));
        assert_eq!(
            extension_from_mime("audio/mp4; codecs=\"mp4a.40.2\""),
            Some("m4a")
        );
        assert_eq!(extension_from_mime("video/webm"), Some("webm"));
        assert_eq!(
            extension_from_mime("application/vnd.apple.mpegurl"),
            Some("m3u8")
        );
        assert_eq!(extension_from_mime("text/html"), None);
    }

    #[test]
    fn the_extension_falls_back_to_the_path() {
        let url = Url::parse("https://example.com/Album/01%20Song.FLAC?token=x").unwrap();
        assert_eq!(extension_for(None, &url), "flac");
        assert_eq!(extension_for(Some("audio/ogg"), &url), "ogg");
        assert_eq!(
            extension_for(None, &Url::parse("https://example.com/stream").unwrap()),
            "bin"
        );
    }

    #[test]
    fn live_detection() {
        let mut probe = Probe::default();
        assert!(!probe.is_live());
        probe.content_type = Some("audio/mpeg".into());
        probe.content_length = Some(1_000);
        assert!(!probe.is_live());
        probe.content_length = None;
        assert!(probe.is_live());
        probe.content_length = Some(1_000);
        probe.icy_name = Some("Radio".into());
        assert!(probe.is_live());
        probe.icy_name = None;
        probe.playlist = true;
        assert!(probe.is_live());
    }

    #[test]
    fn titles_and_ids_follow_the_link() {
        let url = Url::parse("https://example.com/Artist%20-%20Song.mp3?x=1#t=2").unwrap();
        assert_eq!(title_from_url(&url), "Artist - Song");
        let a = link_id(&url);
        let b = link_id(&Url::parse("https://example.com/Artist%20-%20Song.mp3?x=2").unwrap());
        assert_eq!(a.len(), 32);
        assert_ne!(a, b, "a different file is a different entry");
        let live = Url::parse("https://example.com/listen").unwrap();
        assert_eq!(title_from_url(&live), "listen");
        assert_eq!(
            title_from_url(&Url::parse("https://radio.example/").unwrap()),
            "radio.example"
        );
    }

    #[test]
    fn delivery_follows_the_track() {
        let file = track_from_probe(
            &Url::parse("https://example.com/a.mp3").unwrap(),
            &Probe {
                content_type: Some("audio/mpeg".into()),
                content_length: Some(10),
                ..Probe::default()
            },
            false,
        );
        assert_eq!(file.provider, ProviderKind::Direct);
        assert_eq!(delivery_for(&file), Delivery::File);
        assert!(stream_source(&file).cacheable);
        let hls = track_from_probe(
            &Url::parse("https://example.com/a.m3u8").unwrap(),
            &Probe {
                playlist: true,
                ..Probe::default()
            },
            true,
        );
        assert_eq!(hls.provider, ProviderKind::Radio);
        assert_eq!(delivery_for(&hls), Delivery::Hls);
        assert!(!stream_source(&hls).cacheable);
        let ice = track_from_probe(
            &Url::parse("https://example.com/stream").unwrap(),
            &Probe {
                icy_name: Some("Radio".into()),
                ..Probe::default()
            },
            true,
        );
        assert_eq!(ice.title, "Radio");
        assert_eq!(delivery_for(&ice), Delivery::Stream);
    }
}
