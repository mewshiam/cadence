//! Application configuration.
//!
//! Two layers exist:
//!
//! * The **bootstrap file** (`config/cadence.toml`, see [`BootstrapConfig`]) is read before
//!   anything else. It fixes the data directory, the dashboard bind address and the log
//!   level, because those are needed to even reach the database. It can also carry initial
//!   values for every runtime setting; those are only applied when the database has no value
//!   yet (first start) or when `settings.reset_on_start` is enabled.
//! * The **runtime settings** ([`Settings`]) live in SQLite and are edited from the
//!   dashboard or through chat commands. They are the single source of truth while the
//!   application runs.

use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// Default dashboard address: loopback only.
pub const DEFAULT_BIND: &str = "127.0.0.1:8080";
/// Default TeamSpeak voice port.
pub const DEFAULT_TS3_PORT: u16 = 9987;
/// Default media proxy endpoint (host machine itself, no Docker gateway logic).
pub const DEFAULT_PROXY_ENDPOINT: &str = "127.0.0.1:10808";

/// Protocol spoken by the configured media proxy. The endpoint alone does not tell whether
/// a proxy is SOCKS5 or HTTP, so this must be chosen explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProxyProtocol {
    #[default]
    Socks5,
    Http,
    /// HTTPS proxy (TLS to the proxy itself).
    Https,
}

impl ProxyProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            ProxyProtocol::Socks5 => "socks5",
            ProxyProtocol::Http => "http",
            ProxyProtocol::Https => "https",
        }
    }

    pub fn parse(s: &str) -> Result<ProxyProtocol> {
        match s.trim().to_ascii_lowercase().as_str() {
            "socks5" | "socks5h" => Ok(ProxyProtocol::Socks5),
            "http" => Ok(ProxyProtocol::Http),
            "https" => Ok(ProxyProtocol::Https),
            other => Err(Error::Config(format!(
                "unknown proxy protocol `{other}` (expected socks5, http or https)"
            ))),
        }
    }

    /// reqwest proxy URL scheme for this protocol.
    pub fn scheme(self) -> &'static str {
        match self {
            ProxyProtocol::Socks5 => "socks5",
            ProxyProtocol::Http => "http",
            ProxyProtocol::Https => "https",
        }
    }
}

// ---------------------------------------------------------------------------
// Bootstrap file
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct BootstrapConfig {
    pub app: BootstrapApp,
    pub server: BootstrapServer,
    pub logging: BootstrapLogging,
    /// Initial runtime settings (applied when the database has no value yet).
    pub settings: Option<Settings>,
    /// Replace all runtime settings in the database with `settings` on every start.
    pub settings_reset_on_start: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BootstrapApp {
    /// Override the data directory (also settable with `--data-dir` or `CADENCE_DATA_DIR`).
    pub data_dir: Option<PathBuf>,
    /// Open the dashboard in the default browser when the desktop application starts.
    pub open_browser: bool,
    /// Name shown in the window title, tray and dashboard header.
    pub product_name: String,
}

impl Default for BootstrapApp {
    fn default() -> Self {
        Self {
            data_dir: None,
            open_browser: true,
            product_name: "Cadence".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BootstrapServer {
    /// `ip:port` to listen on. Loopback by default; LAN access requires `allow_lan`.
    pub bind: String,
    /// Explicit opt-in for binding to a non-loopback address.
    pub allow_lan: bool,
    /// Additional origins accepted for state-changing requests (scheme://host:port).
    pub trusted_origins: Vec<String>,
}

impl Default for BootstrapServer {
    fn default() -> Self {
        Self {
            bind: DEFAULT_BIND.to_string(),
            allow_lan: false,
            trusted_origins: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BootstrapLogging {
    /// `trace`, `debug`, `info`, `warn`, `error` or an env-filter expression.
    pub level: String,
    /// Also write logs to the console (useful when running in a terminal).
    pub console: bool,
    /// Keep this many daily files per category.
    pub max_files: usize,
    /// Write logs as JSON lines instead of human-readable text.
    pub json: bool,
}

impl Default for BootstrapLogging {
    fn default() -> Self {
        Self {
            level: "info".to_string(),
            console: cfg!(debug_assertions),
            max_files: 14,
            json: false,
        }
    }
}

impl BootstrapConfig {
    pub fn load_from_file(path: &Path) -> Result<BootstrapConfig> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| Error::Config(format!("cannot read {}: {e}", path.display())))?;
        toml::from_str(&text)
            .map_err(|e| Error::Config(format!("invalid config file {}: {e}", path.display())))
    }

    pub fn to_toml(&self) -> Result<String> {
        toml::to_string_pretty(self)
            .map_err(|e| Error::Config(format!("cannot serialise config: {e}")))
    }

    pub fn write_to_file(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| Error::Config(format!("cannot create {}: {e}", parent.display())))?;
        }
        std::fs::write(path, self.to_toml()?)
            .map_err(|e| Error::Config(format!("cannot write {}: {e}", path.display())))
    }

    pub fn bind_address(&self) -> Result<SocketAddr> {
        let addr: SocketAddr = self.server.bind.parse().map_err(|e| {
            Error::Config(format!("invalid server.bind `{}`: {e}", self.server.bind))
        })?;
        if !addr.ip().is_loopback() && !self.server.allow_lan {
            return Err(Error::Config(format!(
                "server.bind `{}` is not loopback; set server.allow_lan = true to expose the dashboard to the LAN",
                self.server.bind
            )));
        }
        Ok(addr)
    }
}

// ---------------------------------------------------------------------------
// Runtime settings (stored in SQLite)
// ---------------------------------------------------------------------------

/// All runtime-editable settings. Every field has a default so partial JSON can be merged in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Settings {
    pub teamspeak: TsSettings,
    pub proxy: ProxySettings,
    pub audio: AudioSettings,
    pub providers: ProviderSettings,
    pub queue: QueueSettings,
    pub commands: CommandSettings,
    pub automation: AutomationSettings,
    pub radio: RadioSettings,
    pub extras: ExtraSettings,
}

impl Settings {
    /// Merge a JSON object into these settings (`null` resets a field to its default).
    pub fn merge_json(&mut self, patch: serde_json::Value) -> Result<()> {
        let mut current =
            serde_json::to_value(&*self).map_err(|e| Error::Internal(e.to_string()))?;
        merge_values(&mut current, patch)?;
        clamp_json_numbers(&mut current);
        *self = serde_json::from_value(current)
            .map_err(|e| Error::InvalidInput(format!("invalid settings: {e}")))?;
        self.normalise();
        Ok(())
    }

    /// Clamp values into their valid ranges (same ranges as [`NUMERIC_RANGES`]).
    pub fn normalise(&mut self) {
        self.teamspeak.port = if self.teamspeak.port == 0 {
            DEFAULT_TS3_PORT
        } else {
            self.teamspeak.port
        };
        self.teamspeak.connect_timeout_seconds =
            self.teamspeak.connect_timeout_seconds.clamp(1, 300);
        self.teamspeak.reconnect_min_seconds = self.teamspeak.reconnect_min_seconds.clamp(1, 3600);
        self.teamspeak.reconnect_max_seconds = self
            .teamspeak
            .reconnect_max_seconds
            .clamp(self.teamspeak.reconnect_min_seconds, 86_400);
        self.proxy.retry_seconds = self.proxy.retry_seconds.clamp(1, 3600);
        self.proxy.test_interval_seconds = self.proxy.test_interval_seconds.clamp(5, 3600);
        self.audio.bitrate_bps = self.audio.bitrate_bps.clamp(16_000, 320_000);
        self.audio.volume = self.audio.volume.clamp(0, 150);
        if !self.audio.target_lufs.is_finite() {
            self.audio.target_lufs = AudioSettings::default().target_lufs;
        }
        self.audio.target_lufs = self.audio.target_lufs.clamp(-40.0, 0.0);
        self.audio.buffer_ms = self.audio.buffer_ms.clamp(200, 30_000);
        self.audio.complexity = self.audio.complexity.min(10);
        self.providers.timeout_seconds = self.providers.timeout_seconds.clamp(1, 600);
        self.providers.retries = self.providers.retries.min(10);
        self.providers.fallback_min_confidence = self.providers.fallback_min_confidence.min(100);
        self.queue.max_length = self.queue.max_length.clamp(1, 10_000);
        self.queue.per_user_limit = self.queue.per_user_limit.clamp(1, 1000);
        self.automation.cache_max_age_hours = self.automation.cache_max_age_hours.clamp(1, 8760);
        self.automation.cache_max_size_mib = self.automation.cache_max_size_mib.clamp(16, 102_400);
        self.automation.cache_max_file_mib = self.automation.cache_max_file_mib.min(16_384);
        self.automation.prefetch_upcoming = self.automation.prefetch_upcoming.min(50);
        self.automation.empty_channel_grace_seconds =
            self.automation.empty_channel_grace_seconds.min(86_400);
    }
}

/// Numeric setting paths and the range they are clamped into before validation. A value outside
/// its range is corrected instead of rejected so one bad field never prevents the settings from loading.
const NUMERIC_RANGES: &[(&str, f64, f64)] = &[
    ("teamspeak.port", 0.0, 65_535.0),
    ("teamspeak.connect_timeout_seconds", 1.0, 300.0),
    ("teamspeak.reconnect_min_seconds", 1.0, 3600.0),
    ("teamspeak.reconnect_max_seconds", 1.0, 86_400.0),
    ("proxy.retry_seconds", 1.0, 3600.0),
    ("proxy.test_interval_seconds", 5.0, 3600.0),
    ("audio.bitrate_bps", 16_000.0, 320_000.0),
    ("audio.volume", 0.0, 150.0),
    ("audio.target_lufs", -40.0, 0.0),
    ("audio.buffer_ms", 200.0, 30_000.0),
    ("audio.complexity", 0.0, 10.0),
    ("providers.timeout_seconds", 1.0, 600.0),
    ("providers.retries", 0.0, 10.0),
    ("providers.fallback_min_confidence", 0.0, 100.0),
    ("queue.max_length", 1.0, 10_000.0),
    ("queue.per_user_limit", 1.0, 1000.0),
    ("automation.cache_max_age_hours", 1.0, 8760.0),
    ("automation.cache_max_size_mib", 16.0, 102_400.0),
    ("automation.cache_max_file_mib", 0.0, 16_384.0),
    ("automation.prefetch_upcoming", 0.0, 50.0),
    ("automation.empty_channel_grace_seconds", 0.0, 86_400.0),
];

fn clamp_json_numbers(value: &mut serde_json::Value) {
    for (path, min, max) in NUMERIC_RANGES {
        let (section, field) = path.split_once('.').expect("section.field");
        let Some(field_value) = value.get_mut(section).and_then(|s| s.get_mut(field)) else {
            continue;
        };
        let Some(number) = field_value.as_f64() else {
            continue;
        };
        let clamped = number.clamp(*min, *max);
        if clamped == number {
            continue;
        }
        *field_value = if field_value.is_f64() {
            serde_json::Value::from(clamped)
        } else {
            serde_json::Value::from(clamped.round() as i64)
        };
    }
}

/// Replace `null` values by the default at that path, then merge `patch` into `base`.
fn merge_values(base: &mut serde_json::Value, patch: serde_json::Value) -> Result<()> {
    let defaults =
        serde_json::to_value(Settings::default()).map_err(|e| Error::Internal(e.to_string()))?;
    merge_inner(base, patch, &defaults)
}

fn merge_inner(
    base: &mut serde_json::Value,
    patch: serde_json::Value,
    defaults: &serde_json::Value,
) -> Result<()> {
    match patch {
        serde_json::Value::Object(map) => {
            if !base.is_object() {
                *base = serde_json::Map::new().into();
            }
            for (key, value) in map {
                let entry = base
                    .as_object_mut()
                    .expect("checked above")
                    .entry(key.clone())
                    .or_insert_with(|| {
                        defaults
                            .get(&key)
                            .cloned()
                            .unwrap_or(serde_json::Value::Null)
                    });
                let child_defaults = defaults.get(&key).unwrap_or(&serde_json::Value::Null);
                if value.is_null() {
                    *entry = child_defaults.clone();
                } else {
                    merge_inner(entry, value, child_defaults)?;
                }
            }
            Ok(())
        }
        other => {
            *base = other;
            Ok(())
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TsSettings {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    /// Server password, stored encrypted.
    pub password: String,
    pub nickname: String,
    /// Channel path ("Lobby/Music") or numeric channel id ("12") to join after connecting.
    pub default_channel: String,
    pub channel_password: String,
    /// Seconds to wait for the connection handshake.
    pub connect_timeout_seconds: u32,
    pub reconnect_min_seconds: u64,
    pub reconnect_max_seconds: u64,
    /// Rejoin the configured channel after a kick.
    pub recover_after_kick: bool,
    /// Announce the current track in chat when it changes.
    pub announce_track: bool,
    /// Description shown in the client's server info ("playing …").
    pub set_description: bool,
}

impl Default for TsSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            host: String::new(),
            port: DEFAULT_TS3_PORT,
            password: String::new(),
            nickname: "Cadence".to_string(),
            default_channel: String::new(),
            channel_password: String::new(),
            connect_timeout_seconds: 20,
            reconnect_min_seconds: 2,
            reconnect_max_seconds: 120,
            recover_after_kick: true,
            announce_track: true,
            set_description: true,
        }
    }
}

impl TsSettings {
    /// `host:port` for the TeamSpeak voice connection.
    pub fn address(&self) -> String {
        let host = self.host.trim().trim_start_matches("ts3://");
        if host.contains(':') && !host.starts_with('[') {
            // host already carries a port
            host.to_string()
        } else {
            format!("{host}:{}", self.port)
        }
    }

    pub fn is_configured(&self) -> bool {
        !self.host.trim().is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxySettings {
    /// Media traffic *must* use the proxy. When enabled and the proxy is down, media fails
    /// with a clear error instead of silently connecting directly.
    pub enabled: bool,
    /// `host:port` of the proxy on this machine (default `127.0.0.1:10808`).
    pub endpoint: String,
    pub protocol: ProxyProtocol,
    pub username: String,
    pub password: String,
    /// Resolve media host names on the proxy (SOCKS5h). Keep enabled for privacy and for
    /// proxies that cannot reach names resolved locally.
    pub remote_dns: bool,
    /// Seconds between retries when the proxy is unreachable.
    pub retry_seconds: u64,
    /// Background probe interval while media is idle (0 disables probing).
    pub test_interval_seconds: u64,
}

impl Default for ProxySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            endpoint: DEFAULT_PROXY_ENDPOINT.to_string(),
            protocol: ProxyProtocol::Socks5,
            username: String::new(),
            password: String::new(),
            remote_dns: true,
            retry_seconds: 5,
            test_interval_seconds: 30,
        }
    }
}

impl ProxySettings {
    /// Full reqwest proxy URL including credentials, e.g. `socks5://user:pw@127.0.0.1:10808`.
    pub fn proxy_url(&self) -> Result<String> {
        let endpoint = self.endpoint.trim();
        // An explicit scheme, a bracketed IPv6 address or `host:port` is complete; anything
        // else is a bare host name (possibly IPv6 without brackets) and gets brackets.
        let endpoint = if endpoint.contains("://")
            || endpoint.starts_with('[')
            || endpoint.matches(':').count() == 1
        {
            endpoint.to_string()
        } else {
            format!("[{endpoint}]")
        };
        // SOCKS5 with remote DNS uses the `socks5h` scheme so the proxy resolves host names.
        let scheme = match self.protocol {
            ProxyProtocol::Socks5 if self.remote_dns => "socks5h",
            other => other.scheme(),
        };
        if !self.username.is_empty() || !self.password.is_empty() {
            let user = urlencoding_override(&self.username);
            let pass = urlencoding_override(&self.password);
            let credentials = if self.password.is_empty() {
                user
            } else {
                format!("{user}:{pass}")
            };
            Ok(format!("{scheme}://{credentials}@{endpoint}"))
        } else {
            Ok(format!("{scheme}://{endpoint}"))
        }
    }
}

/// Minimal percent-encoding for the user-info part of a proxy URL (RFC 3986 unreserved set).
fn urlencoding_override(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioSettings {
    /// Opus bitrate for the TeamSpeak voice packets.
    pub bitrate_bps: u32,
    /// false = stereo (OpusMusic), true = mono.
    pub mono: bool,
    /// Master volume 0-150 (100 = unchanged).
    pub volume: u8,
    /// Normalise loudness towards `target_lufs` (EBU R128 style measurement).
    pub normalize: bool,
    pub target_lufs: f64,
    /// Milliseconds of decoded audio kept ahead of the pacer.
    pub buffer_ms: u32,
    /// Lower CPU usage at the cost of quality (0-10, libopus default 5 at 48 kHz... we use 8 for music).
    pub complexity: u8,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            bitrate_bps: 96_000,
            mono: false,
            volume: 80,
            normalize: true,
            target_lufs: -16.0,
            buffer_ms: 2_000,
            complexity: 8,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderSettings {
    pub youtube: bool,
    pub soundcloud: bool,
    pub direct: bool,
    pub radio: bool,
    /// Search order used when a track has to be found on an alternative source.
    pub priority: Vec<String>,
    /// Seconds before a provider request is abandoned.
    pub timeout_seconds: u32,
    pub retries: u32,
    /// Minimum match confidence (0-100) to substitute a track from another provider.
    pub fallback_min_confidence: u8,
    /// SoundCloud API client id; auto-discovered when empty.
    pub soundcloud_client_id: String,
}

impl Default for ProviderSettings {
    fn default() -> Self {
        Self {
            youtube: true,
            soundcloud: true,
            direct: true,
            radio: true,
            priority: vec!["youtube".into(), "soundcloud".into(), "direct".into()],
            timeout_seconds: 20,
            retries: 2,
            fallback_min_confidence: 70,
            soundcloud_client_id: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QueueSettings {
    pub max_length: usize,
    pub per_user_limit: usize,
    pub duplicate_detection: bool,
    /// Pre-shuffle playlists when they are loaded.
    pub playlist_shuffle: bool,
}

impl Default for QueueSettings {
    fn default() -> Self {
        Self {
            max_length: 100,
            per_user_limit: 20,
            duplicate_detection: true,
            playlist_shuffle: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandSettings {
    /// Chat command prefix.
    pub prefix: String,
    /// Answer commands in the channel they were written in (otherwise private message).
    pub reply_in_channel: bool,
    /// Ignore the bot's own messages and other bots.
    pub ignore_bots: bool,
    /// Show the "now playing" name of the user who requested a track.
    pub show_requester: bool,
}

impl Default for CommandSettings {
    fn default() -> Self {
        Self {
            prefix: "!".to_string(),
            reply_in_channel: true,
            ignore_bots: true,
            show_requester: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutomationSettings {
    /// Pause when the bot's channel has no other human listeners.
    pub pause_when_channel_empty: bool,
    /// Resume when a listener returns.
    pub resume_when_listeners_return: bool,
    /// Keep playing even when nobody is in the channel (disables the two options above).
    pub always_on: bool,
    /// Start the TeamSpeak engine automatically when the application starts.
    pub auto_connect: bool,
    /// Restore the queue from the database on start.
    pub restore_queue: bool,
    /// Delete cached downloads that have not been used for this many hours (minimum 1).
    pub cache_max_age_hours: u32,
    /// Maximum size of the media cache in MiB; the least recently used files are removed first.
    pub cache_max_size_mib: u32,
    /// Keep downloaded audio on disk so it plays again without a new download.
    pub cache_enabled: bool,
    /// Files larger than this many MiB are played but not kept (0 keeps every size).
    pub cache_max_file_mib: u32,
    /// Upcoming queue entries downloaded in the background so they start instantly (0 disables).
    pub prefetch_upcoming: usize,
    /// Seconds without listeners before pausing.
    pub empty_channel_grace_seconds: u64,
}

impl Default for AutomationSettings {
    fn default() -> Self {
        Self {
            pause_when_channel_empty: false,
            resume_when_listeners_return: true,
            always_on: true,
            auto_connect: true,
            restore_queue: true,
            cache_max_age_hours: 72,
            cache_max_size_mib: 512,
            cache_enabled: true,
            cache_max_file_mib: 128,
            prefetch_upcoming: 2,
            empty_channel_grace_seconds: 60,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RadioSettings {
    /// Play the radio when the queue is empty.
    pub auto_dj: bool,
    /// Station id used for Auto-DJ (empty = the first station).
    pub auto_dj_station: String,
}

/// Optional modules that are not part of the core music path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtraSettings {
    pub soundboard_enabled: bool,
    pub tts_enabled: bool,
    pub greetings_enabled: bool,
    /// Greeting sent (privately) to users entering the bot's channel; `{name}` is replaced.
    pub greeting_template: String,
}

impl Default for ExtraSettings {
    fn default() -> Self {
        Self {
            soundboard_enabled: true,
            tts_enabled: false,
            greetings_enabled: false,
            greeting_template: "Welcome {name}! Type !help for music commands.".to_string(),
        }
    }
}

/// Data paths shared by the desktop application and the Windows service.
#[derive(Debug, Clone)]
pub struct DataPaths {
    pub root: PathBuf,
}

impl DataPaths {
    /// Resolve the data directory: explicit argument > `CADENCE_DATA_DIR` > platform default.
    pub fn resolve(explicit: Option<&Path>) -> Result<DataPaths> {
        let root = if let Some(p) = explicit {
            p.to_path_buf()
        } else if let Ok(env) = std::env::var("CADENCE_DATA_DIR") {
            if env.trim().is_empty() {
                return Err(Error::Config("CADENCE_DATA_DIR is set but empty".into()));
            }
            PathBuf::from(env)
        } else {
            default_data_dir()?
        };
        let paths = DataPaths { root };
        paths.ensure_created()?;
        Ok(paths)
    }

    pub fn ensure_created(&self) -> Result<()> {
        for dir in self.all_dirs() {
            std::fs::create_dir_all(&dir)
                .map_err(|e| Error::Config(format!("cannot create {}: {e}", dir.display())))?;
        }
        Ok(())
    }

    pub fn all_dirs(&self) -> Vec<PathBuf> {
        vec![
            self.root.clone(),
            self.config_dir(),
            self.data_dir(),
            self.logs_dir(),
            self.cache_dir(),
            self.soundboard_dir(),
        ]
    }

    pub fn config_dir(&self) -> PathBuf {
        self.root.join("config")
    }
    pub fn config_file(&self) -> PathBuf {
        self.config_dir().join("cadence.toml")
    }
    pub fn data_dir(&self) -> PathBuf {
        self.root.join("data")
    }
    pub fn database_file(&self) -> PathBuf {
        self.data_dir().join("cadence.db")
    }
    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }
    pub fn cache_dir(&self) -> PathBuf {
        self.root.join("cache")
    }
    pub fn soundboard_dir(&self) -> PathBuf {
        self.data_dir().join("soundboard")
    }
    pub fn backup_dir(&self) -> PathBuf {
        self.root.join("backups")
    }
    pub fn instance_lock_file(&self) -> PathBuf {
        self.data_dir().join("instance.lock")
    }
    pub fn pid_file(&self) -> PathBuf {
        self.data_dir().join("cadence.pid")
    }
}

/// Platform default data directory.
///
/// * Windows: `%ProgramData%\ModernTS3MusicBot` (shared by the desktop app and the service).
/// * Linux/macOS: `$XDG_DATA_HOME/cadence` (development and tests).
pub fn default_data_dir() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        let program_data = std::env::var_os("ProgramData")
            .ok_or_else(|| Error::Config("%ProgramData% is not set".into()))?;
        return Ok(PathBuf::from(program_data).join("ModernTS3MusicBot"));
    }
    #[cfg(not(windows))]
    {
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
            if !xdg.trim().is_empty() {
                return Ok(PathBuf::from(xdg).join("cadence"));
            }
        }
        let home = std::env::var("HOME").map_err(|_| {
            Error::Config("neither CADENCE_DATA_DIR, XDG_DATA_HOME nor HOME is set".into())
        })?;
        Ok(PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("cadence"))
    }
}

/// Name of the Windows service and of the named pipe used for single-instance IPC.
pub const SERVICE_NAME: &str = "CadenceMusicBot";
pub const SERVICE_DISPLAY_NAME: &str = "Cadence TeamSpeak 3 Music Bot";
pub const IPC_PIPE_NAME: &str = "CadenceMusicBot.Ipc";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_settings_are_normalised() {
        let s = Settings::default();
        assert_eq!(s.proxy.endpoint, DEFAULT_PROXY_ENDPOINT);
        assert_eq!(s.teamspeak.port, 9987);
        assert!(s.proxy.remote_dns);
    }

    #[test]
    fn proxy_url_builds_with_and_without_credentials() {
        let mut p = ProxySettings::default();
        assert_eq!(p.proxy_url().unwrap(), "socks5h://127.0.0.1:10808");
        p.protocol = ProxyProtocol::Http;
        p.username = "user@x".into();
        p.password = "p:w".into();
        assert_eq!(
            p.proxy_url().unwrap(),
            "http://user%40x:p%3Aw@127.0.0.1:10808"
        );
        p.endpoint = "[::1]".into();
        assert_eq!(p.proxy_url().unwrap(), "http://user%40x:p%3Aw@[::1]");
        p.endpoint = "proxy.local:3128".into();
        assert_eq!(
            p.proxy_url().unwrap(),
            "http://user%40x:p%3Aw@proxy.local:3128"
        );
        let mut socks = ProxySettings::default();
        assert_eq!(socks.proxy_url().unwrap(), "socks5h://127.0.0.1:10808");
        socks.remote_dns = false;
        assert_eq!(socks.proxy_url().unwrap(), "socks5://127.0.0.1:10808");
        socks.username = "u".into();
        assert_eq!(socks.proxy_url().unwrap(), "socks5://u@127.0.0.1:10808");
    }

    #[test]
    fn merge_json_updates_and_resets_fields() {
        let mut s = Settings::default();
        s.merge_json(serde_json::json!({"teamspeak": {"host": "ts.example.com", "nickname": "Jukebox"}, "audio": {"volume": 42}}))
            .unwrap();
        assert_eq!(s.teamspeak.host, "ts.example.com");
        assert_eq!(s.teamspeak.nickname, "Jukebox");
        assert_eq!(s.audio.volume, 42);
        // null resets to default
        s.merge_json(serde_json::json!({"audio": {"volume": null}}))
            .unwrap();
        assert_eq!(s.audio.volume, Settings::default().audio.volume);
        // out-of-range values are clamped
        s.merge_json(serde_json::json!({"audio": {"volume": 999}}))
            .unwrap();
        assert_eq!(s.audio.volume, 150);
        // wrong type is rejected
        assert!(s
            .merge_json(serde_json::json!({"audio": {"volume": "loud"}}))
            .is_err());
    }

    #[test]
    fn bind_address_rejects_lan_without_opt_in() {
        let mut cfg = BootstrapConfig::default();
        assert!(cfg.bind_address().is_ok());
        cfg.server.bind = "0.0.0.0:8080".into();
        assert!(cfg.bind_address().is_err());
        cfg.server.allow_lan = true;
        assert!(cfg.bind_address().is_ok());
    }

    #[test]
    fn bootstrap_config_round_trips_through_toml() {
        let cfg = BootstrapConfig::default();
        let text = cfg.to_toml().unwrap();
        let parsed: BootstrapConfig = toml::from_str(&text).unwrap();
        assert_eq!(parsed.server.bind, DEFAULT_BIND);
    }
}
