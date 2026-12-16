//! Media providers: turning links and search text into playable tracks and streams.
//!
//! Every provider answers the same three questions: does this link belong to you, which tracks
//! does it name, and where are the bytes of a track. All requests go through the shared
//! [`MediaHttpClient`], so a provider cannot reach the network without the configured proxy.
//! Providers never download audio themselves: they return a [`StreamSource`] and the player
//! hands it to the audio cache (`cadence-cache`), which stores the file for later plays.
//!
//! The [`ProviderRegistry`] ties them together: it recognises links by their host, searches
//! text on the enabled providers in the configured order, and finds the same recording on
//! another provider when one fails (with a confidence threshold, never a merely similar track).

pub mod challenge;
pub mod direct;
pub mod matcher;
pub mod soundcloud;
pub mod spotify;
pub mod youtube;

use std::sync::Arc;

use async_trait::async_trait;
use cadence_cache::FetchRequest;
use cadence_core::{Error, ProviderKind, ProviderSettings, Result, Track};
use cadence_net::MediaHttpClient;
use url::Url;

pub use direct::{DirectProvider, RadioProvider};
pub use matcher::{confidence, TrackFacts};
pub use soundcloud::SoundcloudProvider;
pub use youtube::YoutubeProvider;

/// How the player receives the bytes of a stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    /// One finite file at `url`: fetched through the audio cache, which keeps it for later plays.
    File,
    /// A finite list of files (an on-demand HLS track: its init segment, then every media
    /// fragment). The cache writes them into one file and keeps it for later plays.
    Segments(Vec<Url>),
    /// A live HLS playlist at `url`: read segment by segment, never cached.
    Hls,
    /// An endless stream (radio): read as it arrives, never cached.
    Stream,
}

/// Everything the player needs to fetch a track's bytes, without the bytes themselves.
///
/// Stream URLs expire (YouTube signs them for a few hours), so a source is resolved when a
/// track starts and never stored. `cache_key` identifies the recording independently of the
/// URL, which is what lets the cache recognise a track that was played before.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamSource {
    pub url: Url,
    /// Extra headers every request for this stream must carry.
    pub headers: Vec<(String, String)>,
    /// Container hint for the cache file name (`m4a`, `webm`, `mp3`...).
    pub extension: String,
    /// Cache identity: provider, track and quality, never the expiring URL.
    pub cache_key: String,
    /// False for live sources, which are read as they arrive and never stored.
    pub cacheable: bool,
    pub delivery: Delivery,
}

impl StreamSource {
    /// The cache request that stores this source for later plays: one file, or a list of
    /// segments the cache writes into one file. `None` for live sources.
    pub fn fetch_request(&self, track: &Track) -> Option<FetchRequest> {
        let segments = match &self.delivery {
            Delivery::File => Vec::new(),
            Delivery::Segments(segments) => segments.clone(),
            Delivery::Hls | Delivery::Stream => return None,
        };
        Some(FetchRequest {
            key: self.cache_key.clone(),
            url: self.url.clone(),
            headers: self.headers.clone(),
            extension: self.extension.clone(),
            provider: track.provider.as_str().to_string(),
            title: Some(track.title.clone()),
            segments,
        })
    }
}

/// A source of music.
#[async_trait]
pub trait MusicProvider: Send + Sync {
    fn kind(&self) -> ProviderKind;

    /// True when this provider handles the given link.
    fn matches_url(&self, url: &Url) -> bool;

    /// Resolve a link of this provider: one track, or the tracks of a playlist or album.
    async fn resolve_url(&self, url: &Url) -> Result<Vec<Track>>;

    /// Find tracks by text; an empty list means nothing was found.
    async fn search(&self, query: &str, limit: usize) -> Result<Vec<Track>>;

    /// Where the bytes of `track` come from.
    async fn stream(&self, track: &Track) -> Result<StreamSource>;
}

/// What a user typed.
#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    /// A link to a track, a playlist or a file.
    Url(Url),
    /// Free text to search for.
    Query(String),
}

/// Tell a link from search text. Links without a scheme (`youtube.com/watch?v=...`) are
/// completed with `https://`.
pub fn classify(input: &str) -> Input {
    let text = input.trim();
    if text.contains("://") {
        return match Url::parse(text) {
            Ok(url) if matches!(url.scheme(), "http" | "https") => Input::Url(url),
            _ => Input::Query(text.to_string()),
        };
    }
    let without_path = text.split(['/', '?', '#']).next().unwrap_or(text);
    // The last label must start with a letter, so "3.14" stays a search.
    let host_like = !text.contains(char::is_whitespace)
        && !without_path.is_empty()
        && without_path.contains('.')
        && !without_path.starts_with('.')
        && without_path
            .rsplit('.')
            .next()
            .and_then(|label| label.chars().next())
            .is_some_and(char::is_alphabetic)
        && without_path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '@'));
    if host_like {
        if let Ok(url) = Url::parse(&format!("https://{text}")) {
            return Input::Url(url);
        }
    }
    Input::Query(text.to_string())
}

fn host_of(url: &Url) -> Option<String> {
    let host = url.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let host = host.strip_prefix("m.").unwrap_or(host);
    let host = host.strip_prefix("music.").unwrap_or(host);
    Some(host.to_string())
}

/// The provider that owns a link, from its host. `None` for every other link (the direct
/// provider takes those) and for Spotify links, which carry metadata only.
pub fn detect(url: &Url) -> Option<ProviderKind> {
    match host_of(url)?.as_str() {
        "youtube.com" | "youtu.be" | "youtube-nocookie.com" | "youtubeeducation.com" => {
            Some(ProviderKind::Youtube)
        }
        "soundcloud.com" | "on.soundcloud.com" | "w.soundcloud.com" | "sndcdn.com" => {
            Some(ProviderKind::Soundcloud)
        }
        _ => None,
    }
}

/// Spotify links name a track but never play it; the registry looks the recording up on the
/// enabled providers instead.
pub fn is_spotify(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_start_matches("www.").to_ascii_lowercase();
    host == "spotify.link" || host == "spotify.com" || host.ends_with(".spotify.com")
}

/// All providers of a bot, and the entry point for links and searches.
pub struct ProviderRegistry {
    client: Arc<MediaHttpClient>,
    providers: Vec<Arc<dyn MusicProvider>>,
    settings: ProviderSettings,
}

impl ProviderRegistry {
    /// The providers enabled by the settings, sharing one media client.
    pub fn new(client: Arc<MediaHttpClient>, settings: &ProviderSettings) -> Self {
        let mut providers: Vec<Arc<dyn MusicProvider>> = Vec::new();
        if settings.youtube {
            providers.push(Arc::new(YoutubeProvider::new(client.clone())));
        }
        if settings.soundcloud {
            providers.push(Arc::new(SoundcloudProvider::new(client.clone(), settings)));
        }
        if settings.direct {
            providers.push(Arc::new(DirectProvider::new(client.clone())));
        }
        if settings.radio {
            providers.push(Arc::new(RadioProvider::new(client.clone())));
        }
        Self {
            client,
            providers,
            settings: settings.clone(),
        }
    }

    /// The media client every provider shares (and Spotify metadata requests go through).
    pub fn client(&self) -> &MediaHttpClient {
        &self.client
    }

    pub fn provider(&self, kind: ProviderKind) -> Option<Arc<dyn MusicProvider>> {
        self.providers.iter().find(|p| p.kind() == kind).cloned()
    }

    pub fn kinds(&self) -> Vec<ProviderKind> {
        self.providers.iter().map(|p| p.kind()).collect()
    }

    pub fn settings(&self) -> &ProviderSettings {
        &self.settings
    }

    /// Enabled providers in search order: the configured priority first, the rest after it.
    fn search_order(&self) -> Vec<Arc<dyn MusicProvider>> {
        let mut ordered: Vec<Arc<dyn MusicProvider>> = Vec::new();
        for name in &self.settings.priority {
            if let Some(kind) = ProviderKind::parse(name.trim()) {
                if let Some(provider) = self.provider(kind) {
                    if !ordered.iter().any(|p| p.kind() == kind) {
                        ordered.push(provider);
                    }
                }
            }
        }
        for provider in &self.providers {
            if !ordered.iter().any(|p| p.kind() == provider.kind()) {
                ordered.push(provider.clone());
            }
        }
        ordered
    }

    /// Resolve whatever a user typed: a link becomes its tracks, text becomes search results.
    pub async fn resolve(&self, input: &str, limit: usize) -> Result<Vec<Track>> {
        match classify(input) {
            Input::Url(url) => self.resolve_url(&url).await,
            Input::Query(query) => self.search(&query, limit).await,
        }
    }

    /// Resolve a link: known hosts go to their provider, everything else is opened directly
    /// (which tells a file from a radio stream), Spotify links are looked up elsewhere.
    pub async fn resolve_url(&self, url: &Url) -> Result<Vec<Track>> {
        if is_spotify(url) {
            return spotify::resolve(self, url).await;
        }
        if let Some(kind) = detect(url) {
            let provider = self.provider(kind).ok_or_else(|| Error::Provider {
                provider: kind.as_str().into(),
                message: "this provider is disabled in the settings".into(),
            })?;
            return provider.resolve_url(url).await;
        }
        let direct = self
            .provider(ProviderKind::Direct)
            .or_else(|| self.provider(ProviderKind::Radio))
            .ok_or_else(|| Error::Provider {
                provider: "direct".into(),
                message: "direct links are disabled in the settings".into(),
            })?;
        direct.resolve_url(url).await
    }

    /// Search text on the enabled providers in order until one returns results.
    pub async fn search(&self, query: &str, limit: usize) -> Result<Vec<Track>> {
        let query = query.trim();
        if query.is_empty() {
            return Err(Error::InvalidInput("a search needs a few words".into()));
        }
        let mut last_error = None;
        for provider in self.search_order() {
            match provider.search(query, limit).await {
                Ok(tracks) if !tracks.is_empty() => return Ok(tracks),
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(target: "cadence::providers", "search on {} failed: {error}", provider.kind().label());
                    last_error = Some(error);
                }
            }
        }
        Err(last_error
            .unwrap_or_else(|| Error::NotFound(format!("no track found for \"{query}\""))))
    }

    /// The same recording on another enabled provider, when a provider fails or a Spotify
    /// link has to be played. Returns the track and its confidence (0-100); `None` when no
    /// candidate reaches `providers.fallback_min_confidence`.
    pub async fn find_equivalent(&self, track: &Track) -> Result<Option<(Track, u8)>> {
        self.find(&TrackFacts::from(track), Some(track.provider))
            .await
    }

    /// The track on any enabled provider that matches the given title, artist and length with
    /// at least `providers.fallback_min_confidence` (used for Spotify entries).
    pub async fn match_reference(&self, facts: &TrackFacts<'_>) -> Result<Option<(Track, u8)>> {
        self.find(facts, None).await
    }

    async fn find(
        &self,
        facts: &TrackFacts<'_>,
        skip: Option<ProviderKind>,
    ) -> Result<Option<(Track, u8)>> {
        let query = if facts.artist.trim().is_empty() {
            facts.title.to_string()
        } else {
            format!("{} {}", facts.artist, facts.title)
        };
        if query.trim().is_empty() {
            return Ok(None);
        }
        let threshold = self.settings.fallback_min_confidence;
        for provider in self.search_order() {
            if Some(provider.kind()) == skip {
                continue;
            }
            let candidates = match provider.search(&query, 10).await {
                Ok(candidates) => candidates,
                Err(error) => {
                    tracing::warn!(target: "cadence::providers", "fallback search on {} failed: {error}", provider.kind().label());
                    continue;
                }
            };
            if let Some((best, score)) = matcher::best_match(facts, &candidates) {
                if score >= threshold {
                    let instead = skip
                        .map(|kind| format!(" instead of {}", kind.label()))
                        .unwrap_or_default();
                    tracing::info!(target: "cadence::providers", "playing \"{}\" from {}{instead} (confidence {score})", best.title, best.provider.label());
                    return Ok(Some((best.clone(), score)));
                }
                tracing::debug!(target: "cadence::providers", "best candidate on {} scored {score}, below {threshold}", provider.kind().label());
            }
        }
        Ok(None)
    }

    /// Where the bytes of a track come from.
    pub async fn stream(&self, track: &Track) -> Result<StreamSource> {
        let provider = self
            .provider(track.provider)
            .ok_or_else(|| Error::Provider {
                provider: track.provider.as_str().into(),
                message: "this provider is disabled in the settings".into(),
            })?;
        provider.stream(track).await
    }

    /// Add a radio station by its stream URL.
    pub async fn radio(&self, url: &Url) -> Result<Track> {
        let provider = self
            .provider(ProviderKind::Radio)
            .or_else(|| self.provider(ProviderKind::Direct))
            .ok_or_else(|| Error::Provider {
                provider: "radio".into(),
                message: "radio is disabled in the settings".into(),
            })?;
        let mut tracks = provider.resolve_url(url).await?;
        match tracks.len() {
            0 => Err(Error::NotFound("the link holds no stream".into())),
            _ => Ok(tracks.remove(0)),
        }
    }

    /// Apply new provider settings (enabled providers and search order).
    pub fn set_settings(&mut self, settings: ProviderSettings) {
        *self = Self::new(self.client.clone(), &settings);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_told_from_search_text() {
        assert_eq!(
            classify("  https://youtu.be/dQw4w9WgXcQ  "),
            Input::Url(Url::parse("https://youtu.be/dQw4w9WgXcQ").unwrap())
        );
        assert_eq!(
            classify("youtube.com/watch?v=dQw4w9WgXcQ&t=10"),
            Input::Url(Url::parse("https://youtube.com/watch?v=dQw4w9WgXcQ&t=10").unwrap())
        );
        assert_eq!(
            classify("never gonna give you up"),
            Input::Query("never gonna give you up".into())
        );
        assert_eq!(
            classify("Rick Astley - Song"),
            Input::Query("Rick Astley - Song".into())
        );
        assert_eq!(classify("3.14"), Input::Query("3.14".into()));
        assert_eq!(
            classify("https://user:pw@host/x"),
            Input::Url(Url::parse("https://user:pw@host/x").unwrap())
        );
    }

    #[test]
    fn hosts_select_their_provider() {
        for link in [
            "https://www.youtube.com/watch?v=x",
            "https://m.youtube.com/shorts/x",
            "https://music.youtube.com/watch?v=x",
            "https://youtu.be/x",
            "https://www.youtube-nocookie.com/embed/x",
        ] {
            assert_eq!(
                detect(&Url::parse(link).unwrap()),
                Some(ProviderKind::Youtube),
                "{link}"
            );
        }
        for link in [
            "https://soundcloud.com/artist/song",
            "https://on.soundcloud.com/abc",
            "https://m.soundcloud.com/artist/song",
            "https://w.soundcloud.com/player/?url=x",
        ] {
            assert_eq!(
                detect(&Url::parse(link).unwrap()),
                Some(ProviderKind::Soundcloud),
                "{link}"
            );
        }
        for link in [
            "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT",
            "https://spotify.link/abc",
            "https://play.spotify.com/track/x",
        ] {
            assert!(is_spotify(&Url::parse(link).unwrap()), "{link}");
        }
        assert_eq!(
            detect(&Url::parse("https://example.com/song.mp3").unwrap()),
            None
        );
        assert_eq!(
            detect(&Url::parse("https://notyoutube.com/watch?v=x").unwrap()),
            None
        );
        assert!(!is_spotify(
            &Url::parse("https://example.com/spotify.com/track/x").unwrap()
        ));
    }

    #[test]
    fn the_registry_lists_the_enabled_providers() {
        let client = Arc::new(
            MediaHttpClient::new(&cadence_core::ProxySettings {
                enabled: false,
                ..Default::default()
            })
            .unwrap(),
        );
        let all = ProviderRegistry::new(client.clone(), &ProviderSettings::default());
        assert_eq!(
            all.kinds(),
            vec![
                ProviderKind::Youtube,
                ProviderKind::Soundcloud,
                ProviderKind::Direct,
                ProviderKind::Radio
            ]
        );
        assert_eq!(
            all.search_order()
                .iter()
                .map(|p| p.kind())
                .collect::<Vec<_>>(),
            vec![
                ProviderKind::Youtube,
                ProviderKind::Soundcloud,
                ProviderKind::Direct,
                ProviderKind::Radio
            ]
        );

        let mut settings = ProviderSettings {
            youtube: false,
            priority: vec!["direct".into(), "soundcloud".into()],
            ..Default::default()
        };
        settings.direct = false;
        let some = ProviderRegistry::new(client, &settings);
        assert_eq!(
            some.kinds(),
            vec![ProviderKind::Soundcloud, ProviderKind::Radio]
        );
        assert!(some.provider(ProviderKind::Youtube).is_none());
        assert_eq!(
            some.search_order()
                .iter()
                .map(|p| p.kind())
                .collect::<Vec<_>>(),
            vec![ProviderKind::Soundcloud, ProviderKind::Radio]
        );
    }

    #[tokio::test]
    async fn an_empty_search_is_rejected_without_a_request() {
        let client = Arc::new(
            MediaHttpClient::new(&cadence_core::ProxySettings {
                enabled: false,
                ..Default::default()
            })
            .unwrap(),
        );
        let registry = ProviderRegistry::new(client, &ProviderSettings::default());
        let error = registry.search("   ", 5).await.unwrap_err();
        assert!(matches!(error, Error::InvalidInput(_)), "{error}");
    }
}
