//! Cadence persistent storage (SQLite via sqlx).
//!
//! The desktop application and the Windows service open the same file under
//! `%ProgramData%\ModernTS3MusicBot\data\cadence.db`. SQLite in WAL mode allows the two
//! processes to coordinate through the shared state while the single-instance lock makes
//! sure only one of them runs the bot.

pub mod library;
pub mod misc;
pub mod queue;
pub mod settings;
pub mod users;

use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use cadence_core::{Error, Result};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::Row;
use sqlx::SqlitePool;

/// Serialise a value for storage.
pub fn to_json<T: serde::Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|e| Error::Storage(format!("serialise: {e}")))
}

/// Deserialise a JSON column.
pub fn from_json<T: serde::de::DeserializeOwned>(text: &str) -> Result<T> {
    serde_json::from_str(text).map_err(|e| Error::Storage(format!("deserialise stored value: {e}")))
}

/// Current time as RFC 3339.
pub fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// Parse an RFC 3339 timestamp produced by [`now_rfc3339`].
pub fn parse_time(text: &str) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339(text)
        .map(|t| t.with_timezone(&chrono::Utc))
        .unwrap_or_else(|_| chrono::Utc::now())
}

/// Database handle; cheap to clone (pool inside).
#[derive(Clone)]
pub struct Storage {
    pool: SqlitePool,
}

impl Storage {
    /// Open (or create) the database at `path` and run pending migrations.
    pub async fn open(path: &Path) -> Result<Storage> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| Error::Storage(format!("cannot create {}: {e}", parent.display())))?;
        }
        let options = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))
            .map_err(|e| Error::Storage(format!("invalid database path {}: {e}", path.display())))?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(10));
        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .acquire_timeout(Duration::from_secs(15))
            .connect_with(options)
            .await
            .map_err(|e| Error::Storage(format!("cannot open {}: {e}", path.display())))?;
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .map_err(|e| Error::Storage(format!("migration failed: {e}")))?;
        let storage = Storage { pool };
        storage.seed_defaults().await?;
        Ok(storage)
    }

    /// In-memory database for tests.
    pub async fn open_in_memory() -> Result<Storage> {
        // A single connection keeps the in-memory database alive for every query.
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .in_memory(true)
                    .foreign_keys(true),
            )
            .await
            .map_err(|e| Error::Storage(e.to_string()))?;
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .map_err(|e| Error::Storage(format!("migration failed: {e}")))?;
        let storage = Storage { pool };
        storage.seed_defaults().await?;
        Ok(storage)
    }

    /// Create built-in roles on the first start. Existing rows are left untouched so
    /// administrator customisations survive upgrades.
    async fn seed_defaults(&self) -> Result<()> {
        for role in cadence_core::Role::built_ins() {
            sqlx::query(
                "INSERT INTO roles (id, name, description, permissions, ts_server_groups, ts_unique_ids, built_in, default_for_unknown)
                 VALUES (?1, ?2, ?3, ?4, '[]', '[]', 1, ?5)
                 ON CONFLICT(id) DO NOTHING",
            )
            .bind(&role.id)
            .bind(&role.name)
            .bind(&role.description)
            .bind(to_json(&role.permissions.names())?)
            .bind(role.default_for_unknown)
            .execute(&self.pool)
            .await
            .map_err(|e| Error::Storage(e.to_string()))?;
        }
        Ok(())
    }

    /// Consistent online backup of the whole database into `dest` (SQLite `VACUUM INTO`).
    pub async fn backup_to(&self, dest: &Path) -> Result<()> {
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| Error::Storage(format!("cannot create {}: {e}", parent.display())))?;
        }
        let _ = std::fs::remove_file(dest);
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| Error::Storage(e.to_string()))?;
        // VACUUM does not accept bound parameters, so the path is quoted in the statement text.
        let dest_text = dest.display().to_string().replace('\'', "''");
        sqlx::query(&format!("VACUUM INTO '{dest_text}'"))
            .execute(&mut *conn)
            .await
            .map_err(|e| Error::Storage(format!("backup failed: {e}")))?;
        Ok(())
    }

    /// Replace the database contents with those of `source`. Callers must stop the engines first.
    ///
    /// ATTACH and DETACH cannot run inside a transaction, so the work happens on one dedicated
    /// connection: attach, copy every table, detach.
    pub async fn restore_from(&self, source: &Path) -> Result<()> {
        let source_text = source.display().to_string().replace('\'', "''");
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| Error::Storage(e.to_string()))?;
        let db: &mut sqlx::SqliteConnection = &mut conn;
        sqlx::query(&format!("ATTACH DATABASE '{source_text}' AS restore_src"))
            .execute(&mut *db)
            .await
            .map_err(|e| Error::Storage(format!("cannot open backup: {e}")))?;
        let result = copy_attached_tables(db).await;
        // Always detach, also after a failed copy, so the connection returns cleanly to the pool.
        let detach = sqlx::query("DETACH DATABASE restore_src").execute(db).await;
        result?;
        detach.map_err(|e| Error::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Simple health check used by the dashboard's system page.
    pub async fn ping(&self) -> Result<()> {
        sqlx::query("SELECT 1")
            .execute(&self.pool)
            .await
            .map_err(|e| Error::Storage(e.to_string()))?;
        Ok(())
    }

    /// Size of the database file in bytes.
    pub async fn size_bytes(&self) -> Result<u64> {
        let (pages, page_size): (i64, i64) = sqlx::query_as(
            "SELECT page_count, page_size FROM pragma_page_count(), pragma_page_size()",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(|e| Error::Storage(e.to_string()))?;
        Ok((pages * page_size) as u64)
    }
}

/// Copy every application table from the attached `restore_src` database into `main`, in one transaction.
async fn copy_attached_tables(db: &mut sqlx::SqliteConnection) -> Result<()> {
    let tables = [
        "settings",
        "roles",
        "users",
        "sessions",
        "queue",
        "history",
        "radio_stations",
        "playlists",
        "playlist_tracks",
        "secrets",
        "meta",
        "activity",
        "sound_clips",
    ];
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *db)
        .await
        .map_err(|e| Error::Storage(e.to_string()))?;
    for table in tables {
        let rows = sqlx::query(&format!("PRAGMA restore_src.table_info({table})"))
            .fetch_all(&mut *db)
            .await
            .map_err(|e| Error::Storage(e.to_string()))?;
        let mut columns = Vec::new();
        for row in rows {
            columns.push(
                row.try_get::<String, _>("name")
                    .map_err(|e| Error::Storage(e.to_string()))?,
            );
        }
        if columns.is_empty() {
            let _ = sqlx::query("ROLLBACK").execute(&mut *db).await;
            return Err(Error::Storage(format!("backup is missing table {table}")));
        }
        let list = columns.join(", ");
        sqlx::query(&format!("DELETE FROM main.{table}"))
            .execute(&mut *db)
            .await
            .map_err(|e| Error::Storage(e.to_string()))?;
        sqlx::query(&format!(
            "INSERT INTO main.{table} ({list}) SELECT {list} FROM restore_src.{table}"
        ))
        .execute(&mut *db)
        .await
        .map_err(|e| Error::Storage(format!("restore of {table} failed: {e}")))?;
    }
    sqlx::query("COMMIT")
        .execute(&mut *db)
        .await
        .map_err(|e| Error::Storage(e.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn opens_in_memory_and_seeds_roles() {
        let storage = Storage::open_in_memory().await.unwrap();
        let roles = storage.list_roles().await.unwrap();
        assert_eq!(roles.len(), 4);
        assert!(storage.ping().await.is_ok());
    }

    #[tokio::test]
    async fn backup_and_restore_round_trip() {
        let dir =
            std::env::temp_dir().join(format!("cadence-backup-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let storage = Storage::open(&dir.join("source.db")).await.unwrap();
        storage
            .set_setting_section("teamspeak", &serde_json::json!({"host": "ts.example.org"}))
            .await
            .unwrap();
        let backup = dir.join("backup.db");
        storage.backup_to(&backup).await.unwrap();
        if !backup.exists() {
            let entries: Vec<String> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            panic!("backup {} missing; dir has {entries:?}", backup.display());
        }
        let target = Storage::open(&dir.join("target.db")).await.unwrap();
        target.restore_from(&backup).await.unwrap();
        let settings = target.load_settings().await.unwrap();
        assert_eq!(settings.teamspeak.host, "ts.example.org");
        assert_eq!(target.list_roles().await.unwrap().len(), 4);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
