//! Shared error type for the Cadence application.

use thiserror::Error;

/// Every fallible operation in Cadence returns this error type.
#[derive(Debug, Error)]
pub enum Error {
    #[error("configuration error: {0}")]
    Config(String),

    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("authentication required")]
    Unauthenticated,

    #[error("permission denied: {0}")]
    PermissionDenied(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("storage error: {0}")]
    Storage(String),

    #[error("network error: {0}")]
    Network(String),

    #[error("proxy error: {0}")]
    Proxy(String),

    #[error("media provider error ({provider}): {message}")]
    Provider { provider: String, message: String },

    #[error("audio error: {0}")]
    Audio(String),

    #[error("TeamSpeak error: {0}")]
    TeamSpeak(String),

    #[error("service error: {0}")]
    Service(String),

    #[error("internal error: {0}")]
    Internal(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Log categories. Every component tags its tracing spans with one of these so the
/// logging layers can route events into separate rolling files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LogCategory {
    Application,
    TeamSpeak,
    Provider,
    Proxy,
    Audio,
    Service,
    Security,
}

impl LogCategory {
    pub const ALL: [LogCategory; 7] = [
        LogCategory::Application,
        LogCategory::TeamSpeak,
        LogCategory::Provider,
        LogCategory::Proxy,
        LogCategory::Audio,
        LogCategory::Service,
        LogCategory::Security,
    ];

    /// Target prefix used by tracing spans/events of this category.
    pub fn target_prefix(self) -> &'static str {
        match self {
            LogCategory::Application => "cadence::app",
            LogCategory::TeamSpeak => "cadence::ts3",
            LogCategory::Provider => "cadence::provider",
            LogCategory::Proxy => "cadence::proxy",
            LogCategory::Audio => "cadence::audio",
            LogCategory::Service => "cadence::service",
            LogCategory::Security => "cadence::security",
        }
    }

    /// Lower-case name used in log lines and the dashboard.
    pub fn as_str(self) -> &'static str {
        match self {
            LogCategory::Application => "application",
            LogCategory::TeamSpeak => "teamspeak",
            LogCategory::Provider => "provider",
            LogCategory::Proxy => "proxy",
            LogCategory::Audio => "audio",
            LogCategory::Service => "service",
            LogCategory::Security => "security",
        }
    }
}

impl std::str::FromStr for LogCategory {
    type Err = ();

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        LogCategory::ALL
            .iter()
            .copied()
            .find(|c| c.as_str() == s)
            .ok_or(())
    }
}
