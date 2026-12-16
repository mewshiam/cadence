//! Secrets, activity log and generic metadata.

use cadence_core::{ActivityEvent, Error, Result};
use sqlx::Row;

use crate::{now_rfc3339, parse_time, Storage};

fn map_sql(e: sqlx::Error) -> Error {
    Error::Storage(e.to_string())
}

impl Storage {
    // ----- secrets (stored encrypted by the caller) -----------------------

    pub async fn secret_get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        sqlx::query_scalar::<_, Vec<u8>>("SELECT value FROM secrets WHERE key = ?1")
            .bind(key)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sql)
    }

    pub async fn secret_set(&self, key: &str, value: &[u8]) -> Result<()> {
        if key.trim().is_empty() {
            return Err(Error::InvalidInput("secret key must not be empty".into()));
        }
        sqlx::query("INSERT INTO secrets (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value")
            .bind(key)
            .bind(value)
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        Ok(())
    }

    pub async fn secret_delete(&self, key: &str) -> Result<()> {
        sqlx::query("DELETE FROM secrets WHERE key = ?1")
            .bind(key)
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        Ok(())
    }

    pub async fn secret_keys(&self) -> Result<Vec<String>> {
        let keys: Vec<String> = sqlx::query_scalar("SELECT key FROM secrets ORDER BY key")
            .fetch_all(&self.pool)
            .await
            .map_err(map_sql)?;
        Ok(keys)
    }

    // ----- activity --------------------------------------------------------

    pub async fn activity_add(&self, kind: &str, message: &str) -> Result<i64> {
        let rec = sqlx::query("INSERT INTO activity (at, kind, message) VALUES (?1, ?2, ?3)")
            .bind(now_rfc3339())
            .bind(kind)
            .bind(message)
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        // bounded log of dashboard events
        sqlx::query("DELETE FROM activity WHERE id NOT IN (SELECT id FROM activity ORDER BY id DESC LIMIT 2000)").execute(&self.pool).await.map_err(map_sql)?;
        Ok(rec.last_insert_rowid())
    }

    pub async fn activity(&self, limit: usize) -> Result<Vec<ActivityEvent>> {
        let rows = sqlx::query("SELECT at, kind, message FROM activity ORDER BY id DESC LIMIT ?1")
            .bind(limit as i64)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sql)?;
        rows.iter()
            .map(|row| {
                Ok(ActivityEvent {
                    at: parse_time(&row.try_get::<String, _>("at").map_err(map_sql)?),
                    kind: row.try_get("kind").map_err(map_sql)?,
                    message: row.try_get("message").map_err(map_sql)?,
                })
            })
            .collect()
    }

    pub async fn activity_clear(&self) -> Result<()> {
        sqlx::query("DELETE FROM activity")
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        Ok(())
    }

    // ----- meta ------------------------------------------------------------

    pub async fn meta_get(&self, key: &str) -> Result<Option<String>> {
        sqlx::query_scalar::<_, String>("SELECT value FROM meta WHERE key = ?1")
            .bind(key)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sql)
    }

    pub async fn meta_set(&self, key: &str, value: &str) -> Result<()> {
        sqlx::query("INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value")
            .bind(key)
            .bind(value)
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        Ok(())
    }

    /// Record startup time and return the previous shutdown/startup marker, if any.
    pub async fn record_startup(&self) -> Result<Option<String>> {
        let previous = self.meta_get("last_startup").await?;
        self.meta_set("last_startup", &now_rfc3339()).await?;
        Ok(previous)
    }

    pub async fn record_shutdown(&self) -> Result<()> {
        self.meta_set("last_shutdown", &now_rfc3339()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn secrets_activity_and_meta() {
        let storage = Storage::open_in_memory().await.unwrap();
        assert!(storage.secret_get("ts_identity").await.unwrap().is_none());
        storage
            .secret_set("ts_identity", b"\x01\x02\x03")
            .await
            .unwrap();
        assert_eq!(
            storage.secret_get("ts_identity").await.unwrap().unwrap(),
            vec![1, 2, 3]
        );
        storage.secret_set("ts_identity", b"rotated").await.unwrap();
        assert_eq!(
            storage.secret_get("ts_identity").await.unwrap().unwrap(),
            b"rotated"
        );
        assert_eq!(
            storage.secret_keys().await.unwrap(),
            vec!["ts_identity".to_string()]
        );
        storage.secret_delete("ts_identity").await.unwrap();
        assert!(storage.secret_get("ts_identity").await.unwrap().is_none());
        assert!(storage.secret_set(" ", b"x").await.is_err());

        storage
            .activity_add("play", "Started Track a")
            .await
            .unwrap();
        storage.activity_add("stop", "Stopped").await.unwrap();
        let events = storage.activity(10).await.unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].kind, "stop");
        assert_eq!(events[1].message, "Started Track a");
        storage.activity_clear().await.unwrap();
        assert!(storage.activity(10).await.unwrap().is_empty());

        assert!(storage.record_startup().await.unwrap().is_none());
        assert!(storage.record_startup().await.unwrap().is_some());
        storage.record_shutdown().await.unwrap();
        assert!(storage.meta_get("last_shutdown").await.unwrap().is_some());
        storage.meta_set("schema_note", "hello").await.unwrap();
        assert_eq!(
            storage.meta_get("schema_note").await.unwrap().as_deref(),
            Some("hello")
        );
    }
}
