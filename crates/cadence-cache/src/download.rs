//! Downloading a media file to the cache while the decoder already reads it.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};

use cadence_audio::{HttpRangeSource, StreamMediaSource};
use cadence_core::{Error, Result};
use cadence_net::{redact, ByteStream, MediaHttpClient};
use futures::StreamExt;
use sha2::{Digest, Sha256};
use symphonia::core::io::MediaSource;
use url::Url;

use crate::entry::{self, EntryMeta, EntryPaths};

/// Progress shared between the download task and every reader of the file.
pub struct DownloadShared {
    state: Mutex<DownloadState>,
    wake: Condvar,
    /// Path of the file being written; it is renamed into the cache when the download completes.
    pub tmp_path: PathBuf,
}

#[derive(Debug, Default)]
pub struct DownloadState {
    /// Bytes that are on disk and may be read.
    pub written: u64,
    /// `Content-Length` of the response, when the server announced it.
    pub total: Option<u64>,
    /// Set once the download has ended, successfully or not.
    pub result: Option<std::result::Result<(), String>>,
}

impl DownloadShared {
    pub fn new(tmp_path: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(DownloadState::default()),
            wake: Condvar::new(),
            tmp_path,
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, DownloadState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn snapshot(&self) -> (u64, Option<u64>, Option<std::result::Result<(), String>>) {
        let state = self.lock();
        (state.written, state.total, state.result.clone())
    }

    fn progress(&self, written: u64) {
        self.lock().written = written;
        self.wake.notify_all();
    }

    fn finish(&self, result: std::result::Result<(), String>) {
        self.lock().result = Some(result);
        self.wake.notify_all();
    }
}

/// Seekable reader over a file that is still being downloaded.
///
/// Reads wait for the downloader when they reach bytes that are not on disk yet, so playback
/// starts as soon as the first bytes arrive. When the download fails the reader returns that
/// error instead of a silent end-of-file, so a broken transfer is never mistaken for a short
/// track. Must be used from a thread that may block (the decoder thread), not on the runtime.
pub struct DownloadingSource {
    file: File,
    shared: Arc<DownloadShared>,
    position: u64,
}

impl DownloadingSource {
    /// Open a second handle on the file `shared` describes.
    pub fn open(shared: Arc<DownloadShared>) -> io::Result<Self> {
        let file = File::open(&shared.tmp_path)?;
        Ok(Self {
            file,
            shared,
            position: 0,
        })
    }

    /// Path of the file being read; it is renamed into the cache when the download completes.
    pub fn tmp_path(&self) -> PathBuf {
        self.shared.tmp_path.clone()
    }
}

impl Read for DownloadingSource {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let available = {
            let mut state = self.shared.lock();
            loop {
                if self.position < state.written {
                    break state.written - self.position;
                }
                match &state.result {
                    Some(Ok(())) => return Ok(0),
                    Some(Err(message)) => {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            message.clone(),
                        ))
                    }
                    None => {
                        state = self
                            .shared
                            .wake
                            .wait(state)
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                    }
                }
            }
        };
        let wanted = out.len().min(available as usize);
        let read = self.file.read(&mut out[..wanted])?;
        if read == 0 {
            return Err(io::Error::other(
                "the download reported data that is not in its file",
            ));
        }
        self.position += read as u64;
        Ok(read)
    }
}

impl Seek for DownloadingSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let (_, total, _) = self.shared.snapshot();
        let target = match pos {
            SeekFrom::Start(n) => n as i64,
            SeekFrom::Current(n) => self.position as i64 + n,
            SeekFrom::End(n) => match total {
                Some(total) => total as i64 + n,
                None => {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "the length of the download is not known yet",
                    ))
                }
            },
        };
        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before start",
            ));
        }
        self.position = self.file.seek(SeekFrom::Start(target as u64))?;
        Ok(self.position)
    }
}

impl MediaSource for DownloadingSource {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        self.shared.snapshot().1
    }
}

/// Outcome of a background (prefetch) download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadOutcome {
    Stored { bytes: u64 },
    TooLarge { bytes: u64 },
}

/// Whether a reader is consuming the bytes while they arrive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadMode {
    /// Playback reads the file as it grows; oversized downloads continue but are not kept.
    Streaming,
    /// Nobody reads the file; an oversized download is abandoned immediately.
    Background,
}

pub struct Download {
    client: Arc<MediaHttpClient>,
    url: Url,
    /// Files fetched in order into one entry; empty for a single-file download.
    segments: Vec<Url>,
    headers: Vec<(String, String)>,
    /// Plain file: every write completes before the reader is told about the bytes, which an
    /// asynchronously buffering file would not guarantee.
    file: Option<File>,
    shared: Arc<DownloadShared>,
    paths: EntryPaths,
    meta: EntryMeta,
    /// Files above this size are not kept (0 keeps every size).
    max_file_bytes: u64,
    mode: DownloadMode,
    /// Bytes of all parts written so far.
    written: u64,
}

impl Download {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        client: Arc<MediaHttpClient>,
        url: Url,
        segments: Vec<Url>,
        headers: Vec<(String, String)>,
        file: File,
        shared: Arc<DownloadShared>,
        paths: EntryPaths,
        meta: EntryMeta,
        max_file_bytes: u64,
        mode: DownloadMode,
    ) -> Self {
        Self {
            client,
            url,
            segments,
            headers,
            file: Some(file),
            shared,
            paths,
            meta,
            max_file_bytes,
            mode,
            written: 0,
        }
    }

    /// Download the whole file. On success the file has been moved into the cache (or removed
    /// when it was too large); on failure the partial file is deleted and readers are told.
    pub async fn run(mut self) -> Result<DownloadOutcome> {
        let result = self.download().await;
        match &result {
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(target: "cadence::cache", "download of {} failed: {e}", redact(self.url.as_ref()));
                let _ = std::fs::remove_file(&self.shared.tmp_path);
            }
        }
        self.shared.finish(match &result {
            Ok(_) => std::result::Result::Ok(()),
            Err(e) => std::result::Result::Err(e.to_string()),
        });
        result
    }

    /// Write one chunk from the blocking pool; the bytes are in the file once this returns.
    async fn write_chunk(&mut self, chunk: &[u8]) -> Result<()> {
        let mut file = self
            .file
            .take()
            .ok_or_else(|| Error::Internal("download file already closed".into()))?;
        let data = chunk.to_vec();
        let length = data.len();
        let written = tokio::task::spawn_blocking(move || {
            let result = file.write_all(&data);
            (file, result)
        })
        .await
        .map_err(|e| Error::Internal(format!("download writer stopped: {e}")))?;
        self.file = Some(written.0);
        written.1.map_err(Error::Io)?;
        self.written += length as u64;
        self.shared.progress(self.written);
        Ok(())
    }

    /// Copy one response into the file; returns how many bytes it held.
    async fn copy_response(
        &mut self,
        url: &Url,
        response: reqwest::Response,
        hasher: &mut Sha256,
        keep: &mut bool,
    ) -> Result<u64> {
        let total = response.content_length();
        let mut stream = response.bytes_stream();
        let mut part_written: u64 = 0;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| {
                Error::Network(format!(
                    "download of {} was interrupted after {part_written} bytes: {e}",
                    redact(url.as_ref())
                ))
            })?;
            if !chunk.is_empty() && total == Some(part_written) {
                return Err(Error::Network(format!(
                    "{} sent more data than it announced",
                    redact(url.as_ref())
                )));
            }
            self.write_chunk(&chunk).await?;
            hasher.update(&chunk);
            part_written += chunk.len() as u64;
            if *keep && self.max_file_bytes > 0 && self.written > self.max_file_bytes {
                *keep = false;
                if self.mode == DownloadMode::Background {
                    return Ok(part_written);
                }
            }
        }
        if let Some(total) = total {
            if part_written != total {
                return Err(Error::Network(format!(
                    "{} sent {part_written} of {total} bytes",
                    redact(url.as_ref())
                )));
            }
        }
        Ok(part_written)
    }

    async fn download(&mut self) -> Result<DownloadOutcome> {
        let headers = self.headers.clone();
        let parts: Vec<Url> = if self.segments.is_empty() {
            vec![self.url.clone()]
        } else {
            self.segments.clone()
        };
        let mut hasher = Sha256::new();
        let mut keep = true;
        for part in &parts {
            let refs: Vec<(&str, &str)> = headers
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let response = self.client.open_stream(part, &refs).await?;
            // A single file that is known to be too large is refused before it is read; the
            // parts of a segmented download only add up while they arrive.
            if parts.len() == 1 {
                let total = response.content_length();
                keep = self.max_file_bytes == 0
                    || total.is_none_or(|total| total <= self.max_file_bytes);
                self.shared.lock().total = total;
            }
            self.copy_response(part, response, &mut hasher, &mut keep)
                .await?;
            if !keep && self.mode == DownloadMode::Background {
                let _ = std::fs::remove_file(&self.shared.tmp_path);
                return Ok(DownloadOutcome::TooLarge {
                    bytes: self.written,
                });
            }
        }

        if !keep {
            // Played from the temporary file, which goes away once the last reader closes it.
            let _ = std::fs::remove_file(&self.shared.tmp_path);
            return Ok(DownloadOutcome::TooLarge {
                bytes: self.written,
            });
        }
        std::fs::create_dir_all(&self.paths.dir)?;
        entry::replace_file(&self.shared.tmp_path, &self.paths.data)?;
        self.meta.bytes = self.written;
        self.meta.sha256 = hex::encode(hasher.finalize());
        entry::write_meta(&self.paths, &self.meta)?;
        Ok(DownloadOutcome::Stored {
            bytes: self.written,
        })
    }
}

/// Stream the parts of a segmented download in order without storing anything.
pub async fn open_segments_uncached(
    client: Arc<MediaHttpClient>,
    segments: Vec<Url>,
    headers: Vec<(String, String)>,
) -> Result<Box<dyn MediaSource>> {
    struct Parts {
        client: Arc<MediaHttpClient>,
        headers: Vec<(String, String)>,
        remaining: std::vec::IntoIter<Url>,
        current: Option<ByteStream>,
    }
    let parts = Parts {
        client,
        headers,
        remaining: segments.into_iter(),
        current: None,
    };
    let stream = futures::stream::unfold(parts, |mut parts| async move {
        loop {
            let chunk = match parts.current.as_mut() {
                Some(current) => current.next().await,
                None => None,
            };
            match chunk {
                Some(Ok(bytes)) => return Some((Ok(bytes), parts)),
                Some(Err(error)) => return Some((Err(error), parts)),
                None => {}
            }
            parts.current = None;
            match parts.remaining.next() {
                Some(url) => {
                    let headers: Vec<(&str, &str)> = parts
                        .headers
                        .iter()
                        .map(|(k, v)| (k.as_str(), v.as_str()))
                        .collect();
                    match parts.client.open_stream(&url, &headers).await {
                        Ok(response) => {
                            let label = redact(url.as_ref());
                            let body = response.bytes_stream().map(move |chunk| {
                                chunk.map_err(|e| {
                                    Error::Network(format!(
                                        "download of {label} was interrupted: {e}"
                                    ))
                                })
                            });
                            parts.current = Some(Box::pin(body));
                        }
                        Err(error) => return Some((Err(error), parts)),
                    }
                }
                None => return None,
            }
        }
    });
    Ok(Box::new(StreamMediaSource::new(Box::pin(stream))))
}

/// Stream a file without storing it: range requests when the server supports them (seekable,
/// needed by MP4), a plain stream otherwise.
pub async fn open_uncached(
    client: Arc<MediaHttpClient>,
    url: Url,
    headers: Vec<(String, String)>,
) -> Result<Box<dyn MediaSource>> {
    if let Ok(source) = HttpRangeSource::open(client.clone(), url.clone(), headers.clone()).await {
        return Ok(Box::new(source));
    }
    let refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let response = client.open_stream(&url, &refs).await?;
    let label = redact(url.as_ref());
    let stream = response.bytes_stream().map(move |chunk| {
        chunk.map_err(|e| Error::Network(format!("download of {label} was interrupted: {e}")))
    });
    Ok(Box::new(StreamMediaSource::new(Box::pin(stream))))
}
