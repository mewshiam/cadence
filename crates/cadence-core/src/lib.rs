//! Cadence core: configuration, data paths, domain models, permissions and errors.
//!
//! This crate has no runtime dependencies beyond serde and is shared by every other crate.

pub mod config;
pub mod error;
pub mod models;
pub mod permissions;

pub use config::{
    AudioSettings, AutomationSettings, BootstrapConfig, CommandSettings, DataPaths, ExtraSettings,
    ProviderSettings, ProxyProtocol, ProxySettings, QueueSettings, RadioSettings, Settings,
    TsSettings, DEFAULT_BIND, DEFAULT_PROXY_ENDPOINT, DEFAULT_TS3_PORT,
};
pub use error::{Error, LogCategory, Result};
pub use models::*;
pub use permissions::{
    Actor, Permission, PermissionSet, Role, UserAccount, ROLE_ADMIN, ROLE_DJ, ROLE_LISTENER,
    ROLE_MODERATOR,
};

/// Application version from `Cargo.toml`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Name of the application (used for the window class, mutex and service names).
pub const APP_NAME: &str = "Cadence";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_permission_has_a_unique_name() {
        let mut names: Vec<&str> = Permission::ALL.iter().map(|p| p.as_str()).collect();
        names.sort();
        let before = names.len();
        names.dedup();
        assert_eq!(before, names.len());
        assert_eq!(names.len(), Permission::ALL.len());
    }
}
