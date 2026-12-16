//! HTTP Live Streaming: playlist parsing and a live-capable segment stream.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use cadence_core::{Error, Result};
use futures::Stream;
use tokio::sync::{mpsc, watch};
use tokio_stream::wrappers::ReceiverStream;
use url::Url;

use crate::proxy::MediaHttpClient;

/// Fields collected from one `#EXT-X-STREAM-INF` line before its URI line is read.
type PendingVariant = (
    u64,
    Option<String>,
    Option<String>,
    Option<(u32, u32)>,
    bool,
);

#[derive(Debug, Clone, PartialEq)]
pub struct HlsSegment {
    pub uri: Url,
    pub duration_secs: f64,
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VariantStream {
    pub uri: Url,
    pub bandwidth: u64,
    pub codecs: Option<String>,
    pub audio_group: Option<String>,
    pub resolution: Option<(u32, u32)>,
    pub audio_only: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct HlsPlaylist {
    pub is_master: bool,
    pub variant_streams: Vec<VariantStream>,
    pub segments: Vec<HlsSegment>,
    /// Init segment (`#EXT-X-MAP`) needed before the first fMP4 segment.
    pub init_uri: Option<Url>,
    pub media_sequence: u64,
    pub target_duration: f64,
    pub end_list: bool,
}

/// Parse `#EXT-X-...:KEY=VALUE,KEY="quoted"` attribute lists.
pub fn parse_attributes(text: &str) -> HashMap<String, String> {
    let mut attributes = HashMap::new();
    let mut key = String::new();
    let mut value = String::new();
    let mut quoted = false;
    let mut in_value = false;
    for ch in text.chars() {
        match ch {
            '"' => quoted = !quoted,
            '=' if !quoted && !in_value => in_value = true,
            ',' if !quoted => {
                attributes.insert(key.trim().to_string(), value.trim().to_string());
                key.clear();
                value.clear();
                in_value = false;
            }
            _ => {
                if in_value {
                    value.push(ch);
                } else {
                    key.push(ch);
                }
            }
        }
    }
    if !key.trim().is_empty() {
        attributes.insert(key.trim().to_string(), value.trim().to_string());
    }
    attributes
}

fn join(base: &Url, uri: &str) -> Result<Url> {
    base.join(uri.trim()).map_err(|e| Error::Provider {
        provider: "hls".into(),
        message: format!("invalid segment URI `{uri}`: {e}"),
    })
}

fn parse_number(text: &str) -> Option<f64> {
    text.trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
}

/// Parse a master or media playlist. Relative URIs are resolved against `base`.
pub fn parse_m3u8(text: &str, base: &Url) -> Result<HlsPlaylist> {
    let mut playlist = HlsPlaylist::default();
    if !text.trim_start_matches('\u{feff}').starts_with("#EXTM3U") {
        return Err(Error::Provider {
            provider: "hls".into(),
            message: "not an M3U8 playlist".into(),
        });
    }
    let mut pending_variant: Option<PendingVariant> = None;
    let mut pending_duration: Option<(f64, Option<String>)> = None;
    let mut audio_groups_with_uri: Vec<String> = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let attrs = parse_attributes(rest);
            let bandwidth = attrs
                .get("BANDWIDTH")
                .and_then(|b| b.parse::<u64>().ok())
                .unwrap_or(0);
            let codecs = attrs.get("CODECS").cloned();
            let audio_group = attrs.get("AUDIO").cloned();
            let resolution = attrs
                .get("RESOLUTION")
                .and_then(|r| r.split_once('x'))
                .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
            let audio_only = codecs
                .as_deref()
                .map(|c| {
                    !c.split('.').any(|part| {
                        part.starts_with("avc")
                            || part.starts_with("hev")
                            || part.starts_with("vp")
                            || part.starts_with("av01")
                    })
                })
                .unwrap_or(false);
            pending_variant = Some((bandwidth, codecs, audio_group, resolution, audio_only));
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA:") {
            let attrs = parse_attributes(rest);
            if attrs.get("TYPE").map(String::as_str) == Some("AUDIO") {
                if let Some(uri) = attrs.get("URI") {
                    audio_groups_with_uri.push(attrs.get("GROUP-ID").cloned().unwrap_or_default());
                    playlist.variant_streams.push(VariantStream {
                        uri: join(base, uri)?,
                        bandwidth: u64::MAX,
                        codecs: attrs.get("CODECS").cloned(),
                        audio_group: attrs.get("GROUP-ID").cloned(),
                        resolution: None,
                        audio_only: true,
                    });
                }
            }
        } else if let Some(uri) = line
            .strip_prefix("#EXT-X-MAP:")
            .and_then(|rest| parse_attributes(rest).get("URI").cloned())
        {
            playlist.init_uri = Some(join(base, &uri)?);
        } else if let Some(rest) = line.strip_prefix("#EXTINF:") {
            let (duration, title) = rest
                .split_once(',')
                .map(|(d, t)| {
                    (
                        d.to_string(),
                        Some(t.trim().to_string()).filter(|t| !t.is_empty()),
                    )
                })
                .unwrap_or((rest.to_string(), None));
            pending_duration = parse_number(&duration).map(|d| (d, title));
        } else if let Some(rest) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            playlist.target_duration = parse_number(rest).unwrap_or(10.0);
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            playlist.media_sequence = rest.trim().parse().unwrap_or(0);
        } else if line == "#EXT-X-ENDLIST" {
            playlist.end_list = true;
        } else if line == "#EXTM3U"
            || line.starts_with("#EXT-X-PLAYLIST-TYPE")
            || line.starts_with("#EXT-X-VERSION")
            || line.starts_with("#EXT-X-INDEPENDENT-SEGMENTS")
            || line.starts_with("#EXT-X-MEDIA-SEQUENCE")
        {
            // informational tags
        } else if line.starts_with('#') {
            // other tags (EXT-X-KEY, EXT-X-PROGRAM-DATE-TIME, comments) are ignored
        } else if let Some((bandwidth, codecs, audio_group, resolution, audio_only)) =
            pending_variant.take()
        {
            playlist.variant_streams.push(VariantStream {
                uri: join(base, line)?,
                bandwidth,
                codecs,
                audio_group,
                resolution,
                audio_only,
            });
            playlist.is_master = true;
        } else if let Some((duration, title)) = pending_duration.take() {
            playlist.segments.push(HlsSegment {
                uri: join(base, line)?,
                duration_secs: duration,
                title,
            });
        } else {
            return Err(Error::Provider {
                provider: "hls".into(),
                message: format!("unexpected playlist line `{line}`"),
            });
        }
    }
    if playlist.is_master {
        // Variants that reference a separate audio group carry no audio themselves.
        for variant in playlist
            .variant_streams
            .iter_mut()
            .filter(|v| v.bandwidth != u64::MAX)
        {
            if variant
                .audio_group
                .as_deref()
                .map(|g| audio_groups_with_uri.iter().any(|h| h == g))
                .unwrap_or(false)
            {
                variant.audio_only = false;
            }
        }
    }
    Ok(playlist)
}

/// Pick the variant to play: a dedicated audio rendition when the master offers one, otherwise
/// the audio-only variant with the highest bandwidth, otherwise the highest-bandwidth stream.
pub fn select_variant(playlist: &HlsPlaylist) -> Option<&VariantStream> {
    fn best<'a>(candidates: impl Iterator<Item = &'a VariantStream>) -> Option<&'a VariantStream> {
        candidates.max_by_key(|v| v.bandwidth)
    }
    best(
        playlist
            .variant_streams
            .iter()
            .filter(|v| v.audio_only && v.bandwidth == u64::MAX),
    )
    .or_else(|| best(playlist.variant_streams.iter().filter(|v| v.audio_only)))
    .or_else(|| best(playlist.variant_streams.iter()))
}

/// Load `url`; when it is a master playlist, follow the best variant. Returns the media playlist
/// URL and the init segment (if any).
pub async fn resolve(
    client: &MediaHttpClient,
    url: &Url,
    headers: &[(&str, &str)],
) -> Result<(Url, Option<Url>)> {
    let playlist = load_playlist(client, url, headers).await?;
    if playlist.is_master {
        let variant = select_variant(&playlist).ok_or_else(|| Error::Provider {
            provider: "hls".into(),
            message: "master playlist has no streams".into(),
        })?;
        let media = load_playlist(client, &variant.uri, headers).await?;
        return Ok((variant.uri.clone(), media.init_uri.or(playlist.init_uri)));
    }
    Ok((url.clone(), playlist.init_uri))
}

async fn load_playlist(
    client: &MediaHttpClient,
    url: &Url,
    headers: &[(&str, &str)],
) -> Result<HlsPlaylist> {
    let body = client.bytes(url, headers).await?;
    let text = String::from_utf8_lossy(&body);
    parse_m3u8(&text, url)
}

/// Stream the segments of an HLS media playlist in order, following live playlists until they
/// end. Titles from `#EXTINF` are published on the returned watch channel.
pub fn stream(
    client: MediaHttpClient,
    media_url: Url,
    init_uri: Option<Url>,
    headers: Vec<(String, String)>,
) -> (
    impl Stream<Item = Result<Bytes>> + Send + 'static,
    watch::Receiver<Option<String>>,
) {
    let (tx, rx) = mpsc::channel(4);
    let (title_tx, title_rx) = watch::channel(None::<String>);
    let client = Arc::new(client);
    tokio::spawn(async move {
        if let Err(error) = run(client, media_url, init_uri, headers, tx.clone(), title_tx).await {
            let _ = tx.send(Err(error)).await;
        }
    });
    (ReceiverStream::new(rx), title_rx)
}

async fn run(
    client: Arc<MediaHttpClient>,
    media_url: Url,
    init_uri: Option<Url>,
    headers: Vec<(String, String)>,
    tx: mpsc::Sender<Result<Bytes>>,
    title_tx: watch::Sender<Option<String>>,
) -> Result<()> {
    let header_refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    if let Some(init) = &init_uri {
        send_resource(&client, init, &header_refs, &tx).await?;
    }
    let mut next_sequence: Option<u64> = None;
    let mut consecutive_errors = 0u32;
    loop {
        let playlist = match load_playlist(&client, &media_url, &header_refs).await {
            Ok(playlist) => {
                consecutive_errors = 0;
                playlist
            }
            Err(error) => {
                consecutive_errors += 1;
                if consecutive_errors >= 3 {
                    return Err(error);
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        let first_sequence = match next_sequence {
            Some(sequence) => sequence,
            None => {
                // Start live streams a few segments behind the edge so the segments exist.
                let skip = if playlist.end_list {
                    0
                } else {
                    playlist.segments.len().saturating_sub(3) as u64
                };
                playlist.media_sequence + skip
            }
        };
        for (index, segment) in playlist.segments.iter().enumerate() {
            let sequence = playlist.media_sequence + index as u64;
            if sequence < first_sequence {
                continue;
            }
            if let Some(title) = &segment.title {
                let _ = title_tx.send(Some(title.clone()));
            }
            send_resource(&client, &segment.uri, &header_refs, &tx).await?;
            next_sequence = Some(sequence + 1);
        }
        if playlist.end_list {
            return Ok(());
        }
        let reload = Duration::from_secs_f64((playlist.target_duration / 2.0).clamp(1.0, 10.0));
        tokio::time::sleep(reload).await;
    }
}

async fn send_resource(
    client: &MediaHttpClient,
    url: &Url,
    headers: &[(&str, &str)],
    tx: &mpsc::Sender<Result<Bytes>>,
) -> Result<()> {
    let mut response = client.get_with_headers(url, headers).await?;
    let mut buffer = BytesMut::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        let chunk = chunk;
        buffer.extend_from_slice(&chunk);
        if buffer.len() >= 64 * 1024 && tx.send(Ok(buffer.split().freeze())).await.is_err() {
            return Err(Error::Audio("stream closed".into()));
        }
    }
    if !buffer.is_empty() && tx.send(Ok(buffer.freeze())).await.is_err() {
        return Err(Error::Audio("stream closed".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Url {
        Url::parse("https://cdn.example.com/live/master.m3u8").unwrap()
    }

    #[test]
    fn parses_media_playlist() {
        let text = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:10\n#EXT-X-MEDIA-SEQUENCE:42\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:9.5,First Song\nseg1.m4s\n#EXTINF:10,\nseg2.m4s\n#EXT-X-ENDLIST\n";
        let playlist = parse_m3u8(text, &base()).unwrap();
        assert!(!playlist.is_master);
        assert_eq!(playlist.media_sequence, 42);
        assert_eq!(playlist.target_duration, 10.0);
        assert_eq!(
            playlist.init_uri.as_ref().unwrap().as_str(),
            "https://cdn.example.com/live/init.mp4"
        );
        assert_eq!(playlist.segments.len(), 2);
        assert_eq!(
            playlist.segments[0].uri.as_str(),
            "https://cdn.example.com/live/seg1.m4s"
        );
        assert_eq!(playlist.segments[0].title.as_deref(), Some("First Song"));
        assert!(playlist.end_list);
        assert!(parse_m3u8("not a playlist", &base()).is_err());
    }

    #[test]
    fn parses_master_and_picks_audio() {
        let text = "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"English\",URI=\"audio/playlist.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1280x720,CODECS=\"avc1.640028,mp4a.40.2\",AUDIO=\"aud\"\nvideo/720.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=800000,CODECS=\"mp4a.40.2\"\naudio_only.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=400000,CODECS=\"mp4a.40.2\"\naudio_low.m3u8\n";
        let playlist = parse_m3u8(text, &base()).unwrap();
        assert!(playlist.is_master);
        assert_eq!(playlist.variant_streams.len(), 4);
        assert_eq!(
            select_variant(&playlist).unwrap().uri.as_str(),
            "https://cdn.example.com/live/audio/playlist.m3u8"
        );

        let mut without_rendition = playlist.clone();
        without_rendition.variant_streams.remove(0);
        assert_eq!(
            select_variant(&without_rendition).unwrap().uri.as_str(),
            "https://cdn.example.com/live/audio_only.m3u8"
        );
    }

    #[test]
    fn attribute_quotes() {
        let attrs =
            parse_attributes("BANDWIDTH=128000,CODECS=\"mp4a.40.2,foo=bar\",URI=\"a,b.m3u8\"");
        assert_eq!(attrs.get("BANDWIDTH").unwrap(), "128000");
        assert_eq!(attrs.get("CODECS").unwrap(), "mp4a.40.2,foo=bar");
        assert_eq!(attrs.get("URI").unwrap(), "a,b.m3u8");
    }
}
