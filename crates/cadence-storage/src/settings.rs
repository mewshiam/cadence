//! Runtime settings stored as one JSON object per section.

use crate::{from_json, to_json, Storage};
use cadence_core::{Error, Result, Settings};

/// Sections of [`Settings`] in storage order.
pub const SECTIONS: [&str; 9] = [
    "teamspeak",
    "proxy",
    "audio",
    "providers",
    "queue",
    "commands",
    "automation",
    "radio",
    "extras",
];

fn map_sql(e: sqlx::Error) -> Error {
    Error::Storage(e.to_string())
}

impl Storage {
    /// Load all settings; missing sections fall back to their defaults.
    pub async fn load_settings(&self) -> Result<Settings> {
        let rows: Vec<(String, String)> = sqlx::query_as("SELECT key, value FROM settings")
            .fetch_all(&self.pool)
            .await
            .map_err(map_sql)?;
        let mut value = serde_json::to_value(Settings::default())
            .map_err(|e| Error::Internal(e.to_string()))?;
        for (key, json) in rows {
            let parsed: serde_json::Value = serde_json::from_str(&json)
                .map_err(|e| Error::Storage(format!("settings.{key}: {e}")))?;
            if let Some(obj) = value.as_object_mut() {
                obj.insert(key, parsed);
            }
        }
        let mut settings: Settings =
            serde_json::from_value(value).map_err(|e| Error::Storage(format!("settings: {e}")))?;
        settings.normalise();
        Ok(settings)
    }

    /// Store every section (full write after a settings change).
    pub async fn save_settings(&self, settings: &Settings) -> Result<()> {
        let value = serde_json::to_value(settings).map_err(|e| Error::Internal(e.to_string()))?;
        let mut tx = self.pool.begin().await.map_err(map_sql)?;
        for section in SECTIONS {
            let json = value
                .get(section)
                .cloned()
                .unwrap_or(serde_json::Value::Object(Default::default()));
            let text = serde_json::to_string(&json).map_err(|e| Error::Internal(e.to_string()))?;
            sqlx::query("INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value")
                .bind(section)
                .bind(text)
                .execute(&mut *tx)
                .await
                .map_err(map_sql)?;
        }
        tx.commit().await.map_err(map_sql)
    }

    /// Replace one section with a JSON object.
    pub async fn set_setting_section(&self, section: &str, json: &serde_json::Value) -> Result<()> {
        if !SECTIONS.contains(&section) {
            return Err(Error::InvalidInput(format!(
                "unknown settings section `{section}`"
            )));
        }
        let mut settings = self.load_settings().await?;
        settings.merge_json(serde_json::json!({ section: json }))?;
        self.save_settings(&settings).await
    }

    /// Apply a partial settings patch (`{"audio": {"volume": 55}}`).
    pub async fn patch_settings(&self, patch: serde_json::Value) -> Result<Settings> {
        let mut settings = self.load_settings().await?;
        settings.merge_json(patch)?;
        self.save_settings(&settings).await?;
        Ok(settings)
    }

    /// Import complete settings (used by backup restore of the TOML defaults).
    pub async fn import_settings(&self, settings: &Settings) -> Result<()> {
        let mut normalised = settings.clone();
        normalised.normalise();
        self.save_settings(&normalised).await
    }
}

/// Helper for other crates that need to decode a stored JSON column.
pub fn decode<T: serde::de::DeserializeOwned>(text: &str) -> Result<T> {
    from_json(text)
}

/// Helper for other crates that need to encode a JSON column.
pub fn encode<T: serde::Serialize>(value: &T) -> Result<String> {
    to_json(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn settings_round_trip_and_patch() {
        let storage = Storage::open_in_memory().await.unwrap();
        let mut settings = storage.load_settings().await.unwrap();
        settings.teamspeak.host = "voice.example.com".into();
        settings.audio.volume = 33;
        storage.save_settings(&settings).await.unwrap();

        let loaded = storage.load_settings().await.unwrap();
        assert_eq!(loaded.teamspeak.host, "voice.example.com");
        assert_eq!(loaded.audio.volume, 33);
        assert_eq!(loaded.proxy.endpoint, "127.0.0.1:10808");

        let patched = storage
            .patch_settings(serde_json::json!({"audio": {"volume": 77}}))
            .await
            .unwrap();
        assert_eq!(patched.audio.volume, 77);
        assert_eq!(patched.teamspeak.host, "voice.example.com");
        assert!(storage
            .set_setting_section("bogus", &serde_json::json!({}))
            .await
            .is_err());
    }
}
