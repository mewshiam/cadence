//! Persistent playback queue and history.

use cadence_core::{Error, HistoryEntry, QueueEntry, Result, Track};
use sqlx::Row;

use crate::{from_json, now_rfc3339, parse_time, to_json, Storage};

fn map_sql(e: sqlx::Error) -> Error {
    Error::Storage(e.to_string())
}

fn row_to_entry(row: &sqlx::sqlite::SqliteRow) -> Result<QueueEntry> {
    let track_json: String = row.try_get("track_json").map_err(map_sql)?;
    Ok(QueueEntry {
        id: row.try_get("position").map_err(map_sql)?,
        track: from_json::<Track>(&track_json)?,
        requested_by: row.try_get("requested_by").map_err(map_sql)?,
        requested_by_name: row.try_get("requested_by_name").map_err(map_sql)?,
        added_at: parse_time(&row.try_get::<String, _>("added_at").map_err(map_sql)?),
    })
}

/// Move every entry at `from` or below by `delta` without breaking the uniqueness of `position`:
/// SQLite enforces unique indexes per row, so the rows first move to negative placeholders.
async fn shift_positions(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    from: i64,
    delta: i64,
) -> Result<()> {
    sqlx::query("UPDATE queue SET position = -position - 1 WHERE position >= ?1")
        .bind(from)
        .execute(&mut **tx)
        .await
        .map_err(map_sql)?;
    sqlx::query("UPDATE queue SET position = -position - 1 + ?1 WHERE position < 0")
        .bind(delta)
        .execute(&mut **tx)
        .await
        .map_err(map_sql)?;
    Ok(())
}

/// State of the track that is (or was last) playing; restored after restarts.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct NowPlaying {
    pub track: Track,
    pub position_ms: u64,
    pub started_at: String,
    pub requested_by: Option<String>,
    pub requested_by_name: Option<String>,
}

impl Storage {
    // ----- queue ------------------------------------------------------------

    /// All queued (upcoming) entries in play order. Ids are positions starting at 1.
    pub async fn queue(&self) -> Result<Vec<QueueEntry>> {
        let rows = sqlx::query("SELECT * FROM queue ORDER BY position")
            .fetch_all(&self.pool)
            .await
            .map_err(map_sql)?;
        rows.iter().map(row_to_entry).collect()
    }

    pub async fn queue_length(&self) -> Result<usize> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM queue")
            .fetch_one(&self.pool)
            .await
            .map_err(map_sql)?;
        Ok(count as usize)
    }

    /// Append a track; returns its position.
    pub async fn queue_push(
        &self,
        track: &Track,
        requested_by: Option<&str>,
        requested_by_name: Option<&str>,
    ) -> Result<i64> {
        let next: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(position), 0) + 1 FROM queue")
            .fetch_one(&self.pool)
            .await
            .map_err(map_sql)?;
        self.queue_insert_at(next, track, requested_by, requested_by_name)
            .await?;
        Ok(next)
    }

    /// Insert a track at `position` (1-based); existing entries move down.
    pub async fn queue_insert_at(
        &self,
        position: i64,
        track: &Track,
        requested_by: Option<&str>,
        requested_by_name: Option<&str>,
    ) -> Result<()> {
        let max: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(position), 0) FROM queue")
            .fetch_one(&self.pool)
            .await
            .map_err(map_sql)?;
        let position = position.clamp(1, max + 1);
        let mut tx = self.pool.begin().await.map_err(map_sql)?;
        shift_positions(&mut tx, position, 1).await?;
        sqlx::query("INSERT INTO queue (position, provider, track_id, track_json, requested_by, requested_by_name, added_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")
            .bind(position)
            .bind(track.provider.as_str())
            .bind(&track.id)
            .bind(to_json(track)?)
            .bind(requested_by)
            .bind(requested_by_name)
            .bind(now_rfc3339())
            .execute(&mut *tx)
            .await
            .map_err(map_sql)?;
        tx.commit().await.map_err(map_sql)
    }

    /// Number of queue entries requested by `requester`.
    pub async fn queue_count_for(&self, requester: &str) -> Result<usize> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM queue WHERE requested_by = ?1")
            .bind(requester)
            .fetch_one(&self.pool)
            .await
            .map_err(map_sql)?;
        Ok(count as usize)
    }

    pub async fn queue_contains_track(&self, track: &Track) -> Result<bool> {
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM queue WHERE provider = ?1 AND track_id = ?2")
                .bind(track.provider.as_str())
                .bind(&track.id)
                .fetch_one(&self.pool)
                .await
                .map_err(map_sql)?;
        Ok(count > 0)
    }

    /// Remove the entry at `position`; returns the removed entry.
    pub async fn queue_remove(&self, position: i64) -> Result<QueueEntry> {
        let row = sqlx::query("SELECT * FROM queue WHERE position = ?1")
            .bind(position)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sql)?;
        let entry = row
            .as_ref()
            .map(row_to_entry)
            .transpose()?
            .ok_or_else(|| Error::NotFound(format!("queue position {position}")))?;
        let mut tx = self.pool.begin().await.map_err(map_sql)?;
        sqlx::query("DELETE FROM queue WHERE position = ?1")
            .bind(position)
            .execute(&mut *tx)
            .await
            .map_err(map_sql)?;
        shift_positions(&mut tx, position + 1, -1).await?;
        tx.commit().await.map_err(map_sql)?;
        Ok(entry)
    }

    /// Move the entry at `from` to `to` (both 1-based).
    pub async fn queue_move(&self, from: i64, to: i64) -> Result<()> {
        let entries = self.queue().await?;
        let len = entries.len() as i64;
        if from < 1 || from > len {
            return Err(Error::NotFound(format!("queue position {from}")));
        }
        let to = to.clamp(1, len);
        let mut ids: Vec<i64> = (1..=len).collect();
        let removed = ids.remove((from - 1) as usize);
        ids.insert((to - 1) as usize, removed);
        let mut tx = self.pool.begin().await.map_err(map_sql)?;
        // Two-phase update keeps the primary key unique.
        for (index, old) in ids.iter().enumerate() {
            sqlx::query("UPDATE queue SET position = ?1 WHERE position = ?2")
                .bind(-((index + 1) as i64))
                .bind(old)
                .execute(&mut *tx)
                .await
                .map_err(map_sql)?;
        }
        sqlx::query("UPDATE queue SET position = -position")
            .execute(&mut *tx)
            .await
            .map_err(map_sql)?;
        tx.commit().await.map_err(map_sql)?;
        Ok(())
    }

    /// Reorder the queue according to `order` (list of old positions in the new order).
    pub async fn queue_reorder(&self, order: &[i64]) -> Result<()> {
        let len = self.queue_length().await? as i64;
        let mut sorted = order.to_vec();
        sorted.sort_unstable();
        let expected: Vec<i64> = (1..=len).collect();
        if sorted != expected {
            return Err(Error::InvalidInput(
                "order must be a permutation of the queue positions".into(),
            ));
        }
        let mut tx = self.pool.begin().await.map_err(map_sql)?;
        for (index, old) in order.iter().enumerate() {
            sqlx::query("UPDATE queue SET position = ?1 WHERE position = ?2")
                .bind(-((index + 1) as i64))
                .bind(old)
                .execute(&mut *tx)
                .await
                .map_err(map_sql)?;
        }
        sqlx::query("UPDATE queue SET position = -position")
            .execute(&mut *tx)
            .await
            .map_err(map_sql)?;
        tx.commit().await.map_err(map_sql)?;
        Ok(())
    }

    pub async fn queue_clear(&self) -> Result<()> {
        sqlx::query("DELETE FROM queue")
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        Ok(())
    }

    // ----- now playing -----------------------------------------------------

    pub async fn save_now_playing(&self, now_playing: &NowPlaying) -> Result<()> {
        sqlx::query("INSERT INTO meta (key, value) VALUES ('now_playing', ?1) ON CONFLICT(key) DO UPDATE SET value = excluded.value")
            .bind(to_json(now_playing)?)
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        Ok(())
    }

    pub async fn load_now_playing(&self) -> Result<Option<NowPlaying>> {
        let value: Option<String> =
            sqlx::query_scalar("SELECT value FROM meta WHERE key = 'now_playing'")
                .fetch_optional(&self.pool)
                .await
                .map_err(map_sql)?;
        value.as_deref().map(from_json).transpose()
    }

    pub async fn clear_now_playing(&self) -> Result<()> {
        sqlx::query("DELETE FROM meta WHERE key = 'now_playing'")
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        Ok(())
    }

    // ----- history ---------------------------------------------------------

    pub async fn history_add(
        &self,
        track: &Track,
        requested_by: Option<&str>,
        requested_by_name: Option<&str>,
        played_seconds: f64,
    ) -> Result<i64> {
        let rec = sqlx::query("INSERT INTO history (played_at, provider, track_id, track_json, requested_by, requested_by_name, played_seconds) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")
            .bind(now_rfc3339())
            .bind(track.provider.as_str())
            .bind(&track.id)
            .bind(to_json(track)?)
            .bind(requested_by)
            .bind(requested_by_name)
            .bind(played_seconds)
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        // keep the history bounded
        sqlx::query("DELETE FROM history WHERE id NOT IN (SELECT id FROM history ORDER BY id DESC LIMIT 5000)").execute(&self.pool).await.map_err(map_sql)?;
        Ok(rec.last_insert_rowid())
    }

    pub async fn history(&self, limit: usize) -> Result<Vec<HistoryEntry>> {
        let rows = sqlx::query("SELECT * FROM history ORDER BY id DESC LIMIT ?1")
            .bind(limit as i64)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sql)?;
        rows.iter()
            .map(|row| {
                let track_json: String = row.try_get("track_json").map_err(map_sql)?;
                Ok(HistoryEntry {
                    id: row.try_get("id").map_err(map_sql)?,
                    track: from_json::<Track>(&track_json)?,
                    requested_by: row.try_get("requested_by").map_err(map_sql)?,
                    played_at: parse_time(&row.try_get::<String, _>("played_at").map_err(map_sql)?),
                    played_seconds: row.try_get("played_seconds").map_err(map_sql)?,
                })
            })
            .collect()
    }

    pub async fn history_clear(&self) -> Result<()> {
        sqlx::query("DELETE FROM history")
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cadence_core::ProviderKind;

    fn track(id: &str) -> Track {
        Track {
            id: id.into(),
            provider: ProviderKind::Youtube,
            title: format!("Track {id}"),
            artist: String::new(),
            album: None,
            duration_ms: 1000,
            url: format!("https://www.youtube.com/watch?v={id}"),
            artwork_url: None,
            live: false,
            content_type: None,
        }
    }

    async fn titles(storage: &Storage) -> Vec<String> {
        storage
            .queue()
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.track.title)
            .collect()
    }

    #[tokio::test]
    async fn queue_operations() {
        let storage = Storage::open_in_memory().await.unwrap();
        for (index, id) in ["a", "b", "c"].iter().enumerate() {
            let pos = storage
                .queue_push(&track(id), Some("uid1"), Some("Bob"))
                .await
                .unwrap();
            assert_eq!(pos as usize, index + 1);
        }
        assert_eq!(
            titles(&storage).await,
            vec!["Track a", "Track b", "Track c"]
        );
        assert_eq!(storage.queue_count_for("uid1").await.unwrap(), 3);

        storage
            .queue_insert_at(1, &track("next"), None, None)
            .await
            .unwrap();
        assert_eq!(
            titles(&storage).await,
            vec!["Track next", "Track a", "Track b", "Track c"]
        );

        storage.queue_move(4, 1).await.unwrap();
        assert_eq!(
            titles(&storage).await,
            vec!["Track c", "Track next", "Track a", "Track b"]
        );

        storage.queue_reorder(&[3, 1, 4, 2]).await.unwrap();
        assert_eq!(
            titles(&storage).await,
            vec!["Track a", "Track c", "Track b", "Track next"]
        );

        let removed = storage.queue_remove(2).await.unwrap();
        assert_eq!(removed.track.id, "c");
        assert_eq!(
            titles(&storage).await,
            vec!["Track a", "Track b", "Track next"]
        );
        assert!(storage.queue_move(9, 1).await.is_err());
        assert!(storage.queue_reorder(&[1, 1]).await.is_err());

        assert!(storage.queue_contains_track(&track("a")).await.unwrap());
        storage.queue_clear().await.unwrap();
        assert_eq!(storage.queue_length().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn now_playing_and_history() {
        let storage = Storage::open_in_memory().await.unwrap();
        let np = NowPlaying {
            track: track("x"),
            position_ms: 12_345,
            started_at: now_rfc3339(),
            requested_by: None,
            requested_by_name: None,
        };
        storage.save_now_playing(&np).await.unwrap();
        assert_eq!(storage.load_now_playing().await.unwrap(), Some(np));
        storage.clear_now_playing().await.unwrap();
        assert!(storage.load_now_playing().await.unwrap().is_none());

        storage
            .history_add(&track("x"), Some("uid"), Some("Bob"), 42.5)
            .await
            .unwrap();
        let history = storage.history(10).await.unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].played_seconds, 42.5);
        storage.history_clear().await.unwrap();
        assert!(storage.history(10).await.unwrap().is_empty());
    }
}
