//! Checks against the real services. They need the network and are skipped by default:
//! `cargo test -p cadence-providers --test live -- --ignored --nocapture`.
//!
//! Set `CADENCE_PROXY=host:port` to send every request through a SOCKS5 proxy, as the bot does
//! by default; without it the tests connect directly.

use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cadence_cache::{AudioCache, CacheLimits, CachedMedia};
use cadence_core::{ProviderKind, ProviderSettings, ProxyProtocol, ProxySettings, Track};
use cadence_net::MediaHttpClient;
use cadence_providers::{confidence, Delivery, ProviderRegistry, TrackFacts};
use url::Url;

const SOUNDCLOUD_TRACK: &str = "https://soundcloud.com/forss/flickermood";
const YOUTUBE_VIDEO: &str = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
const SPOTIFY_TRACK: &str = "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT";

fn client() -> Arc<MediaHttpClient> {
    let settings = match std::env::var("CADENCE_PROXY") {
        Ok(endpoint) => ProxySettings {
            enabled: true,
            endpoint,
            protocol: ProxyProtocol::Socks5,
            ..ProxySettings::default()
        },
        Err(_) => ProxySettings {
            enabled: false,
            ..ProxySettings::default()
        },
    };
    Arc::new(MediaHttpClient::new(&settings).unwrap())
}

fn registry(client: Arc<MediaHttpClient>) -> ProviderRegistry {
    ProviderRegistry::new(
        client,
        &ProviderSettings {
            youtube: true,
            soundcloud: true,
            direct: true,
            radio: false,
            ..ProviderSettings::default()
        },
    )
}

fn cache_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "cadence-live-{name}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn resolve(registry: &ProviderRegistry, link: &str) -> Track {
    let tracks = tokio::time::timeout(
        Duration::from_secs(60),
        registry.resolve_url(&Url::parse(link).unwrap()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        tracks.len(),
        1,
        "{link} resolved to {} tracks: {:?}",
        tracks.len(),
        tracks.iter().map(|t| &t.title).collect::<Vec<_>>()
    );
    tracks.into_iter().next().unwrap()
}

/// Play a track through the cache twice and return what the stored file decoded to.
async fn play_twice(
    registry: &ProviderRegistry,
    cache: &AudioCache,
    track: &Track,
) -> (usize, bool, u64, Delivery, String) {
    let source = tokio::time::timeout(Duration::from_secs(60), registry.stream(track))
        .await
        .unwrap()
        .unwrap();
    let delivery = source.delivery.clone();
    let host = source.url.host_str().unwrap_or("").to_string();
    let first = cache
        .open(source.fetch_request(track).unwrap())
        .await
        .unwrap();
    let (cached_first, bytes) = (first.info.cached, first.info.bytes);
    let samples = decode(first).await;
    let second = cache
        .open(source.fetch_request(track).unwrap())
        .await
        .unwrap();
    let cached_second = second.info.cached;
    let samples_again = decode(second).await;
    assert_eq!(
        samples, samples_again,
        "the stored file decodes to the same audio on the second play"
    );
    (
        samples,
        cached_first || cached_second,
        bytes.unwrap_or(0),
        delivery,
        host,
    )
}

async fn decode(media: CachedMedia) -> usize {
    let extension = media.info.extension.clone();
    let mut source = media.source;
    tokio::task::spawn_blocking(move || {
        let mut bytes = Vec::new();
        source.read_to_end(&mut bytes).unwrap();
        let hint = Some(extension.as_str());
        cadence_audio::decode_all_to_48k(Box::new(std::io::Cursor::new(bytes)), hint)
            .map(|samples| samples.len())
    })
    .await
    .unwrap()
    .unwrap_or_else(|error| panic!("the stored file does not decode: {error}"))
}

/// SoundCloud does not offer every track everywhere: from data-centre addresses the
/// reference track can be reported as not available for streaming. The reference link is
/// tried first; when it cannot be streamed, the first search result that can be is used.
async fn streamable_soundcloud_track(registry: &ProviderRegistry) -> Track {
    let mut candidates = Vec::new();
    if let Ok(tracks) = registry
        .resolve_url(&Url::parse(SOUNDCLOUD_TRACK).unwrap())
        .await
    {
        candidates.extend(tracks);
    }
    if let Ok(found) = registry.search("Flickermood Forss", 10).await {
        candidates.extend(
            found
                .into_iter()
                .filter(|track| track.provider == ProviderKind::Soundcloud),
        );
    }
    for track in &candidates {
        let stream = tokio::time::timeout(Duration::from_secs(30), registry.stream(track)).await;
        if stream.is_ok_and(|result| result.is_ok()) {
            println!(
                "soundcloud: streaming \"{}\" by {} ({})",
                track.title, track.artist, track.url
            );
            return track.clone();
        }
    }
    panic!(
        "none of the {} SoundCloud candidates can be streamed",
        candidates.len()
    );
}

#[tokio::test]
#[ignore]
async fn soundcloud_track_is_downloaded_once_and_kept() {
    let client = client();
    let registry = registry(client.clone());
    let cache = AudioCache::new(cache_dir("soundcloud"), client, CacheLimits::default()).unwrap();
    let track = streamable_soundcloud_track(&registry).await;
    assert_eq!(track.provider, ProviderKind::Soundcloud);
    println!(
        "soundcloud: \"{}\" by {}, {} ms, id {}",
        track.title, track.artist, track.duration_ms, track.id
    );

    let (samples, cached, _bytes, delivery, _host) = play_twice(&registry, &cache, &track).await;
    assert!(
        matches!(delivery, Delivery::Segments(_)),
        "an on-demand SoundCloud track arrives as {delivery:?}"
    );
    assert!(cached, "the second play came from the cache");
    let seconds = samples as f64 / 48_000.0 / 2.0;
    let expected = track.duration_ms as f64 / 1000.0;
    assert!(
        (seconds - expected).abs() < expected * 0.05 + 2.0,
        "{seconds:.1} s of audio for a {expected:.1} s track"
    );
    let entries = cache.list().unwrap();
    println!(
        "soundcloud: stored {} bytes as {}, decoded {seconds:.1} s of audio, second play cached",
        entries[0].bytes, entries[0].extension
    );
}

#[tokio::test]
#[ignore]
async fn soundcloud_search_finds_the_recording() {
    let registry = registry(client());
    let results = tokio::time::timeout(
        Duration::from_secs(60),
        registry.search("Flickermood Forss", 5),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!results.is_empty());
    let best = results
        .iter()
        .map(|t| {
            (
                t,
                confidence(
                    &TrackFacts {
                        title: "Flickermood",
                        artist: "Forss",
                        duration_ms: 213_890,
                    },
                    &TrackFacts::from(t),
                ),
            )
        })
        .max_by_key(|(_, score)| *score)
        .unwrap();
    assert!(
        best.1 >= 90,
        "best result \"{}\" by {} scored {}",
        best.0.title,
        best.0.artist,
        best.1
    );
    println!(
        "soundcloud search: {} results, best \"{}\" by {} ({})",
        results.len(),
        best.0.title,
        best.0.artist,
        best.1
    );
}

#[tokio::test]
#[ignore]
async fn youtube_video_is_downloaded_once_and_kept() {
    let client = client();
    let registry = registry(client.clone());
    let cache = AudioCache::new(cache_dir("youtube"), client, CacheLimits::default()).unwrap();
    let track = resolve(&registry, YOUTUBE_VIDEO).await;
    assert_eq!(track.provider, ProviderKind::Youtube);
    assert!(
        track.title.contains("Never Gonna Give You Up"),
        "{}",
        track.title
    );
    assert_eq!(track.artist, "Rick Astley");
    println!(
        "youtube: \"{}\" by {}, {} ms",
        track.title, track.artist, track.duration_ms
    );

    let (samples, cached, _bytes, delivery, host) = play_twice(&registry, &cache, &track).await;
    assert_eq!(delivery, Delivery::File);
    assert!(
        host.ends_with(".googlevideo.com"),
        "the stream comes from {host}"
    );
    assert!(cached, "the second play came from the cache");
    let seconds = samples as f64 / 48_000.0 / 2.0;
    assert!((seconds - 212.0).abs() < 12.0, "{seconds:.1} s of audio");
    let entries = cache.list().unwrap();
    println!("youtube: stored {} bytes as {}, decoded {seconds:.1} s of audio, second play cached, stream host {host}", entries[0].bytes, entries[0].extension);
}

#[tokio::test]
#[ignore]
async fn youtube_search_finds_the_recording() {
    let registry = registry(client());
    let results = tokio::time::timeout(
        Duration::from_secs(60),
        registry.search("Never Gonna Give You Up Rick Astley", 5),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!results.is_empty());
    let best = results
        .iter()
        .map(|t| {
            (
                t,
                confidence(
                    &TrackFacts {
                        title: "Never Gonna Give You Up",
                        artist: "Rick Astley",
                        duration_ms: 212_000,
                    },
                    &TrackFacts::from(t),
                ),
            )
        })
        .max_by_key(|(_, score)| *score)
        .unwrap();
    assert!(
        best.1 >= 90,
        "best result \"{}\" by {} scored {}",
        best.0.title,
        best.0.artist,
        best.1
    );
    println!(
        "youtube search: {} results, best \"{}\" by {} ({})",
        results.len(),
        best.0.title,
        best.0.artist,
        best.1
    );
}

/// Not yet passing against the live service (15 December 2026): YouTube answers with a newer
/// page layout than the one `parse_playlist_page` reads. Kept to reproduce and finish.
#[tokio::test]
#[ignore]
async fn youtube_playlist_lists_its_videos() {
    let registry = registry(client());
    let playlist = std::env::var("CADENCE_TEST_PLAYLIST")
        .expect("set CADENCE_TEST_PLAYLIST to a public playlist id (PL...)");
    let tracks = tokio::time::timeout(
        Duration::from_secs(90),
        registry.resolve_url(
            &Url::parse(&format!("https://www.youtube.com/playlist?list={playlist}")).unwrap(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        tracks.len() > 1,
        "the playlist holds {} tracks",
        tracks.len()
    );
    assert!(tracks
        .iter()
        .all(|t| t.provider == ProviderKind::Youtube && t.duration_ms > 0));
    println!(
        "youtube playlist {playlist}: {} tracks, first \"{}\"",
        tracks.len(),
        tracks[0].title
    );
}

#[tokio::test]
#[ignore]
async fn a_spotify_link_plays_the_recording_from_another_provider() {
    let registry = registry(client());
    let track = resolve(&registry, SPOTIFY_TRACK).await;
    assert!(
        matches!(
            track.provider,
            ProviderKind::Youtube | ProviderKind::Soundcloud
        ),
        "{:?}",
        track.provider
    );
    let score = confidence(
        &TrackFacts {
            title: "Never Gonna Give You Up",
            artist: "Rick Astley",
            duration_ms: 212_000,
        },
        &TrackFacts::from(&track),
    );
    assert!(
        score >= 70,
        "\"{}\" by {} scored {score}",
        track.title,
        track.artist
    );
    println!(
        "spotify: matched \"{}\" by {} on {} ({})",
        track.title,
        track.artist,
        track.provider.label(),
        score
    );
}
