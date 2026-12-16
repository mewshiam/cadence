//! Persistent TeamSpeak identity.
//!
//! The identity is the key pair a TeamSpeak server knows a client by. It is created on the
//! first start, kept in a JSON file under the data directory and re-used for every
//! connection, so the bot keeps its unique id, its permissions and its server groups. An
//! identity exported from the official client can be imported instead.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use base64::Engine;
use cadence_core::{Error, Result};
use serde::{Deserialize, Serialize};
use tsclientlib::Identity;

#[derive(Serialize, Deserialize)]
struct Stored {
    identity: Identity,
    /// Unique id the server sees for this key.
    uid: String,
    created_at: String,
}

pub struct IdentityStore {
    path: PathBuf,
}

impl IdentityStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The stored identity, or a newly created one (hash cash level 8, like the official
    /// client creates for new users), which is then stored.
    pub fn load_or_create(&self) -> Result<Identity> {
        if self.path.exists() {
            return self.load();
        }
        let identity = Identity::create();
        self.save(&identity)?;
        Ok(identity)
    }

    pub fn load(&self) -> Result<Identity> {
        let text = fs::read_to_string(&self.path).map_err(|e| {
            Error::TeamSpeak(format!(
                "cannot read the identity file {}: {e}",
                self.path.display()
            ))
        })?;
        let stored: Stored = serde_json::from_str(&text).map_err(|e| {
            Error::TeamSpeak(format!(
                "the identity file {} is damaged: {e}",
                self.path.display()
            ))
        })?;
        Ok(stored.identity)
    }

    /// Replaces the identity with one exported from a TeamSpeak client
    /// (`<counter>V<key>`), keeping the counter the client computed.
    pub fn import(&self, exported: &str) -> Result<Identity> {
        let identity = Identity::new_from_ts_str(exported.trim())
            .map_err(|e| Error::TeamSpeak(format!("not a TeamSpeak identity: {e}")))?;
        self.save(&identity)?;
        Ok(identity)
    }

    pub fn save(&self, identity: &Identity) -> Result<()> {
        let stored = Stored {
            identity: identity.clone(),
            uid: uid_of(identity),
            created_at: chrono::Utc::now().to_rfc3339(),
        };
        let text = serde_json::to_string_pretty(&stored)
            .map_err(|e| Error::TeamSpeak(format!("cannot encode the identity: {e}")))?;
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                Error::TeamSpeak(format!("cannot create {}: {e}", parent.display()))
            })?;
        }
        let temporary = self.path.with_extension("tmp");
        let mut file = fs::File::create(&temporary)
            .map_err(|e| Error::TeamSpeak(format!("cannot write {}: {e}", temporary.display())))?;
        file.write_all(text.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|e| Error::TeamSpeak(format!("cannot write {}: {e}", temporary.display())))?;
        drop(file);
        fs::rename(&temporary, &self.path).map_err(|e| {
            Error::TeamSpeak(format!("cannot replace {}: {e}", self.path.display()))
        })?;
        Ok(())
    }
}

/// The unique id the server derives from the identity's public key.
pub fn uid_of(identity: &Identity) -> String {
    identity.key().to_pub().get_uid()
}

/// The identity in the text form the TeamSpeak client exports and imports.
pub fn export(identity: &Identity) -> String {
    format!(
        "{}V{}",
        identity.counter(),
        base64::engine::general_purpose::STANDARD.encode(identity.key().to_short())
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let directory =
            std::env::temp_dir().join(format!("cadence-identity-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        directory
    }

    #[test]
    fn a_new_identity_is_created_once_and_kept() {
        let directory = scratch("create");
        let store = IdentityStore::new(directory.join("identity.json"));
        let first = store.load_or_create().unwrap();
        let second = store.load_or_create().unwrap();
        assert_eq!(uid_of(&first), uid_of(&second));
        assert!(
            first.level() >= 8,
            "a fresh identity must reach level 8, got {}",
            first.level()
        );
        assert!(store.path().exists());
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn an_exported_client_identity_round_trips() {
        let directory = scratch("import");
        let store = IdentityStore::new(directory.join("identity.json"));
        let created = store.load_or_create().unwrap();
        let exported = export(&created);
        store.import(&exported).unwrap();
        let imported = store.load().unwrap();
        assert_eq!(uid_of(&imported), uid_of(&created));
        assert_eq!(imported.counter(), created.counter());
        assert!(store.import("not an identity").is_err());
        let _ = fs::remove_dir_all(&directory);
    }
}
