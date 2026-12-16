//! Spotify links are metadata: Spotify does not let third-party players stream its catalogue.
//!
//! The public embed page of a track, an album or a playlist lists titles, artists and lengths
//! without an API key. Each entry is then looked up on the enabled providers with the
//! confidence matcher, so a Spotify link plays the same recording from YouTube or SoundCloud,
//! and a Spotify playlist becomes a queue of matched tracks. Entries that cannot be matched
//! with sufficient confidence are skipped and reported, never replaced by something similar.

use cadence_core::{Error, Result, Track};
use cadence_net::MediaHttpClient;
use serde_json::Value;
use url::Url;

use crate::{matcher, ProviderRegistry};

/// The embed page lists the first tracks only; a longer playlist is cut here.
pub const MAX_PLAYLIST_TRACKS: usize = 50;

const EMBED: &str = "https://open.spotify.com/embed";

/// One entry of a Spotify page.
#[derive(Debug, Clone, PartialEq)]
pub struct SpotifyTrack {
    pub id: String,
    pub title: String,
    pub artists: Vec<String>,
    pub duration_ms: u64,
}

impl SpotifyTrack {
    fn artist_line(&self) -> String {
        self.artists.join(", ")
    }
}

/// A Spotify page: one track, or the tracks of an album or playlist.
#[derive(Debug, Clone, PartialEq)]
pub struct SpotifyPage {
    pub kind: String,
    pub title: String,
    pub artwork_url: Option<String>,
    pub tracks: Vec<SpotifyTrack>,
}

/// Kind and id of a Spotify link (`open.spotify.com/track/<id>`, also with a locale prefix
/// such as `/intl-de/` and any query string).
pub fn parse_link(url: &Url) -> Option<(&'static str, String)> {
    if !crate::is_spotify(url) {
        return None;
    }
    let parts: Vec<&str> = url
        .path_segments()?
        .filter(|part| !part.is_empty())
        .collect();
    let kind_at = parts
        .iter()
        .position(|part| matches!(*part, "track" | "album" | "playlist"))?;
    let kind = match parts[kind_at] {
        "track" => "track",
        "album" => "album",
        _ => "playlist",
    };
    let id = parts
        .get(kind_at + 1)
        .filter(|id| id.chars().all(|c| c.is_ascii_alphanumeric()))?;
    Some((kind, (*id).to_string()))
}

fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(|s| s.replace('\u{a0}', " ").trim().to_string())
        .filter(|s| !s.is_empty())
}

fn track_from_list_entry(entry: &Value) -> Option<SpotifyTrack> {
    let uri = entry["uri"].as_str()?;
    let id = uri.strip_prefix("spotify:track:")?;
    let title = text(&entry["title"])?;
    let artists = entry["artists"]
        .as_array()
        .map(|artists| artists.iter().filter_map(|a| text(&a["name"])).collect())
        .unwrap_or_else(|| {
            text(&entry["subtitle"])
                .map(|s| s.split(',').map(str::trim).map(str::to_string).collect())
                .unwrap_or_default()
        });
    Some(SpotifyTrack {
        id: id.to_string(),
        title,
        artists,
        duration_ms: entry["duration"].as_u64().unwrap_or(0),
    })
}

/// Read the track list out of an embed page.
pub fn parse_embed_page(html: &str) -> Option<SpotifyPage> {
    let start = html.find(r#"<script id="__NEXT_DATA__" type="application/json">"#)?
        + r#"<script id="__NEXT_DATA__" type="application/json">"#.len();
    let end = html[start..].find("</script>")? + start;
    let data: Value = serde_json::from_str(&html[start..end]).ok()?;
    let entity = &data["props"]["pageProps"]["state"]["data"]["entity"];
    let kind = entity["type"].as_str()?.to_string();
    let title = text(&entity["title"]).or_else(|| text(&entity["name"]))?;
    let artwork_url = entity["coverArt"]["sources"]
        .as_array()
        .and_then(|sources| sources.last())
        .and_then(|source| source["url"].as_str())
        .map(str::to_string);
    let tracks = if kind == "track" {
        vec![SpotifyTrack {
            id: entity["id"].as_str().unwrap_or("").to_string(),
            title: title.clone(),
            artists: entity["artists"]
                .as_array()
                .map(|artists| artists.iter().filter_map(|a| text(&a["name"])).collect())
                .unwrap_or_default(),
            duration_ms: entity["duration"].as_u64().unwrap_or(0),
        }]
    } else {
        entity["trackList"]
            .as_array()?
            .iter()
            .filter_map(track_from_list_entry)
            .collect()
    };
    Some(SpotifyPage {
        kind,
        title,
        artwork_url,
        tracks,
    })
}

/// Load the embed page of a track, an album or a playlist.
pub async fn load(client: &MediaHttpClient, kind: &str, id: &str) -> Result<SpotifyPage> {
    let url = Url::parse(&format!("{EMBED}/{kind}/{id}")).expect("constant address");
    let body = client
        .bytes(&url, &[("Accept-Language", "en-US,en;q=0.9")])
        .await?;
    let html = String::from_utf8_lossy(&body).into_owned();
    parse_embed_page(&html).ok_or_else(|| Error::Provider {
        provider: "spotify".into(),
        message: format!("the Spotify page of this {kind} did not list its tracks (unknown id, or a changed page layout)"),
    })
}

/// The playable tracks for a Spotify link, found on the enabled providers.
pub async fn resolve(registry: &ProviderRegistry, url: &Url) -> Result<Vec<Track>> {
    let (kind, id) = parse_link(url).ok_or_else(|| Error::Provider {
        provider: "spotify".into(),
        message: "this is not a Spotify track, album or playlist link".into(),
    })?;
    let page = load(registry.client(), kind, &id).await?;
    let entries: Vec<SpotifyTrack> = page
        .tracks
        .into_iter()
        .take(if kind == "track" {
            1
        } else {
            MAX_PLAYLIST_TRACKS
        })
        .collect();
    if entries.is_empty() {
        return Err(Error::Provider {
            provider: "spotify".into(),
            message: format!(
                "the Spotify {kind} \"{title}\" lists no tracks",
                title = page.title
            ),
        });
    }
    let mut tracks = Vec::new();
    let mut unmatched = 0;
    for entry in &entries {
        let facts = matcher::TrackFacts {
            title: &entry.title,
            artist: &entry.artist_line(),
            duration_ms: entry.duration_ms,
        };
        match registry.match_reference(&facts).await {
            Ok(Some((track, _))) => tracks.push(track),
            Ok(None) => {
                unmatched += 1;
                tracing::info!(target: "cadence::providers", "no match for \"{}\" by {} on the enabled providers", entry.title, entry.artist_line());
            }
            Err(error) => return Err(error),
        }
    }
    if tracks.is_empty() {
        let entry = &entries[0];
        return Err(Error::Provider {
            provider: "spotify".into(),
            message: format!(
                "\"{}\" by {} was not found on any enabled provider",
                entry.title,
                entry.artist_line()
            ),
        });
    }
    if unmatched > 0 {
        tracing::warn!(target: "cadence::providers", "{unmatched} of {} Spotify tracks had no match and were skipped", entries.len());
    }
    Ok(tracks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_name_a_kind_and_an_id() {
        assert_eq!(
            parse_link(
                &Url::parse("https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT?si=abc")
                    .unwrap()
            ),
            Some(("track", "4cOdK2wGLETKBW3PvgPWqT".into()))
        );
        assert_eq!(
            parse_link(
                &Url::parse("https://open.spotify.com/intl-de/album/6dVIqQ8qmX5jsv4SwuV0jx")
                    .unwrap()
            ),
            Some(("album", "6dVIqQ8qmX5jsv4SwuV0jx".into()))
        );
        assert_eq!(
            parse_link(
                &Url::parse("https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M?si=x")
                    .unwrap()
            ),
            Some(("playlist", "37i9dQZF1DXcBWIGoYBM5M".into()))
        );
        assert_eq!(
            parse_link(
                &Url::parse("https://open.spotify.com/artist/0gxyHStUsqpMadRV0Di1Qt").unwrap()
            ),
            None
        );
        assert_eq!(
            parse_link(&Url::parse("https://open.spotify.com/track/").unwrap()),
            None
        );
        assert_eq!(
            parse_link(&Url::parse("https://example.com/track/abc").unwrap()),
            None
        );
    }

    fn page(body: &str) -> String {
        format!("<html><head></head><body><script id=\"__NEXT_DATA__\" type=\"application/json\">{body}</script></body></html>")
    }

    #[test]
    fn a_track_page_yields_one_entry() {
        let body = r#"{"props":{"pageProps":{"state":{"data":{"entity":{"type":"track","name":"Never Gonna Give You Up","uri":"spotify:track:4cOdK2wGLETKBW3PvgPWqT","id":"4cOdK2wGLETKBW3PvgPWqT","title":"Never Gonna Give You Up","artists":[{"name":"Rick Astley","uri":"spotify:artist:0gxyHStUsqpMadRV0Di1Qt"}],"duration":213560,"isPlayable":true,"coverArt":{"sources":[{"url":"https://img/x300","width":300},{"url":"https://img/x640","width":640}]}}}}}}}"#;
        let parsed = parse_embed_page(&page(body)).unwrap();
        assert_eq!(parsed.kind, "track");
        assert_eq!(parsed.title, "Never Gonna Give You Up");
        assert_eq!(parsed.artwork_url.as_deref(), Some("https://img/x640"));
        assert_eq!(parsed.tracks.len(), 1);
        assert_eq!(parsed.tracks[0].id, "4cOdK2wGLETKBW3PvgPWqT");
        assert_eq!(parsed.tracks[0].artists, vec!["Rick Astley"]);
        assert_eq!(parsed.tracks[0].duration_ms, 213560);
    }

    #[test]
    fn a_playlist_page_lists_its_tracks() {
        let body = r#"{"props":{"pageProps":{"state":{"data":{"entity":{"type":"playlist","title":"Today’s Top Hits","subtitle":"Spotify","trackList":[{"uri":"spotify:track:0KZi2EIPlUGzm75Mcp9MGo","title":"VOGUE (feat. Tame Impala & FKA Twigs)","subtitle":"Don Toliver,\u00a0Tame Impala,\u00a0FKA twigs","duration":187906},{"uri":"spotify:artist:x","title":"not a track"}]}}}}}}"#;
        let parsed = parse_embed_page(&page(body)).unwrap();
        assert_eq!(parsed.kind, "playlist");
        assert_eq!(parsed.title, "Today’s Top Hits");
        assert_eq!(parsed.tracks.len(), 1);
        assert_eq!(
            parsed.tracks[0].artists,
            vec!["Don Toliver", "Tame Impala", "FKA twigs"]
        );
        assert_eq!(parsed.tracks[0].duration_ms, 187906);
    }

    #[test]
    fn pages_without_data_are_rejected() {
        assert!(parse_embed_page("<html></html>").is_none());
        assert!(parse_embed_page(&page("not json")).is_none());
    }
}
