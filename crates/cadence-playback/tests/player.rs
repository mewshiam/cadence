//! End-to-end tests of the player: a WAV served by a local HTTP server is downloaded
//! through the cache, decoded, encoded as Opus and paced to a recording voice sink.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::{header, StatusCode};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use cadence_cache::{AudioCache, CacheLimits};
use cadence_core::{
    Actor, CommandSettings, PlaybackStatus, ProviderKind, ProviderSettings, RadioStation,
    RepeatMode, Role, Track,
};
use cadence_net::MediaHttpClient;
use cadence_playback::{
    AddOutcome, CommandHandler, EndReason, Player, PlayerCommand, PlayerDeps, PlayerEvent,
    PlayerSettings, RecordingSink, Source,
};
use cadence_providers::ProviderRegistry;
use cadence_storage::Storage;
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use tokio::task::JoinHandle;

fn temp_dir(name: &str) -> PathBuf {
    let unique = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "playback-{name}-{}-{}",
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

/// A 48 kHz stereo 16-bit WAV holding `seconds` of a quiet 440 Hz sine.
fn wav_bytes(seconds: u64) -> Vec<u8> {
    let count = 48_000 * seconds as usize;
    let samples: Vec<i16> = (0..count)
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
    base: String,
    requests: Arc<AtomicUsize>,
}

impl Server {
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }
}

async fn start_server() -> Server {
    let requests = Arc::new(AtomicUsize::new(0));
    let wav = Arc::new(wav_bytes(3));
    let long = Arc::new(wav_bytes(7));
    let count = {
        let requests = requests.clone();
        move || requests.fetch_add(1, Ordering::SeqCst)
    };
    let app = Router::new()
        .route(
            "/tone.wav",
            get({
                let count = count.clone();
                let wav = wav.clone();
                move || {
                    count();
                    let wav = wav.clone();
                    async move { ([(header::CONTENT_TYPE, "audio/wav")], wav.as_ref().clone()) }
                }
            }),
        )
        // A live-looking stream: no content length, the body arrives in pieces.
        .route(
            "/radio",
            get({
                let count = count.clone();
                let long = long.clone();
                move || {
                    count();
                    let long = long.clone();
                    async move {
                        let pieces = long
                            .chunks(16_384)
                            .map(|piece| Ok::<_, std::io::Error>(piece.to_vec()))
                            .collect::<Vec<_>>();
                        Response::builder()
                            .header(header::CONTENT_TYPE, "audio/mpeg")
                            .body(axum::body::Body::from_stream(futures::stream::iter(pieces)))
                            .unwrap()
                    }
                }
            }),
        )
        .route(
            "/missing.wav",
            get({
                let count = count.clone();
                move || {
                    count();
                    async move { StatusCode::NOT_FOUND }
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Server { base, requests }
}

struct Rig {
    player: Player,
    sink: Arc<RecordingSink>,
    storage: Arc<Storage>,
    cache: Arc<AudioCache>,
    registry: Arc<RwLock<ProviderRegistry>>,
    server: Server,
    task: JoinHandle<()>,
}

impl Rig {
    async fn shutdown(self) {
        self.player.send(PlayerCommand::Shutdown).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), self.task)
            .await
            .expect("the player task did not stop")
            .unwrap();
    }
}

fn track(url: String, title: &str, seconds: u64) -> Track {
    Track {
        id: format!("id-{title}"),
        provider: ProviderKind::Direct,
        title: title.to_string(),
        artist: String::new(),
        album: None,
        duration_ms: seconds * 1000,
        url,
        artwork_url: None,
        live: false,
        content_type: Some("audio/wav".into()),
    }
}

async fn rig(name: &str, settings: PlayerSettings) -> Rig {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_test_writer()
        .try_init();
    let server = start_server().await;
    let storage = Arc::new(Storage::open_in_memory().await.unwrap());
    let client = Arc::new(
        MediaHttpClient::new(&cadence_core::ProxySettings {
            enabled: false,
            ..cadence_core::ProxySettings::default()
        })
        .unwrap()
        .without_ssrf_check(),
    );
    let registry = Arc::new(RwLock::new(ProviderRegistry::new(
        client.clone(),
        &ProviderSettings::default(),
    )));
    let cache = Arc::new(AudioCache::new(temp_dir(name), client, CacheLimits::default()).unwrap());
    let sink = Arc::new(RecordingSink::new(true));
    let (player, task) = Player::spawn(PlayerDeps {
        storage: storage.clone(),
        registry: registry.clone(),
        cache: cache.clone(),
        sink: sink.clone(),
        settings,
    });
    Rig {
        player,
        sink,
        storage,
        cache,
        registry,
        server,
        task,
    }
}

async fn wait_for(timeout: Duration, what: &str, condition: impl Fn() -> bool) {
    let begun = Instant::now();
    while !condition() {
        assert!(begun.elapsed() < timeout, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

type Events = tokio::sync::broadcast::Receiver<PlayerEvent>;

/// The next event that is not a queue listing change.
async fn next_signal(events: &mut Events) -> PlayerEvent {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(15), events.recv())
            .await
            .expect("no player event")
            .expect("event channel closed");
        if !matches!(event, PlayerEvent::QueueChanged) {
            return event;
        }
    }
}

fn played_ms(event: &PlayerEvent) -> u64 {
    match event {
        PlayerEvent::TrackFinished { played_ms, .. } => *played_ms,
        other => panic!("not a finished event: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_is_cached_and_played_in_real_time() {
    let rig = rig("cache", PlayerSettings::default()).await;
    let mut events = rig.player.subscribe();
    let tone = track(rig.server.url("/tone.wav"), "Tone", 3);
    let begun = Instant::now();
    let outcome = rig
        .player
        .queue_add(tone.clone(), Some("uid-1".into()), Some("Ann".into()))
        .await
        .unwrap();
    assert_eq!(outcome, AddOutcome::Started);
    wait_for(Duration::from_secs(5), "playback to start", || {
        rig.player.state().status == PlaybackStatus::Playing
    })
    .await;
    assert_eq!(
        rig.player.state().track.as_ref().map(Track::key),
        Some(tone.key())
    );
    assert!(
        !rig.player.state().from_cache,
        "the first play downloads the file"
    );
    assert_eq!(
        next_signal(&mut events).await,
        PlayerEvent::TrackStarted {
            track: tone.clone(),
            source: Source::Queue,
            requested_by_name: Some("Ann".into()),
            from_cache: false
        }
    );

    let finished = next_signal(&mut events).await;
    assert_eq!(
        finished,
        PlayerEvent::TrackFinished {
            track: tone.clone(),
            played_ms: played_ms(&finished),
            reason: EndReason::Completed
        }
    );
    assert!(
        (2_900..=3_100).contains(&played_ms(&finished)),
        "played {}",
        played_ms(&finished)
    );
    assert!(
        begun.elapsed() >= Duration::from_millis(2_900),
        "three seconds of audio cannot take less than three seconds"
    );
    assert_eq!(rig.player.state().status, PlaybackStatus::Stopped);
    assert_eq!(rig.sink.end_count(), 1);
    let frames = rig.sink.frame_count();
    assert!(
        (148..=152).contains(&frames),
        "{frames} frames for three seconds of audio"
    );
    let times = rig.sink.arrival_times();
    assert!(
        times[50] >= Duration::from_millis(950) && times[50] <= Duration::from_millis(1_350),
        "frame 50 after {:?}",
        times[50]
    );
    assert!(
        times[frames - 1] >= Duration::from_millis(2_850),
        "last frame after {:?}",
        times[frames - 1]
    );
    assert!(
        rig.sink.max_frame_size() <= 1_275,
        "Opus packets are at most 1275 bytes"
    );

    let history = rig.storage.history(10).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].track.key(), tone.key());
    assert!(
        (2.9..=3.1).contains(&history[0].played_seconds),
        "played {} s",
        history[0].played_seconds
    );
    assert_eq!(history[0].requested_by.as_deref(), Some("uid-1"));
    assert_eq!(rig.cache.stats().unwrap().entries, 1);
    assert_eq!(rig.server.requests(), 1);

    // The second play comes from the cache: no request, no download.
    let outcome = rig
        .player
        .queue_add(tone.clone(), Some("uid-2".into()), Some("Bob".into()))
        .await
        .unwrap();
    assert_eq!(outcome, AddOutcome::Started);
    let started = next_signal(&mut events).await;
    assert_eq!(
        started,
        PlayerEvent::TrackStarted {
            track: tone.clone(),
            source: Source::Queue,
            requested_by_name: Some("Bob".into()),
            from_cache: true
        }
    );
    assert_eq!(rig.server.requests(), 1);
    assert!(rig.player.state().from_cache);
    rig.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_seek_and_skip_control_the_stream() {
    let rig = rig("control", PlayerSettings::default()).await;
    let mut events = rig.player.subscribe();
    let tone = track(rig.server.url("/tone.wav"), "Tone", 3);
    rig.player
        .queue_add(tone.clone(), None, None)
        .await
        .unwrap();
    wait_for(Duration::from_secs(5), "playback to start", || {
        rig.player.state().position_ms >= 300
    })
    .await;
    assert_eq!(rig.player.state().status, PlaybackStatus::Playing);
    assert!(matches!(
        next_signal(&mut events).await,
        PlayerEvent::TrackStarted { .. }
    ));

    rig.player.pause().await;
    wait_for(Duration::from_secs(2), "the pause", || {
        rig.player.state().status == PlaybackStatus::Paused
    })
    .await;
    let paused_at = rig.player.state().position_ms;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let still = rig.player.state().position_ms;
    assert!(
        still.abs_diff(paused_at) <= 40,
        "position moved from {paused_at} to {still} while paused"
    );
    let frames_while_paused = rig.sink.frame_count();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        rig.sink.frame_count(),
        frames_while_paused,
        "no audio is sent while paused"
    );

    rig.player.resume().await;
    wait_for(Duration::from_secs(2), "the resume", || {
        rig.player.state().position_ms >= paused_at + 200
    })
    .await;
    assert_eq!(rig.player.state().status, PlaybackStatus::Playing);

    rig.player.seek(2_500).await.unwrap();
    wait_for(Duration::from_secs(3), "the seek", || {
        rig.player.state().position_ms >= 2_500
    })
    .await;
    assert!(
        rig.player.state().position_ms < 2_900,
        "seek landed at {}",
        rig.player.state().position_ms
    );
    // The seek restarts the same track: its new start is announced before anything else.
    assert!(
        matches!(next_signal(&mut events).await, PlayerEvent::TrackStarted { track, .. } if track.key() == tone.key())
    );

    rig.player.skip().await;
    let finished = next_signal(&mut events).await;
    assert!(
        matches!(&finished, PlayerEvent::TrackFinished { reason: EndReason::Skipped, played_ms, .. } if *played_ms >= 2_500),
        "{finished:?}"
    );
    wait_for(Duration::from_secs(2), "the stop", || {
        rig.player.state().status == PlaybackStatus::Stopped
    })
    .await;
    let frames_after_skip = rig.sink.frame_count();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        rig.sink.frame_count() <= frames_after_skip + 1,
        "frames kept arriving after the skip"
    );
    assert_eq!(rig.storage.history(10).await.unwrap().len(), 1);
    rig.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_queue_advances_and_repeats() {
    let mut settings = PlayerSettings::default();
    settings.radio.auto_dj = false;
    let rig = rig("queue", settings).await;
    let mut events = rig.player.subscribe();
    let first = track(rig.server.url("/tone.wav"), "First", 3);
    let second = track(rig.server.url("/tone.wav"), "Second", 3);
    assert_eq!(
        rig.player
            .queue_add(first.clone(), Some("uid-1".into()), Some("Ann".into()))
            .await
            .unwrap(),
        AddOutcome::Started
    );
    assert_eq!(
        rig.player
            .queue_add(second.clone(), Some("uid-2".into()), Some("Bob".into()))
            .await
            .unwrap(),
        AddOutcome::Queued { position: 1 }
    );
    wait_for(Duration::from_secs(5), "the first track", || {
        rig.player.state().track.as_ref().map(Track::key) == Some(first.key())
    })
    .await;
    assert_eq!(
        next_signal(&mut events).await,
        PlayerEvent::TrackStarted {
            track: first.clone(),
            source: Source::Queue,
            requested_by_name: Some("Ann".into()),
            from_cache: false
        }
    );

    rig.player.set_repeat(RepeatMode::Queue);
    wait_for(Duration::from_secs(10), "the second track to start", || {
        rig.player.state().track.as_ref().map(Track::key) == Some(second.key())
    })
    .await;
    let finished = next_signal(&mut events).await;
    assert_eq!(
        finished,
        PlayerEvent::TrackFinished {
            track: first.clone(),
            played_ms: played_ms(&finished),
            reason: EndReason::Completed
        }
    );
    // Repeat-all puts the finished track back at the end of the queue.
    assert_eq!(rig.player.state().queue.len(), 1);
    assert_eq!(rig.player.state().queue[0].track.key(), first.key());
    // The next track was downloaded ahead of time (prefetch), so it starts from the cache.
    assert_eq!(
        next_signal(&mut events).await,
        PlayerEvent::TrackStarted {
            track: second.clone(),
            source: Source::Queue,
            requested_by_name: Some("Bob".into()),
            from_cache: true
        }
    );

    rig.player.set_repeat(RepeatMode::Off);
    // Repeat-all put the first track back, so it plays again after the second one.
    wait_for(
        Duration::from_secs(10),
        "the repeated track to play",
        || rig.player.state().track.as_ref().map(Track::key) == Some(first.key()),
    )
    .await;
    let finished = next_signal(&mut events).await;
    assert_eq!(
        finished,
        PlayerEvent::TrackFinished {
            track: second.clone(),
            played_ms: played_ms(&finished),
            reason: EndReason::Completed
        }
    );
    assert_eq!(
        next_signal(&mut events).await,
        PlayerEvent::TrackStarted {
            track: first.clone(),
            source: Source::Queue,
            requested_by_name: Some("Ann".into()),
            from_cache: true
        }
    );
    assert_eq!(rig.server.requests(), 2, "each track was downloaded once (the second one ahead of time); the repeated track adds no request");
    assert!(
        rig.player.state().queue.is_empty(),
        "nothing waits once the repeated track plays"
    );

    rig.player.stop().await;
    wait_for(Duration::from_secs(2), "the stop", || {
        rig.player.state().track.is_none()
    })
    .await;
    let history = rig.storage.history(10).await.unwrap();
    assert_eq!(
        history
            .iter()
            .map(|entry| entry.track.title.clone())
            .collect::<Vec<_>>(),
        ["First", "Second", "First"]
    );
    rig.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn radio_auto_dj_plays_when_the_queue_is_empty() {
    let mut settings = PlayerSettings::default();
    settings.radio.auto_dj = true;
    settings.radio.auto_dj_station = "test".into();
    let rig = rig("radio", settings).await;
    let station = RadioStation {
        id: "test".into(),
        name: "Test FM".into(),
        url: rig.server.url("/radio"),
        genre: "indie".into(),
        notes: String::new(),
        added_at: None,
    };
    rig.storage.radio_save(&station).await.unwrap();
    let mut events = rig.player.subscribe();
    let tone = track(rig.server.url("/tone.wav"), "Tone", 3);
    rig.player
        .queue_add(tone.clone(), None, None)
        .await
        .unwrap();
    assert_eq!(
        next_signal(&mut events).await,
        PlayerEvent::TrackStarted {
            track: tone.clone(),
            source: Source::Queue,
            requested_by_name: None,
            from_cache: false
        }
    );
    wait_for(Duration::from_secs(15), "the radio to start", || {
        rig.player
            .state()
            .radio
            .as_ref()
            .map(|station| station.name.as_str())
            == Some("Test FM")
            && rig.player.state().status == PlaybackStatus::Playing
    })
    .await;
    assert!(rig.player.state().track.as_ref().unwrap().live);
    let finished = next_signal(&mut events).await;
    assert_eq!(
        finished,
        PlayerEvent::TrackFinished {
            track: tone.clone(),
            played_ms: played_ms(&finished),
            reason: EndReason::Completed
        }
    );
    let saved = rig.storage.radio_station("test").await.unwrap();
    assert_eq!(
        next_signal(&mut events).await,
        PlayerEvent::RadioStarted(saved.clone())
    );
    let radio_track = next_signal(&mut events).await;
    assert!(
        matches!(
            &radio_track,
            PlayerEvent::TrackStarted {
                source: Source::Radio,
                from_cache: false,
                ..
            }
        ),
        "{radio_track:?}"
    );
    let before = rig.sink.frame_count();
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(
        rig.sink.frame_count() >= before + 20,
        "the radio stream sends audio"
    );
    assert_eq!(
        rig.cache.stats().unwrap().entries,
        1,
        "live streams are never cached"
    );

    // A requested track takes over from the radio.
    let again = track(rig.server.url("/tone.wav"), "Again", 3);
    assert_eq!(
        rig.player
            .queue_add(again.clone(), None, None)
            .await
            .unwrap(),
        AddOutcome::Started
    );
    wait_for(Duration::from_secs(5), "the track to take over", || {
        rig.player.state().track.as_ref().map(Track::key) == Some(again.key())
    })
    .await;
    assert!(rig.player.state().radio.is_none());
    rig.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn broken_tracks_are_reported_and_do_not_hang() {
    let rig = rig("broken", PlayerSettings::default()).await;
    let mut events = rig.player.subscribe();
    for index in 1..=4 {
        let broken = track(
            rig.server.url("/missing.wav"),
            &format!("Broken {index}"),
            60,
        );
        rig.player.queue_add(broken, None, None).await.unwrap();
    }
    wait_for(
        Duration::from_secs(15),
        "the failures to be reported",
        || {
            rig.player.state().last_error.is_some()
                && rig.player.state().status == PlaybackStatus::Stopped
        },
    )
    .await;
    let mut failures = 0;
    let mut stopped_message = false;
    while let Ok(event) = events.try_recv() {
        match event {
            PlayerEvent::TrackFinished {
                reason: EndReason::Failed,
                ..
            } => failures += 1,
            PlayerEvent::Error(message) if message.contains("tracks in a row") => {
                stopped_message = true
            }
            _ => {}
        }
    }
    assert_eq!(
        failures, 3,
        "three broken tracks are reported before the player gives up"
    );
    assert!(stopped_message, "the player says why it stopped trying");
    assert!(rig
        .player
        .state()
        .last_error
        .as_deref()
        .unwrap()
        .contains("could not be played"));
    assert_eq!(
        rig.player.state().queue.len(),
        1,
        "the rest of the queue is kept"
    );
    assert_eq!(rig.sink.frame_count(), 0);
    assert!(
        rig.storage.history(10).await.unwrap().is_empty(),
        "tracks nobody heard do not count as played"
    );
    assert_eq!(
        rig.server.requests(),
        6,
        "each broken track is tried twice before it is reported"
    );

    // Queue rules are enforced before anything reaches the decoder.
    rig.player.queue_clear().await.unwrap();
    let mut settings = PlayerSettings::default();
    settings.queue.max_length = 1;
    rig.player.update_settings(settings);
    assert_eq!(
        rig.player
            .queue_add(track(rig.server.url("/tone.wav"), "Tone", 3), None, None)
            .await
            .unwrap(),
        AddOutcome::Started
    );
    assert_eq!(
        rig.player
            .queue_add(track(rig.server.url("/tone.wav"), "Other", 3), None, None)
            .await
            .unwrap(),
        AddOutcome::Queued { position: 1 }
    );
    let error = rig
        .player
        .queue_add(track(rig.server.url("/tone.wav"), "Third", 3), None, None)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("queue is full"), "{error}");
    rig.player.update_settings(PlayerSettings::default());
    let error = rig
        .player
        .queue_add(track(rig.server.url("/tone.wav"), "Other", 3), None, None)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("already in the queue"),
        "{error}"
    );
    rig.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_commands_follow_the_roles() {
    let rig = rig("chat", PlayerSettings::default()).await;
    let handler = Arc::new(CommandHandler::new(
        rig.player.clone(),
        rig.storage.clone(),
        rig.registry.clone(),
        rig.cache.clone(),
        CommandSettings::default(),
    ));
    let mut roles = Role::built_ins();
    roles[0].ts_server_groups = vec![6];
    let listener = Actor::teamspeak("Ann", "uid-ann", 7, vec![], &roles);
    let admin = Actor::teamspeak("Admin", "uid-admin", 8, vec![6], &roles);
    assert!(
        admin.is_admin,
        "the administrator role is mapped to a server group"
    );
    assert!(handler.handle(&listener, "!ping", "channel").await[0].starts_with("Pong! Uptime:"));
    assert_eq!(
        handler.handle(&listener, "hello", "channel").await,
        Vec::<String>::new()
    );
    assert_eq!(
        handler.handle(&listener, "!skip", "channel").await,
        ["Nothing is playing."]
    );
    let reply = handler
        .handle(
            &listener,
            &format!("!play {}", rig.server.url("/tone.wav")),
            "channel",
        )
        .await;
    assert_eq!(reply, ["Playing now."]);
    wait_for(Duration::from_secs(5), "playback to start", || {
        rig.player.state().status == PlaybackStatus::Playing
    })
    .await;
    let denied = handler.handle(&listener, "!volume 50", "channel").await;
    assert!(denied[0].starts_with("You cannot do that"), "{denied:?}");
    assert_eq!(
        handler.handle(&admin, "!volume 50", "channel").await,
        ["Volume is now 50%."]
    );
    assert_eq!(rig.player.state().volume, 50);
    let queue = handler.handle(&listener, "!queue", "channel").await;
    assert!(queue[0].starts_with("Playing: tone"), "{queue:?}");
    let now_playing = handler.handle(&listener, "!np", "channel").await;
    assert!(
        now_playing[0].starts_with("Now playing: tone [0:0"),
        "{now_playing:?}"
    );
    let help = handler
        .handle(&listener, "!help", "channel")
        .await
        .join("\n");
    assert!(
        help.contains("!play") && help.contains("!skip") && !help.contains("!volume"),
        "{help}"
    );
    assert_eq!(handler.handle(&listener, "!help radio", "channel").await[0], "Radio: !radio list, !radio play <name>, !radio stop, !radio add <name> <url>, !radio remove <name>.");
    assert_eq!(
        handler.handle(&listener, "!radio list", "channel").await,
        ["No radio stations saved. Add one with !radio add <name> <url>."]
    );
    let saved = handler
        .handle(
            &admin,
            "!radio add Jazz https://stream.example.com/jazz",
            "channel",
        )
        .await;
    assert!(
        saved[0].starts_with("Saved the radio station Jazz (jazz-"),
        "{saved:?}"
    );
    assert!(
        handler.handle(&admin, "!radio add Jazz", "channel").await[0].contains("usage"),
        "a station needs a URL"
    );
    assert_eq!(
        handler.handle(&listener, "!radio", "channel").await.len(),
        2
    );
    assert!(handler
        .handle(
            &listener,
            "!radio add Rock https://stream.example.com/rock",
            "channel"
        )
        .await[0]
        .starts_with("You cannot do that"));

    // A listener's skip is a vote; alone in the channel, one vote is enough.
    rig.player.set_listeners(1);
    wait_for(Duration::from_secs(2), "the listener count", || {
        rig.player.state().listeners == 1
    })
    .await;
    let vote = handler.handle(&listener, "!skip", "channel").await;
    assert!(vote[0].contains("vote to skip passed"), "{vote:?}");
    wait_for(Duration::from_secs(3), "the skip", || {
        rig.player.state().status == PlaybackStatus::Stopped
    })
    .await;
    rig.shutdown().await;
}

/// A clip file of `seconds` in its own temporary directory.
fn clip_file(name: &str, seconds: u64) -> PathBuf {
    let dir = temp_dir(&format!("clip-{name}"));
    let path = dir.join(format!("{name}.wav"));
    std::fs::write(&path, wav_bytes(seconds)).unwrap();
    path
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_clip_plays_over_the_track_and_the_track_continues() {
    let rig = rig("clip", PlayerSettings::default()).await;
    let mut events = rig.player.subscribe();
    let ding = clip_file("ding", 1);

    let tone = track(rig.server.url("/tone.wav"), "Tone", 3);
    rig.player
        .queue_add(tone.clone(), None, Some("Ann".into()))
        .await
        .unwrap();
    wait_for(Duration::from_secs(5), "the track to start", || {
        rig.player.state().status == PlaybackStatus::Playing
    })
    .await;
    wait_for(Duration::from_secs(3), "half a second of the track", || {
        rig.player.state().position_ms >= 500
    })
    .await;
    let before = rig.player.state().position_ms;
    let frames_before = rig.sink.frame_count();

    rig.player
        .play_clip(&ding, "Ding", 100, true)
        .await
        .unwrap();
    wait_for(Duration::from_secs(3), "the clip to start", || {
        rig.player.state().clip.is_some()
    })
    .await;
    {
        let state = rig.player.state();
        assert_eq!(
            state.clip.as_ref().map(|clip| clip.name.as_str()),
            Some("Ding")
        );
        assert_eq!(state.clip.as_ref().map(|clip| clip.queued), Some(0));
        // Held for the clip, not paused.
        assert_eq!(state.status, PlaybackStatus::Playing);
        assert_eq!(state.track.as_ref().map(Track::key), Some(tone.key()));
    }
    tokio::time::sleep(Duration::from_millis(600)).await;
    let during = rig.player.state().position_ms;
    assert!(
        during <= before + 120,
        "the track kept playing during the clip: {before} -> {during}"
    );
    assert_eq!(
        rig.player
            .state()
            .clip
            .as_ref()
            .map(|clip| clip.name.as_str()),
        Some("Ding")
    );

    wait_for(Duration::from_secs(5), "the clip to end", || {
        rig.player.state().clip.is_none()
    })
    .await;
    let clip_frames = rig.sink.frame_count() - frames_before;
    // One second of audio is fifty frames.
    assert!(
        (45..=56).contains(&clip_frames),
        "the clip sent {clip_frames} frames"
    );

    // The clip was announced, then the track finished in full, not earlier.
    let started = next_signal(&mut events).await;
    assert!(
        matches!(started, PlayerEvent::TrackStarted { .. }),
        "{started:?}"
    );
    let started = next_signal(&mut events).await;
    assert_eq!(
        started,
        PlayerEvent::ClipStarted {
            name: "Ding".into()
        }
    );
    let finished = next_signal(&mut events).await;
    assert_eq!(
        finished,
        PlayerEvent::ClipFinished {
            name: "Ding".into(),
            error: None,
        }
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        rig.player.state().position_ms > during,
        "the track did not continue after the clip"
    );
    let finished = next_signal(&mut events).await;
    assert_eq!(
        finished,
        PlayerEvent::TrackFinished {
            track: tone.clone(),
            played_ms: played_ms(&finished),
            reason: EndReason::Completed
        }
    );
    assert!(
        (2_900..=3_100).contains(&played_ms(&finished)),
        "played {}",
        played_ms(&finished)
    );
    assert_eq!(rig.player.state().clip, None);
    rig.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clips_are_queued_in_order_and_a_missing_file_is_reported() {
    let rig = rig("clip-queue", PlayerSettings::default()).await;
    let mut events = rig.player.subscribe();
    let first = clip_file("first", 1);
    let second = clip_file("second", 1);
    let missing = clip_file("missing", 1);
    std::fs::remove_file(&missing).unwrap();

    // Nothing plays: the clips are the whole output.
    rig.player
        .play_clip(&first, "One", 100, false)
        .await
        .unwrap();
    rig.player
        .play_clip(&second, "Two", 100, false)
        .await
        .unwrap();
    wait_for(Duration::from_secs(3), "the first clip", || {
        rig.player
            .state()
            .clip
            .as_ref()
            .map(|clip| clip.name.as_str())
            == Some("One")
    })
    .await;
    assert_eq!(
        rig.player.state().clip.as_ref().map(|clip| clip.queued),
        Some(1),
        "the second clip waits"
    );
    assert_eq!(rig.player.state().status, PlaybackStatus::Stopped);

    let started = next_signal(&mut events).await;
    assert_eq!(started, PlayerEvent::ClipStarted { name: "One".into() });
    let finished = next_signal(&mut events).await;
    assert_eq!(
        finished,
        PlayerEvent::ClipFinished {
            name: "One".into(),
            error: None,
        }
    );
    let started = next_signal(&mut events).await;
    assert_eq!(started, PlayerEvent::ClipStarted { name: "Two".into() });

    // A file that cannot be opened fails its own request and is skipped.
    let error = rig
        .player
        .play_clip(&missing, "Missing", 100, false)
        .await
        .expect_err("a missing clip file is an error");
    assert!(error.to_string().contains("Missing"), "{error}");
    wait_for(Duration::from_secs(6), "every clip to end", || {
        rig.player.state().clip.is_none()
    })
    .await;
    let finished = next_signal(&mut events).await;
    assert_eq!(
        finished,
        PlayerEvent::ClipFinished {
            name: "Two".into(),
            error: None,
        }
    );
    assert!(rig
        .player
        .state()
        .last_error
        .as_deref()
        .unwrap_or("")
        .contains("Missing"));
    assert_eq!(rig.player.state().status, PlaybackStatus::Stopped);
    rig.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pause_during_a_clip_outlasts_the_clip() {
    let rig = rig("clip-pause", PlayerSettings::default()).await;
    let ding = clip_file("ding", 1);

    let tone = track(rig.server.url("/tone.wav"), "Tone", 3);
    rig.player
        .queue_add(tone.clone(), None, None)
        .await
        .unwrap();
    wait_for(Duration::from_secs(5), "the track to start", || {
        rig.player.state().status == PlaybackStatus::Playing
    })
    .await;
    rig.player
        .play_clip(&ding, "Ding", 100, true)
        .await
        .unwrap();
    wait_for(Duration::from_secs(3), "the clip", || {
        rig.player.state().clip.is_some()
    })
    .await;
    rig.player.pause().await;
    wait_for(Duration::from_secs(5), "the clip to end", || {
        rig.player.state().clip.is_none()
    })
    .await;
    assert_eq!(rig.player.state().status, PlaybackStatus::Paused);
    let paused_at = rig.player.state().position_ms;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(rig.player.state().position_ms, paused_at);

    // Resuming during a clip continues the track once the clip is over.
    rig.player
        .play_clip(&ding, "Ding", 100, true)
        .await
        .unwrap();
    wait_for(Duration::from_secs(3), "the second clip", || {
        rig.player.state().clip.is_some()
    })
    .await;
    assert_eq!(rig.player.state().status, PlaybackStatus::Paused);
    rig.player.resume().await;
    wait_for(
        Duration::from_secs(2),
        "the track to continue after the clip",
        || rig.player.state().status == PlaybackStatus::Playing,
    )
    .await;
    let resumed = rig.player.state().position_ms;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        rig.player.state().position_ms <= resumed + 120,
        "the track played over the clip"
    );
    wait_for(Duration::from_secs(5), "the clip to end", || {
        rig.player.state().clip.is_none()
    })
    .await;
    wait_for(Duration::from_secs(6), "the track to finish", || {
        rig.player.state().status == PlaybackStatus::Stopped
    })
    .await;
    rig.shutdown().await;
}
