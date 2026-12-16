//! Shoutcast/Icecast metadata: stream headers (`icy-*`) and in-band `StreamTitle` blocks.

use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::{Bytes, BytesMut};
use cadence_core::Result;
use futures::{ready, Stream, StreamExt};
use tokio::sync::watch;

/// `icy-*` headers of a radio response.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IcyHeaders {
    pub name: Option<String>,
    pub genre: Option<String>,
    pub url: Option<String>,
    pub bitrate_kbps: Option<u32>,
    /// Interval in bytes between metadata blocks; `None` means the server sends plain audio.
    pub metaint: Option<usize>,
}

pub const ICY_REQUEST_HEADERS: [(&str, &str); 2] = [
    ("Icy-MetaData", "1"),
    ("Accept", "audio/*,application/ogg,*/*"),
];

pub fn parse_icy_headers(response: &reqwest::Response) -> IcyHeaders {
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .map(str::to_string)
            .filter(|v| !v.is_empty())
    };
    IcyHeaders {
        name: header("icy-name"),
        genre: header("icy-genre"),
        url: header("icy-url"),
        bitrate_kbps: header("icy-br").and_then(|v| v.parse().ok()),
        metaint: header("icy-metaint")
            .and_then(|v| v.parse().ok())
            .filter(|v: &usize| *v > 0),
    }
}

/// Parse a metadata block such as `StreamTitle='Artist - Title';StreamUrl='https://x';`.
pub fn parse_metadata(block: &[u8]) -> Vec<(String, String)> {
    let text = String::from_utf8_lossy(block);
    let mut entries = Vec::new();
    let mut rest: &str = text.trim_end_matches('\0').trim();
    while let Some(eq) = rest.find('=') {
        let key = rest[..eq].trim().trim_matches('\'').to_string();
        let after = rest[eq + 1..].trim_start();
        let mut value = String::new();
        let consumed;
        if let Some(stripped) = after.strip_prefix('\'') {
            // ICY values are single-quoted but may contain apostrophes ("It's"); only a quote
            // followed by `;` or the end of the block closes the value.
            let mut closed_at = None;
            for (index, ch) in stripped.char_indices() {
                if ch == '\'' {
                    let rest = stripped[index + ch.len_utf8()..].trim_start();
                    if rest.is_empty() || rest.starts_with(';') {
                        closed_at = Some(index);
                        break;
                    }
                }
                value.push(ch);
            }
            consumed = 1 + closed_at.map(|index| index + 1).unwrap_or(stripped.len());
        } else if let Some(semi) = after.find(';') {
            value = after[..semi].to_string();
            consumed = semi;
        } else {
            value = after.to_string();
            consumed = after.len();
        }
        if !key.is_empty() {
            entries.push((key, value.trim().to_string()));
        }
        rest = after[consumed..]
            .trim_start()
            .trim_start_matches(';')
            .trim_start();
        if rest.is_empty() {
            break;
        }
    }
    entries
}

/// Removes ICY metadata blocks from a byte stream and publishes `StreamTitle` changes.
pub struct IcyReader<S> {
    inner: S,
    metaint: usize,
    bytes_until_meta: usize,
    buffer: BytesMut,
    pending: VecDeque<Bytes>,
    titles: watch::Sender<Option<String>>,
    ended: bool,
}

impl<S> IcyReader<S> {
    pub fn new(inner: S, metaint: Option<usize>, titles: watch::Sender<Option<String>>) -> Self {
        let metaint = metaint.unwrap_or(0);
        Self {
            inner,
            bytes_until_meta: metaint,
            metaint,
            buffer: BytesMut::new(),
            pending: VecDeque::new(),
            titles,
            ended: false,
        }
    }
}

impl<S: Stream<Item = reqwest::Result<Bytes>> + Unpin> Stream for IcyReader<S> {
    type Item = Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        loop {
            if let Some(chunk) = this.pending.pop_front() {
                return Poll::Ready(Some(Ok(chunk)));
            }
            if this.ended {
                return Poll::Ready(None);
            }
            match ready!(this.inner.poll_next_unpin(cx)) {
                Some(Ok(bytes)) => {
                    this.buffer.extend_from_slice(&bytes);
                    this.drain();
                }
                Some(Err(e)) => {
                    this.ended = true;
                    return Poll::Ready(Some(Err(cadence_core::Error::Network(format!(
                        "radio stream interrupted: {e}"
                    )))));
                }
                None => {
                    this.ended = true;
                    if !this.buffer.is_empty() {
                        this.pending.push_back(this.buffer.split().freeze());
                    }
                }
            }
        }
    }
}

impl<S> IcyReader<S> {
    /// Split buffered audio from metadata blocks.
    fn drain(&mut self) {
        if self.metaint == 0 {
            if !self.buffer.is_empty() {
                self.pending.push_back(self.buffer.split().freeze());
            }
            return;
        }
        loop {
            if self.bytes_until_meta > 0 {
                if self.buffer.len() < self.bytes_until_meta {
                    return;
                }
                self.pending
                    .push_back(self.buffer.split_to(self.bytes_until_meta).freeze());
                self.bytes_until_meta = 0;
            }
            // one length byte, then length * 16 bytes of metadata
            if self.buffer.is_empty() {
                return;
            }
            let length = self.buffer[0] as usize * 16;
            if self.buffer.len() < 1 + length {
                return;
            }
            let _ = self.buffer.split_to(1);
            let block = self.buffer.split_to(length);
            if let Some((_, title)) = parse_metadata(&block)
                .into_iter()
                .find(|(key, _)| key == "StreamTitle")
            {
                if this_title_differs(&self.titles, &title) {
                    let _ = self.titles.send(Some(title));
                }
            }
            self.bytes_until_meta = self.metaint;
        }
    }
}

fn this_title_differs(titles: &watch::Sender<Option<String>>, title: &str) -> bool {
    titles.borrow().as_deref() != Some(title)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_stream::wrappers::ReceiverStream;

    fn metadata(text: &str) -> Vec<u8> {
        let mut block = text.as_bytes().to_vec();
        while block.len() % 16 != 0 {
            block.push(0);
        }
        let mut out = vec![(block.len() / 16) as u8];
        out.extend_from_slice(&block);
        out
    }

    #[test]
    fn metadata_blocks_parse() {
        let block = metadata("StreamTitle='Artist - It's over';StreamUrl='https://x';");
        let entries = parse_metadata(&block[1..]);
        assert_eq!(
            entries[0],
            ("StreamTitle".to_string(), "Artist - It's over".to_string())
        );
        assert_eq!(
            entries[1],
            ("StreamUrl".to_string(), "https://x".to_string())
        );
        assert!(parse_metadata(&[0u8; 16]).is_empty());
    }

    #[tokio::test]
    async fn reader_strips_metadata_and_keeps_audio() {
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let (titles, _title_rx) = watch::channel(None::<String>);
        let mut audio = vec![0xAAu8; 100];
        audio.extend_from_slice(&metadata("StreamTitle='Song A'"));
        audio.extend_from_slice(&[0xBBu8; 100]);
        audio.extend_from_slice(&[0u8]); // empty metadata block
        audio.extend_from_slice(&[0xCCu8; 50]);
        // deliver in odd chunk sizes so block boundaries are split
        tx.send(Ok(Bytes::copy_from_slice(&audio[..37])))
            .await
            .unwrap();
        tx.send(Ok(Bytes::copy_from_slice(&audio[37..150])))
            .await
            .unwrap();
        tx.send(Ok(Bytes::copy_from_slice(&audio[150..])))
            .await
            .unwrap();
        drop(tx);
        let mut reader = IcyReader::new(ReceiverStream::new(rx), Some(100), titles.clone());
        let mut out = BytesMut::new();
        while let Some(chunk) = reader.next().await {
            out.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(out.len(), 250);
        assert!(out[..100].iter().all(|b| *b == 0xAA));
        assert!(out[100..200].iter().all(|b| *b == 0xBB));
        assert!(out[200..].iter().all(|b| *b == 0xCC));
        assert_eq!(titles.borrow().clone(), Some("Song A".to_string()));
    }
}
