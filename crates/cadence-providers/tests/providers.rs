//! Providers describe where a track's bytes are; the audio cache fetches them and keeps them.
//! These tests run a local server and follow a track from its link to a stored, decodable
//! file that later plays without a single request to the server.

use std::io::{self, Read};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::header;
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use cadence_audio::decode_all_to_48k;
use cadence_cache::{AudioCache, CacheLimits, CachedMedia};
use cadence_core::{ProviderKind, ProviderSettings, ProxySettings, Track};
use cadence_net::MediaHttpClient;
use cadence_providers::{Delivery, ProviderRegistry};
use futures::StreamExt;
use tokio::net::TcpListener;
use url::Url;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "cadence-providers-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A valid 48 kHz stereo 16-bit WAV holding one second of a quiet 440 Hz sine.
fn wav_bytes() -> Vec<u8> {
    let samples: Vec<i16> = (0..48_000)
        .map(|i| ((i as f64 / 48_000.0 * 440.0 * std::f64::consts::TAU).sin() * 8_000.0) as i16)
        .collect();
    let mut data = Vec::with_capacity(samples.len() * 4);
    for sample in &samples {
        data.extend_from_slice(&sample.to_le_bytes());
        data.extend_from_slice(&sample.to_le_bytes());
    }
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&((36 + data.len()) as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&48_000u32.to_le_bytes());
    wav.extend_from_slice(&(48_000u32 * 4).to_le_bytes());
    wav.extend_from_slice(&4u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
    wav.extend_from_slice(&data);
    wav
}

struct Server {
    address: SocketAddr,
    requests: Arc<AtomicUsize>,
    wav: Vec<u8>,
}

impl Server {
    fn url(&self, path: &str) -> Url {
        Url::parse(&format!("http://{}{path}", self.address)).unwrap()
    }

    fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }
}

async fn start_server() -> Server {
    let requests = Arc::new(AtomicUsize::new(0));
    let wav = Arc::new(wav_bytes());
    let count = {
        let requests = requests.clone();
        move || requests.fetch_add(1, Ordering::SeqCst)
    };
    let app = Router::new()
        .route(
            "/song.mp3",
            get({
                let count = count.clone();
                let wav = wav.clone();
                move || {
                    let count = count.clone();
                    let wav = wav.clone();
                    async move {
                        count();
                        ([(header::CONTENT_TYPE, "audio/wav")], wav.to_vec())
                    }
                }
            }),
        )
        .route(
            "/page",
            get({
                let count = count.clone();
                move || {
                    let count = count.clone();
                    async move {
                        count();
                        (
                            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                            "<!doctype html><html><body>A page about a song.</body></html>"
                                .to_string(),
                        )
                    }
                }
            }),
        )
        .route(
            "/radio",
            get({
                let count = count.clone();
                move || {
                    let count = count.clone();
                    async move {
                        count();
                        // An endless stream: the same second of audio for as long as anyone listens.
                        let piece = axum::body::Bytes::from(wav_bytes());
                        Response::builder()
                            .header(header::CONTENT_TYPE, "audio/mpeg")
                            .header("Icy-Name", "Test Jazz FM")
                            .header("Icy-Genre", "jazz")
                            .header("Icy-Br", "128")
                            .body(Body::from_stream(
                                futures::stream::repeat(piece).map(Ok::<_, io::Error>),
                            ))
                            .unwrap()
                    }
                }
            }),
        )
        .route(
            "/live.m3u8",
            get({
                let count = count.clone();
                move || {
                    let count = count.clone();
                    async move {
                        count();
                        let playlist =
                            "#EXTM3U\n#EXT-X-TARGETDURATION:10\n#EXTINF:10.0,\nradio.ts\n";
                        (
                            [(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")],
                            playlist.to_string(),
                        )
                    }
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Server {
        address,
        requests,
        wav: Arc::try_unwrap(wav).ok().unwrap_or_else(wav_bytes),
    }
}

fn settings() -> ProviderSettings {
    // Only the providers that talk to the local server; YouTube and SoundCloud stay off.
    ProviderSettings {
        youtube: false,
        soundcloud: false,
        direct: true,
        radio: true,
        ..ProviderSettings::default()
    }
}

fn client() -> Arc<MediaHttpClient> {
    Arc::new(
        MediaHttpClient::new(&ProxySettings {
            enabled: false,
            ..ProxySettings::default()
        })
        .unwrap()
        .without_ssrf_check(),
    )
}

async fn read_all(media: CachedMedia) -> io::Result<Vec<u8>> {
    tokio::task::spawn_blocking(move || {
        let mut source = media.source;
        let mut bytes = Vec::new();
        source.read_to_end(&mut bytes)?;
        Ok(bytes)
    })
    .await
    .unwrap()
}

async fn stream_of(
    registry: &ProviderRegistry,
    track: &Track,
) -> cadence_core::Result<cadence_providers::StreamSource> {
    // Let a play while the first download is still running finish first.
    tokio::time::timeout(Duration::from_secs(30), registry.stream(track))
        .await
        .unwrap()
}

#[tokio::test]
async fn a_direct_link_becomes_a_stored_file() {
    let server = start_server().await;
    let client = client();
    let registry = ProviderRegistry::new(client.clone(), &settings());
    let cache = AudioCache::new(temp_dir("direct"), client, CacheLimits::default()).unwrap();

    let tracks = registry
        .resolve_url(&server.url("/song.mp3"))
        .await
        .unwrap();
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].provider, ProviderKind::Direct);
    assert_eq!(
        tracks[0].title, "song",
        "the title comes from the file name when the server names no stream"
    );
    assert!(!tracks[0].live);

    // First play: the cache downloads the file through the provider's description of it.
    let source = stream_of(&registry, &tracks[0]).await.unwrap();
    assert_eq!(source.delivery, Delivery::File);
    assert_eq!(
        source.extension, "wav",
        "the content type wins over the misleading .mp3 path"
    );
    assert!(source.cacheable);
    let media = cache
        .open(source.fetch_request(&tracks[0]).unwrap())
        .await
        .unwrap();
    assert!(!media.info.cached);
    let bytes = read_all(media).await.unwrap();
    assert_eq!(bytes, server.wav);
    assert_eq!(
        server.requests(),
        2,
        "one probe while resolving, one download"
    );

    // Second play: a fresh stream description (the old URL is never stored), the same cache
    // key, and the file comes from disk without a request.
    let source = stream_of(&registry, &tracks[0]).await.unwrap();
    let requests_before = server.requests();
    let media = cache
        .open(source.fetch_request(&tracks[0]).unwrap())
        .await
        .unwrap();
    assert!(media.info.cached);
    assert_eq!(media.info.extension, "wav");
    let samples = decode_all_to_48k(media.source, Some("wav")).unwrap();
    assert_eq!(
        samples.len(),
        48_000 * 2,
        "one second of stereo audio decoded from the stored file"
    );
    assert_eq!(
        server.requests(),
        requests_before,
        "a repeated play is served from the cache"
    );

    let entries = cache.list().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].title.as_deref(), Some("song"));
    assert_eq!(entries[0].bytes as usize, server.wav.len());
    assert_eq!(cache.stats().unwrap().hits, 1);
}

#[tokio::test]
async fn a_web_page_is_not_a_track() {
    let server = start_server().await;
    let registry = ProviderRegistry::new(client(), &settings());
    let error = registry
        .resolve_url(&server.url("/page"))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("web page"), "{error}");
}

#[tokio::test]
async fn radio_and_live_playlists_are_never_stored() {
    let server = start_server().await;
    let registry = ProviderRegistry::new(client(), &settings());

    let station = registry.radio(&server.url("/radio")).await.unwrap();
    assert!(station.live);
    assert_eq!(station.title, "Test Jazz FM");
    let source = registry.stream(&station).await.unwrap();
    assert_eq!(source.delivery, Delivery::Stream);
    assert!(!source.cacheable);
    assert!(
        source.fetch_request(&station).is_none(),
        "an endless stream has no file to keep"
    );

    let tracks = registry
        .resolve_url(&server.url("/live.m3u8"))
        .await
        .unwrap();
    assert_eq!(tracks.len(), 1);
    assert!(
        tracks[0].live,
        "a playlist without an end marker is a live broadcast"
    );
    let source = registry.stream(&tracks[0]).await.unwrap();
    assert_eq!(source.delivery, Delivery::Hls);
    assert!(source.fetch_request(&tracks[0]).is_none());
}
