//! The playback actor.
//!
//! The player owns the queue, the current track and the decoder/encoder pipeline. It takes
//! commands over an mpsc channel, publishes a [`PlayerState`] snapshot on a watch channel and
//! announces [`PlayerEvent`]s on a broadcast channel. Decoding runs on a blocking thread
//! (see [`crate::pump`]); a pacer task hands the encoded frames to the [`VoiceSink`] at a
//! real-time pace of one 20 ms frame every 20 ms.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cadence_audio::StreamMediaSource;
use cadence_cache::AudioCache;
use cadence_core::{
    format_duration, AudioSettings, AutomationSettings, Error, PlaybackStatus, QueueEntry,
    QueueSettings, RadioSettings, RadioStation, RepeatMode, Result, Track,
};
use cadence_net::hls;
use cadence_providers::{Delivery, ProviderRegistry};
use cadence_storage::queue::NowPlaying;
use cadence_storage::Storage;
use chrono::{DateTime, Utc};
use futures::StreamExt;
use serde::Serialize;
use tokio::sync::{broadcast, mpsc, oneshot, watch, RwLock};
use tokio::task::JoinHandle;

use crate::pump::{spawn_pump, EncoderSettings, PumpSource};
use crate::queue::{check_add, QueueError, QueueManager};
use crate::sink::VoiceSink;

/// Tracks that fail in a row before the player gives up and waits for the user.
const MAX_CONSECUTIVE_FAILURES: u32 = 3;
/// A radio stream that ends sooner than this counts as a failure, not as a station that
/// went off the air.
const MIN_RADIO_UPTIME_MS: u64 = 5_000;
/// Length of one Opus frame.
const FRAME: Duration = Duration::from_millis(20);

/// The settings the player reads; updated while it runs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlayerSettings {
    pub audio: AudioSettings,
    pub queue: QueueSettings,
    pub automation: AutomationSettings,
    pub radio: RadioSettings,
}

/// Snapshot of the player for the dashboard and the chat replies.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct PlayerState {
    pub status: PlaybackStatus,
    pub track: Option<Track>,
    /// Name of the user who asked for the current track, when known.
    pub requested_by_name: Option<String>,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub volume: u8,
    pub repeat: RepeatMode,
    pub shuffle: bool,
    pub queue: Vec<QueueEntry>,
    /// The station playing (Auto-DJ or `!radio`).
    pub radio: Option<RadioStation>,
    /// Other clients in the bot's channel.
    pub listeners: u32,
    pub last_error: Option<String>,
    /// True when the bytes of the current track came from the audio cache.
    pub from_cache: bool,
    pub started_at: Option<DateTime<Utc>>,
    /// The soundboard clip or spoken message playing over the track.
    pub clip: Option<ClipState>,
}

/// A clip that is playing over the current track.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ClipState {
    pub name: String,
    pub started_at: DateTime<Utc>,
    /// Clips waiting behind this one (spoken messages are spoken in order).
    pub queued: usize,
}

impl PlayerState {
    pub fn position(&self) -> String {
        format_duration(self.position_ms)
    }
}

/// How the current track was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Queue,
    Radio,
    History,
    /// Restored after a restart; playback continues where it stopped.
    Restore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EndReason {
    Completed,
    Skipped,
    Stopped,
    Replaced,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum PlayerEvent {
    TrackStarted {
        track: Track,
        source: Source,
        requested_by_name: Option<String>,
        from_cache: bool,
    },
    TrackFinished {
        track: Track,
        played_ms: u64,
        reason: EndReason,
    },
    ClipStarted {
        name: String,
    },
    ClipFinished {
        name: String,
        error: Option<String>,
    },
    QueueChanged,
    RadioStarted(RadioStation),
    RadioStopped,
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase", tag = "result")]
pub enum AddOutcome {
    Started,
    Queued { position: i64 },
}

pub enum PlayerCommand {
    QueueAdd {
        track: Track,
        requested_by: Option<String>,
        requested_by_name: Option<String>,
        reply: Option<oneshot::Sender<Result<AddOutcome>>>,
    },
    QueueAddNext {
        track: Track,
        requested_by: Option<String>,
        requested_by_name: Option<String>,
        reply: Option<oneshot::Sender<Result<AddOutcome>>>,
    },
    QueueRemove {
        position: i64,
        reply: Option<oneshot::Sender<Result<QueueEntry>>>,
    },
    QueueMove {
        from: i64,
        to: i64,
        reply: Option<oneshot::Sender<Result<()>>>,
    },
    QueueClear {
        reply: Option<oneshot::Sender<Result<()>>>,
    },
    QueueShuffle {
        reply: Option<oneshot::Sender<Result<()>>>,
    },
    Pause,
    Resume,
    TogglePause,
    Stop,
    Skip,
    Previous,
    Seek {
        position_ms: u64,
        reply: Option<oneshot::Sender<Result<()>>>,
    },
    SetVolume {
        volume: u8,
        reply: Option<oneshot::Sender<Result<u8>>>,
    },
    SetRepeat(RepeatMode),
    SetShuffle(bool),
    RadioStart {
        station_id: String,
        reply: Option<oneshot::Sender<Result<()>>>,
    },
    RadioStop,
    /// Play a local audio file over the current track (soundboard, text-to-speech).
    PlayClip {
        path: PathBuf,
        name: String,
        /// 0-150, independent of the player volume.
        volume: u8,
        /// Replace a clip that is still playing; otherwise wait behind it.
        interrupt: bool,
        reply: Option<oneshot::Sender<Result<()>>>,
    },
    SetListeners(u32),
    UpdateSettings(PlayerSettings),
    Shutdown,
}

/// Everything the player needs.
pub struct PlayerDeps {
    pub storage: Arc<Storage>,
    pub registry: Arc<RwLock<ProviderRegistry>>,
    pub cache: Arc<AudioCache>,
    pub sink: Arc<dyn VoiceSink>,
    pub settings: PlayerSettings,
}

/// Handle to the player task.
#[derive(Clone)]
pub struct Player {
    commands: mpsc::Sender<PlayerCommand>,
    state: watch::Sender<PlayerState>,
    events: broadcast::Sender<PlayerEvent>,
}

impl Player {
    pub fn spawn(deps: PlayerDeps) -> (Self, JoinHandle<()>) {
        let (commands, command_rx) = mpsc::channel(64);
        let (state, _) = watch::channel(PlayerState::default());
        let (events, _) = broadcast::channel(256);
        let (done_tx, done_rx) = mpsc::channel(16);
        let volume = Arc::new(AtomicU8::new(deps.settings.audio.volume));
        let actor = Actor {
            queue: QueueManager::new(deps.storage.clone()),
            storage: deps.storage,
            registry: deps.registry,
            cache: deps.cache,
            sink: deps.sink,
            settings: deps.settings,
            volume,
            state: state.clone(),
            events: events.clone(),
            done_tx,
            current: None,
            queue_entries: Vec::new(),
            next_session_id: 1,
            consecutive_failures: 0,
            buffering: false,
            radio: None,
            listeners: 0,
            last_error: None,
            tracks_played: 0,
            repeat: RepeatMode::Off,
            shuffle: false,
            from_cache: false,
            clip: None,
            clip_queue: VecDeque::new(),
            pause_pending: false,
        };
        let handle = tokio::spawn(actor.run(command_rx, done_rx));
        (
            Self {
                commands,
                state,
                events,
            },
            handle,
        )
    }

    /// Events: track started/finished, errors, queue and radio changes.
    pub fn subscribe(&self) -> broadcast::Receiver<PlayerEvent> {
        self.events.subscribe()
    }

    pub fn state(&self) -> watch::Ref<'_, PlayerState> {
        self.state.borrow()
    }

    /// Resolves after every state change.
    pub fn watch(&self) -> watch::Receiver<PlayerState> {
        self.state.subscribe()
    }

    pub async fn send(&self, command: PlayerCommand) -> Result<()> {
        self.commands
            .send(command)
            .await
            .map_err(|_| Error::Audio("the player has stopped".into()))
    }

    pub fn try_send(&self, command: PlayerCommand) -> bool {
        self.commands.try_send(command).is_ok()
    }

    /// Add a track to the queue; it starts at once when nothing plays.
    pub async fn queue_add(
        &self,
        track: Track,
        requested_by: Option<String>,
        requested_by_name: Option<String>,
    ) -> Result<AddOutcome> {
        let (tx, rx) = oneshot::channel();
        self.send(PlayerCommand::QueueAdd {
            track,
            requested_by,
            requested_by_name,
            reply: Some(tx),
        })
        .await?;
        rx.await
            .map_err(|_| Error::Audio("the player dropped the request".into()))?
    }

    pub async fn queue_add_next(
        &self,
        track: Track,
        requested_by: Option<String>,
        requested_by_name: Option<String>,
    ) -> Result<AddOutcome> {
        let (tx, rx) = oneshot::channel();
        self.send(PlayerCommand::QueueAddNext {
            track,
            requested_by,
            requested_by_name,
            reply: Some(tx),
        })
        .await?;
        rx.await
            .map_err(|_| Error::Audio("the player dropped the request".into()))?
    }

    pub async fn queue_remove(&self, position: i64) -> Result<QueueEntry> {
        let (tx, rx) = oneshot::channel();
        self.send(PlayerCommand::QueueRemove {
            position,
            reply: Some(tx),
        })
        .await?;
        rx.await
            .map_err(|_| Error::Audio("the player dropped the request".into()))?
    }

    pub async fn queue_move(&self, from: i64, to: i64) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.send(PlayerCommand::QueueMove {
            from,
            to,
            reply: Some(tx),
        })
        .await?;
        rx.await
            .map_err(|_| Error::Audio("the player dropped the request".into()))?
    }

    pub async fn queue_clear(&self) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.send(PlayerCommand::QueueClear { reply: Some(tx) })
            .await?;
        rx.await
            .map_err(|_| Error::Audio("the player dropped the request".into()))?
    }

    pub async fn pause(&self) {
        let _ = self.send(PlayerCommand::Pause).await;
    }

    pub async fn resume(&self) {
        let _ = self.send(PlayerCommand::Resume).await;
    }

    pub async fn stop(&self) {
        let _ = self.send(PlayerCommand::Stop).await;
    }

    pub async fn skip(&self) {
        let _ = self.send(PlayerCommand::Skip).await;
    }

    pub async fn seek(&self, position_ms: u64) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.send(PlayerCommand::Seek {
            position_ms,
            reply: Some(tx),
        })
        .await?;
        rx.await
            .map_err(|_| Error::Audio("the player dropped the request".into()))?
    }

    pub async fn set_volume(&self, volume: u8) -> Result<u8> {
        let (tx, rx) = oneshot::channel();
        self.send(PlayerCommand::SetVolume {
            volume,
            reply: Some(tx),
        })
        .await?;
        rx.await
            .map_err(|_| Error::Audio("the player dropped the request".into()))?
    }

    pub fn set_repeat(&self, mode: RepeatMode) -> bool {
        self.try_send(PlayerCommand::SetRepeat(mode))
    }

    pub fn set_shuffle(&self, enabled: bool) -> bool {
        self.try_send(PlayerCommand::SetShuffle(enabled))
    }

    pub async fn radio_start(&self, station_id: impl Into<String>) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.send(PlayerCommand::RadioStart {
            station_id: station_id.into(),
            reply: Some(tx),
        })
        .await?;
        rx.await
            .map_err(|_| Error::Audio("the player dropped the request".into()))?
    }

    pub async fn radio_stop(&self) {
        let _ = self.send(PlayerCommand::RadioStop).await;
    }

    /// Play a local audio file (a soundboard clip, a spoken message) over the current
    /// track. The track waits while the clip plays and continues afterwards.
    pub async fn play_clip(
        &self,
        path: impl Into<PathBuf>,
        name: impl Into<String>,
        volume: u8,
        interrupt: bool,
    ) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.send(PlayerCommand::PlayClip {
            path: path.into(),
            name: name.into(),
            volume,
            interrupt,
            reply: Some(tx),
        })
        .await?;
        rx.await
            .map_err(|_| Error::Audio("the player dropped the request".into()))?
    }

    pub fn set_listeners(&self, listeners: u32) {
        let _ = self.try_send(PlayerCommand::SetListeners(listeners));
    }

    pub fn update_settings(&self, settings: PlayerSettings) -> bool {
        self.try_send(PlayerCommand::UpdateSettings(settings))
    }
}

// ----- internals -------------------------------------------------------------------------

struct Session {
    id: u64,
    /// Audio the pacer has sent so far, in milliseconds.
    sent_ms: Arc<AtomicU64>,
    alive: watch::Sender<bool>,
    paused: watch::Sender<bool>,
    pump: Option<JoinHandle<()>>,
    pacer: Option<JoinHandle<()>>,
}

impl Session {
    /// Stop the decoder and the pacer; they end on their own, the handles are only detached.
    fn stop(&mut self) -> u64 {
        let _ = self.alive.send(false);
        self.pacer = None;
        self.pump = None;
        self.sent_ms.load(Ordering::SeqCst)
    }
}

struct Current {
    track: Track,
    requested_by: Option<String>,
    requested_by_name: Option<String>,
    source: Source,
    /// Where this run started inside the track (0 unless sought).
    start_ms: u64,
    session: Option<Session>,
    /// Position while no session runs (restored after a restart).
    idle_position_ms: u64,
    started_at: DateTime<Utc>,
    /// 0 for the first attempt to play the track, 1 for the automatic retry.
    attempt: u32,
}

impl Current {
    fn position_ms(&self) -> u64 {
        match &self.session {
            Some(session) => self.start_ms + session.sent_ms.load(Ordering::Relaxed),
            None => self.start_ms + self.idle_position_ms,
        }
    }

    fn is_paused(&self) -> bool {
        self.session
            .as_ref()
            .is_none_or(|session| *session.paused.borrow())
    }
}

/// What a pacer task reports back, in order: the first frame, then the end of the session.
enum PacerEvent {
    /// The first audio frame was handed to the sink: the track is really playing.
    Started {
        id: u64,
    },
    Done(SessionDone),
}

struct SessionDone {
    id: u64,
    sent_ms: u64,
    /// The decoder reached the end of the track (false when the session was stopped).
    completed: bool,
    /// The decoder or the download failed.
    error: Option<Error>,
}

/// A soundboard clip or a spoken message playing over the current track.
struct Clip {
    name: String,
    started_at: DateTime<Utc>,
    session: Session,
    /// The current track was paused for the clip and continues when it is over.
    holds_main: bool,
}

/// A clip waiting for the one that plays.
struct QueuedClip {
    path: PathBuf,
    name: String,
    volume: u8,
    reply: Option<oneshot::Sender<Result<()>>>,
}

/// How a track is started.
struct Start {
    track: Track,
    start_ms: u64,
    requested_by: Option<String>,
    requested_by_name: Option<String>,
    source: Source,
    /// The track that is replaced is the same one (seek, resume after a restart, a retry):
    /// it is not recorded and no "replaced" event is sent for it.
    same_track: bool,
    attempt: u32,
}

struct Actor {
    storage: Arc<Storage>,
    registry: Arc<RwLock<ProviderRegistry>>,
    cache: Arc<AudioCache>,
    sink: Arc<dyn VoiceSink>,
    queue: QueueManager,
    settings: PlayerSettings,
    volume: Arc<AtomicU8>,
    state: watch::Sender<PlayerState>,
    events: broadcast::Sender<PlayerEvent>,
    done_tx: mpsc::Sender<PacerEvent>,
    current: Option<Current>,
    queue_entries: Vec<QueueEntry>,
    next_session_id: u64,
    consecutive_failures: u32,
    buffering: bool,
    radio: Option<RadioStation>,
    listeners: u32,
    last_error: Option<String>,
    tracks_played: u64,
    repeat: RepeatMode,
    shuffle: bool,
    from_cache: bool,
    clip: Option<Clip>,
    clip_queue: VecDeque<QueuedClip>,
    /// Pause requested while the current track was still being opened.
    pause_pending: bool,
}

impl Actor {
    async fn run(
        mut self,
        mut commands: mpsc::Receiver<PlayerCommand>,
        mut done_rx: mpsc::Receiver<PacerEvent>,
    ) {
        self.restore().await;
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                command = commands.recv() => {
                    match command {
                        Some(PlayerCommand::Shutdown) | None => break,
                        Some(command) => self.handle(command).await,
                    }
                }
                Some(event) = done_rx.recv() => match event {
                    PacerEvent::Started { id } => self.session_started(id),
                    PacerEvent::Done(done) => self.session_done(done).await,
                },
                _ = tick.tick() => self.publish(),
            }
        }
        self.shutdown().await;
    }

    // ----- state -------------------------------------------------------------------------

    fn status(&self) -> PlaybackStatus {
        if self.buffering {
            return PlaybackStatus::Buffering;
        }
        match &self.current {
            None => PlaybackStatus::Stopped,
            // Held for a clip: not paused as far as the user is concerned.
            Some(_) if self.clip.as_ref().is_some_and(|clip| clip.holds_main) => {
                PlaybackStatus::Playing
            }
            Some(current) if current.is_paused() => PlaybackStatus::Paused,
            Some(_) => PlaybackStatus::Playing,
        }
    }

    fn snapshot(&self) -> PlayerState {
        let current = self.current.as_ref();
        PlayerState {
            status: self.status(),
            track: current.map(|current| current.track.clone()),
            requested_by_name: current.and_then(|current| current.requested_by_name.clone()),
            position_ms: current.map(Current::position_ms).unwrap_or(0),
            duration_ms: current
                .map(|current| current.track.duration_ms)
                .unwrap_or(0),
            volume: self.volume.load(Ordering::Relaxed),
            repeat: self.repeat,
            shuffle: self.shuffle,
            queue: self.queue_entries.clone(),
            radio: self.radio.clone(),
            listeners: self.listeners,
            last_error: self.last_error.clone(),
            from_cache: self.from_cache,
            started_at: current.map(|current| current.started_at),
            clip: self.clip.as_ref().map(|clip| ClipState {
                name: clip.name.clone(),
                started_at: clip.started_at,
                queued: self.clip_queue.len(),
            }),
        }
    }

    fn publish(&mut self) {
        let snapshot = self.snapshot();
        let _ = self.state.send_replace(snapshot);
    }

    fn emit(&self, event: PlayerEvent) {
        let _ = self.events.send(event);
    }

    async fn refresh_queue(&mut self) {
        if let Ok(entries) = self.queue.entries().await {
            self.queue_entries = entries;
        }
    }

    /// Nothing plays and no track is paused: the next queued track starts at once.
    fn is_idle(&self) -> bool {
        match &self.current {
            None => true,
            // The radio yields to requested music.
            Some(current) => current.source == Source::Radio && !self.buffering,
        }
    }

    // ----- lifecycle -----------------------------------------------------------------------

    /// Load the queue and, when the automation asks for it, the track that was playing at
    /// the last shutdown (paused, so the user can continue it).
    async fn restore(&mut self) {
        self.refresh_queue().await;
        let now_playing = if self.settings.automation.restore_queue {
            self.storage.load_now_playing().await.ok().flatten()
        } else {
            None
        };
        if !self.settings.automation.restore_queue {
            let _ = self.queue.clear().await;
            self.refresh_queue().await;
        }
        if let Some(now_playing) = now_playing.filter(|now_playing| !now_playing.track.live) {
            self.current = Some(Current {
                track: now_playing.track,
                requested_by: now_playing.requested_by,
                requested_by_name: now_playing.requested_by_name,
                source: Source::Restore,
                start_ms: 0,
                session: None,
                idle_position_ms: now_playing.position_ms,
                attempt: 0,
                started_at: DateTime::parse_from_rfc3339(&now_playing.started_at)
                    .map(|at| at.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
            });
        }
        self.publish();
    }

    async fn shutdown(&mut self) {
        if let Some(clip) = self.clip.as_mut() {
            clip.session.stop();
        }
        self.clip = None;
        if let Some(mut current) = self.current.take() {
            if let Some(session) = current.session.as_mut() {
                session.stop();
            }
            self.sink.end_transmission();
            self.save_now_playing(&current).await;
        }
        self.publish();
    }

    async fn save_now_playing(&self, current: &Current) {
        let now_playing = NowPlaying {
            track: current.track.clone(),
            position_ms: current.position_ms(),
            started_at: current.started_at.to_rfc3339(),
            requested_by: current.requested_by.clone(),
            requested_by_name: current.requested_by_name.clone(),
        };
        let _ = self.storage.save_now_playing(&now_playing).await;
    }

    // ----- commands --------------------------------------------------------------------------

    async fn handle(&mut self, command: PlayerCommand) {
        match command {
            PlayerCommand::QueueAdd {
                track,
                requested_by,
                requested_by_name,
                reply,
            } => {
                let outcome = self
                    .add_track(track, requested_by, requested_by_name, false)
                    .await;
                answer(reply, outcome);
            }
            PlayerCommand::QueueAddNext {
                track,
                requested_by,
                requested_by_name,
                reply,
            } => {
                let outcome = self
                    .add_track(track, requested_by, requested_by_name, true)
                    .await;
                answer(reply, outcome);
            }
            PlayerCommand::QueueRemove { position, reply } => {
                let removed = self.queue.remove(position).await;
                self.refresh_queue().await;
                self.publish();
                self.emit(PlayerEvent::QueueChanged);
                answer(reply, removed);
            }
            PlayerCommand::QueueMove { from, to, reply } => {
                let moved = self.queue.move_entry(from, to).await;
                self.refresh_queue().await;
                self.publish();
                self.emit(PlayerEvent::QueueChanged);
                answer(reply, moved);
            }
            PlayerCommand::QueueClear { reply } => {
                let cleared = self.queue.clear().await;
                self.refresh_queue().await;
                self.publish();
                self.emit(PlayerEvent::QueueChanged);
                answer(reply, cleared);
            }
            PlayerCommand::QueueShuffle { reply } => {
                let shuffled = self.queue.shuffle().await;
                self.refresh_queue().await;
                self.publish();
                self.emit(PlayerEvent::QueueChanged);
                answer(reply, shuffled);
            }
            PlayerCommand::Pause => self.pause_session().await,
            PlayerCommand::Resume => self.resume().await,
            PlayerCommand::TogglePause => {
                if self.status() == PlaybackStatus::Paused {
                    self.resume().await;
                } else {
                    self.pause_session().await;
                }
            }
            PlayerCommand::Stop => self.stop(EndReason::Stopped).await,
            PlayerCommand::Skip => self.skip().await,
            PlayerCommand::Previous => self.previous().await,
            PlayerCommand::Seek { position_ms, reply } => {
                let sought = self.seek(position_ms).await;
                answer(reply, sought);
            }
            PlayerCommand::SetVolume { volume, reply } => {
                let volume = volume.min(150);
                self.volume.store(volume, Ordering::Relaxed);
                self.publish();
                answer(reply, Ok(volume));
            }
            PlayerCommand::SetRepeat(mode) => {
                self.repeat = mode;
                self.publish();
            }
            PlayerCommand::SetShuffle(enabled) => {
                self.shuffle = enabled;
                if enabled {
                    let _ = self.queue.shuffle().await;
                    self.refresh_queue().await;
                }
                self.publish();
                if enabled {
                    self.emit(PlayerEvent::QueueChanged);
                }
            }
            PlayerCommand::RadioStart { station_id, reply } => {
                let started = match self.storage.radio_station(&station_id).await {
                    Ok(station) => {
                        self.start_radio(station).await;
                        Ok(())
                    }
                    Err(error) => Err(error),
                };
                answer(reply, started);
            }
            PlayerCommand::RadioStop => {
                if self.radio.take().is_some() {
                    self.publish();
                    self.emit(PlayerEvent::RadioStopped);
                    if self
                        .current
                        .as_ref()
                        .is_some_and(|current| current.source == Source::Radio)
                    {
                        self.stop(EndReason::Stopped).await;
                    }
                    self.publish();
                }
            }
            PlayerCommand::PlayClip {
                path,
                name,
                volume,
                interrupt,
                reply,
            } => {
                // A clip that interrupts takes over from the one playing, including the
                // track it holds; otherwise it waits behind the clips already queued.
                let held = self.clip.as_ref().is_some_and(|clip| clip.holds_main);
                if interrupt || self.clip.is_none() {
                    self.play_clip(
                        QueuedClip {
                            path,
                            name,
                            volume,
                            reply,
                        },
                        held,
                    );
                } else if !path.is_file() {
                    let error = Error::NotFound(format!(
                        "the clip \"{name}\" ({}) does not exist",
                        path.display()
                    ));
                    self.last_error = Some(error.to_string());
                    self.publish();
                    answer(reply, Err(error));
                } else {
                    // The request is accepted now; a failure when the clip plays is an event.
                    self.clip_queue.push_back(QueuedClip {
                        path,
                        name,
                        volume,
                        reply: None,
                    });
                    self.publish();
                    answer(reply, Ok(()));
                }
            }
            PlayerCommand::SetListeners(listeners) => {
                self.listeners = listeners;
                self.publish();
            }
            PlayerCommand::UpdateSettings(settings) => {
                self.settings = settings;
                self.publish();
            }
            PlayerCommand::Shutdown => {}
        }
    }

    async fn add_track(
        &mut self,
        track: Track,
        requested_by: Option<String>,
        requested_by_name: Option<String>,
        next: bool,
    ) -> Result<AddOutcome> {
        check_add(
            &self.settings.queue,
            &self.queue_entries,
            &track,
            requested_by.as_deref(),
            requested_by_name.as_deref(),
        )
        .map_err(|error: QueueError| Error::InvalidInput(error.to_string()))?;
        let position = if next {
            self.queue
                .push_next(
                    &track,
                    requested_by.as_deref(),
                    requested_by_name.as_deref(),
                )
                .await?;
            1
        } else {
            self.queue
                .push(
                    &track,
                    requested_by.as_deref(),
                    requested_by_name.as_deref(),
                )
                .await?
        };
        self.refresh_queue().await;
        self.publish();
        self.emit(PlayerEvent::QueueChanged);
        if self.is_idle() {
            // Nothing plays: the new track starts at once. When older entries are still
            // waiting (after a stop, a restart or a series of failures), the queue keeps its
            // order and the new track is played before them.
            let first_is_new = self
                .queue_entries
                .first()
                .is_some_and(|entry| entry.track.key() == track.key());
            if first_is_new {
                self.advance().await;
            } else {
                self.start(Start {
                    track,
                    start_ms: 0,
                    requested_by,
                    requested_by_name,
                    source: Source::Queue,
                    same_track: false,
                    attempt: 0,
                })
                .await;
            }
            return Ok(AddOutcome::Started);
        }
        Ok(AddOutcome::Queued { position })
    }

    /// Pause the running decoder/pacer; a restored track (no session) is already paused.
    async fn pause_session(&mut self) {
        // A pause during a clip outlast the clip: the track does not continue afterwards.
        if let Some(clip) = self.clip.as_mut() {
            clip.holds_main = false;
        }
        if let Some(session) = self
            .current
            .as_ref()
            .and_then(|current| current.session.as_ref())
        {
            let _ = session.paused.send(true);
            self.publish();
        } else if self.buffering {
            // The track is still being opened: it starts paused.
            self.pause_pending = true;
        }
    }

    async fn resume(&mut self) {
        self.pause_pending = false;
        if let Some(clip) = self.clip.as_mut() {
            // A clip has the output; the track continues when it is over.
            clip.holds_main = true;
            self.publish();
            return;
        }
        match self.current.as_mut() {
            Some(current) => {
                if let Some(session) = current.session.as_ref() {
                    let _ = session.paused.send(false);
                } else {
                    // Restored after a restart: start decoding where it stopped.
                    let start = Start {
                        track: current.track.clone(),
                        start_ms: current.idle_position_ms,
                        requested_by: current.requested_by.clone(),
                        requested_by_name: current.requested_by_name.clone(),
                        source: current.source,
                        same_track: true,
                        attempt: current.attempt,
                    };
                    self.start(start).await;
                }
                self.publish();
            }
            None => self.advance().await,
        }
    }

    /// Stop the current track and record it; `reason` tells listeners why.
    async fn stop(&mut self, reason: EndReason) {
        let Some(mut current) = self.current.take() else {
            return;
        };
        let sent_ms = current.session.as_mut().map_or(0, Session::stop);
        self.sink.end_transmission();
        self.finish(&current, sent_ms, reason).await;
        self.publish();
    }

    async fn skip(&mut self) {
        let Some(mut current) = self.current.take() else {
            return;
        };
        let sent_ms = current.session.as_mut().map_or(0, Session::stop);
        self.sink.end_transmission();
        let was_radio = current.source == Source::Radio;
        self.finish(&current, sent_ms, EndReason::Skipped).await;
        if was_radio {
            self.radio = None;
            self.emit(PlayerEvent::RadioStopped);
            self.publish();
            return;
        }
        self.advance().await;
    }

    /// Play the last finished track again, or restart the current one when there is none.
    async fn previous(&mut self) {
        let last = match self.storage.history(1).await {
            Ok(history) => history.into_iter().next(),
            Err(_) => None,
        };
        match last {
            Some(entry) => {
                self.radio = None;
                self.start(Start {
                    track: entry.track,
                    start_ms: 0,
                    requested_by: entry.requested_by,
                    requested_by_name: None,
                    source: Source::History,
                    same_track: false,
                    attempt: 0,
                })
                .await;
            }
            None => {
                if let Some(current) = self.current.take() {
                    self.start(Start {
                        track: current.track,
                        start_ms: 0,
                        requested_by: current.requested_by,
                        requested_by_name: current.requested_by_name,
                        source: current.source,
                        same_track: true,
                        attempt: current.attempt,
                    })
                    .await;
                }
            }
        }
    }

    async fn seek(&mut self, position_ms: u64) -> Result<()> {
        let current = self
            .current
            .as_mut()
            .ok_or_else(|| Error::InvalidInput("nothing is playing".into()))?;
        if current.track.live {
            return Err(Error::InvalidInput("a live stream cannot seek".into()));
        }
        let duration = current.track.duration_ms;
        let position = if duration > 0 {
            position_ms.min(duration.saturating_sub(1))
        } else {
            position_ms
        };
        let current = self.current.take().expect("checked above");
        if let Some(mut session) = current.session {
            session.stop();
        }
        self.sink.end_transmission();
        self.start(Start {
            track: current.track,
            start_ms: position,
            requested_by: current.requested_by,
            requested_by_name: current.requested_by_name,
            source: current.source,
            same_track: true,
            attempt: 0,
        })
        .await;
        Ok(())
    }

    /// Record the finished track and tell the listeners.
    async fn finish(&mut self, current: &Current, sent_ms: u64, reason: EndReason) {
        let played_ms = current.start_ms + sent_ms;
        // Radio is not a track, and a track nobody heard is not "recently played".
        if current.source != Source::Radio && !(reason == EndReason::Failed && played_ms == 0) {
            let _ = self
                .storage
                .history_add(
                    &current.track,
                    current.requested_by.as_deref(),
                    current.requested_by_name.as_deref(),
                    played_ms as f64 / 1000.0,
                )
                .await;
            self.tracks_played += 1;
        }
        let _ = self.storage.clear_now_playing().await;
        tracing::debug!(target: "cadence::playback", "{} finished ({reason:?}) after {played_ms} ms", current.track.display_title());
        self.publish();
        self.emit(PlayerEvent::TrackFinished {
            track: current.track.clone(),
            played_ms,
            reason,
        });
    }

    /// Remove and return the first waiting queue entry, if any.
    async fn take_entry(&mut self) -> Option<QueueEntry> {
        let entry = self.queue.entries().await.ok()?.into_iter().next()?;
        self.queue.remove(1).await.ok()?;
        self.refresh_queue().await;
        Some(entry)
    }

    async fn play_entry(&mut self, entry: QueueEntry) {
        self.radio = None;
        self.start(Start {
            track: entry.track,
            start_ms: 0,
            requested_by: entry.requested_by,
            requested_by_name: entry.requested_by_name,
            source: Source::Queue,
            same_track: false,
            attempt: 0,
        })
        .await;
    }

    /// Start the first waiting queue entry, or the radio when nothing waits.
    async fn advance(&mut self) {
        match self.take_entry().await {
            Some(entry) => self.play_entry(entry).await,
            None => {
                self.auto_dj().await;
                self.publish();
            }
        }
    }

    /// Play the configured (or first saved) station while nothing is queued.
    async fn auto_dj(&mut self) {
        if !self.settings.radio.auto_dj {
            return;
        }
        let wanted = self.settings.radio.auto_dj_station.trim().to_string();
        let stations = self.storage.radio_stations().await.unwrap_or_default();
        let station = stations
            .iter()
            .find(|station| station.id == wanted || station.name.eq_ignore_ascii_case(&wanted))
            .or_else(|| stations.first())
            .cloned();
        if let Some(station) = station {
            self.start_radio(station).await;
        }
    }

    async fn start_radio(&mut self, station: RadioStation) {
        let track = cadence_providers::direct::RadioProvider::station_track(&station);
        self.radio = Some(station.clone());
        self.publish();
        self.emit(PlayerEvent::RadioStarted(station));
        self.start(Start {
            track,
            start_ms: 0,
            requested_by: None,
            requested_by_name: None,
            source: Source::Radio,
            same_track: false,
            attempt: 0,
        })
        .await;
    }

    /// Resolve the track's bytes and start the decoder and the pacer.
    ///
    /// A track that replaces another one is recorded first (unless it is the same track,
    /// see [`Start::same_track`]). The track counts as started when its first audio frame
    /// reaches the sink, so a track that fails before that is never announced. A track that
    /// cannot be opened is reported as failed and the next one is tried, up to
    /// [`MAX_CONSECUTIVE_FAILURES`] tracks in a row.
    async fn start(&mut self, start: Start) {
        let Start {
            track,
            start_ms,
            requested_by,
            requested_by_name,
            source,
            same_track,
            attempt,
        } = start;
        if let Some(mut previous) = self.current.take() {
            let sent_ms = previous.session.as_mut().map_or(0, Session::stop);
            self.sink.end_transmission();
            if !same_track {
                self.finish(&previous, sent_ms, EndReason::Replaced).await;
            }
        }
        let started_at = Utc::now();
        self.buffering = true;
        self.last_error = None;
        self.from_cache = false;
        self.current = Some(Current {
            track: track.clone(),
            requested_by,
            requested_by_name,
            source,
            start_ms,
            session: None,
            idle_position_ms: start_ms,
            started_at,
            attempt,
        });
        self.publish();

        let launched = match self.open_source(&track).await {
            Ok((pump_source, extension, from_cache)) => {
                self.from_cache = from_cache;
                self.launch(
                    pump_source,
                    extension,
                    start_ms,
                    EncoderSettings::from_settings(&self.settings.audio, self.volume.clone()),
                )
            }
            Err(error) => Err(error),
        };
        match launched {
            Ok(session) => {
                self.buffering = false;
                // Paused while the track was still being opened, or held for a clip that
                // plays now: the session starts paused.
                let pause = std::mem::take(&mut self.pause_pending);
                let held = match self.clip.as_mut() {
                    Some(clip) => {
                        clip.holds_main = !pause;
                        true
                    }
                    None => false,
                };
                if pause || held {
                    let _ = session.paused.send(true);
                }
                let current = self.current.as_mut().expect("set above");
                current.session = Some(session);
                current.idle_position_ms = 0;
                let now_playing = NowPlaying {
                    track: current.track.clone(),
                    position_ms: current.position_ms(),
                    started_at: current.started_at.to_rfc3339(),
                    requested_by: current.requested_by.clone(),
                    requested_by_name: current.requested_by_name.clone(),
                };
                let _ = self.storage.save_now_playing(&now_playing).await;
                self.publish();
            }
            Err(error) => {
                let current = self.current.take().expect("set above");
                self.fail(current, 0, error).await;
            }
        }
    }

    /// Report a track that could not be played, or that stopped early, then try the next one.
    async fn fail(&mut self, current: Current, sent_ms: u64, error: Error) {
        self.buffering = false;
        self.sink.end_transmission();
        let source = current.source;
        let title = current.track.display_title();
        // Nothing was heard on the first attempt: one more try covers a connection that
        // dropped and a download that broke off.
        if sent_ms == 0
            && current.attempt == 0
            && source != Source::Radio
            && may_be_transient(&error)
        {
            tracing::debug!(target: "cadence::playback", "{title} failed once ({error}); trying again");
            // Boxed: the second attempt may fail again.
            Box::pin(self.start(Start {
                track: current.track,
                start_ms: current.start_ms,
                requested_by: current.requested_by,
                requested_by_name: current.requested_by_name,
                source,
                same_track: true,
                attempt: 1,
            }))
            .await;
            return;
        }
        self.consecutive_failures += 1;
        let played = if sent_ms > 0 {
            format!(" after {}", format_duration(current.start_ms + sent_ms))
        } else {
            String::new()
        };
        let message = format!("{title} could not be played{played}: {error}");
        tracing::warn!(target: "cadence::playback", "{message}");
        self.last_error = Some(message.clone());
        self.finish(&current, sent_ms, EndReason::Failed).await;
        self.publish();
        self.emit(PlayerEvent::Error(message));
        if source == Source::Radio {
            // Boxed: tuning in again may fail right away.
            Box::pin(self.radio_ended(&title)).await;
        } else if self.consecutive_failures < MAX_CONSECUTIVE_FAILURES {
            // Boxed: `advance` starts the next track, which may fail again.
            Box::pin(self.advance()).await;
        } else {
            self.publish();
            self.emit(PlayerEvent::Error(format!(
                "stopped after {MAX_CONSECUTIVE_FAILURES} tracks in a row could not be played"
            )));
        }
    }

    /// Bytes for the track: the cache entry (or the running download) for files, a live
    /// stream for HLS playlists and radio.
    async fn open_source(&self, track: &Track) -> Result<(PumpSource, Option<String>, bool)> {
        let source = self.registry.read().await.stream(track).await?;
        let client = self.registry.read().await.client().clone();
        match &source.delivery {
            Delivery::File | Delivery::Segments(_) => {
                let request = source.fetch_request(track).ok_or_else(|| Error::Provider {
                    provider: track.provider.as_str().into(),
                    message: "the track has no downloadable source".into(),
                })?;
                let media = self.cache.open(request).await?;
                let from_cache = media.info.cached;
                Ok((
                    PumpSource::Cached(media),
                    Some(source.extension),
                    from_cache,
                ))
            }
            Delivery::Hls => {
                let headers = header_refs(&source.headers);
                let (media_url, init_uri) = hls::resolve(&client, &source.url, &headers).await?;
                let (stream, _titles) =
                    hls::stream(client, media_url, init_uri, source.headers.clone());
                Ok((
                    PumpSource::Live(StreamMediaSource::new(Box::pin(stream))),
                    Some(source.extension),
                    false,
                ))
            }
            Delivery::Stream => {
                let headers = header_refs(&source.headers);
                let response = client.open_stream(&source.url, &headers).await?;
                let stream = response.bytes_stream().map(|chunk| {
                    chunk.map_err(|error| Error::Network(format!("the live stream ended: {error}")))
                });
                Ok((
                    PumpSource::Live(StreamMediaSource::new(Box::pin(stream))),
                    Some(source.extension),
                    false,
                ))
            }
        }
    }

    fn launch(
        &mut self,
        source: PumpSource,
        extension: Option<String>,
        start_ms: u64,
        settings: EncoderSettings,
    ) -> Result<Session> {
        let id = self.next_session_id;
        self.next_session_id += 1;
        let (alive, alive_rx) = watch::channel(true);
        let (paused, paused_rx) = watch::channel(false);
        let pump = spawn_pump(source, extension, start_ms, settings, alive_rx.clone());
        let sent_ms = Arc::new(AtomicU64::new(0));
        let pacer = tokio::spawn(pace(
            pump.frames,
            pump.done,
            self.sink.clone(),
            paused_rx,
            alive_rx,
            sent_ms.clone(),
            self.done_tx.clone(),
            id,
        ));
        Ok(Session {
            id,
            sent_ms,
            alive,
            paused,
            pump: Some(pump.handle),
            pacer: Some(pacer),
        })
    }

    /// Play a local file over the current track. `held` says that the track is already
    /// held for the clip before this one, so this clip takes over without a gap in which
    /// the track would play. Returns false when the file could not be played.
    fn play_clip(&mut self, clip: QueuedClip, held: bool) -> bool {
        let QueuedClip {
            path,
            name,
            volume,
            reply,
        } = clip;
        let launched = match std::fs::File::open(&path) {
            Ok(file) => {
                let extension = path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .unwrap_or("wav")
                    .to_ascii_lowercase();
                // A clip has a volume of its own, and it is too short for the loudness
                // normalisation to settle.
                let mut settings = EncoderSettings::from_settings(
                    &self.settings.audio,
                    Arc::new(AtomicU8::new(volume.min(150))),
                );
                settings.normalize = false;
                self.launch(
                    PumpSource::File {
                        source: Box::new(file),
                        extension,
                    },
                    None,
                    0,
                    settings,
                )
            }
            Err(error) => Err(Error::NotFound(format!(
                "the clip \"{name}\" ({}) could not be opened: {error}",
                path.display()
            ))),
        };
        match launched {
            Ok(session) => {
                // A clip that is still playing is replaced; its end is told apart by id.
                if let Some(previous) = self.clip.as_mut() {
                    previous.session.stop();
                }
                let holds_main = held
                    || self
                        .current
                        .as_ref()
                        .is_some_and(|current| !current.is_paused());
                if let Some(session) = self
                    .current
                    .as_ref()
                    .and_then(|current| current.session.as_ref())
                {
                    let _ = session.paused.send(true);
                }
                tracing::debug!(target: "cadence::playback", "playing clip {name}");
                self.clip = Some(Clip {
                    name: name.clone(),
                    started_at: Utc::now(),
                    session,
                    holds_main,
                });
                self.publish();
                self.emit(PlayerEvent::ClipStarted { name });
                answer(reply, Ok(()));
                true
            }
            Err(error) => {
                let message = error.to_string();
                tracing::warn!(target: "cadence::playback", "{message}");
                self.last_error = Some(message.clone());
                self.publish();
                self.emit(PlayerEvent::Error(message));
                answer(reply, Err(error));
                false
            }
        }
    }

    /// The current track continues after a clip (unless it was paused in the meantime).
    fn release_main(&self) {
        if let Some(session) = self
            .current
            .as_ref()
            .and_then(|current| current.session.as_ref())
        {
            let _ = session.paused.send(false);
        }
    }

    /// Play the waiting clips in order. `held` says that the track is paused for the clip
    /// that just ended; it continues when no clip is left.
    fn start_next_clip(&mut self, mut held: bool) {
        while let Some(clip) = self.clip_queue.pop_front() {
            if self.play_clip(clip, held) {
                return;
            }
            // A clip that could not be played does not hold the track.
            held = held && !self.clip_queue.is_empty();
        }
        if held {
            self.release_main();
        }
        self.publish();
    }

    /// Download the next tracks while the current one plays.
    fn schedule_prefetch(&self) {
        let upcoming = self.settings.automation.prefetch_upcoming;
        if upcoming == 0 {
            return;
        }
        let tracks: Vec<Track> = self
            .queue_entries
            .iter()
            .take(upcoming)
            .map(|entry| entry.track.clone())
            .collect();
        if tracks.is_empty() {
            return;
        }
        let registry = self.registry.clone();
        let cache = self.cache.clone();
        tokio::spawn(async move {
            for track in tracks {
                let request = match registry.read().await.stream(&track).await {
                    Ok(source) => source.fetch_request(&track),
                    Err(error) => {
                        tracing::debug!(target: "cadence::playback", "prefetch of {} skipped: {error}", track.display_title());
                        None
                    }
                };
                if let Some(request) = request {
                    if let Err(error) = cache.prefetch(request).await {
                        tracing::debug!(target: "cadence::playback", "prefetch of {} failed: {error}", track.display_title());
                    }
                }
            }
        });
    }

    // ----- pacer results -------------------------------------------------------------------

    /// The first audio frame of a session reached the sink: now the track is playing.
    fn session_started(&mut self, id: u64) {
        let Some(current) = self.current.as_ref() else {
            return;
        };
        if current.session.as_ref().map(|session| session.id) != Some(id) {
            return;
        }
        self.consecutive_failures = 0;
        let event = PlayerEvent::TrackStarted {
            track: current.track.clone(),
            source: current.source,
            requested_by_name: current.requested_by_name.clone(),
            from_cache: self.from_cache,
        };
        self.publish();
        self.emit(event);
        self.schedule_prefetch();
    }

    /// The pacer of the current track ended: the track is over, the decoder failed, or the
    /// session was stopped by a command (which has already handled the track).
    async fn session_done(&mut self, done: SessionDone) {
        if self.clip.as_ref().map(|clip| clip.session.id) == Some(done.id) {
            self.clip_done(done);
            return;
        }
        let Some(current) = self.current.take() else {
            return;
        };
        if current.session.as_ref().map(|session| session.id) != Some(done.id) {
            self.current = Some(current);
            return;
        }
        self.buffering = false;
        tracing::debug!(target: "cadence::playback", "session {} ended: completed={}, error={:?}, {} frames sent", done.id, done.completed, done.error, done.sent_ms / 20);
        if !done.completed {
            self.current = Some(current);
            return;
        }
        if let Some(error) = done.error {
            self.fail(current, done.sent_ms, error).await;
            return;
        }
        let played_ms = current.start_ms + done.sent_ms;
        let source = current.source;
        let repeat = self.repeat;
        if source == Source::Radio {
            // A stream that ends after a few seconds is a failure, not a station that went
            // off the air; otherwise the station stays on.
            if played_ms < MIN_RADIO_UPTIME_MS {
                self.consecutive_failures += 1;
            } else {
                self.consecutive_failures = 0;
            }
            let title = current.track.display_title();
            self.finish(&current, done.sent_ms, EndReason::Completed)
                .await;
            self.radio_ended(&title).await;
            return;
        }
        self.consecutive_failures = 0;
        self.finish(&current, done.sent_ms, EndReason::Completed)
            .await;
        if repeat == RepeatMode::Track {
            self.start(Start {
                track: current.track,
                start_ms: 0,
                requested_by: current.requested_by,
                requested_by_name: current.requested_by_name,
                source,
                same_track: true,
                attempt: 0,
            })
            .await;
            return;
        }
        if repeat == RepeatMode::Queue {
            let _ = self
                .queue
                .push(
                    &current.track,
                    current.requested_by.as_deref(),
                    current.requested_by_name.as_deref(),
                )
                .await;
            self.refresh_queue().await;
            self.publish();
            self.emit(PlayerEvent::QueueChanged);
        }
        self.advance().await;
    }

    /// A clip is over: the track it held continues, unless another clip follows at once.
    fn clip_done(&mut self, done: SessionDone) {
        let Some(clip) = self.clip.take() else {
            return;
        };
        tracing::debug!(target: "cadence::playback", "clip \"{}\" ended after {} ms, error={:?}", clip.name, done.sent_ms, done.error);
        let error = done
            .error
            .filter(|_| done.completed)
            .map(|error| format!("the clip \"{}\" stopped early: {error}", clip.name));
        if let Some(message) = &error {
            self.last_error = Some(message.clone());
        }
        self.emit(PlayerEvent::ClipFinished {
            name: clip.name.clone(),
            error,
        });
        self.start_next_clip(clip.holds_main);
    }

    /// The radio stream ended or failed: queued tracks come first, otherwise the station is
    /// tuned in again unless it keeps failing.
    async fn radio_ended(&mut self, title: &str) {
        if self.consecutive_failures >= MAX_CONSECUTIVE_FAILURES {
            self.radio = None;
            self.publish();
            self.emit(PlayerEvent::RadioStopped);
            self.emit(PlayerEvent::Error(format!(
                "the radio stream {title} keeps failing; radio playback stopped"
            )));
            return;
        }
        match self.take_entry().await {
            Some(entry) => self.play_entry(entry).await,
            None => match self.radio.clone() {
                Some(station) => self.start_radio(station).await,
                None => self.publish(),
            },
        }
    }
}

fn answer<T>(reply: Option<oneshot::Sender<Result<T>>>, value: Result<T>) {
    if let Some(reply) = reply {
        let _ = reply.send(value);
    }
}

/// Errors a second attempt can fix (a dropped connection, a download that broke off, a
/// link that expired); a missing file or a rejected request fails the same way twice.
fn may_be_transient(error: &Error) -> bool {
    !matches!(
        error,
        Error::InvalidInput(_)
            | Error::NotFound(_)
            | Error::Unauthenticated
            | Error::PermissionDenied(_)
            | Error::Config(_)
    )
}

fn header_refs(headers: &[(String, String)]) -> Vec<(&str, &str)> {
    headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect()
}

/// Hand the frames to the sink at real-time speed, one every 20 ms, waiting while the
/// track is paused. Returns when the decoder is done or the session is stopped.
#[allow(clippy::too_many_arguments)]
async fn pace(
    mut frames: mpsc::Receiver<Vec<u8>>,
    decoded: oneshot::Receiver<Result<u64>>,
    sink: Arc<dyn VoiceSink>,
    mut paused: watch::Receiver<bool>,
    mut alive: watch::Receiver<bool>,
    sent_ms: Arc<AtomicU64>,
    done: mpsc::Sender<PacerEvent>,
    id: u64,
) {
    let mut sent = 0u64;
    let mut deadline = Instant::now();
    let completed = 'send: loop {
        let frame = tokio::select! {
            frame = frames.recv() => match frame {
                Some(frame) => frame,
                None => break true,
            },
            _ = alive.changed() => {
                if !*alive.borrow() {
                    break false;
                }
                continue;
            },
            _ = paused.changed() => {
                if *paused.borrow() {
                    if !wait_while_paused(&mut paused, &mut alive).await {
                        break false;
                    }
                    deadline = Instant::now();
                }
                continue;
            },
        };
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline.into()) => break,
                _ = alive.changed() => {
                    if !*alive.borrow() {
                        break 'send false;
                    }
                },
                _ = paused.changed() => {
                    if *paused.borrow() {
                        if !wait_while_paused(&mut paused, &mut alive).await {
                            break 'send false;
                        }
                        deadline = Instant::now();
                    }
                },
            }
        }
        if !*alive.borrow() {
            break false;
        }
        sink.send_frame(frame);
        sent += 1;
        if sent == 1 {
            let _ = done.send(PacerEvent::Started { id }).await;
        }
        sent_ms.store(sent * 20, Ordering::Relaxed);
        deadline += FRAME;
        // Far behind schedule after a stall: continue from now instead of bursting.
        if deadline + FRAME < Instant::now() {
            deadline = Instant::now();
        }
    };
    // Stopped by a command: whatever the decoder reports no longer matters.
    let completed = completed && *alive.borrow();
    let error = if completed {
        match decoded.await {
            Ok(Ok(_)) => None,
            Ok(Err(error)) => Some(error),
            Err(_) => Some(Error::Audio("the decoder stopped without a result".into())),
        }
    } else {
        None
    };
    if completed && error.is_none() {
        sink.end_transmission();
    }
    tracing::debug!(target: "cadence::playback", "pacer {id}: {sent} frames, completed={completed}, error={error:?}, decoder result seen");
    let _ = done
        .send(PacerEvent::Done(SessionDone {
            id,
            sent_ms: sent * 20,
            completed,
            error,
        }))
        .await;
}

async fn wait_while_paused(
    paused: &mut watch::Receiver<bool>,
    alive: &mut watch::Receiver<bool>,
) -> bool {
    loop {
        if !*alive.borrow() {
            return false;
        }
        if !*paused.borrow() {
            return true;
        }
        tokio::select! {
            changed = paused.changed() => {
                if changed.is_err() {
                    return false;
                }
            },
            changed = alive.changed() => {
                if changed.is_err() {
                    return false;
                }
            },
        }
    }
}
