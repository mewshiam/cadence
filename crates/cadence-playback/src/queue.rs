//! The persistent queue and the rules for adding to it.

use std::sync::Arc;

use cadence_core::{QueueEntry, QueueSettings, Result, Track};
use cadence_storage::Storage;
use rand::seq::SliceRandom;
use tokio::sync::broadcast;

/// Why a track cannot be added to the queue.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum QueueError {
    #[error("the queue is full ({limit} tracks)")]
    Full { limit: usize },
    #[error("{name} already has {limit} tracks in the queue (the limit per user is {limit})")]
    UserLimit { name: String, limit: usize },
    #[error("{title} is already in the queue at position {position}")]
    Duplicate { title: String, position: usize },
}

/// Apply the queue rules to a new entry. `entries` is the current queue in play order.
pub fn check_add(
    settings: &QueueSettings,
    entries: &[QueueEntry],
    track: &Track,
    requested_by: Option<&str>,
    requested_by_name: Option<&str>,
) -> std::result::Result<(), QueueError> {
    if settings.max_length > 0 && entries.len() >= settings.max_length {
        return Err(QueueError::Full {
            limit: settings.max_length,
        });
    }
    if let Some(requester) = requested_by {
        if settings.per_user_limit > 0 {
            let count = entries
                .iter()
                .filter(|entry| entry.requested_by.as_deref() == Some(requester))
                .count();
            if count >= settings.per_user_limit {
                return Err(QueueError::UserLimit {
                    name: requested_by_name.unwrap_or(requester).to_string(),
                    limit: settings.per_user_limit,
                });
            }
        }
    }
    if settings.duplicate_detection {
        if let Some(position) = entries
            .iter()
            .position(|entry| entry.track.key() == track.key())
        {
            return Err(QueueError::Duplicate {
                title: track.display_title(),
                position: position + 1,
            });
        }
    }
    Ok(())
}

/// Queue edits, all persisted through the storage. Every change is announced on a broadcast
/// channel so the dashboard and the chat can refresh.
#[derive(Clone)]
pub struct QueueManager {
    storage: Arc<Storage>,
    changed: broadcast::Sender<()>,
}

impl QueueManager {
    pub fn new(storage: Arc<Storage>) -> Self {
        let (changed, _) = broadcast::channel(64);
        Self { storage, changed }
    }

    pub fn storage(&self) -> &Arc<Storage> {
        &self.storage
    }

    /// Resolves after the next queue change.
    pub fn subscribe(&self) -> broadcast::Receiver<()> {
        self.changed.subscribe()
    }

    pub fn notify(&self) {
        let _ = self.changed.send(());
    }

    pub async fn entries(&self) -> Result<Vec<QueueEntry>> {
        self.storage.queue().await
    }

    pub async fn len(&self) -> Result<usize> {
        self.storage.queue_length().await
    }

    /// Append at the end; returns the new position (1-based).
    pub async fn push(
        &self,
        track: &Track,
        requested_by: Option<&str>,
        requested_by_name: Option<&str>,
    ) -> Result<i64> {
        let position = self
            .storage
            .queue_push(track, requested_by, requested_by_name)
            .await?;
        self.notify();
        Ok(position)
    }

    /// Insert in front of the queue.
    pub async fn push_next(
        &self,
        track: &Track,
        requested_by: Option<&str>,
        requested_by_name: Option<&str>,
    ) -> Result<()> {
        self.storage
            .queue_insert_at(1, track, requested_by, requested_by_name)
            .await?;
        self.notify();
        Ok(())
    }

    pub async fn remove(&self, position: i64) -> Result<QueueEntry> {
        let removed = self.storage.queue_remove(position).await?;
        self.notify();
        Ok(removed)
    }

    pub async fn move_entry(&self, from: i64, to: i64) -> Result<()> {
        self.storage.queue_move(from, to).await?;
        self.notify();
        Ok(())
    }

    pub async fn clear(&self) -> Result<()> {
        self.storage.queue_clear().await?;
        self.notify();
        Ok(())
    }

    /// Shuffle the upcoming entries.
    pub async fn shuffle(&self) -> Result<()> {
        let len = self.len().await? as i64;
        if len < 2 {
            return Ok(());
        }
        let mut order: Vec<i64> = (1..=len).collect();
        order.shuffle(&mut rand::thread_rng());
        self.storage.queue_reorder(&order).await?;
        self.notify();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str) -> Track {
        Track {
            id: id.to_string(),
            provider: cadence_core::ProviderKind::Youtube,
            title: format!("Track {id}"),
            artist: String::new(),
            album: None,
            duration_ms: 60_000,
            url: String::new(),
            artwork_url: None,
            live: false,
            content_type: None,
        }
    }

    fn entry(id: &str, requester: Option<&str>) -> QueueEntry {
        QueueEntry {
            id: 1,
            track: track(id),
            requested_by: requester.map(str::to_string),
            requested_by_name: requester.map(str::to_string),
            added_at: chrono::Utc::now(),
        }
    }

    fn settings(max_length: usize, per_user_limit: usize, duplicates: bool) -> QueueSettings {
        QueueSettings {
            max_length,
            per_user_limit,
            duplicate_detection: duplicates,
            ..QueueSettings::default()
        }
    }

    #[test]
    fn queue_rules_are_enforced() {
        let entries = vec![
            entry("a", Some("uid-1")),
            entry("b", Some("uid-1")),
            entry("c", Some("uid-2")),
        ];
        assert_eq!(
            check_add(
                &settings(3, 0, false),
                &entries,
                &track("d"),
                Some("uid-3"),
                None
            ),
            Err(QueueError::Full { limit: 3 })
        );
        assert_eq!(
            check_add(
                &settings(10, 2, false),
                &entries,
                &track("d"),
                Some("uid-1"),
                Some("Ann")
            ),
            Err(QueueError::UserLimit {
                name: "Ann".into(),
                limit: 2
            })
        );
        assert!(check_add(
            &settings(10, 2, false),
            &entries,
            &track("d"),
            Some("uid-2"),
            None
        )
        .is_ok());
        assert_eq!(
            check_add(&settings(10, 0, true), &entries, &track("b"), None, None),
            Err(QueueError::Duplicate {
                title: "Track b".into(),
                position: 2
            })
        );
        assert!(check_add(&settings(10, 0, true), &entries, &track("new"), None, None).is_ok());
        // The bot itself (no requester) is not subject to the per-user limit.
        assert!(check_add(&settings(10, 1, false), &entries, &track("d"), None, None).is_ok());
        // A limit of 0 disables the rule.
        assert!(check_add(
            &settings(0, 0, false),
            &entries,
            &track("d"),
            Some("uid-1"),
            None
        )
        .is_ok());
    }

    #[tokio::test]
    async fn queue_edits_are_persisted_and_announced() {
        let storage = Arc::new(Storage::open_in_memory().await.unwrap());
        let queue = QueueManager::new(storage);
        let mut changes = queue.subscribe();
        assert_eq!(
            queue
                .push(&track("a"), Some("uid-1"), Some("Ann"))
                .await
                .unwrap(),
            1
        );
        assert!(changes.try_recv().is_ok());
        queue.push(&track("b"), None, None).await.unwrap();
        queue.push_next(&track("c"), None, None).await.unwrap();
        let titles: Vec<String> = queue
            .entries()
            .await
            .unwrap()
            .into_iter()
            .map(|entry| entry.track.title)
            .collect();
        assert_eq!(titles, ["Track c", "Track a", "Track b"]);
        queue.move_entry(3, 2).await.unwrap();
        let titles: Vec<String> = queue
            .entries()
            .await
            .unwrap()
            .into_iter()
            .map(|entry| entry.track.title)
            .collect();
        assert_eq!(titles, ["Track c", "Track b", "Track a"]);
        let removed = queue.remove(1).await.unwrap();
        assert_eq!(removed.track.title, "Track c");
        assert_eq!(queue.len().await.unwrap(), 2);
        queue.clear().await.unwrap();
        assert_eq!(queue.len().await.unwrap(), 0);
        // An invalid position is an error, not a panic.
        assert!(queue.remove(5).await.is_err());
    }
}
