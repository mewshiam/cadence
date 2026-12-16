//! Minimal WebM/Matroska demuxer for Opus audio.
//!
//! Symphonia has no WebM reader, and YouTube serves its best audio streams as WebM/Opus
//! (itag 251). This reader walks the EBML structure lazily, so it works on non-seekable
//! streams as well: EBML header → Segment → Tracks (codec and OpusHead) → Clusters →
//! SimpleBlocks (all three lacing modes supported). Only the audio track is decoded; Vorbis
//! and video tracks are skipped.

use std::io::Read;

use cadence_core::{Error, Result};

// Matroska element ids used here.
const EBML: u32 = 0x1A45DFA3;
const SEGMENT: u32 = 0x18538067;
const TRACKS: u32 = 0x1654AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const CODEC_ID: u32 = 0x86;
const CODEC_PRIVATE: u32 = 0x63A2;
const INFO: u32 = 0x1549A966;
const TIMESTAMP_SCALE: u32 = 0x2AD7B1;
const DURATION: u32 = 0x4489;
const CLUSTER: u32 = 0x1F43B675;
const CLUSTER_TIMESTAMP: u32 = 0xE7;
const SIMPLE_BLOCK: u32 = 0xA3;
const BLOCK_GROUP: u32 = 0xA0;
const BLOCK: u32 = 0xA1;

/// One encoded packet of the audio track.
#[derive(Debug, Clone, PartialEq)]
pub struct WebmPacket {
    /// Presentation time in milliseconds relative to the segment start.
    pub timecode_ms: u64,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum WebmCodec {
    Opus { channels: u8, pre_skip: u16 },
    Unsupported(String),
}

pub struct WebmReader<R: Read> {
    reader: R,
    codec: Option<WebmCodec>,
    duration_ms: Option<u64>,
    /// Body of the cluster currently being parsed (header already consumed).
    cluster: Vec<u8>,
    cluster_timecode: u64,
    packets: std::collections::VecDeque<WebmPacket>,
    finished: bool,
}

/// Read an element id from `bytes[pos..]`; returns the id and its length.
fn read_id(bytes: &[u8], pos: usize) -> Option<(u32, usize)> {
    let first = *bytes.get(pos)?;
    let length = first.leading_zeros() as usize + 1;
    if length > 4 || pos + length > bytes.len() {
        return None;
    }
    let mut id = 0u32;
    for b in &bytes[pos..pos + length] {
        id = (id << 8) | *b as u32;
    }
    Some((id, length))
}

/// Read a size vint from `bytes[pos..]`; `None` size means "unknown" (until the parent ends).
fn read_size(bytes: &[u8], pos: usize) -> Option<(Option<u64>, usize)> {
    let first = *bytes.get(pos)?;
    let length = first.leading_zeros() as usize + 1;
    if length > 8 || pos + length > bytes.len() {
        return None;
    }
    let mask = 0xFFu8.checked_shr(length as u32).unwrap_or(0);
    let mut value = (first & mask) as u64;
    let mut all_ones = first & mask == mask;
    for b in &bytes[pos + 1..pos + length] {
        value = (value << 8) | *b as u64;
        all_ones &= *b == 0xFF;
    }
    Some((if all_ones { None } else { Some(value) }, length))
}

/// Read a vint whose value is the payload (track numbers, not sizes).
fn read_vint(bytes: &[u8], pos: usize) -> Option<(u64, usize)> {
    let first = *bytes.get(pos)?;
    let length = first.leading_zeros() as usize + 1;
    if length > 8 || pos + length > bytes.len() {
        return None;
    }
    let mask = 0xFFu8.checked_shr(length as u32).unwrap_or(0);
    let mut value = (first & mask) as u64;
    for b in &bytes[pos + 1..pos + length] {
        value = (value << 8) | *b as u64;
    }
    Some((value, length))
}

fn read_exact_vec<R: Read>(reader: &mut R, len: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf)?;
    Ok(buf)
}

fn skip<R: Read>(reader: &mut R, len: u64) -> std::io::Result<()> {
    std::io::copy(&mut reader.by_ref().take(len), &mut std::io::sink())?;
    Ok(())
}

/// Iterate over the children of an element body: yields `(id, body)`.
fn children(data: &[u8]) -> Vec<(u32, &[u8])> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < data.len() {
        let Some((id, id_len)) = read_id(data, pos) else {
            break;
        };
        let Some((size, size_len)) = read_size(data, pos + id_len) else {
            break;
        };
        let body_start = pos + id_len + size_len;
        let body_end = match size {
            Some(size) => (body_start + size as usize).min(data.len()),
            None => data.len(),
        };
        out.push((id, &data[body_start..body_end]));
        pos = body_end;
    }
    out
}

/// Samples (at 48 kHz) in one Opus packet, derived from its TOC byte like libopus does.
fn opus_packet_samples(data: &[u8]) -> u32 {
    let Some(&toc) = data.first() else { return 960 };
    let per_frame = if toc & 0x80 != 0 {
        // CELT (config 16-31): 2.5, 5, 10 or 20 ms
        (48_000u32 << ((toc >> 3) & 0x3)) / 400
    } else if toc & 0x60 == 0x60 {
        // Hybrid (config 12-15): 10 or 20 ms
        if toc & 0x08 != 0 {
            960
        } else {
            480
        }
    } else {
        // SILK (config 0-11): 10, 20, 40 or 60 ms
        match (toc >> 3) & 0x3 {
            3 => 2_880,
            other => (48_000u32 << other) / 100,
        }
    };
    let frames = match toc & 0x3 {
        0 => 1,
        3 => data.get(1).map_or(1, |b| b & 0x3F) as u32,
        _ => 2,
    };
    per_frame * frames
}

/// Split a block body into its frames according to the lacing bits (Matroska spec §block).
fn split_lacing(body: &[u8], lace: u8) -> Option<Vec<&[u8]>> {
    match lace {
        0 => Some(vec![body]),
        1 => {
            // Xiph lacing: frame count, then the size of every frame but the last as
            // a run of 255 bytes terminated by the remainder.
            let count = *body.first()? as usize + 1;
            let mut pos = 1;
            let mut frames = Vec::with_capacity(count);
            for _ in 0..count - 1 {
                let mut size = 0usize;
                loop {
                    let byte = *body.get(pos)?;
                    pos += 1;
                    size += byte as usize;
                    if byte != 255 {
                        break;
                    }
                }
                frames.push(body.get(pos..pos + size)?);
                pos += size;
            }
            frames.push(body.get(pos..)?);
            Some(frames)
        }
        2 => {
            // Fixed-size lacing: one byte holding the common frame size minus one.
            let size = *body.first()? as usize + 1;
            if body.len() < 1 + size {
                return None;
            }
            Some(body[1..].chunks_exact(size).collect())
        }
        3 => {
            // EBML lacing: the first size as a plain vint, then signed deltas from the
            // previous size (value minus 2^(7n-1) - 1).
            let (size, len) = read_vint(body, 0)?;
            let mut size = size as usize;
            let mut pos = len;
            let mut frames = vec![body.get(pos..pos + size)?];
            pos += size;
            while pos < body.len() {
                let (delta, len) = read_vint(body, pos)?;
                pos += len;
                let delta = delta as i64 - ((1i64 << (7 * len - 1)) - 1);
                size = (size as i64 + delta).max(0) as usize;
                frames.push(body.get(pos..pos + size)?);
                pos += size;
            }
            Some(frames)
        }
        _ => None,
    }
}

impl<R: Read> WebmReader<R> {
    /// Read the EBML header and the tracks of the segment. Fails when the data is not WebM.
    pub fn new(reader: R) -> Result<Self> {
        let mut state = Self {
            reader,
            codec: None,
            duration_ms: None,
            cluster: Vec::new(),
            cluster_timecode: 0,
            packets: Default::default(),
            finished: false,
        };
        state.parse_headers()?;
        Ok(state)
    }

    pub fn codec(&self) -> Option<&WebmCodec> {
        self.codec.as_ref()
    }

    fn next_element_header(&mut self) -> std::io::Result<Option<(u32, Option<u64>)>> {
        let mut first = [0u8; 1];
        loop {
            match self.reader.read(&mut first) {
                Ok(0) => return Ok(None),
                Ok(_) => break,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        let id_len = first[0].leading_zeros() as usize + 1;
        let mut id_bytes = vec![first[0]];
        id_bytes.extend(read_exact_vec(&mut self.reader, id_len - 1)?);
        let mut id = 0u32;
        for b in id_bytes {
            id = (id << 8) | b as u32;
        }
        let mut size_first = [0u8; 1];
        self.reader.read_exact(&mut size_first)?;
        let size_len = size_first[0].leading_zeros() as usize + 1;
        let mut size_bytes = vec![size_first[0]];
        size_bytes.extend(read_exact_vec(&mut self.reader, size_len - 1)?);
        let (size, _) = read_size(&size_bytes, 0)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "bad size vint"))?;
        Ok(Some((id, size)))
    }

    fn parse_headers(&mut self) -> Result<()> {
        loop {
            let (id, size) = self
                .next_element_header()?
                .ok_or_else(|| Error::Audio("WebM: unexpected end of file".into()))?;
            let size = size.ok_or_else(|| {
                Error::Audio("WebM: element with unknown size before the tracks".into())
            })?;
            if id == EBML {
                skip(&mut self.reader, size)?;
                continue;
            }
            if id != SEGMENT {
                return Err(Error::Audio("WebM: missing Segment element".into()));
            }
            // Children of the segment are parsed until the first cluster.
            loop {
                let (id, size) = self
                    .next_element_header()?
                    .ok_or_else(|| Error::Audio("WebM: segment ended before the tracks".into()))?;
                let size = match size {
                    Some(size) => size,
                    None if id == CLUSTER => {
                        // A live cluster with an unknown size runs to the end of the stream.
                        let mut rest = Vec::new();
                        self.reader.read_to_end(&mut rest)?;
                        self.cluster = rest;
                        self.cluster_timecode = 0;
                        return Ok(());
                    }
                    None => {
                        return Err(Error::Audio(
                            "WebM: element with unknown size before the tracks".into(),
                        ))
                    }
                };
                match id {
                    TRACKS => {
                        let data = read_exact_vec(&mut self.reader, size as usize)?;
                        for (child, body) in children(&data) {
                            if child == TRACK_ENTRY {
                                self.parse_track_entry(body)?;
                            }
                        }
                    }
                    INFO => {
                        let data = read_exact_vec(&mut self.reader, size as usize)?;
                        self.parse_info(&data);
                    }
                    CLUSTER => {
                        self.cluster = read_exact_vec(&mut self.reader, size as usize)?;
                        self.cluster_timecode = 0;
                        return Ok(());
                    }
                    _ => skip(&mut self.reader, size)?,
                }
            }
        }
    }

    fn parse_track_entry(&mut self, data: &[u8]) -> Result<()> {
        let mut codec_id = String::new();
        let mut private: Option<Vec<u8>> = None;
        for (id, body) in children(data) {
            match id {
                CODEC_ID => codec_id = String::from_utf8_lossy(body).into_owned(),
                CODEC_PRIVATE => private = Some(body.to_vec()),
                _ => {}
            }
        }
        self.codec = Some(match (codec_id.as_str(), private) {
            ("A_OPUS", Some(head)) if head.len() >= 19 && &head[..8] == b"OpusHead" => {
                let channels = head[9];
                let pre_skip = u16::from_le_bytes([head[10], head[11]]);
                WebmCodec::Opus {
                    channels: channels.max(1),
                    pre_skip,
                }
            }
            (other, _) => WebmCodec::Unsupported(other.to_string()),
        });
        Ok(())
    }

    /// Read the segment duration (Info → Duration, scaled by TimestampScale, in nanoseconds).
    fn parse_info(&mut self, data: &[u8]) {
        let mut scale_ns: f64 = 1_000_000.0;
        let mut duration: Option<f64> = None;
        for (id, body) in children(data) {
            match (id, body.len()) {
                (TIMESTAMP_SCALE, 1..=8) => {
                    let mut value = 0u64;
                    for byte in body {
                        value = (value << 8) | *byte as u64;
                    }
                    if value > 0 {
                        scale_ns = value as f64;
                    }
                }
                (DURATION, 4) => {
                    duration = Some(f32::from_be_bytes([body[0], body[1], body[2], body[3]]) as f64)
                }
                (DURATION, 8) => {
                    duration = Some(f64::from_be_bytes([
                        body[0], body[1], body[2], body[3], body[4], body[5], body[6], body[7],
                    ]))
                }
                _ => {}
            }
        }
        if let Some(duration) = duration.filter(|d| d.is_finite() && *d >= 0.0) {
            self.duration_ms = Some((duration * scale_ns / 1_000_000.0).round() as u64);
        }
    }

    /// Duration from the segment Info, when the muxer wrote one.
    pub fn duration_ms(&self) -> Option<u64> {
        self.duration_ms
    }

    /// Next audio packet, or `None` at the end of the stream.
    pub fn next_packet(&mut self) -> Result<Option<WebmPacket>> {
        loop {
            if let Some(packet) = self.packets.pop_front() {
                return Ok(Some(packet));
            }
            if self.finished {
                return Ok(None);
            }
            self.parse_cluster();
            if self.packets.is_empty() {
                self.load_next_cluster()?;
            }
        }
    }

    fn parse_cluster(&mut self) {
        let data = std::mem::take(&mut self.cluster);
        for (id, body) in children(&data) {
            match id {
                CLUSTER_TIMESTAMP => {
                    let mut value = 0u64;
                    for b in body {
                        value = (value << 8) | *b as u64;
                    }
                    self.cluster_timecode = value;
                }
                SIMPLE_BLOCK => self.push_block(body),
                BLOCK_GROUP => {
                    if let Some((_, block)) =
                        children(body).into_iter().find(|(id, _)| *id == BLOCK)
                    {
                        self.push_block(block);
                    }
                }
                _ => {}
            }
        }
    }

    fn push_block(&mut self, block: &[u8]) {
        let Some((_, track_len)) = read_vint(block, 0) else {
            return;
        };
        if block.len() < track_len + 3 {
            return;
        }
        let relative = i16::from_be_bytes([block[track_len], block[track_len + 1]]);
        let flags = block[track_len + 2];
        let Some(frames) = split_lacing(&block[track_len + 3..], (flags & 0x06) >> 1) else {
            return;
        };
        let mut offset_ms = 0u64;
        for frame in frames {
            self.packets.push_back(WebmPacket {
                timecode_ms: (self.cluster_timecode as i64 + relative as i64 + offset_ms as i64)
                    .max(0) as u64,
                data: frame.to_vec(),
            });
            offset_ms += u64::from(opus_packet_samples(frame) / 48); // 48 kHz: 48 samples per millisecond
        }
    }

    /// Read the following element(s) until a cluster yields packets or the file ends.
    fn load_next_cluster(&mut self) -> Result<()> {
        loop {
            let Some((id, size)) = self.next_element_header()? else {
                self.finished = true;
                return Ok(());
            };
            match size {
                Some(size) if id == CLUSTER => {
                    self.cluster = read_exact_vec(&mut self.reader, size as usize)?;
                    self.cluster_timecode = 0;
                    self.parse_cluster();
                    if !self.packets.is_empty() {
                        return Ok(());
                    }
                }
                Some(size) => skip(&mut self.reader, size)?,
                None => {
                    if id == CLUSTER {
                        let mut rest = Vec::new();
                        self.reader.read_to_end(&mut rest)?;
                        self.cluster = rest;
                        self.cluster_timecode = 0;
                        self.parse_cluster();
                    }
                    self.finished = true;
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Encode a size vint with the shortest length.
    fn vint(value: u64) -> Vec<u8> {
        let mut length = 1;
        while value >= (1u64 << (7 * length)) - (1u64 << (7 * (length - 1))) && length < 8 {
            length += 1;
        }
        let mut out = vec![0u8; length];
        for i in (0..length).rev() {
            out[i] = ((value >> (8 * (length - 1 - i))) & 0xFF) as u8;
        }
        out[0] |= 0x80 >> (length - 1);
        out
    }

    fn element(id: &[u8], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend(vint(body.len() as u64));
        out.extend_from_slice(body);
        out
    }

    /// Build a tiny WebM/Opus file: EBML header, Segment with Tracks (Opus) and one Cluster.
    fn build_webm(packets: &[(&[u8], i16)], unknown_cluster_size: bool) -> Vec<u8> {
        let ebml = element(
            &[0x1A, 0x45, 0xDF, 0xA3],
            &[
                0x42, 0x86, 0x81, 0x01, 0x42, 0xF7, 0x81, 0x01, 0x42, 0xF2, 0x81, 0x04, 0x42, 0xF3,
                0x81, 0x08, 0x42, 0x82, 0x84, 0x77, 0x65, 0x62, 0x6D, 0x42, 0x87, 0x81, 0x04, 0x42,
                0x85, 0x81, 0x02,
            ],
        );
        let mut opus_head = b"OpusHead".to_vec();
        opus_head.extend_from_slice(&[1, 2, 0x38, 0x01, 0x80, 0xBB, 0, 0, 0, 0, 0]);
        let mut track_entry = element(&[0xD7], &[1]);
        track_entry.extend(element(&[0x86], b"A_OPUS"));
        track_entry.extend(element(&[0x63, 0xA2], &opus_head));
        let tracks = element(&[0x16, 0x54, 0xAE, 0x6B], &element(&[0xAE], &track_entry));
        let mut cluster_body = element(&[0xE7], &[0, 0, 0, 0]);
        for (data, relative) in packets {
            let mut block = vec![0x81];
            block.extend_from_slice(&relative.to_be_bytes());
            block.push(0);
            block.extend_from_slice(data);
            cluster_body.extend(element(&[0xA3], &block));
        }
        let mut cluster = vec![0x1F, 0x43, 0xB6, 0x75];
        if unknown_cluster_size {
            cluster.push(0xFF);
        } else {
            cluster.extend(vint(cluster_body.len() as u64));
        }
        cluster.extend_from_slice(&cluster_body);
        let mut out = ebml;
        let mut segment_body = tracks;
        segment_body.extend_from_slice(&cluster);
        out.extend(element(&[0x18, 0x53, 0x80, 0x67], &segment_body));
        out
    }

    #[test]
    fn parses_webm_opus_packets() {
        for unknown in [false, true] {
            let file = build_webm(&[(&[1, 2, 3], 0), (&[4, 5], 20)], unknown);
            let mut reader = WebmReader::new(&file[..]).unwrap();
            assert_eq!(
                reader.codec(),
                Some(&WebmCodec::Opus {
                    channels: 2,
                    pre_skip: 312
                })
            );
            let first = reader.next_packet().unwrap().unwrap();
            assert_eq!((first.timecode_ms, first.data.clone()), (0, vec![1, 2, 3]));
            let second = reader.next_packet().unwrap().unwrap();
            assert_eq!((second.timecode_ms, second.data.clone()), (20, vec![4, 5]));
            assert!(reader.next_packet().unwrap().is_none());
        }
        assert!(WebmReader::new(&b"not webm"[..]).is_err());
    }

    #[test]
    fn splits_laced_blocks() {
        // Xiph: two frames, the first 300 bytes long (255 + 45).
        let mut body = vec![1, 255, 45];
        body.extend_from_slice(&vec![7u8; 300]);
        body.extend_from_slice(&[8, 8, 8]);
        let frames = split_lacing(&body, 1).unwrap();
        assert_eq!(
            (frames.len(), frames[0].len(), frames[1].len()),
            (2, 300, 3)
        );
        // Fixed-size: two frames of 4 bytes.
        let frames = split_lacing(&[3, 1, 2, 3, 4, 5, 6, 7, 8], 2).unwrap();
        assert_eq!(frames, vec![&[1, 2, 3, 4][..], &[5, 6, 7, 8][..]]);
        // EBML: first frame 4 bytes (vint 0x84), second 2 bytes (delta -2 = signed vint 0xBD).
        let frames = split_lacing(&[0x84, 1, 2, 3, 4, 0xBD, 5, 6], 3).unwrap();
        assert_eq!(frames, vec![&[1, 2, 3, 4][..], &[5, 6][..]]);
        assert!(split_lacing(&[9, 255], 1).is_none());
        assert!(split_lacing(&[9], 2).is_none());
    }

    #[test]
    fn opus_packet_durations() {
        assert_eq!(opus_packet_samples(&[0xF8]), 960); // CELT 20 ms, 1 frame
        assert_eq!(opus_packet_samples(&[0x78]), 960); // hybrid 20 ms
        assert_eq!(opus_packet_samples(&[0x00]), 480); // SILK 10 ms
        assert_eq!(opus_packet_samples(&[0x0C, 0x01]), 960); // code 3, 2 frames
        assert_eq!(opus_packet_samples(&[0xF9]), 1_920); // code 1, 2 frames
    }

    #[test]
    fn laced_block_packets_carry_increasing_timecodes() {
        let mut block = vec![0x81, 0, 0, 0x02, 1, 255, 45]; // Xiph lacing flag, 2 frames
        block.extend_from_slice(&vec![0xF8u8; 300]);
        block.extend_from_slice(&[0xF8, 1]);
        let mut reader = WebmReader {
            reader: &b""[..],
            codec: Some(WebmCodec::Opus {
                channels: 2,
                pre_skip: 0,
            }),
            duration_ms: None,
            cluster: Vec::new(),
            cluster_timecode: 100,
            packets: Default::default(),
            finished: false,
        };
        reader.push_block(&block);
        let first = reader.next_packet().unwrap().unwrap();
        let second = reader.next_packet().unwrap().unwrap();
        assert_eq!((first.timecode_ms, first.data.len()), (100, 300));
        assert_eq!((second.timecode_ms, second.data.len()), (120, 2));
    }
}
