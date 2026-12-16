//! The running application: storage, settings, the TeamSpeak engine, the player, the
//! chat command handler and the services the HTTP API needs.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;
use std::time::Duration;

use cadence_cache::{AudioCache, CacheLimits};
use cadence_core::models::RepeatMode;
use cadence_core::{Actor, BootstrapConfig, DataPaths, Error, Result, Settings};
use cadence_net::MediaHttpClient;
use cadence_playback::commands::CommandHandler;
use cadence_playback::{BotSettings, MusicBot, Player, PlayerDeps, PlayerSettings};
use cadence_providers::ProviderRegistry;
use cadence_storage::Storage;
use cadence_ts3::{EngineCommand, IdentityStore, TsEngine};
use chrono::Utc;
use serde_json::{json, Value};
use tokio::sync::{watch, RwLock};

use crate::auth::RateLimiter;
use crate::logs::LogBuffer;
use crate::secrets::SecretStore;
use crate::service::{ServiceControl, ServiceStatus};
use crate::system::SystemMonitor;
use crate::updates::UpdateCheck;

/// How often the dashboard snapshot is rebuilt for the WebSocket.
pub const SNAPSHOT_INTERVAL: Duration = Duration::from_secs(1);

/// Everything the server needs from the launcher.
pub struct ServerConfig {
    pub paths: DataPaths,
    pub bootstrap: BootstrapConfig,
    /// Built dashboard (`trunk build` output); served when it contains an `index.html`.
    pub dashboard_dir: Option<PathBuf>,
    pub service: Arc<dyn ServiceControl>,
    pub logs: Arc<LogBuffer>,
}

/// The running bot.
pub struct App {
    pub paths: DataPaths,
    pub bootstrap: BootstrapConfig,
    pub dashboard_dir: Option<PathBuf>,
    pub storage: Arc<Storage>,
    /// Settings with the secrets filled in.
    pub settings: tokio::sync::RwLock<Settings>,
    pub secrets: SecretStore,
    pub http: Arc<MediaHttpClient>,
    pub registry: Arc<RwLock<ProviderRegistry>>,
    pub cache: Arc<AudioCache>,
    pub engine: TsEngine,
    pub player: Player,
    pub commands: Arc<CommandHandler>,
    pub bot_settings: watch::Sender<BotSettings>,
    pub logs: Arc<LogBuffer>,
    pub service: Arc<dyn ServiceControl>,
    pub system: SystemMonitor,
    pub shutdown: watch::Sender<bool>,
    pub started_at: chrono::DateTime<Utc>,
    pub rate: RateLimiter,
    pub updates: tokio::sync::Mutex<Option<UpdateCheck>>,
    pub ws_connections: AtomicUsize,
    /// The latest overview, rebuilt every [`SNAPSHOT_INTERVAL`].
    pub snapshots: watch::Sender<Arc<Value>>,
    identity: IdentityStore,
    _engine_task: tokio::task::JoinHandle<()>,
    _player_task: tokio::task::JoinHandle<()>,
    _bot_task: std::thread::JoinHandle<()>,
    snapshot_task: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl App {
    /// Open the database, start the engine, the player and the bot.
    pub async fn build(config: ServerConfig) -> Result<Arc<App>> {
        let ServerConfig {
            paths,
            bootstrap,
            dashboard_dir,
            service,
            logs,
        } = config;
        paths.ensure_created()?;
        let storage = Arc::new(Storage::open(&paths.database_file()).await?);

        // First start: the settings from cadence.toml are the initial settings.
        let mut settings = storage.load_settings().await?;
        if storage.meta_get("settings_initialised").await?.is_none() {
            if let Some(initial) = &bootstrap.settings {
                storage.import_settings(initial).await?;
                settings = initial.clone();
            }
            storage.meta_set("settings_initialised", "1").await?;
        }
        if bootstrap.settings_reset_on_start {
            if let Some(initial) = &bootstrap.settings {
                storage.import_settings(initial).await?;
                settings = initial.clone();
            }
        }
        let secrets = SecretStore::new(storage.clone(), &paths.data_dir())?;
        let settings = secrets.resolve(&settings).await?;

        let http = Arc::new(MediaHttpClient::new(&settings.proxy)?);
        let registry = Arc::new(RwLock::new(ProviderRegistry::new(
            http.clone(),
            &settings.providers,
        )));
        let cache = Arc::new(AudioCache::new(
            paths.cache_dir(),
            http.clone(),
            cache_limits(&settings),
        )?);

        let identity = IdentityStore::new(paths.data_dir().join("identity.toml"));
        let identity = identity.load_or_create()?;
        let identity_path = paths.data_dir().join("identity.toml");
        let identity_store = IdentityStore::new(&identity_path);
        let (engine, engine_task) = TsEngine::spawn(
            settings.teamspeak.clone(),
            identity,
            Some(identity_path),
        );
        let player_settings = player_settings(&settings);
        let (player, player_task) = Player::spawn(PlayerDeps {
            storage: storage.clone(),
            registry: registry.clone(),
            cache: cache.clone(),
            sink: Arc::new(engine.clone()),
            settings: player_settings.clone(),
        });
        let commands = Arc::new(
            CommandHandler::new(
                player.clone(),
                storage.clone(),
                registry.clone(),
                cache.clone(),
                settings.commands.clone(),
            )
            .with_soundboard(paths.soundboard_dir()),
        );
        let (bot_settings, bot_rx) = watch::channel(bot_settings(&settings));
        let (shutdown, shutdown_rx) = watch::channel(false);
        let bot = MusicBot::new(
            engine.clone(),
            player.clone(),
            storage.clone(),
            commands.clone(),
            bot_rx,
        );
        // `MusicBot::run` keeps a standard read guard across an await, so it runs on
        // its own thread with a current-thread runtime instead of the worker pool.
        let bot_task = std::thread::Builder::new()
            .name("cadence-bot".to_string())
            .spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("bot runtime")
                    .block_on(bot.run(shutdown_rx));
            })
            .map_err(|e| Error::Internal(format!("cannot start the bot thread: {e}")))?;
        let _ = player.update_settings(player_settings);

        let _ = storage.record_startup().await;
        let _ = storage.delete_expired_sessions().await;
        let started_at = Utc::now();
        let (snapshots, _) = watch::channel(Arc::new(Value::Null));
        let app = Arc::new(App {
            paths,
            bootstrap,
            dashboard_dir,
            storage,
            settings: tokio::sync::RwLock::new(settings),
            secrets,
            http,
            registry,
            cache,
            engine,
            player,
            commands,
            bot_settings,
            logs,
            service,
            system: SystemMonitor::new(),
            shutdown,
            started_at,
            rate: RateLimiter::default(),
            updates: tokio::sync::Mutex::new(None),
            ws_connections: AtomicUsize::new(0),
            snapshots,
            identity: identity_store,
            _engine_task: engine_task,
            _player_task: player_task,
            _bot_task: bot_task,
            snapshot_task: std::sync::Mutex::new(None),
        });
        // Rebuild the overview for the dashboard every second.
        let weak = Arc::downgrade(&app);
        let task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(SNAPSHOT_INTERVAL);
            loop {
                interval.tick().await;
                let Some(app) = weak.upgrade() else {
                    return;
                };
                let snapshot = Arc::new(app.snapshot().await);
                let _ = app.snapshots.send_if_modified(|current| {
                    if **current == *snapshot {
                        false
                    } else {
                        *current = snapshot;
                        true
                    }
                });
            }
        });
        *app.snapshot_task.lock().unwrap_or_else(|e| e.into_inner()) = Some(task);
        Ok(app)
    }

    /// The URL the dashboard is served on.
    pub fn dashboard_url(&self) -> String {
        format!("http://{}", self.bootstrap.bind_address().unwrap_or_default())
    }

    /// Open the dashboard in the default browser.
    pub fn open_dashboard(&self) -> Result<()> {
        let url = self.dashboard_url();
        #[cfg(windows)]
        let opened = std::process::Command::new("cmd").args(["/C", "start", "", &url]).spawn();
        #[cfg(not(windows))]
        let opened = std::process::Command::new("xdg-open").arg(&url).spawn();
        opened
            .map(|_| ())
            .map_err(|e| Error::Io(e))
    }

    pub async fn settings(&self) -> Settings {
        self.settings.read().await.clone()
    }

    /// Apply a settings patch: validate, store, and change the running parts.
    pub async fn apply_patch(&self, patch: Value) -> Result<Settings> {
        let mut current = self.settings.write().await;
        let next = self.secrets.patch(&current, patch).await?;
        self.commit(&mut current, next).await
    }

    /// Replace the settings entirely (import).
    pub async fn apply_settings(&self, next: Settings) -> Result<Settings> {
        let mut current = self.settings.write().await;
        self.commit(&mut current, next).await
    }

    /// Load the settings from the database again (after a backup restore).
    pub async fn reload_settings(&self) -> Result<Settings> {
        let stored = self.storage.load_settings().await?;
        let next = self.secrets.resolve(&stored).await?;
        let mut current = self.settings.write().await;
        self.commit(&mut current, next).await
    }

    async fn commit(
        &self,
        current: &mut tokio::sync::RwLockWriteGuard<'_, Settings>,
        next: Settings,
    ) -> Result<Settings> {
        let teamspeak_changed = json_of(&current.teamspeak) != json_of(&next.teamspeak);
        let plain = self.secrets.store(&next).await?;
        self.storage.save_settings(&plain).await?;
        **current = next.clone();
        self.apply_live(&next, teamspeak_changed).await;
        Ok(next)
    }

    async fn apply_live(&self, settings: &Settings, teamspeak_changed: bool) {
        let _ = self.http.reconfigure(&settings.proxy);
        self.registry.write().await.set_settings(settings.providers.clone());
        self.cache.set_limits(cache_limits(settings));
        let _ = self.player.update_settings(player_settings(settings));
        self.commands.set_settings(settings.commands.clone());
        let _ = self
            .bot_settings
            .send_if_modified(|bot| bot_settings_changed(bot, settings));
        if teamspeak_changed {
            let _ = self
                .engine
                .send(EngineCommand::Reconfigure(Box::new(
                    settings.teamspeak.clone(),
                )))
                .await;
        }
        tracing::info!(target: "cadence::app", "settings applied");
    }

    /// Record the activity of a dashboard user.
    pub async fn activity(&self, actor: &Actor, kind: &str, message: impl Into<String>) {
        let _ = self
            .storage
            .activity_add(kind, &format!("{}: {}", actor.name, message.into()))
            .await;
    }

    pub async fn service_status(&self) -> ServiceStatus {
        let started = self.started_at;
        ServiceStatus {
            mode: self.service.mode(),
            running: true,
            installed: self.service.installed(),
            startup_type: self.service.startup_type(),
            install_path: self.service.install_path(),
            account: self.service.account(),
            recovery: self.service.recovery(),
            pid: std::process::id(),
            started_at: Some(started.to_rfc3339()),
            last_startup: self
                .storage
                .meta_get("last_startup")
                .await
                .ok()
                .flatten(),
            last_shutdown: self
                .storage
                .meta_get("last_shutdown")
                .await
                .ok()
                .flatten(),
            uptime_seconds: (Utc::now() - started).num_seconds().max(0) as u64,
        }
    }

    /// The overview the dashboard's first page and the WebSocket show.
    pub async fn snapshot(&self) -> Value {
        let player = self.player.state().clone();
        let teamspeak = self.engine.status().clone();
        let proxy = self.http.monitor().get();
        let cache = self.cache.stats().ok();
        let settings = self.settings.read().await.clone();
        let repeat = match player.repeat {
            RepeatMode::Off => "off",
            RepeatMode::Track => "track",
            RepeatMode::Queue => "queue",
        };
        let mut providers = serde_json::Map::new();
        for (name, enabled) in [
            ("youtube", settings.providers.youtube),
            ("soundcloud", settings.providers.soundcloud),
            ("direct", settings.providers.direct),
            ("radio", settings.providers.radio),
        ] {
            providers.insert(name.to_string(), json!(enabled));
        }
        json!({
            "player": {
                "status": player.status,
                "track": player.track,
                "requested_by_name": player.requested_by_name,
                "position_ms": player.position_ms,
                "duration_ms": player.duration_ms,
                "volume": player.volume,
                "repeat": repeat,
                "shuffle": player.shuffle,
                "queue": player.queue,
                "radio": player.radio,
                "listeners": player.listeners,
                "last_error": player.last_error,
                "from_cache": player.from_cache,
                "clip": player.clip,
                "started_at": player.started_at,
            },
            "teamspeak": teamspeak,
            "proxy": proxy,
            "service": self.service_status().await,
            "system": self.system.snapshot(&self.paths.root),
            "providers": providers,
            "cache": cache.map(|stats| json!({
                "enabled": stats.enabled,
                "entries": stats.entries,
                "bytes": stats.bytes,
                "limit_bytes": stats.limit_bytes,
                "hits": stats.hits,
                "misses": stats.misses,
            })),
            "activity": self.storage.activity(20).await.unwrap_or_default(),
            "uptime_seconds": (Utc::now() - self.started_at).num_seconds().max(0),
            "version": env!("CARGO_PKG_VERSION"),
        })
    }

    /// The identity as TeamSpeak shows it.
    pub fn identity(&self) -> (String, String) {
        let loaded = self.identity.load().ok();
        let unique = loaded
            .as_ref()
            .map(cadence_ts3::identity::uid_of)
            .unwrap_or_default();
        let exported = loaded
            .as_ref()
            .map(cadence_ts3::identity::export)
            .unwrap_or_default();
        (unique, exported)
    }

    /// Import an exported identity (the TeamSpeak identity export format).
    pub fn import_identity(&self, exported: &str) -> Result<String> {
        let identity = self.identity.import(exported)?;
        Ok(cadence_ts3::identity::uid_of(&identity))
    }

    /// Stop the player and record the shutdown; the process exits afterwards.
    pub async fn shutdown(&self) {
        use cadence_playback::PlayerCommand;
        let _ = self.player.send(PlayerCommand::Shutdown).await;
        let _ = self.storage.record_shutdown().await;
    }
}

fn json_of<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

fn bot_settings_changed(bot: &mut BotSettings, settings: &Settings) -> bool {
    let next = bot_settings(settings);
    let changed = *bot != next;
    if changed {
        *bot = next;
    }
    changed
}

pub fn bot_settings(settings: &Settings) -> BotSettings {
    BotSettings {
        announce_track: settings.teamspeak.announce_track,
        set_description: settings.teamspeak.set_description,
        pause_when_channel_empty: settings.automation.pause_when_channel_empty,
        empty_channel_grace_seconds: settings.automation.empty_channel_grace_seconds,
        resume_when_listeners_return: settings.automation.resume_when_listeners_return,
        always_on: settings.automation.always_on,
        greetings_enabled: settings.extras.greetings_enabled,
        greeting_template: settings.extras.greeting_template.clone(),
    }
}

pub fn player_settings(settings: &Settings) -> PlayerSettings {
    PlayerSettings {
        audio: settings.audio.clone(),
        queue: settings.queue.clone(),
        automation: settings.automation.clone(),
        radio: settings.radio.clone(),
    }
}

pub fn cache_limits(settings: &Settings) -> CacheLimits {
    CacheLimits {
        enabled: settings.automation.cache_enabled,
        max_size_bytes: settings.automation.cache_max_size_mib as u64 * 1024 * 1024,
        max_age: Duration::from_secs(settings.automation.cache_max_age_hours as u64 * 3600),
        max_file_bytes: settings.automation.cache_max_file_mib as u64 * 1024 * 1024,
    }
}

/// The queue limits the chat and the dashboard share.
pub fn queue_limits(settings: &Settings) -> HashMap<String, usize> {
    let mut limits = HashMap::new();
    limits.insert("max_length".into(), settings.queue.max_length);
    limits.insert("per_user_limit".into(), settings.queue.per_user_limit);
    limits
}
