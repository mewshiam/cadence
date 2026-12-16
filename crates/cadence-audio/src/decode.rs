//! Decoding of every supported container/codec to interleaved f32 PCM.

use std::io::{self, Read, Seek, SeekFrom};

use cadence_core::{Error, Result};
use symphonia::core::audio::{SampleBuffer, SignalSpec};
use symphonia::core::codecs::{Decoder, DecoderOptions, CODEC_TYPE_OPUS};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;

use crate::webm::{WebmCodec, WebmReader};

/// Interleaved f32 samples at the file's native sample rate.
#[derive(Debug, Clone)]
pub struct DecodedAudio {
    pub samples: Vec<f32>,
    pub channels: usize,
    pub sample_rate: u32,
    /// Presentation timestamp in milliseconds, when the container provides one.
    pub time_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackInfo {
    pub codec: String,
    pub sample_rate: u32,
    pub channels: usize,
    pub duration_ms: Option<u64>,
    pub seekable: bool,
}

/// Where encoded Opus packets come from: Symphonia's Ogg reader or our own WebM reader.
enum OpusSource {
    Ogg {
        format: Box<dyn FormatReader>,
        track_id: u32,
    },
    Webm(WebmReader<Box<dyn MediaSource>>),
}

enum Backend {
    Symphonia {
        format: Box<dyn FormatReader>,
        decoder: Box<dyn Decoder>,
        track_id: u32,
        time_base: Option<symphonia::core::units::TimeBase>,
        start_ts: u64,
    },
    /// Symphonia ships no Opus decoder; rusty-opus (pure Rust) decodes Ogg Opus and WebM Opus.
    Opus {
        source: OpusSource,
        decoder: Box<rusty_opus::OpusDecoder>,
        channels: usize,
        pre_skip: usize,
        time_base: Option<symphonia::core::units::TimeBase>,
        start_ts: u64,
    },
}

/// A blocking decoder; run it on a `spawn_blocking` thread.
pub struct AudioReader {
    backend: Backend,
    info: TrackInfo,
    /// Created on the first decoded packet, once the real signal spec is known.
    sample_buffer: Option<SampleBuffer<f32>>,
}

impl AudioReader {
    /// Open a source. `extension` (e.g. "mp3", "webm") helps the probe when the data has no
    /// reliable magic bytes.
    pub fn open(source: Box<dyn MediaSource>, extension: Option<&str>) -> Result<Self> {
        let seekable = source.is_seekable();
        let sniffed = SniffedSource::new(source)
            .map_err(|e| Error::Audio(format!("cannot read the audio data: {e}")))?;
        // Symphonia has no WebM reader: the EBML magic selects our own demuxer.
        if sniffed.prefix().starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
            return Self::open_webm(Box::new(sniffed));
        }
        let mut hint = Hint::new();
        if let Some(extension) = extension {
            hint.with_extension(extension);
        }
        let mss = MediaSourceStream::new(Box::new(sniffed), MediaSourceStreamOptions::default());
        let probed = symphonia::default::get_probe()
            .format(
                &hint,
                mss,
                &FormatOptions::default(),
                &MetadataOptions::default(),
            )
            .map_err(|e| Error::Audio(format!("unsupported or damaged audio: {e}")))?;
        Self::open_symphonia(probed.format, seekable)
    }

    fn open_symphonia(format: Box<dyn FormatReader>, seekable: bool) -> Result<Self> {
        let track = format
            .default_track()
            .ok_or_else(|| Error::Audio("the file has no audio track".into()))?
            .clone();
        let params = &track.codec_params;
        let duration_ms = params.time_base.zip(params.n_frames).map(|(base, frames)| {
            (frames as f64 * base.numer as f64 / base.denom as f64 * 1000.0).round() as u64
        });
        let time_base = params.time_base;
        let start_ts = params.start_ts;
        if params.codec == CODEC_TYPE_OPUS {
            // Ogg Opus: the OpusHead in extra_data carries the channel count and pre-skip.
            let head = params.extra_data.as_deref().unwrap_or(&[]);
            let channels = params
                .channels
                .map(|c| c.count())
                .filter(|c| *c > 0)
                .unwrap_or_else(|| *head.get(9).unwrap_or(&2) as usize)
                .max(1);
            let pre_skip = head
                .get(10..12)
                .map(|b| u16::from_le_bytes([b[0], b[1]]) as usize)
                .unwrap_or(0);
            let decoder = Box::new(
                rusty_opus::OpusDecoder::new(48_000, channels)
                    .map_err(|e| Error::Audio(format!("Opus decoder: {e}")))?,
            );
            let info = TrackInfo {
                codec: "Opus".into(),
                sample_rate: 48_000,
                channels,
                duration_ms,
                seekable,
            };
            return Ok(Self {
                backend: Backend::Opus {
                    source: OpusSource::Ogg {
                        format,
                        track_id: track.id,
                    },
                    decoder,
                    channels,
                    pre_skip,
                    time_base,
                    start_ts,
                },
                info,
                sample_buffer: None,
            });
        }
        let decoder = symphonia::default::get_codecs()
            .make(params, &DecoderOptions::default())
            .map_err(|_| {
                Error::Audio(format!("cannot decode this audio codec ({})", params.codec))
            })?;
        let sample_rate = params.sample_rate.unwrap_or(48_000);
        let channels = params.channels.map(|c| c.count()).unwrap_or(2);
        let info = TrackInfo {
            codec: params.codec.to_string(),
            sample_rate,
            channels,
            duration_ms,
            seekable,
        };
        Ok(Self {
            backend: Backend::Symphonia {
                format,
                decoder,
                track_id: track.id,
                time_base,
                start_ts,
            },
            info,
            sample_buffer: None,
        })
    }

    fn open_webm(source: Box<dyn MediaSource>) -> Result<Self> {
        let reader = WebmReader::new(source)?;
        let (channels, pre_skip) = match reader.codec() {
            Some(WebmCodec::Opus { channels, pre_skip }) => {
                (*channels as usize, *pre_skip as usize)
            }
            Some(WebmCodec::Unsupported(codec)) => {
                return Err(Error::Audio(format!(
                    "WebM codec {codec} is not supported; choose an MP4/M4A audio format"
                )))
            }
            None => return Err(Error::Audio("WebM file has no audio track".into())),
        };
        let decoder = Box::new(
            rusty_opus::OpusDecoder::new(48_000, channels)
                .map_err(|e| Error::Audio(format!("Opus decoder: {e}")))?,
        );
        let info = TrackInfo {
            codec: "Opus (WebM)".into(),
            sample_rate: 48_000,
            channels,
            duration_ms: reader.duration_ms(),
            seekable: false,
        };
        Ok(Self {
            backend: Backend::Opus {
                source: OpusSource::Webm(reader),
                decoder,
                channels,
                pre_skip,
                time_base: None,
                start_ts: 0,
            },
            info,
            sample_buffer: None,
        })
    }

    pub fn info(&self) -> &TrackInfo {
        &self.info
    }

    /// Duration reported by the container, when known.
    pub fn duration_ms(&self) -> Option<u64> {
        self.info.duration_ms
    }

    /// Decode the next chunk of audio (typically one codec packet ≈ 20-40 ms). `None` = end.
    pub fn read(&mut self) -> Result<Option<DecodedAudio>> {
        match &mut self.backend {
            Backend::Symphonia {
                format,
                decoder,
                track_id,
                time_base,
                start_ts,
            } => loop {
                let packet = match format.next_packet() {
                    Ok(packet) => packet,
                    Err(SymError::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => {
                        return Ok(None)
                    }
                    Err(SymError::ResetRequired) => {
                        return Err(Error::Audio("the stream changed format mid-track".into()))
                    }
                    Err(e) => return Err(Error::Audio(format!("decoding failed: {e}"))),
                };
                if packet.track_id() != *track_id {
                    continue;
                }
                let decoded = match decoder.decode(&packet) {
                    Ok(decoded) => decoded,
                    Err(SymError::DecodeError(e)) => {
                        tracing::debug!(target: "cadence::audio", "skipping a damaged packet: {e}");
                        continue;
                    }
                    Err(e) => return Err(Error::Audio(format!("decoding failed: {e}"))),
                };
                let spec: SignalSpec = *decoded.spec();
                let frames = decoded.frames();
                let channels = spec.channels.count();
                // Header packets (Vorbis setup, MP3 Xing) decode to nothing.
                if frames == 0 || channels == 0 {
                    continue;
                }
                let needed = frames * channels;
                if self
                    .sample_buffer
                    .as_ref()
                    .is_none_or(|buffer| buffer.capacity() < needed)
                {
                    // `SampleBuffer::new` takes a duration in frames; allocate exactly this packet.
                    self.sample_buffer = Some(SampleBuffer::<f32>::new(frames as u64, spec));
                }
                let buffer = self
                    .sample_buffer
                    .as_mut()
                    .expect("sample buffer allocated above");
                buffer.copy_interleaved_ref(decoded);
                // The decoder's output is authoritative: some containers omit the channel
                // layout or rate in their track header.
                self.info.sample_rate = spec.rate;
                self.info.channels = channels;
                let time_ms = time_base.map(|base| {
                    ((packet.ts() as i64 - *start_ts as i64).max(0) as f64 * base.numer as f64
                        / base.denom as f64
                        * 1000.0) as u64
                });
                return Ok(Some(DecodedAudio {
                    samples: buffer.samples()[..needed].to_vec(),
                    channels,
                    sample_rate: spec.rate,
                    time_ms,
                }));
            },
            Backend::Opus {
                source,
                decoder,
                channels,
                pre_skip,
                time_base,
                start_ts,
            } => loop {
                let channels = *channels;
                let Some((data, ts)) = next_opus_packet(source)? else {
                    return Ok(None);
                };
                // Up to 120 ms per packet; the decoder returns the packet's real duration.
                let mut output = vec![0f32; 5760 * channels];
                let samples = match decoder.decode(&data, 5760, &mut output) {
                    Ok(samples) => samples,
                    Err(e) => {
                        tracing::debug!(target: "cadence::audio", "skipping a damaged Opus packet: {e}");
                        continue;
                    }
                };
                let total = samples * channels;
                let mut samples_f32: Vec<f32> = output[..total].to_vec();
                if *pre_skip > 0 {
                    let discard = (*pre_skip * channels).min(samples_f32.len());
                    samples_f32.drain(..discard);
                    *pre_skip -= discard / channels;
                }
                let time_ms = match time_base {
                    Some(base) => Some(
                        ((ts as i64 - *start_ts as i64).max(0) as f64 * base.numer as f64
                            / base.denom as f64
                            * 1000.0) as u64,
                    ),
                    None => Some(ts),
                };
                return Ok(Some(DecodedAudio {
                    samples: samples_f32,
                    channels,
                    sample_rate: 48_000,
                    time_ms,
                }));
            },
        }
    }

    /// Seek to a position; only possible for seekable sources.
    pub fn seek(&mut self, position_ms: u64) -> Result<()> {
        if !self.info.seekable {
            return Err(Error::Audio("this stream cannot seek".into()));
        }
        let time = Time::new(position_ms / 1000, (position_ms % 1000) as f64 / 1000.0);
        match &mut self.backend {
            Backend::Symphonia {
                format, decoder, ..
            } => {
                format
                    .seek(
                        SeekMode::Accurate,
                        SeekTo::Time {
                            time,
                            track_id: None,
                        },
                    )
                    .map_err(|e| Error::Audio(format!("cannot seek: {e}")))?;
                decoder.reset();
                Ok(())
            }
            Backend::Opus {
                source,
                decoder,
                channels,
                pre_skip,
                ..
            } => match source {
                OpusSource::Ogg { format, .. } => {
                    format
                        .seek(
                            SeekMode::Accurate,
                            SeekTo::Time {
                                time,
                                track_id: None,
                            },
                        )
                        .map_err(|e| Error::Audio(format!("cannot seek: {e}")))?;
                    // A fresh decoder has no state from before the seek; pre-skip only applies
                    // to the very start of the stream.
                    **decoder = rusty_opus::OpusDecoder::new(48_000, *channels)
                        .map_err(|e| Error::Audio(format!("Opus decoder: {e}")))?;
                    *pre_skip = 0;
                    Ok(())
                }
                OpusSource::Webm(_) => Err(Error::Audio(
                    "WebM streams are played without seeking; use the MP4 audio format for seeking"
                        .into(),
                )),
            },
        }
    }
}

fn next_opus_packet(source: &mut OpusSource) -> Result<Option<(Vec<u8>, u64)>> {
    match source {
        OpusSource::Ogg { format, track_id } => loop {
            let packet = match format.next_packet() {
                Ok(packet) => packet,
                Err(SymError::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => {
                    return Ok(None)
                }
                Err(SymError::ResetRequired) => {
                    return Err(Error::Audio("the stream changed format mid-track".into()))
                }
                Err(e) => return Err(Error::Audio(format!("decoding failed: {e}"))),
            };
            if packet.track_id() != *track_id {
                continue;
            }
            return Ok(Some((packet.data.to_vec(), packet.ts())));
        },
        OpusSource::Webm(reader) => Ok(reader
            .next_packet()?
            .map(|packet| (packet.data, packet.timecode_ms))),
    }
}

/// Decode a whole in-memory file to 48 kHz stereo f32 (used for sound clips and tests).
pub fn decode_all_to_48k(
    source: Box<dyn MediaSource>,
    extension: Option<&str>,
) -> Result<Vec<f32>> {
    let mut decoder = StereoDecoder::open(source, extension)?;
    let mut out = Vec::new();
    while let Some(chunk) = decoder.read()? {
        out.extend(chunk);
    }
    out.extend(decoder.finish());
    Ok(out)
}

/// A decoder that always yields 48 kHz stereo, whatever the source format.
///
/// The resampler is created from the first decoded packet, because container headers do not
/// always state the real channel count or sample rate.
pub struct StereoDecoder {
    reader: AudioReader,
    resampler: Option<crate::resample::Resampler>,
}

impl StereoDecoder {
    pub fn open(source: Box<dyn MediaSource>, extension: Option<&str>) -> Result<Self> {
        Ok(Self {
            reader: AudioReader::open(source, extension)?,
            resampler: None,
        })
    }

    /// Track metadata; channel count and rate become exact after the first [`Self::read`].
    pub fn info(&self) -> &TrackInfo {
        self.reader.info()
    }

    /// Next interleaved 48 kHz stereo samples (possibly empty while the resampler fills),
    /// or `None` at the end of the track.
    pub fn read(&mut self) -> Result<Option<Vec<f32>>> {
        let Some(chunk) = self.reader.read()? else {
            return Ok(None);
        };
        let resampler = match self.resampler.as_mut() {
            Some(resampler) => resampler,
            None => self.resampler.insert(crate::resample::Resampler::new(
                chunk.sample_rate,
                chunk.channels,
            )?),
        };
        Ok(Some(resampler.push(&chunk.samples)))
    }

    /// Samples still inside the resampler at the end of the track.
    pub fn finish(&mut self) -> Vec<f32> {
        self.resampler
            .as_mut()
            .map(|resampler| resampler.flush())
            .unwrap_or_default()
    }

    pub fn seek(&mut self, position_ms: u64) -> Result<()> {
        self.reader.seek(position_ms)?;
        if let Some(resampler) = self.resampler.as_mut() {
            resampler.reset();
        }
        Ok(())
    }
}

/// Replays the bytes consumed while sniffing the container, so the decoder sees the complete file.
struct SniffedSource {
    inner: Box<dyn MediaSource>,
    prefix: Vec<u8>,
    /// Next byte of `prefix` to serve.
    next: usize,
    /// Position of `inner` itself (the prefix has already been consumed from it).
    inner_position: u64,
    /// Logical position in the stream.
    position: u64,
}

impl SniffedSource {
    fn new(mut inner: Box<dyn MediaSource>) -> io::Result<Self> {
        let mut prefix = vec![0u8; 4];
        let mut filled = 0;
        while filled < prefix.len() {
            match inner.read(&mut prefix[filled..])? {
                0 => break,
                n => filled += n,
            }
        }
        prefix.truncate(filled);
        let inner_position = filled as u64;
        Ok(Self {
            inner,
            prefix,
            next: 0,
            inner_position,
            position: 0,
        })
    }

    fn prefix(&self) -> &[u8] {
        &self.prefix
    }
}

impl Read for SniffedSource {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.next < self.prefix.len() {
            let n = out.len().min(self.prefix.len() - self.next);
            out[..n].copy_from_slice(&self.prefix[self.next..self.next + n]);
            self.next += n;
            self.position += n as u64;
            return Ok(n);
        }
        let n = self.inner.read(out)?;
        self.position += n as u64;
        self.inner_position += n as u64;
        Ok(n)
    }
}

impl Seek for SniffedSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        if !self.inner.is_seekable() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the stream cannot seek",
            ));
        }
        let length = self.inner.byte_len().ok_or_else(|| {
            io::Error::new(io::ErrorKind::Unsupported, "the stream length is unknown")
        })?;
        let target = match pos {
            SeekFrom::Start(n) => n as i64,
            SeekFrom::Current(n) => self.position as i64 + n,
            SeekFrom::End(n) => length as i64 + n,
        };
        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before start",
            ));
        }
        let target = target as u64;
        let prefix_len = self.prefix.len() as u64;
        if target <= prefix_len {
            self.next = target as usize;
            if self.inner_position != prefix_len {
                self.inner.seek(SeekFrom::Start(prefix_len))?;
                self.inner_position = prefix_len;
            }
        } else {
            self.next = self.prefix.len();
            self.inner.seek(SeekFrom::Start(target))?;
            self.inner_position = target;
        }
        self.position = target;
        Ok(target)
    }
}

impl MediaSource for SniffedSource {
    fn is_seekable(&self) -> bool {
        self.inner.is_seekable()
    }

    fn byte_len(&self) -> Option<u64> {
        self.inner.byte_len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal 16-bit PCM WAV writer for tests that need no ffmpeg.
    pub fn wav_bytes(sample_rate: u32, channels: usize, samples: &[f32]) -> Vec<u8> {
        let data_len = samples.len() * 2;
        let mut out = Vec::with_capacity(44 + data_len);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len as u32).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&(channels as u16).to_le_bytes());
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&(sample_rate * channels as u32 * 2).to_le_bytes());
        out.extend_from_slice(&((channels * 2) as u16).to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data_len as u32).to_le_bytes());
        for sample in samples {
            let value = (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
            out.extend_from_slice(&value.to_le_bytes());
        }
        out
    }

    #[test]
    fn decodes_wav_and_resamples_to_48k() {
        let rate = 44_100u32;
        let frames = rate as usize / 2;
        let mut samples = Vec::new();
        for i in 0..frames {
            let t = i as f32 / rate as f32;
            let value = (t * 1000.0 * std::f32::consts::TAU).sin() * 0.5;
            samples.extend_from_slice(&[value, value]);
        }
        let bytes = wav_bytes(rate, 2, &samples);
        let out = decode_all_to_48k(Box::new(io::Cursor::new(bytes)), Some("wav")).unwrap();
        // Half a second at 44.1 kHz is 24 000 frames at 48 kHz; the resampler's flush may add
        // up to two chunks of padding (about 2 ms of filter delay plus silence).
        assert!(
            (out.len() / 2) as i64 >= 24_000 - 48 && (out.len() / 2) as i64 <= 24_000 + 2_100,
            "{} frames",
            out.len() / 2
        );
        let rms = (out.iter().map(|s| s * s).sum::<f32>() / out.len() as f32).sqrt();
        assert!((rms - 0.3535).abs() < 0.03, "rms {rms}");
    }

    #[test]
    fn mono_wav_is_duplicated_to_stereo() {
        let rate = 48_000u32;
        let samples: Vec<f32> = (0..rate as usize)
            .map(|i| (i as f32 / 100.0).sin() * 0.5)
            .collect();
        let bytes = wav_bytes(rate, 1, &samples);
        let out = decode_all_to_48k(Box::new(io::Cursor::new(bytes)), Some("wav")).unwrap();
        assert_eq!(out.len(), 96_000);
        for pair in out.chunks_exact(2) {
            assert_eq!(pair[0], pair[1]);
        }
    }

    #[test]
    fn rejects_garbage() {
        let error = AudioReader::open(Box::new(io::Cursor::new(vec![0u8; 64])), None)
            .err()
            .unwrap();
        assert!(
            error.to_string().contains("unsupported or damaged"),
            "{error}"
        );
    }
}
