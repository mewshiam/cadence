//! Radio stations, playlists and soundboard clips.

use cadence_core::{Error, Playlist, RadioStation, Result, SoundClip, Track};
use sqlx::Row;

use crate::{from_json, now_rfc3339, parse_time, to_json, Storage};

fn map_sql(e: sqlx::Error) -> Error {
    Error::Storage(e.to_string())
}

impl Storage {
    // ----- radio -----------------------------------------------------------

    pub async fn radio_stations(&self) -> Result<Vec<RadioStation>> {
        let rows = sqlx::query("SELECT * FROM radio_stations ORDER BY sort, name")
            .fetch_all(&self.pool)
            .await
            .map_err(map_sql)?;
        rows.iter()
            .map(|row| {
                let added: Option<String> = row.try_get("added_at").map_err(map_sql)?;
                Ok(RadioStation {
                    id: row.try_get("id").map_err(map_sql)?,
                    name: row.try_get("name").map_err(map_sql)?,
                    url: row.try_get("url").map_err(map_sql)?,
                    genre: row.try_get("genre").map_err(map_sql)?,
                    notes: row.try_get("notes").map_err(map_sql)?,
                    added_at: added.as_deref().map(parse_time),
                })
            })
            .collect()
    }

    pub async fn radio_station(&self, id: &str) -> Result<RadioStation> {
        self.radio_stations()
            .await?
            .into_iter()
            .find(|s| s.id == id)
            .ok_or_else(|| Error::NotFound(format!("radio station {id}")))
    }

    pub async fn radio_save(&self, station: &RadioStation) -> Result<()> {
        if station.name.trim().is_empty()
            || !(station.url.starts_with("http://") || station.url.starts_with("https://"))
        {
            return Err(Error::InvalidInput(
                "a radio station needs a name and an http(s) stream URL".into(),
            ));
        }
        let existing = sqlx::query("SELECT id FROM radio_stations WHERE id = ?1")
            .bind(&station.id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sql)?;
        if existing.is_some() {
            sqlx::query("UPDATE radio_stations SET name = ?2, url = ?3, genre = ?4, notes = ?5 WHERE id = ?1")
                .bind(&station.id)
                .bind(&station.name)
                .bind(&station.url)
                .bind(&station.genre)
                .bind(&station.notes)
                .execute(&self.pool)
                .await
                .map_err(map_sql)?;
        } else {
            let sort: i64 =
                sqlx::query_scalar("SELECT COALESCE(MAX(sort), 0) + 1 FROM radio_stations")
                    .fetch_one(&self.pool)
                    .await
                    .map_err(map_sql)?;
            sqlx::query("INSERT INTO radio_stations (id, name, url, genre, notes, sort, added_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")
                .bind(&station.id)
                .bind(&station.name)
                .bind(&station.url)
                .bind(&station.genre)
                .bind(&station.notes)
                .bind(sort)
                .bind(now_rfc3339())
                .execute(&self.pool)
                .await
                .map_err(map_sql)?;
        }
        Ok(())
    }

    pub async fn radio_delete(&self, id: &str) -> Result<()> {
        sqlx::query("DELETE FROM radio_stations WHERE id = ?1")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        Ok(())
    }

    // ----- playlists -------------------------------------------------------

    async fn playlist_row(&self, row: &sqlx::sqlite::SqliteRow) -> Result<Playlist> {
        let id: i64 = row.try_get("id").map_err(map_sql)?;
        let track_rows = sqlx::query(
            "SELECT track_json FROM playlist_tracks WHERE playlist_id = ?1 ORDER BY position",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sql)?;
        let mut tracks = Vec::with_capacity(track_rows.len());
        for tr in &track_rows {
            let json: String = tr.try_get("track_json").map_err(map_sql)?;
            tracks.push(from_json::<Track>(&json)?);
        }
        Ok(Playlist {
            id,
            name: row.try_get("name").map_err(map_sql)?,
            owner: row.try_get("owner").map_err(map_sql)?,
            created_at: parse_time(&row.try_get::<String, _>("created_at").map_err(map_sql)?),
            updated_at: parse_time(&row.try_get::<String, _>("updated_at").map_err(map_sql)?),
            tracks,
        })
    }

    /// Playlists visible to `user`: their own playlists plus the administrator-managed ones.
    pub async fn playlists(&self, user: Option<&str>) -> Result<Vec<Playlist>> {
        let rows = if let Some(user) = user {
            sqlx::query("SELECT * FROM playlists WHERE owner IS NULL OR owner = ?1 COLLATE NOCASE ORDER BY name").bind(user).fetch_all(&self.pool).await.map_err(map_sql)?
        } else {
            sqlx::query("SELECT * FROM playlists ORDER BY name")
                .fetch_all(&self.pool)
                .await
                .map_err(map_sql)?
        };
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(self.playlist_row(row).await?);
        }
        Ok(out)
    }

    pub async fn playlist(&self, id: i64) -> Result<Playlist> {
        let row = sqlx::query("SELECT * FROM playlists WHERE id = ?1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sql)?;
        match row {
            Some(row) => self.playlist_row(&row).await,
            None => Err(Error::NotFound(format!("playlist {id}"))),
        }
    }

    /// `true` when `user` may modify the playlist (owner or administrator-managed with permission).
    pub async fn playlist_owned_by(&self, id: i64, user: &str) -> Result<bool> {
        let playlist = self.playlist(id).await?;
        Ok(playlist
            .owner
            .as_deref()
            .map(|o| o.eq_ignore_ascii_case(user))
            .unwrap_or(true))
    }

    /// Create a playlist; returns its id.
    pub async fn playlist_create(
        &self,
        name: &str,
        owner: Option<&str>,
        tracks: &[Track],
    ) -> Result<i64> {
        let name = name.trim();
        if name.is_empty() || name.len() > 100 {
            return Err(Error::InvalidInput(
                "playlist name must be 1-100 characters".into(),
            ));
        }
        let now = now_rfc3339();
        let rec = sqlx::query(
            "INSERT INTO playlists (name, owner, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)",
        )
        .bind(name)
        .bind(owner)
        .bind(&now)
        .execute(&self.pool)
        .await
        .map_err(|e| match e {
            sqlx::Error::Database(db) if db.is_unique_violation() => {
                Error::Conflict(format!("a playlist named `{name}` already exists"))
            }
            other => map_sql(other),
        })?;
        let id = rec.last_insert_rowid();
        self.playlist_replace_tracks(id, tracks).await?;
        Ok(id)
    }

    pub async fn playlist_rename(&self, id: i64, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::InvalidInput(
                "playlist name must not be empty".into(),
            ));
        }
        sqlx::query("UPDATE playlists SET name = ?2, updated_at = ?3 WHERE id = ?1")
            .bind(id)
            .bind(name)
            .bind(now_rfc3339())
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        Ok(())
    }

    pub async fn playlist_delete(&self, id: i64) -> Result<()> {
        sqlx::query("DELETE FROM playlists WHERE id = ?1")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        Ok(())
    }

    pub async fn playlist_replace_tracks(&self, id: i64, tracks: &[Track]) -> Result<()> {
        let mut tx = self.pool.begin().await.map_err(map_sql)?;
        sqlx::query("DELETE FROM playlist_tracks WHERE playlist_id = ?1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(map_sql)?;
        for (index, track) in tracks.iter().enumerate() {
            sqlx::query("INSERT INTO playlist_tracks (playlist_id, position, track_json) VALUES (?1, ?2, ?3)")
                .bind(id)
                .bind(index as i64)
                .bind(to_json(track)?)
                .execute(&mut *tx)
                .await
                .map_err(map_sql)?;
        }
        sqlx::query("UPDATE playlists SET updated_at = ?2 WHERE id = ?1")
            .bind(id)
            .bind(now_rfc3339())
            .execute(&mut *tx)
            .await
            .map_err(map_sql)?;
        tx.commit().await.map_err(map_sql)
    }

    pub async fn playlist_add_tracks(&self, id: i64, tracks: &[Track]) -> Result<usize> {
        let existing = self.playlist(id).await?;
        let mut all = existing.tracks;
        all.extend(tracks.iter().cloned());
        let len = all.len();
        self.playlist_replace_tracks(id, &all).await?;
        Ok(len)
    }

    // ----- soundboard ------------------------------------------------------

    pub async fn sound_clips(&self) -> Result<Vec<SoundClip>> {
        let rows = sqlx::query("SELECT * FROM sound_clips ORDER BY category, name")
            .fetch_all(&self.pool)
            .await
            .map_err(map_sql)?;
        rows.iter()
            .map(|row| {
                let volume: i64 = row.try_get("volume").map_err(map_sql)?;
                let duration: i64 = row.try_get("duration_ms").map_err(map_sql)?;
                Ok(SoundClip {
                    id: row.try_get("id").map_err(map_sql)?,
                    name: row.try_get("name").map_err(map_sql)?,
                    category: row.try_get("category").map_err(map_sql)?,
                    volume: volume.clamp(0, 150) as u8,
                    file_name: row.try_get("file_name").map_err(map_sql)?,
                    duration_ms: duration.max(0) as u64,
                })
            })
            .collect()
    }

    pub async fn sound_clip(&self, id: &str) -> Result<SoundClip> {
        self.sound_clips()
            .await?
            .into_iter()
            .find(|c| c.id == id)
            .ok_or_else(|| Error::NotFound(format!("sound clip {id}")))
    }

    pub async fn sound_clip_save(&self, clip: &SoundClip) -> Result<()> {
        let volume = clip.volume.clamp(0, 150) as i64;
        let existing = sqlx::query("SELECT id FROM sound_clips WHERE id = ?1")
            .bind(&clip.id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sql)?;
        if existing.is_some() {
            sqlx::query("UPDATE sound_clips SET name = ?2, category = ?3, volume = ?4, duration_ms = ?5 WHERE id = ?1")
                .bind(&clip.id)
                .bind(&clip.name)
                .bind(&clip.category)
                .bind(volume)
                .bind(clip.duration_ms as i64)
                .execute(&self.pool)
                .await
                .map_err(map_sql)?;
        } else {
            sqlx::query("INSERT INTO sound_clips (id, name, category, volume, file_name, duration_ms, added_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")
                .bind(&clip.id)
                .bind(&clip.name)
                .bind(&clip.category)
                .bind(volume)
                .bind(&clip.file_name)
                .bind(clip.duration_ms as i64)
                .bind(now_rfc3339())
                .execute(&self.pool)
                .await
                .map_err(map_sql)?;
        }
        Ok(())
    }

    pub async fn sound_clip_delete(&self, id: &str) -> Result<SoundClip> {
        let clip = self.sound_clip(id).await?;
        sqlx::query("DELETE FROM sound_clips WHERE id = ?1")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        Ok(clip)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cadence_core::ProviderKind;

    fn track(id: &str) -> Track {
        Track {
            id: id.into(),
            provider: ProviderKind::Direct,
            title: format!("Song {id}"),
            artist: "Artist".into(),
            album: None,
            duration_ms: 10,
            url: format!("https://example.com/{id}.mp3"),
            artwork_url: None,
            live: false,
            content_type: None,
        }
    }

    #[tokio::test]
    async fn radio_stations_crud() {
        let storage = Storage::open_in_memory().await.unwrap();
        let station = RadioStation {
            id: "jazz".into(),
            name: "Jazz FM".into(),
            url: "https://stream.example.com/jazz".into(),
            genre: "jazz".into(),
            notes: String::new(),
            added_at: None,
        };
        storage.radio_save(&station).await.unwrap();
        let bad = RadioStation {
            url: "ftp://x".into(),
            ..station.clone()
        };
        assert!(storage.radio_save(&bad).await.is_err());
        let stations = storage.radio_stations().await.unwrap();
        assert_eq!(stations.len(), 1);
        assert_eq!(stations[0].id, "jazz");
        storage.radio_delete("jazz").await.unwrap();
        assert!(storage.radio_stations().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn playlists_crud_and_visibility() {
        let storage = Storage::open_in_memory().await.unwrap();
        let mine = storage
            .playlist_create("Mine", Some("alice"), &[track("1"), track("2")])
            .await
            .unwrap();
        let shared = storage.playlist_create("Shared", None, &[]).await.unwrap();
        let theirs = storage
            .playlist_create("Theirs", Some("bob"), &[track("9")])
            .await
            .unwrap();
        assert!(storage
            .playlist_create("Mine", Some("alice"), &[])
            .await
            .is_err());

        let visible = storage.playlists(Some("alice")).await.unwrap();
        let names: Vec<String> = visible.iter().map(|p| p.name.clone()).collect();
        assert_eq!(names, vec!["Mine", "Shared"]);
        assert_eq!(storage.playlists(None).await.unwrap().len(), 3);

        storage
            .playlist_add_tracks(mine, &[track("3")])
            .await
            .unwrap();
        assert_eq!(storage.playlist(mine).await.unwrap().tracks.len(), 3);
        storage.playlist_rename(mine, "Our mix").await.unwrap();
        assert_eq!(storage.playlist(mine).await.unwrap().name, "Our mix");
        assert!(storage.playlist_owned_by(mine, "alice").await.unwrap());
        assert!(!storage.playlist_owned_by(mine, "bob").await.unwrap());
        assert!(storage.playlist_owned_by(shared, "anyone").await.unwrap());
        assert!(!storage.playlist_owned_by(theirs, "alice").await.unwrap());

        storage.playlist_delete(mine).await.unwrap();
        assert!(storage.playlist(mine).await.is_err());
        // cascade removed the tracks
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM playlist_tracks WHERE playlist_id = ?1")
                .bind(mine)
                .fetch_one(storage.pool())
                .await
                .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn sound_clips_crud() {
        let storage = Storage::open_in_memory().await.unwrap();
        let clip = SoundClip {
            id: "boom".into(),
            name: "Boom".into(),
            category: "effects".into(),
            volume: 120,
            file_name: "boom.wav".into(),
            duration_ms: 1500,
        };
        storage.sound_clip_save(&clip).await.unwrap();
        let loaded = storage.sound_clip("boom").await.unwrap();
        assert_eq!(loaded.volume, 120);
        let removed = storage.sound_clip_delete("boom").await.unwrap();
        assert_eq!(removed.id, "boom");
        assert!(storage.sound_clip("boom").await.is_err());
    }
}
