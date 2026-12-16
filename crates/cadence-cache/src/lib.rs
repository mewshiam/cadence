#![forbid(unsafe_code)]
//! On-disk cache for downloaded audio.
//!
//! Every track a provider resolves is downloaded once through the proxy-enforced media client
//! and kept under the shared data directory (`cache/media`), so playing it again needs no
//! network at all. Playback does not wait for the download: the decoder reads the file while it
//! is still being written, and an entry only becomes valid once the whole file is on disk.
//!
//! Limits follow the automation settings: a size cap with least-recently-used eviction, an age
//! limit, and a per-file size above which files are played but not kept. The cache can also
//! download upcoming queue entries ahead of time ([`AudioCache::prefetch`]).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use cadence_core::{AutomationSettings, Error, Result};
use cadence_net::MediaHttpClient;
use serde::Serialize;
use symphonia::core::io::MediaSource;
use url::Url;

pub mod download;
mod entry;

pub use download::{
    DownloadMode, DownloadOutcome, DownloadShared, DownloadState, DownloadingSource,
};
pub use entry::EntryMeta;

const MIB: u64 = 1024 * 1024;
/// `last_access` is rewritten at most this often, so repeated hits do not touch the disk.
const TOUCH_INTERVAL_MS: u64 = 60_000;

/// What the cache may store. Constructed from `automation.*` settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheLimits {
    pub enabled: bool,
    /// Total size of all kept entries; the least recently used files are removed above it.
    pub max_size_bytes: u64,
    /// Entries that have not been used for this long are removed.
    pub max_age: Duration,
    /// Files above this size are played but not kept (0 keeps every size).
    pub max_file_bytes: u64,
}

impl CacheLimits {
    pub fn from_settings(settings: &AutomationSettings) -> Self {
        Self {
            enabled: settings.cache_enabled,
            max_size_bytes: u64::from(settings.cache_max_size_mib) * MIB,
            max_age: Duration::from_secs(u64::from(settings.cache_max_age_hours.max(1)) * 3600),
            max_file_bytes: u64::from(settings.cache_max_file_mib) * MIB,
        }
    }
}

impl Default for CacheLimits {
    fn default() -> Self {
        Self::from_settings(&AutomationSettings::default())
    }
}

/// One file to fetch. The key identifies the *audio* (provider, track and quality), never the
/// stream URL: stream URLs are signed and expire, the cached bytes do not.
#[derive(Debug, Clone)]
pub struct FetchRequest {
    pub key: String,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    /// Container hint for the decoder (`m4a`, `webm`, `mp3`...).
    pub extension: String,
    pub provider: String,
    pub title: Option<String>,
    /// Files to download in order into one entry (an on-demand HLS track: its init segment,
    /// then every media fragment). Empty for a single file; `url` is then only used in messages.
    pub segments: Vec<Url>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MediaInfo {
    pub source_key: String,
    /// File the decoder reads: the cache entry, or the temporary download while it is running.
    pub path: Option<PathBuf>,
    pub extension: String,
    pub title: Option<String>,
    pub bytes: Option<u64>,
    /// True when the bytes came from a completed cache entry.
    pub cached: bool,
}

/// A track ready for the decoder. Keeping this value alive marks the entry as in use, so the
/// size limit never deletes the file of a track that is playing.
pub struct CachedMedia {
    pub info: MediaInfo,
    pub source: Box<dyn MediaSource>,
    _in_use: Option<InUseGuard>,
}

impl std::fmt::Debug for CachedMedia {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedMedia")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CacheStats {
    pub enabled: bool,
    pub entries: u32,
    pub bytes: u64,
    pub limit_bytes: u64,
    /// Hits and misses since the application started.
    pub hits: u64,
    pub misses: u64,
    pub directory: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct EntryInfo {
    pub source_key: String,
    pub provider: String,
    pub title: Option<String>,
    pub extension: String,
    pub bytes: u64,
    /// Unix time in milliseconds.
    pub created: u64,
    pub last_access: u64,
    pub in_use: bool,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct EvictionReport {
    pub removed_entries: u32,
    pub freed_bytes: u64,
    pub remaining_entries: u32,
    pub remaining_bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct AuditReport {
    pub checked: u32,
    pub removed: u32,
    pub freed_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PrefetchOutcome {
    /// The cache is disabled in the settings.
    Disabled,
    /// Already on disk.
    Hit,
    /// Another task is downloading the same file.
    InProgress,
    Fetched {
        bytes: u64,
    },
    TooLarge {
        bytes: u64,
    },
}

struct Inner {
    root: PathBuf,
    tmp: PathBuf,
    client: Arc<MediaHttpClient>,
    limits: RwLock<CacheLimits>,
    /// One lock per key, so two requests for the same track never download it twice.
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    in_flight: Mutex<HashMap<String, Arc<DownloadShared>>>,
    in_use: Mutex<HashSet<String>>,
    hits: AtomicU64,
    misses: AtomicU64,
}

/// Disk cache; cloning shares the same state.
#[derive(Clone)]
pub struct AudioCache {
    inner: Arc<Inner>,
}

struct InUseGuard {
    inner: Arc<Inner>,
    key: String,
}

impl Drop for InUseGuard {
    fn drop(&mut self) {
        self.inner
            .in_use
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.key);
    }
}

struct Scan {
    entries: Vec<(EntryMeta, entry::EntryPaths)>,
    /// Leftovers that are not part of any valid entry.
    junk: Vec<PathBuf>,
}

impl AudioCache {
    /// Open the cache below the data directory's `cache` folder. Temporary files from an
    /// earlier run are removed; complete entries are kept.
    pub fn new(
        cache_dir: impl AsRef<Path>,
        client: Arc<MediaHttpClient>,
        limits: CacheLimits,
    ) -> Result<Self> {
        let root = cache_dir.as_ref().join("media");
        let tmp = cache_dir.as_ref().join("tmp");
        std::fs::create_dir_all(&root)?;
        std::fs::create_dir_all(&tmp)?;
        for file in std::fs::read_dir(&tmp)? {
            let path = file?.path();
            if path.extension().is_some_and(|ext| ext == "part") {
                let _ = std::fs::remove_file(path);
            }
        }
        Ok(Self {
            inner: Arc::new(Inner {
                root,
                tmp,
                client,
                limits: RwLock::new(limits),
                locks: Mutex::new(HashMap::new()),
                in_flight: Mutex::new(HashMap::new()),
                in_use: Mutex::new(HashSet::new()),
                hits: AtomicU64::new(0),
                misses: AtomicU64::new(0),
            }),
        })
    }

    pub fn directory(&self) -> &Path {
        &self.inner.root
    }

    pub fn limits(&self) -> CacheLimits {
        *self
            .inner
            .limits
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn set_limits(&self, limits: CacheLimits) {
        *self
            .inner
            .limits
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = limits;
    }

    fn lock_for(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.inner
            .locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(key.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    fn guard(&self, key: &str) -> InUseGuard {
        self.inner
            .in_use
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key.to_string());
        InUseGuard {
            inner: self.inner.clone(),
            key: key.to_string(),
        }
    }

    /// Metadata of a complete, intact entry for this source key.
    pub fn lookup(&self, source_key: &str) -> Option<EntryMeta> {
        self.entry(&entry::file_key(source_key))
            .map(|(meta, _)| meta)
    }

    /// Path of the cached audio file for this source key, when the entry is complete.
    pub fn entry_path(&self, source_key: &str) -> Option<PathBuf> {
        self.entry(&entry::file_key(source_key))
            .map(|(_, paths)| paths.data)
    }

    fn entry(&self, key: &str) -> Option<(EntryMeta, entry::EntryPaths)> {
        let shard = self.inner.root.join(&key[..2]);
        let meta_path = shard.join(format!("{key}.json"));
        let meta = entry::read_meta(&meta_path)?;
        let paths = entry::EntryPaths::from_meta_path(&meta_path, &meta.extension)?;
        let intact = std::fs::metadata(&paths.data)
            .map(|m| m.is_file() && m.len() == meta.bytes)
            .unwrap_or(false);
        intact.then_some((meta, paths))
    }

    fn touch(&self, paths: &entry::EntryPaths, meta: &EntryMeta) {
        let now = entry::now_millis();
        if now.saturating_sub(meta.last_access) < TOUCH_INTERVAL_MS {
            return;
        }
        let mut meta = meta.clone();
        meta.last_access = now;
        if let Err(e) = entry::write_meta(paths, &meta) {
            tracing::debug!(target: "cadence::cache", "cannot update the access time of {}: {e}", paths.meta.display());
        }
    }

    fn prepare(
        &self,
        key: &str,
        req: &FetchRequest,
        mode: DownloadMode,
    ) -> Result<(download::Download, Arc<DownloadShared>)> {
        let limits = self.limits();
        let extension = entry::sanitize_extension(&req.extension);
        let paths = entry::EntryPaths::new(&self.inner.root, key, &extension);
        let tmp_path = self
            .inner
            .tmp
            .join(format!("{key}-{}.part", entry::now_millis()));
        let file = std::fs::File::create(&tmp_path)?;
        let shared = DownloadShared::new(tmp_path);
        let now = entry::now_millis();
        let meta = EntryMeta {
            version: entry::FORMAT_VERSION,
            source_key: req.key.clone(),
            provider: req.provider.clone(),
            title: req.title.clone(),
            extension,
            bytes: 0,
            sha256: String::new(),
            created: now,
            last_access: now,
        };
        let download = download::Download::new(
            self.inner.client.clone(),
            req.url.clone(),
            req.segments.clone(),
            req.headers.clone(),
            file,
            shared.clone(),
            paths,
            meta,
            limits.max_file_bytes,
            mode,
        );
        Ok((download, shared))
    }

    /// Return a track for playback: from the cache when it is there, otherwise by downloading
    /// it through the media client. With the cache disabled the file is streamed instead.
    pub async fn open(&self, req: FetchRequest) -> Result<CachedMedia> {
        let extension = entry::sanitize_extension(&req.extension);
        if !self.limits().enabled {
            let source = if req.segments.is_empty() {
                download::open_uncached(
                    self.inner.client.clone(),
                    req.url.clone(),
                    req.headers.clone(),
                )
                .await?
            } else {
                download::open_segments_uncached(
                    self.inner.client.clone(),
                    req.segments.clone(),
                    req.headers.clone(),
                )
                .await?
            };
            let bytes = source.byte_len();
            return Ok(CachedMedia {
                info: MediaInfo {
                    source_key: req.key,
                    path: None,
                    extension,
                    title: req.title,
                    bytes,
                    cached: false,
                },
                source,
                _in_use: None,
            });
        }
        let key = entry::file_key(&req.key);
        let lock = self.lock_for(&key);
        let _serial = lock.lock().await;
        if let Some((meta, paths)) = self.entry(&key) {
            self.inner.hits.fetch_add(1, Ordering::Relaxed);
            self.touch(&paths, &meta);
            return self.cached_media(&req, key);
        }
        self.inner.misses.fetch_add(1, Ordering::Relaxed);

        // A download for the same track may still be running: read from its file instead of
        // requesting it again.
        // The guard is a statement temporary: it must be released before the `None` arm locks the map again.
        let running = self
            .inner
            .in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
            .cloned();
        let shared = match running {
            Some(shared) => shared,
            None => {
                let (download, shared) = self.prepare(&key, &req, DownloadMode::Streaming)?;
                // The reader is opened before the download task exists: a short track can be
                // complete, and its file moved into the cache, before a slower reader opens it.
                let reader = DownloadingSource::open(shared.clone());
                self.inner
                    .in_flight
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(key.clone(), shared.clone());
                let inner = self.inner.clone();
                let task_key = key.clone();
                tokio::spawn(async move {
                    let _ = download.run().await;
                    inner
                        .in_flight
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .remove(&task_key);
                });
                match reader {
                    Ok(source) => return Ok(self.streaming_media(&req, key, extension, source)),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        return self.cached_media(&req, key)
                    }
                    Err(e) => return Err(Error::Io(e)),
                }
            }
        };
        let source = match DownloadingSource::open(shared) {
            Ok(source) => source,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // The download finished between the lookup of the running transfer and this
                // open: the track is read from the cache instead.
                return match self.cached_media(&req, key) {
                    Ok(media) => Ok(media),
                    Err(Error::NotFound(_)) => Err(Error::Io(e)),
                    Err(error) => Err(error),
                };
            }
            Err(e) => return Err(Error::Io(e)),
        };
        Ok(self.streaming_media(&req, key, extension, source))
    }

    /// A track that is read while it is still being downloaded.
    fn streaming_media(
        &self,
        req: &FetchRequest,
        key: String,
        extension: String,
        source: DownloadingSource,
    ) -> CachedMedia {
        CachedMedia {
            info: MediaInfo {
                source_key: req.key.clone(),
                path: Some(source.tmp_path()),
                extension,
                title: req.title.clone(),
                bytes: None,
                cached: false,
            },
            source: Box::new(source),
            _in_use: Some(self.guard(&key)),
        }
    }

    /// A track that was found in the cache.
    fn cached_media(&self, req: &FetchRequest, key: String) -> Result<CachedMedia> {
        let (meta, paths) = self
            .entry(&key)
            .ok_or_else(|| Error::NotFound(format!("{} is not in the cache", req.key)))?;
        let file = std::fs::File::open(&paths.data).map_err(|e| {
            Error::Io(std::io::Error::new(
                e.kind(),
                format!("cannot open cached file {}: {e}", paths.data.display()),
            ))
        })?;
        Ok(CachedMedia {
            info: MediaInfo {
                source_key: req.key.clone(),
                path: Some(paths.data),
                extension: meta.extension.clone(),
                title: meta.title.or_else(|| req.title.clone()),
                bytes: Some(meta.bytes),
                cached: true,
            },
            source: Box::new(file),
            _in_use: Some(self.guard(&key)),
        })
    }

    /// Download a track ahead of time so it starts instantly when it is played.
    pub async fn prefetch(&self, req: FetchRequest) -> Result<PrefetchOutcome> {
        if !self.limits().enabled {
            return Ok(PrefetchOutcome::Disabled);
        }
        let key = entry::file_key(&req.key);
        let lock = self.lock_for(&key);
        let _serial = lock.lock().await;
        if let Some((meta, paths)) = self.entry(&key) {
            self.touch(&paths, &meta);
            return Ok(PrefetchOutcome::Hit);
        }
        if self
            .inner
            .in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(&key)
        {
            return Ok(PrefetchOutcome::InProgress);
        }
        let (download, _) = self.prepare(&key, &req, DownloadMode::Background)?;
        match download.run().await? {
            DownloadOutcome::Stored { bytes } => Ok(PrefetchOutcome::Fetched { bytes }),
            DownloadOutcome::TooLarge { bytes } => Ok(PrefetchOutcome::TooLarge { bytes }),
        }
    }

    /// Bytes received so far for a running download of this source key.
    pub fn download_progress(&self, source_key: &str) -> Option<(u64, Option<u64>)> {
        let key = entry::file_key(source_key);
        let shared = self
            .inner
            .in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
            .cloned()?;
        let (written, total, _) = shared.snapshot();
        Some((written, total))
    }

    fn scan(&self) -> Result<Scan> {
        let mut scan = Scan {
            entries: Vec::new(),
            junk: Vec::new(),
        };
        let shards = match std::fs::read_dir(&self.inner.root) {
            Ok(shards) => shards,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(scan),
            Err(e) => return Err(e.into()),
        };
        for shard in shards {
            let shard = shard?;
            if !shard.file_type()?.is_dir() {
                scan.junk.push(shard.path());
                continue;
            }
            let dir = shard.path();
            let mut metas: Vec<(EntryMeta, PathBuf)> = Vec::new();
            let mut data_files: Vec<PathBuf> = Vec::new();
            for file in std::fs::read_dir(&dir)? {
                let path = file?.path();
                if !path.is_file() {
                    continue;
                }
                match path.extension().and_then(|ext| ext.to_str()) {
                    Some("json") => match entry::read_meta(&path) {
                        Some(meta) => metas.push((meta, path)),
                        None => scan.junk.push(path),
                    },
                    // Interrupted metadata writes.
                    Some("tmp") => scan.junk.push(path),
                    _ => data_files.push(path),
                }
            }
            let mut referenced = HashSet::new();
            for (meta, meta_path) in metas {
                let paths = entry::EntryPaths::from_meta_path(&meta_path, &meta.extension);
                let intact = paths
                    .as_ref()
                    .and_then(|paths| std::fs::metadata(&paths.data).ok())
                    .is_some_and(|m| m.len() == meta.bytes);
                match paths {
                    Some(paths) if intact => {
                        referenced.insert(paths.data.clone());
                        scan.entries.push((meta, paths));
                    }
                    Some(paths) => {
                        // A data file that does not match its metadata is a damaged entry.
                        scan.junk.push(paths.data);
                        scan.junk.push(paths.meta);
                    }
                    None => scan.junk.push(meta_path),
                }
            }
            for data in data_files {
                if !referenced.contains(&data) {
                    scan.junk.push(data);
                }
            }
        }
        Ok(scan)
    }

    pub fn stats(&self) -> Result<CacheStats> {
        let scan = self.scan()?;
        let bytes = scan.entries.iter().map(|(meta, _)| meta.bytes).sum();
        Ok(CacheStats {
            enabled: self.limits().enabled,
            entries: scan.entries.len() as u32,
            bytes,
            limit_bytes: self.limits().max_size_bytes,
            hits: self.inner.hits.load(Ordering::Relaxed),
            misses: self.inner.misses.load(Ordering::Relaxed),
            directory: self.inner.root.clone(),
        })
    }

    /// All valid entries, most recently used first.
    pub fn list(&self) -> Result<Vec<EntryInfo>> {
        let in_use = self
            .inner
            .in_use
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let mut scan = self.scan()?;
        scan.entries
            .sort_by_key(|a| std::cmp::Reverse(a.0.last_access));
        Ok(scan
            .entries
            .into_iter()
            .map(|(meta, _)| EntryInfo {
                in_use: in_use.contains(&entry::file_key(&meta.source_key)),
                source_key: meta.source_key,
                provider: meta.provider,
                title: meta.title,
                extension: meta.extension,
                bytes: meta.bytes,
                created: meta.created,
                last_access: meta.last_access,
            })
            .collect())
    }

    /// Remove one entry. Returns false when it was not cached.
    pub fn remove(&self, source_key: &str) -> Result<bool> {
        let key = entry::file_key(source_key);
        let Some((_, paths)) = self.entry(&key) else {
            return Ok(false);
        };
        paths.remove();
        Ok(true)
    }

    /// Remove every entry that is not in use; returns the bytes freed.
    pub fn clear(&self) -> Result<u64> {
        let in_use = self
            .inner
            .in_use
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let scan = self.scan()?;
        let mut freed = 0;
        for (meta, paths) in scan.entries {
            if in_use.contains(&entry::file_key(&meta.source_key)) {
                continue;
            }
            paths.remove();
            freed += meta.bytes;
        }
        for path in scan.junk {
            remove_junk(&path);
        }
        Ok(freed)
    }

    /// Apply the limits: delete leftovers and damaged entries, entries older than the age limit
    /// and, above the size cap, the least recently used entries. Entries in use are kept.
    pub fn enforce_limits(&self) -> Result<EvictionReport> {
        let limits = self.limits();
        let in_use = self
            .inner
            .in_use
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let mut report = EvictionReport::default();
        let mut scan = self.scan()?;
        for path in scan.junk.drain(..) {
            if let Ok(size) = std::fs::metadata(&path).map(|m| m.len()) {
                report.freed_bytes += size;
            }
            remove_junk(&path);
        }

        let now = entry::now_millis();
        let expired = now.saturating_sub(limits.max_age.as_millis() as u64);
        let mut kept = Vec::with_capacity(scan.entries.len());
        for (meta, paths) in scan.entries {
            let stale = !limits.max_age.is_zero() && meta.last_access < expired;
            if stale && !in_use.contains(&entry::file_key(&meta.source_key)) {
                paths.remove();
                report.removed_entries += 1;
                report.freed_bytes += meta.bytes;
            } else {
                kept.push((meta, paths));
            }
        }

        kept.sort_by_key(|(meta, _)| meta.last_access);
        let mut total: u64 = kept.iter().map(|(meta, _)| meta.bytes).sum();
        let mut index = 0;
        while total > limits.max_size_bytes && index < kept.len() {
            let (meta, paths) = &kept[index];
            index += 1;
            if in_use.contains(&entry::file_key(&meta.source_key)) {
                continue;
            }
            paths.remove();
            total = total.saturating_sub(meta.bytes);
            report.removed_entries += 1;
            report.freed_bytes += meta.bytes;
        }
        report.remaining_entries = (kept.len() - index) as u32;
        report.remaining_bytes = total;
        Ok(report)
    }

    /// Re-hash every entry and delete those whose content no longer matches the checksum
    /// recorded at download time.
    pub fn audit(&self) -> Result<AuditReport> {
        use sha2::Digest;
        let in_use = self
            .inner
            .in_use
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let mut report = AuditReport::default();
        for (meta, paths) in self.scan()?.entries {
            report.checked += 1;
            let digest = std::fs::File::open(&paths.data).and_then(|file| {
                use std::io::Read;
                let mut hasher = sha2::Sha256::new();
                let mut reader = std::io::BufReader::new(file);
                let mut buffer = [0u8; 256 * 1024];
                loop {
                    let read = reader.read(&mut buffer)?;
                    if read == 0 {
                        break;
                    }
                    hasher.update(&buffer[..read]);
                }
                Ok(hex::encode(hasher.finalize()))
            });
            let matches = digest.is_ok_and(|digest| digest == meta.sha256);
            if !matches && !in_use.contains(&entry::file_key(&meta.source_key)) {
                paths.remove();
                report.removed += 1;
                report.freed_bytes += meta.bytes;
            }
        }
        Ok(report)
    }
}

fn remove_junk(path: &Path) {
    if let Err(e) = std::fs::remove_file(path) {
        if e.kind() != std::io::ErrorKind::NotFound {
            tracing::debug!(target: "cadence::cache", "cannot remove leftover {}: {e}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_follow_the_automation_settings() {
        let limits = CacheLimits::from_settings(&AutomationSettings::default());
        assert!(limits.enabled);
        assert_eq!(limits.max_size_bytes, 512 * MIB);
        assert_eq!(limits.max_age, Duration::from_secs(72 * 3600));
        assert_eq!(limits.max_file_bytes, 128 * MIB);
        let settings = AutomationSettings {
            cache_enabled: false,
            cache_max_file_mib: 0,
            ..Default::default()
        };
        let limits = CacheLimits::from_settings(&settings);
        assert!(!limits.enabled);
        assert_eq!(limits.max_file_bytes, 0);
    }
}
