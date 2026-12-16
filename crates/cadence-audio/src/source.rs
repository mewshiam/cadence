//! Byte sources that satisfy Symphonia's synchronous `MediaSource` trait.

use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use bytes::{Bytes, BytesMut};
use cadence_core::{Error, Result};
use cadence_net::{redact, ByteStream, MediaHttpClient};
use futures::StreamExt;
use symphonia::core::io::MediaSource;
use url::Url;

/// Adapts an async byte stream (HLS segments, radio, ICY) to a blocking `MediaSource`.
///
/// Reads block on the async stream, so this must only be used from a `spawn_blocking` thread
/// (or any thread outside the Tokio runtime). The source cannot seek, which the MP3, AAC/ADTS,
/// OGG and FLAC readers handle by streaming; formats that need the file index (MP4) report an
/// error instead of playing garbage.
pub struct StreamMediaSource {
    /// Behind a mutex because `MediaSource` requires `Sync` while streams are only `Send`.
    stream: std::sync::Mutex<ByteStream>,
    buffer: BytesMut,
    chunk: Option<Bytes>,
    eof: bool,
    handle: tokio::runtime::Handle,
    consumed: Arc<AtomicU64>,
}

impl StreamMediaSource {
    pub fn new(stream: ByteStream) -> Self {
        Self {
            stream: std::sync::Mutex::new(stream),
            buffer: BytesMut::new(),
            chunk: None,
            eof: false,
            handle: tokio::runtime::Handle::current(),
            consumed: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Bytes handed out so far (for progress estimates on endless streams).
    pub fn consumed_bytes(&self) -> u64 {
        self.consumed.load(Ordering::Relaxed)
    }

    fn fill(&mut self) -> io::Result<usize> {
        if self.eof {
            return Ok(0);
        }
        if let Some(chunk) = self.chunk.take() {
            self.buffer.extend_from_slice(&chunk);
            return Ok(chunk.len());
        }
        let mut stream = self
            .stream
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match self.handle.block_on(StreamExt::next(&mut *stream)) {
            Some(Ok(bytes)) => {
                let len = bytes.len();
                self.buffer.extend_from_slice(&bytes);
                Ok(len)
            }
            Some(Err(e)) => Err(io::Error::other(e.to_string())),
            None => {
                self.eof = true;
                Ok(0)
            }
        }
    }
}

impl Read for StreamMediaSource {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.buffer.is_empty() {
            if self.fill()? == 0 {
                return Ok(0);
            }
        }
        let n = out.len().min(self.buffer.len());
        let chunk = self.buffer.split_to(n);
        out[..n].copy_from_slice(&chunk);
        self.consumed.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

impl Seek for StreamMediaSource {
    fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the stream cannot seek",
        ))
    }
}

impl MediaSource for StreamMediaSource {
    fn is_seekable(&self) -> bool {
        false
    }

    fn byte_len(&self) -> Option<u64> {
        None
    }
}

/// Seekable source backed by HTTP range requests, all issued through the media client's proxy.
///
/// Downloads are made in 256 KiB windows, so a seek never re-downloads a whole file, and the
/// decoder sees a normal seekable file. Servers must answer a range request with `206`.
pub struct HttpRangeSource {
    client: Arc<MediaHttpClient>,
    url: Url,
    headers: Vec<(String, String)>,
    length: u64,
    position: u64,
    buffer: BytesMut,
    buffer_start: u64,
    window: u64,
    /// Captured while opening (an async context); range requests run from the decoder's blocking thread.
    handle: tokio::runtime::Handle,
}

const WINDOW: u64 = 256 * 1024;

impl HttpRangeSource {
    /// Open the URL and learn its length with a 1-byte range request.
    pub async fn open(
        client: Arc<MediaHttpClient>,
        url: Url,
        headers: Vec<(String, String)>,
    ) -> Result<Self> {
        let probe: Vec<(&str, &str)> = std::iter::once(("Range", "bytes=0-0"))
            .chain(headers.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .collect();
        let response = client.get_with_headers(&url, &probe).await?;
        let status = response.status();
        if !(status.is_success() || status.as_u16() == 206) {
            return Err(Error::Network(format!(
                "{} responded {}",
                redact(url.as_ref()),
                status
            )));
        }
        let length = match response
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok())
        {
            Some(range) => range
                .rsplit('/')
                .next()
                .and_then(|total| total.parse().ok())
                .ok_or_else(|| Error::Audio("server sent an unusable Content-Range".into()))?,
            None => response.content_length().ok_or_else(|| {
                Error::Audio(format!(
                    "{} does not report a length and cannot be seeked",
                    redact(url.as_ref())
                ))
            })?,
        };
        Ok(Self {
            client,
            url,
            headers,
            length,
            position: 0,
            buffer: BytesMut::new(),
            buffer_start: 0,
            window: WINDOW,
            handle: tokio::runtime::Handle::current(),
        })
    }

    pub fn len(&self) -> u64 {
        self.length
    }

    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    fn load_window(&mut self) -> io::Result<usize> {
        let start = self.position;
        let end = (start + self.window).min(self.length);
        if start >= end {
            return Ok(0);
        }
        let range = format!("bytes={start}-{}", end - 1);
        let refs: Vec<(&str, &str)> = std::iter::once(("Range", range.as_str()))
            .chain(self.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .collect();
        let url = self.url.clone();
        let client = self.client.clone();
        let response = self
            .handle
            .block_on(client.get_with_headers(&url, &refs))
            .map_err(|e| io::Error::other(e.to_string()))?;
        let status = response.status();
        if status.as_u16() != 206 && !(status.is_success() && start == 0 && end == self.length) {
            return Err(io::Error::other(format!(
                "range request answered with {status}"
            )));
        }
        let bytes = self
            .handle
            .block_on(response.bytes())
            .map_err(|e| io::Error::other(e.to_string()))?;
        let len = bytes.len();
        self.buffer.clear();
        self.buffer.extend_from_slice(&bytes);
        self.buffer_start = start;
        Ok(len)
    }
}

impl Read for HttpRangeSource {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.position >= self.length {
            return Ok(0);
        }
        let offset = self.position as i64 - self.buffer_start as i64;
        if offset < 0 || offset as usize >= self.buffer.len() {
            self.load_window()?;
            if self.buffer.is_empty() {
                return Ok(0);
            }
        }
        let offset = (self.position - self.buffer_start) as usize;
        let n = out.len().min(self.buffer.len() - offset);
        out[..n].copy_from_slice(&self.buffer[offset..offset + n]);
        self.position += n as u64;
        Ok(n)
    }
}

impl Seek for HttpRangeSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(n) => n as i64,
            SeekFrom::Current(n) => self.position as i64 + n,
            SeekFrom::End(n) => self.length as i64 + n,
        };
        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before start",
            ));
        }
        self.position = target as u64;
        Ok(self.position)
    }
}

impl MediaSource for HttpRangeSource {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.length)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::get, Router};

    #[tokio::test(flavor = "multi_thread")]
    async fn range_source_reads_and_seeks() {
        let payload: Vec<u8> = (0..1_000_000u32).map(|i| (i % 251) as u8).collect();
        let served = payload.clone();
        let app = Router::new().route(
            "/file",
            get(move |headers: axum::http::HeaderMap| {
                let payload = served.clone();
                async move {
                    let range = headers
                        .get("range")
                        .and_then(|r| r.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let (start, end) = range
                        .trim_start_matches("bytes=")
                        .split_once('-')
                        .map(|(a, b)| {
                            (
                                a.parse::<usize>().unwrap_or(0),
                                b.parse::<usize>().unwrap_or(payload.len() - 1),
                            )
                        })
                        .unwrap_or((0, payload.len() - 1));
                    let body = payload[start..=end.min(payload.len() - 1)].to_vec();
                    (
                        axum::http::StatusCode::PARTIAL_CONTENT,
                        [(
                            axum::http::header::CONTENT_RANGE,
                            format!(
                                "bytes {start}-{}/{}",
                                end.min(payload.len() - 1),
                                payload.len()
                            ),
                        )],
                        body,
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = Arc::new(
            MediaHttpClient::new(&cadence_core::ProxySettings {
                enabled: false,
                ..Default::default()
            })
            .unwrap()
            .without_ssrf_check(),
        );
        let source = HttpRangeSource::open(
            client,
            Url::parse(&format!("http://{address}/file")).unwrap(),
            vec![],
        )
        .await
        .unwrap();
        assert_eq!(source.len(), 1_000_000);
        // Range requests block on the runtime handle, so the source is read from a blocking
        // thread, exactly as the decoder thread does.
        tokio::task::spawn_blocking(move || {
            let mut source = source;
            let mut probe = [0u8; 4];
            source.read_exact(&mut probe).unwrap();
            assert_eq!(probe, [0, 1, 2, 3]);
            source.seek(SeekFrom::Start(500_000)).unwrap();
            let mut mid = [0u8; 4];
            source.read_exact(&mut mid).unwrap();
            assert_eq!(mid, payload[500_000..500_004]);
            source.seek(SeekFrom::End(-4)).unwrap();
            let mut tail = [0u8; 4];
            source.read_exact(&mut tail).unwrap();
            assert_eq!(tail, payload[999_996..]);
            assert_eq!(source.read(&mut [0u8; 1]).unwrap(), 0);
        })
        .await
        .unwrap();
    }
}
