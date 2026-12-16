//! The cache must keep every downloaded track exactly once, never serve a damaged or partial
//! file, and never touch the network on its own: all requests go through the media client.

use std::io::{self, Read, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::header;
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use cadence_cache::{AudioCache, CacheLimits, CachedMedia, FetchRequest, PrefetchOutcome};
use cadence_core::{ProxyProtocol, ProxySettings};
use cadence_net::MediaHttpClient;
use futures::StreamExt;
use tokio::net::TcpListener;
use url::Url;

fn temp_dir(name: &str) -> PathBuf {
    let unique = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "cache-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&unique);
    std::fs::create_dir_all(&unique).unwrap();
    unique
}

fn pattern_bytes(n: usize) -> Vec<u8> {
    (0..n).map(|i| ((i * 7 + 13) % 251) as u8).collect()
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
    // One request counter shared by every route; each route gets its own copy of the closure.
    let count = {
        let requests = requests.clone();
        move || requests.fetch_add(1, Ordering::SeqCst)
    };
    let app = Router::new()
        .route(
            "/track",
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
            "/bytes/{size}",
            get({
                let count = count.clone();
                move |axum::extract::Path(size): axum::extract::Path<usize>| {
                    let count = count.clone();
                    async move {
                        count();
                        (
                            [(header::CONTENT_TYPE, "application/octet-stream")],
                            pattern_bytes(size),
                        )
                    }
                }
            }),
        )
        .route(
            "/slow",
            get({
                let count = count.clone();
                let wav = wav.clone();
                move || {
                    let count = count.clone();
                    let wav = wav.clone();
                    async move {
                        count();
                        // Twelve pieces with a pause before each one: the whole file needs ~600 ms.
                        let pieces = wav
                            .chunks(wav.len().div_ceil(12))
                            .map(|piece| {
                                Ok::<_, io::Error>(axum::body::Bytes::copy_from_slice(piece))
                            })
                            .collect::<Vec<_>>();
                        let stream = futures::stream::iter(pieces).then(|piece| async move {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            piece
                        });
                        Response::builder()
                            .header(header::CONTENT_TYPE, "audio/wav")
                            .header(header::CONTENT_LENGTH, wav.len())
                            .body(Body::from_stream(stream))
                            .unwrap()
                    }
                }
            }),
        )
        .route(
            "/broken",
            get({
                let count = count.clone();
                let wav = wav.clone();
                move || {
                    let count = count.clone();
                    let wav = wav.clone();
                    async move {
                        count();
                        let first_half = wav[..wav.len() / 2].to_vec();
                        let pieces = vec![
                            Ok::<_, io::Error>(axum::body::Bytes::from(first_half)),
                            Err(io::Error::other("origin crashed")),
                        ];
                        Response::builder()
                            .header(header::CONTENT_LENGTH, wav.len())
                            .body(Body::from_stream(futures::stream::iter(pieces)))
                            .unwrap()
                    }
                }
            }),
        )
        .route(
            "/part/{index}",
            get({
                let count = count.clone();
                let wav = wav.clone();
                move |axum::extract::Path(index): axum::extract::Path<usize>| {
                    let count = count.clone();
                    let wav = wav.clone();
                    async move {
                        count();
                        let size = wav.len().div_ceil(3);
                        let part = wav[index * size..((index + 1) * size).min(wav.len())].to_vec();
                        ([(header::CONTENT_TYPE, "video/mp4")], part)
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
        wav: wav_bytes(),
    }
}

fn direct_client() -> Arc<MediaHttpClient> {
    Arc::new(
        MediaHttpClient::new(&ProxySettings {
            enabled: false,
            ..ProxySettings::default()
        })
        .unwrap()
        .without_ssrf_check(),
    )
}

fn request(url: Url, key: &str) -> FetchRequest {
    FetchRequest {
        key: key.to_string(),
        url,
        headers: vec![],
        extension: "wav".into(),
        provider: "test".into(),
        title: Some(format!("Track {key}")),
        segments: vec![],
    }
}

/// A request whose audio arrives as a list of files (an on-demand HLS track).
fn segmented_request(server: &Server, key: &str, parts: usize) -> FetchRequest {
    FetchRequest {
        key: key.to_string(),
        url: server.url("/playlist.m3u8"),
        headers: vec![],
        extension: "mp4".into(),
        provider: "test".into(),
        title: None,
        segments: (0..parts)
            .map(|index| server.url(&format!("/part/{index}")))
            .collect(),
    }
}

async fn read_all(media: CachedMedia) -> io::Result<Vec<u8>> {
    tokio::task::spawn_blocking(move || {
        let mut source = media.source;
        let mut out = Vec::new();
        source.read_to_end(&mut out)?;
        Ok(out)
    })
    .await
    .unwrap()
}

async fn wait_cached(cache: &AudioCache, key: &str) {
    for _ in 0..500 {
        if cache.lookup(key).is_some() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{key} was not cached");
}

async fn wait_tmp_empty(cache: &AudioCache) {
    let tmp = cache.directory().parent().unwrap().join("tmp");
    for _ in 0..500 {
        if std::fs::read_dir(&tmp)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("temporary download files were not removed");
}

#[tokio::test(flavor = "multi_thread")]
async fn first_play_downloads_once_and_later_plays_come_from_disk() {
    let server = start_server().await;
    let cache = AudioCache::new(temp_dir("hit"), direct_client(), CacheLimits::default()).unwrap();
    let url = server.url("/track");

    let media = cache.open(request(url.clone(), "test:one")).await.unwrap();
    assert!(
        !media.info.cached,
        "an empty cache cannot contain the track"
    );
    assert_eq!(read_all(media).await.unwrap(), server.wav);
    wait_cached(&cache, "test:one").await;
    assert_eq!(server.requests(), 1);

    let media = cache.open(request(url.clone(), "test:one")).await.unwrap();
    assert!(media.info.cached);
    assert_eq!(media.info.bytes, Some(server.wav.len() as u64));
    assert_eq!(media.info.title.as_deref(), Some("Track test:one"));
    assert_eq!(read_all(media).await.unwrap(), server.wav);
    assert_eq!(
        server.requests(),
        1,
        "the second play must not download again"
    );

    let stats = cache.stats().unwrap();
    assert_eq!(
        (stats.entries, stats.hits, stats.misses, stats.bytes),
        (1, 1, 1, server.wav.len() as u64)
    );

    // The cached file is a normal audio file for the decoder.
    let file = std::fs::File::open(cache.entry_path("test:one").unwrap()).unwrap();
    let mut decoder = cadence_audio::StereoDecoder::open(Box::new(file), Some("wav")).unwrap();
    let mut frames = 0usize;
    while let Some(chunk) = decoder.read().unwrap() {
        frames += chunk.len() / 2;
    }
    assert!(
        (47_000..=49_000).contains(&frames),
        "decoded {frames} frames"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn playback_starts_before_the_download_has_finished() {
    let server = start_server().await;
    let cache =
        AudioCache::new(temp_dir("stream"), direct_client(), CacheLimits::default()).unwrap();
    let started = Instant::now();
    let media = cache
        .open(request(server.url("/slow"), "test:slow"))
        .await
        .unwrap();
    let (after_first_read, bytes) = tokio::task::spawn_blocking(move || {
        let mut source = media.source;
        let mut first = [0u8; 1024];
        source.read_exact(&mut first)?;
        let after_first_read = started.elapsed();
        let mut rest = Vec::new();
        source.read_to_end(&mut rest)?;
        let mut all = first.to_vec();
        all.extend_from_slice(&rest);
        Ok::<_, io::Error>((after_first_read, all))
    })
    .await
    .unwrap()
    .unwrap();
    assert!(
        after_first_read < Duration::from_millis(450),
        "the first bytes took {after_first_read:?} to arrive; the whole file needs about 600 ms"
    );
    assert_eq!(bytes, server.wav);
    wait_cached(&cache, "test:slow").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_entry_is_downloaded_again() {
    let server = start_server().await;
    let cache =
        AudioCache::new(temp_dir("damaged"), direct_client(), CacheLimits::default()).unwrap();
    let url = server.url("/track");
    read_all(
        cache
            .open(request(url.clone(), "test:damage"))
            .await
            .unwrap(),
    )
    .await
    .unwrap();
    wait_cached(&cache, "test:damage").await;
    assert_eq!(server.requests(), 1);

    // Change the file's length without touching its metadata.
    let path = cache.entry_path("test:damage").unwrap();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    file.write_all(b"garbage").unwrap();
    drop(file);
    let media = cache
        .open(request(url.clone(), "test:damage"))
        .await
        .unwrap();
    assert!(
        !media.info.cached,
        "a file that no longer matches its metadata must not be played"
    );
    assert_eq!(read_all(media).await.unwrap(), server.wav);
    wait_cached(&cache, "test:damage").await;
    assert_eq!(server.requests(), 2);
    assert_eq!(
        std::fs::read(cache.entry_path("test:damage").unwrap()).unwrap(),
        server.wav
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn proxy_failure_is_reported_and_leaves_no_entry() {
    let server = start_server().await;
    // Nothing listens on this port: a direct fallback would reach the local origin.
    let dead_port = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let client = Arc::new(
        MediaHttpClient::new(&ProxySettings {
            enabled: true,
            endpoint: format!("127.0.0.1:{dead_port}"),
            protocol: ProxyProtocol::Socks5,
            retry_seconds: 1,
            ..ProxySettings::default()
        })
        .unwrap()
        .without_ssrf_check(),
    );
    let cache = AudioCache::new(temp_dir("proxy"), client, CacheLimits::default()).unwrap();
    // The request runs in the background download task, so the proxy error surfaces on reading.
    let media = cache
        .open(request(server.url("/track"), "test:proxy"))
        .await
        .unwrap();
    let error = read_all(media).await.unwrap_err();
    assert!(
        error.to_string().contains("never connects directly"),
        "{error}"
    );
    assert_eq!(cache.stats().unwrap().entries, 0);
    assert_eq!(
        server.requests(),
        0,
        "the origin must not be contacted when the proxy is down"
    );
    wait_tmp_empty(&cache).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_download_surfaces_an_error_and_is_not_cached() {
    let server = start_server().await;
    let cache = AudioCache::new(
        temp_dir("interrupted"),
        direct_client(),
        CacheLimits::default(),
    )
    .unwrap();
    // The request itself runs in the background task, so the failure surfaces when reading.
    let media = cache
        .open(request(server.url("/broken"), "test:broken"))
        .await
        .unwrap();
    let error = read_all(media).await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof, "{error}");
    assert!(error.to_string().contains("/broken"), "{error}");
    assert!(cache.lookup("test:broken").is_none());
    wait_tmp_empty(&cache).await;
    assert_eq!(cache.stats().unwrap().entries, 0);
}

async fn fetch_small(cache: &AudioCache, server: &Server, key: &str, size: usize) {
    let media = cache
        .open(request(server.url(&format!("/bytes/{size}")), key))
        .await
        .unwrap();
    assert_eq!(read_all(media).await.unwrap(), pattern_bytes(size));
    wait_cached(cache, key).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn size_limit_removes_the_least_recently_used_entry() {
    let server = start_server().await;
    let limits = CacheLimits {
        max_size_bytes: 1_000,
        ..CacheLimits::default()
    };
    let cache = AudioCache::new(temp_dir("lru"), direct_client(), limits).unwrap();
    fetch_small(&cache, &server, "test:a", 400).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    fetch_small(&cache, &server, "test:b", 400).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    fetch_small(&cache, &server, "test:c", 400).await;

    let report = cache.enforce_limits().unwrap();
    assert_eq!(report.removed_entries, 1);
    assert_eq!(report.freed_bytes, 400);
    assert_eq!((report.remaining_entries, report.remaining_bytes), (2, 800));
    assert!(
        cache.lookup("test:a").is_none(),
        "the oldest entry goes first"
    );
    assert!(cache.lookup("test:b").is_some());
    assert!(cache.lookup("test:c").is_some());

    // An entry that is playing is never evicted; the next-oldest one goes instead.
    let playing = cache
        .open(request(server.url("/bytes/400"), "test:b"))
        .await
        .unwrap();
    assert!(playing.info.cached);
    assert!(cache.list().unwrap().iter().any(|entry| entry.in_use));
    cache.set_limits(CacheLimits {
        max_size_bytes: 500,
        ..limits
    });
    let report = cache.enforce_limits().unwrap();
    assert_eq!(report.removed_entries, 1);
    assert!(cache.lookup("test:b").is_some(), "entries in use are kept");
    assert!(cache.lookup("test:c").is_none());
    drop(playing);
    cache.set_limits(CacheLimits {
        max_size_bytes: 300,
        ..limits
    });
    let report = cache.enforce_limits().unwrap();
    assert_eq!((report.remaining_entries, report.remaining_bytes), (0, 0));
    assert!(cache.lookup("test:b").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn age_limit_removes_stale_entries() {
    let server = start_server().await;
    let limits = CacheLimits {
        max_age: Duration::from_millis(60),
        ..CacheLimits::default()
    };
    let cache = AudioCache::new(temp_dir("age"), direct_client(), limits).unwrap();
    fetch_small(&cache, &server, "test:old", 300).await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    let report = cache.enforce_limits().unwrap();
    assert_eq!(report.removed_entries, 1);
    assert!(cache.lookup("test:old").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn oversized_files_are_played_but_not_kept() {
    let server = start_server().await;
    let limits = CacheLimits {
        max_file_bytes: 1_000,
        ..CacheLimits::default()
    };
    let cache = AudioCache::new(temp_dir("large"), direct_client(), limits).unwrap();
    let media = cache
        .open(request(server.url("/track"), "test:large"))
        .await
        .unwrap();
    assert!(!media.info.cached);
    assert_eq!(
        read_all(media).await.unwrap(),
        server.wav,
        "the track still plays completely"
    );
    assert!(cache.lookup("test:large").is_none());
    wait_tmp_empty(&cache).await;
    assert_eq!(cache.stats().unwrap().entries, 0);

    let outcome = cache
        .prefetch(request(server.url("/track"), "test:large"))
        .await
        .unwrap();
    assert_eq!(
        outcome,
        PrefetchOutcome::TooLarge {
            bytes: server.wav.len() as u64
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn prefetch_fills_the_cache_before_the_track_is_played() {
    let server = start_server().await;
    let cache = AudioCache::new(
        temp_dir("prefetch"),
        direct_client(),
        CacheLimits::default(),
    )
    .unwrap();
    let outcome = cache
        .prefetch(request(server.url("/track"), "test:next"))
        .await
        .unwrap();
    assert_eq!(
        outcome,
        PrefetchOutcome::Fetched {
            bytes: server.wav.len() as u64
        }
    );
    assert_eq!(
        cache
            .prefetch(request(server.url("/track"), "test:next"))
            .await
            .unwrap(),
        PrefetchOutcome::Hit
    );
    let media = cache
        .open(request(server.url("/track"), "test:next"))
        .await
        .unwrap();
    assert!(media.info.cached);
    assert_eq!(read_all(media).await.unwrap(), server.wav);
    assert_eq!(server.requests(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn disabled_cache_streams_without_storing_anything() {
    let server = start_server().await;
    let cache = AudioCache::new(
        temp_dir("disabled"),
        direct_client(),
        CacheLimits {
            enabled: false,
            ..CacheLimits::default()
        },
    )
    .unwrap();
    let media = cache
        .open(request(server.url("/bytes/1000"), "test:off"))
        .await
        .unwrap();
    assert!(!media.info.cached);
    assert!(media.info.path.is_none());
    assert_eq!(read_all(media).await.unwrap(), pattern_bytes(1_000));
    assert_eq!(cache.stats().unwrap().entries, 0);
    assert_eq!(
        cache
            .prefetch(request(server.url("/bytes/1000"), "test:off"))
            .await
            .unwrap(),
        PrefetchOutcome::Disabled
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn list_audit_remove_and_clear_manage_the_cache() {
    let server = start_server().await;
    let cache =
        AudioCache::new(temp_dir("manage"), direct_client(), CacheLimits::default()).unwrap();
    fetch_small(&cache, &server, "test:x", 300).await;
    fetch_small(&cache, &server, "test:y", 500).await;
    let list = cache.list().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list.iter().map(|entry| entry.bytes).sum::<u64>(), 800);
    assert!(list
        .iter()
        .all(|entry| !entry.in_use && entry.provider == "test"));

    let audit = cache.audit().unwrap();
    assert_eq!((audit.checked, audit.removed), (2, 0));
    // Same length, different content: only the checksum can detect this.
    let path = cache.entry_path("test:y").unwrap();
    let mut contents = std::fs::read(&path).unwrap();
    contents[10] ^= 0xFF;
    std::fs::write(&path, &contents).unwrap();
    let audit = cache.audit().unwrap();
    assert_eq!(
        (audit.checked, audit.removed, audit.freed_bytes),
        (2, 1, 500)
    );
    assert!(cache.lookup("test:y").is_none());

    assert!(cache.remove("test:x").unwrap());
    assert!(!cache.remove("test:x").unwrap());
    assert_eq!(cache.stats().unwrap().entries, 0);

    fetch_small(&cache, &server, "test:z", 700).await;
    assert_eq!(cache.clear().unwrap(), 700);
    assert_eq!(cache.stats().unwrap().entries, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn startup_removes_leftover_partial_downloads() {
    let dir = temp_dir("startup");
    std::fs::create_dir_all(dir.join("tmp")).unwrap();
    std::fs::write(dir.join("tmp").join("abc.part"), b"leftover").unwrap();
    let cache = AudioCache::new(&dir, direct_client(), CacheLimits::default()).unwrap();
    wait_tmp_empty(&cache).await;
    assert_eq!(cache.stats().unwrap().entries, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn segmented_downloads_are_stored_as_one_file() {
    let server = start_server().await;
    let cache = AudioCache::new(
        temp_dir("segments"),
        direct_client(),
        CacheLimits::default(),
    )
    .unwrap();
    let request = segmented_request(&server, "soundcloud:293", 3);

    let media = cache.open(request.clone()).await.unwrap();
    assert_eq!(
        read_all(media).await.unwrap(),
        server.wav,
        "the parts are written in order"
    );
    wait_cached(&cache, "soundcloud:293").await;
    assert_eq!(
        server.requests(),
        3,
        "only the parts are requested, never the playlist"
    );

    let media = cache.open(request).await.unwrap();
    assert!(media.info.cached, "the second play comes from the cache");
    assert_eq!(read_all(media).await.unwrap(), server.wav);
    assert_eq!(
        server.requests(),
        3,
        "only the three parts were ever requested"
    );
    let listed = cache.list().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].extension, "mp4");
    assert_eq!(listed[0].bytes, server.wav.len() as u64);
}

#[tokio::test(flavor = "multi_thread")]
async fn segmented_downloads_are_streamed_when_the_cache_is_off() {
    let server = start_server().await;
    let limits = CacheLimits {
        enabled: false,
        ..CacheLimits::default()
    };
    let cache = AudioCache::new(temp_dir("segments-off"), direct_client(), limits).unwrap();
    let media = cache
        .open(segmented_request(&server, "soundcloud:293", 3))
        .await
        .unwrap();
    assert!(!media.info.cached);
    assert_eq!(read_all(media).await.unwrap(), server.wav);
    assert_eq!(cache.stats().unwrap().entries, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_broken_part_leaves_no_entry() {
    let server = start_server().await;
    let cache = AudioCache::new(
        temp_dir("segments-broken"),
        direct_client(),
        CacheLimits::default(),
    )
    .unwrap();
    let mut request = segmented_request(&server, "soundcloud:broken", 3);
    request.segments[1] = server.url("/missing");
    let media = cache.open(request).await.unwrap();
    let error = read_all(media).await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    assert!(error.to_string().contains("/missing"), "{error}");
    wait_tmp_empty(&cache).await;
    assert_eq!(cache.stats().unwrap().entries, 0);
}
