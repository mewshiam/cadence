//! Stopping and restarting the bot, and the Windows service when the build manages it.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use cadence_core::Result;
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceMode {
    Application,
    Service,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupType {
    Automatic,
    Manual,
    Disabled,
}

impl StartupType {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "automatic" | "auto" => Some(Self::Automatic),
            "manual" => Some(Self::Manual),
            "disabled" => Some(Self::Disabled),
            _ => None,
        }
    }
}

/// What the dashboard's service page can do. The Windows build implements this with the
/// service control manager; every other build stops the application itself.
#[async_trait]
pub trait ServiceControl: Send + Sync {
    fn mode(&self) -> ServiceMode;
    fn installed(&self) -> bool {
        false
    }
    fn startup_type(&self) -> Option<StartupType> {
        None
    }
    fn install_path(&self) -> Option<PathBuf> {
        None
    }
    fn account(&self) -> Option<String> {
        None
    }
    /// How the service restarts after a failure, in words.
    fn recovery(&self) -> Option<String> {
        None
    }
    async fn install(&self, _startup: StartupType) -> Result<()> {
        Err(cadence_core::Error::Service(
            "this build cannot register the Windows service".into(),
        ))
    }
    async fn uninstall(&self) -> Result<()> {
        Err(cadence_core::Error::Service(
            "this build cannot remove the Windows service".into(),
        ))
    }
    async fn set_startup(&self, _startup: StartupType) -> Result<()> {
        Err(cadence_core::Error::Service(
            "this build cannot change the service startup type".into(),
        ))
    }
    /// Stop the bot.
    async fn stop(&self);
    /// Stop the bot and start it again.
    async fn restart(&self);
    /// Set once `restart` was called; the process launcher starts the bot again.
    fn restart_requested(&self) -> bool {
        false
    }
}

/// Application mode: the bot stops by signalling its shutdown channel; a restart is a
/// stop with the restart flag set, which the launcher honours.
pub struct LocalControl {
    shutdown: tokio::sync::watch::Sender<bool>,
    restart: Arc<AtomicBool>,
}

impl LocalControl {
    pub fn new(shutdown: tokio::sync::watch::Sender<bool>, restart: Arc<AtomicBool>) -> Self {
        Self { shutdown, restart }
    }
}

#[async_trait]
impl ServiceControl for LocalControl {
    fn mode(&self) -> ServiceMode {
        ServiceMode::Application
    }

    async fn stop(&self) {
        let _ = self.shutdown.send(true);
    }

    async fn restart(&self) {
        self.restart.store(true, Ordering::SeqCst);
        let _ = self.shutdown.send(true);
    }

    fn restart_requested(&self) -> bool {
        self.restart.load(Ordering::SeqCst)
    }
}

/// The service page of the dashboard.
#[derive(Clone, Debug, Serialize)]
pub struct ServiceStatus {
    pub mode: ServiceMode,
    pub running: bool,
    pub installed: bool,
    pub startup_type: Option<StartupType>,
    pub install_path: Option<PathBuf>,
    pub account: Option<String>,
    pub recovery: Option<String>,
    pub pid: u32,
    pub started_at: Option<String>,
    pub last_startup: Option<String>,
    pub last_shutdown: Option<String>,
    pub uptime_seconds: u64,
}
