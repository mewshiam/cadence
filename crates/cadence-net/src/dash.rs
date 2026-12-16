//! Minimal DASH support: static MPD manifests with segment templates or segment lists.
//!
//! YouTube's adaptive formats are plain ranged downloads and do not need this; it serves radio
//! stations and direct links that publish an `.mpd`. Dynamic (live) manifests are rejected with a
//! clear message instead of being mis-played.

use std::collections::HashMap;
use std::sync::Arc;

use bytes::{Bytes, BytesMut};
use cadence_core::{Error, Result};
use futures::Stream;
use quick_xml::events::Event;
use quick_xml::Reader;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use url::Url;

use crate::proxy::MediaHttpClient;

#[derive(Debug, Clone, PartialEq)]
pub struct DashRepresentation {
    pub id: String,
    pub codecs: Option<String>,
    pub bandwidth: u64,
    pub mime_type: Option<String>,
    pub init_url: Option<Url>,
    pub segment_urls: Vec<Url>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DashManifest {
    pub audio: Vec<DashRepresentation>,
}

/// Highest-bandwidth audio representation.
impl DashManifest {
    pub fn best(&self) -> Option<&DashRepresentation> {
        self.audio.first()
    }
}

type Attrs = HashMap<String, String>;

fn read_attributes(e: &quick_xml::events::BytesStart<'_>) -> Attrs {
    e.attributes()
        .filter_map(std::result::Result::ok)
        .map(|a| {
            let key = String::from_utf8_lossy(a.key.as_ref()).into_owned();
            let value = a
                .unescape_value()
                .map(|v| v.into_owned())
                .unwrap_or_default();
            (key, value)
        })
        .collect()
}

fn is_video_codec(codecs: &str) -> bool {
    codecs.split(',').any(|c| {
        c.starts_with("avc")
            || c.starts_with("hev")
            || c.starts_with("hvc")
            || c.starts_with("vp0")
            || c.starts_with("vp9")
            || c.starts_with("av01")
    })
}

fn is_audio(attrs: &Attrs, codecs: Option<&String>, mime: Option<&String>) -> bool {
    attrs.get("contentType").map(String::as_str) == Some("audio")
        || attrs
            .get("mimeType")
            .map(|m| m.starts_with("audio/"))
            .unwrap_or(false)
        || mime.map(|m| m.starts_with("audio/")).unwrap_or(false)
        || codecs
            .map(|c| {
                c.contains("mp4a")
                    || c.contains("opus")
                    || c.contains("vorbis")
                    || c.contains("ac-3")
                    || c.contains("ec-3")
            })
            .unwrap_or(false)
}

fn join(base: &Url, relative: &str) -> Result<Url> {
    base.join(relative).map_err(|e| Error::Provider {
        provider: "dash".into(),
        message: format!("invalid segment URL `{relative}`: {e}"),
    })
}

/// Expand `$RepresentationID$` and `$Number$` in a segment template.
pub fn expand(template: &str, representation_id: &str, number: u64) -> String {
    template
        .replace("$RepresentationID$", representation_id)
        .replace("$Number$", &number.to_string())
        .replace("$$", "$")
}

/// ISO 8601 duration (`PT1H2M3.5S`) in seconds.
pub fn parse_duration(text: &str) -> Option<f64> {
    let text = text.trim().trim_start_matches('P');
    let mut total = 0.0;
    let mut number = String::new();
    for ch in text.chars() {
        if ch.is_ascii_digit() || ch == '.' {
            number.push(ch);
            continue;
        }
        if number.is_empty() {
            if ch == 'T' {
                continue;
            }
            return None;
        }
        let value: f64 = number.parse().ok()?;
        number.clear();
        total += match ch {
            'H' => value * 3600.0,
            'M' => value * 60.0,
            'S' => value,
            'D' => value * 86_400.0,
            _ => return None,
        };
    }
    if !number.is_empty() {
        return None;
    }
    Some(total)
}

struct Parser {
    manifest: DashManifest,
    stack: Vec<(String, Attrs)>,
    bases: Vec<Url>,
    presentation_duration: Option<f64>,
    period_duration: Option<f64>,
    template: Option<(usize, Attrs)>,
    segment_list: Vec<Url>,
    init_from_list: Option<Url>,
    text: String,
    dynamic: bool,
}

impl Parser {
    fn current_base(&self) -> Url {
        self.bases.last().cloned().unwrap()
    }

    fn open(&mut self, name: String, attrs: Attrs) {
        self.text.clear();
        match name.as_str() {
            "MPD" => {
                self.dynamic = attrs.get("type").map(String::as_str) == Some("dynamic");
                self.presentation_duration = attrs
                    .get("mediaPresentationDuration")
                    .and_then(|d| parse_duration(d));
            }
            "Period" => {
                self.period_duration = attrs.get("duration").and_then(|d| parse_duration(d));
                self.bases.push(self.current_base());
            }
            "Representation" => {
                self.bases.push(self.current_base());
                self.segment_list.clear();
                self.init_from_list = None;
            }
            "AdaptationSet" => self.bases.push(self.current_base()),
            _ => {}
        }
        self.stack.push((name, attrs));
    }

    fn close(&mut self) -> Result<()> {
        let Some((name, attrs)) = self.stack.pop() else {
            return Ok(());
        };
        let base = self.current_base();
        match name.as_str() {
            "BaseURL" => {
                if let Ok(joined) = base.join(self.text.trim()) {
                    *self.bases.last_mut().expect("base stack") = joined;
                }
            }
            "SegmentTemplate" => {
                let depth = self.stack.len();
                self.template = Some((depth, attrs));
            }
            "Initialization" => {
                if let Some(source) = attrs.get("sourceURL") {
                    self.init_from_list = Some(join(&base, source)?);
                }
            }
            "SegmentURL" => {
                if let Some(media) = attrs.get("media") {
                    self.segment_list.push(join(&base, media)?);
                }
            }
            "Representation" => {
                let inherited = self
                    .stack
                    .iter()
                    .rev()
                    .find(|(n, _)| n == "AdaptationSet")
                    .map(|(_, a)| a);
                let parent_codecs = inherited.and_then(|a| a.get("codecs"));
                let parent_mime = inherited.and_then(|a| a.get("mimeType"));
                let codecs = attrs.get("codecs").or(parent_codecs).cloned();
                let mime = attrs.get("mimeType").or(parent_mime).cloned();
                // A representation's own codec list decides; only without one does the parent set count.
                let audio = match attrs.get("codecs") {
                    Some(codec) => !is_video_codec(codec) && is_audio(&attrs, Some(codec), None),
                    None => {
                        is_audio(&attrs, codecs.as_ref(), mime.as_ref())
                            || inherited.map(|a| is_audio(a, None, None)).unwrap_or(false)
                    }
                };
                if audio {
                    let id = attrs.get("id").cloned().unwrap_or_default();
                    let bandwidth = attrs
                        .get("bandwidth")
                        .and_then(|b| b.parse().ok())
                        .unwrap_or(0);
                    let mut init_url = self.init_from_list.take();
                    let mut segment_urls = std::mem::take(&mut self.segment_list);
                    if let Some((_, template)) = &self.template {
                        let timescale: f64 = template
                            .get("timescale")
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(1.0);
                        let segment_duration = template
                            .get("duration")
                            .and_then(|v| v.parse::<f64>().ok())
                            .map(|d| d / timescale);
                        let start_number: u64 = template
                            .get("startNumber")
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(1);
                        if init_url.is_none() {
                            init_url = template
                                .get("initialization")
                                .map(|t| join(&base, &expand(t, &id, start_number)))
                                .transpose()?;
                        }
                        if let (Some(media), Some(duration)) =
                            (template.get("media"), segment_duration.filter(|d| *d > 0.0))
                        {
                            let total = self
                                .period_duration
                                .or(self.presentation_duration)
                                .unwrap_or(0.0);
                            let count = if total > 0.0 {
                                (total / duration).ceil() as u64
                            } else {
                                0
                            };
                            for n in start_number..start_number + count {
                                segment_urls.push(join(&base, &expand(media, &id, n))?);
                            }
                        }
                    }
                    self.manifest.audio.push(DashRepresentation {
                        id,
                        codecs,
                        bandwidth,
                        mime_type: mime,
                        init_url,
                        segment_urls,
                    });
                }
                self.bases.pop();
            }
            "Period" | "AdaptationSet" => {
                self.bases.pop();
            }
            _ => {}
        }
        // Templates declared inside an element expire when that element closes.
        if self
            .template
            .as_ref()
            .map(|(depth, _)| *depth > self.stack.len())
            .unwrap_or(false)
        {
            self.template = None;
        }
        self.text.clear();
        Ok(())
    }
}

/// Parse an MPD document. `base` resolves relative `BaseURL` and segment names.
pub fn parse_mpd(xml: &str, base: &Url) -> Result<DashManifest> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut parser = Parser {
        manifest: DashManifest::default(),
        stack: Vec::new(),
        bases: vec![base.clone()],
        presentation_duration: None,
        period_duration: None,
        template: None,
        segment_list: Vec::new(),
        init_from_list: None,
        text: String::new(),
        dynamic: false,
    };
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                let attrs = read_attributes(&e);
                parser.open(name, attrs);
            }
            Ok(Event::Empty(e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                let attrs = read_attributes(&e);
                parser.open(name, attrs);
                parser.close()?;
            }
            Ok(Event::Text(t)) => parser
                .text
                .push_str(&t.unescape().map(|c| c.into_owned()).unwrap_or_default()),
            Ok(Event::CData(t)) => parser.text.push_str(&String::from_utf8_lossy(&t)),
            Ok(Event::End(_)) => parser.close()?,
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(Error::Provider {
                    provider: "dash".into(),
                    message: format!("invalid MPD: {e}"),
                })
            }
            _ => {}
        }
    }
    if parser.dynamic {
        return Err(Error::Provider { provider: "dash".into(), message: "live (dynamic) DASH manifests are not supported; use the station's HLS stream instead".into() });
    }
    parser
        .manifest
        .audio
        .sort_by_key(|a| std::cmp::Reverse(a.bandwidth));
    Ok(parser.manifest)
}

/// Stream the highest-bandwidth audio representation of a static manifest.
pub fn stream(
    client: MediaHttpClient,
    manifest_url: Url,
    headers: Vec<(String, String)>,
) -> impl Stream<Item = Result<Bytes>> + Send + 'static {
    let (tx, rx) = mpsc::channel(4);
    let client = Arc::new(client);
    tokio::spawn(async move {
        let result = async {
            let header_refs: Vec<(&str, &str)> = headers
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let body = client.bytes(&manifest_url, &header_refs).await?;
            let text = String::from_utf8_lossy(&body);
            let manifest = parse_mpd(&text, &manifest_url)?;
            let representation = manifest.best().ok_or_else(|| Error::Provider {
                provider: "dash".into(),
                message: "manifest has no audio representation".into(),
            })?;
            let mut urls = Vec::new();
            if let Some(init) = &representation.init_url {
                urls.push(init.clone());
            }
            urls.extend(representation.segment_urls.iter().cloned());
            for url in urls {
                let mut response = client.get_with_headers(&url, &header_refs).await?;
                let mut buffer = BytesMut::new();
                while let Ok(Some(chunk)) = response.chunk().await {
                    buffer.extend_from_slice(&chunk);
                    if buffer.len() >= 64 * 1024
                        && tx.send(Ok(buffer.split().freeze())).await.is_err()
                    {
                        return Ok(());
                    }
                }
                if !buffer.is_empty() && tx.send(Ok(buffer.freeze())).await.is_err() {
                    return Ok(());
                }
            }
            Ok::<(), Error>(())
        }
        .await;
        if let Err(error) = result {
            let _ = tx.send(Err(error)).await;
        }
    });
    ReceiverStream::new(rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Url {
        Url::parse("https://cdn.example.com/radio/manifest.mpd").unwrap()
    }

    #[test]
    fn parses_segment_template() {
        let xml = r#"<?xml version="1.0"?><MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT1M10S">
<Period><AdaptationSet contentType="audio" mimeType="audio/mp4" codecs="mp4a.40.2">
<SegmentTemplate timescale="48000" duration="960000" media="$RepresentationID$/$Number$.m4s" initialization="$RepresentationID$/init.mp4" startNumber="1"/>
<Representation id="A48" bandwidth="48000"><AudioChannelConfiguration schemeIdUri="urn:mpeg:dash:23003:3:audio_channel_configuration:2011" value="2"/></Representation>
<Representation id="A128" bandwidth="128000"><BaseURL>hi/</BaseURL><SegmentTemplate timescale="48000" duration="960000" media="$RepresentationID$/$Number$.m4s" initialization="$RepresentationID$/init.mp4"/><AudioChannelConfiguration value="2"/></Representation>
<Representation id="V1" bandwidth="900000" codecs="avc1.64001f"/>
</AdaptationSet></Period></MPD>"#;
        let manifest = parse_mpd(xml, &base()).unwrap();
        assert_eq!(manifest.audio.len(), 2);
        let best = manifest.best().unwrap();
        assert_eq!(best.id, "A128");
        assert_eq!(
            best.init_url.as_ref().unwrap().as_str(),
            "https://cdn.example.com/radio/hi/A128/init.mp4"
        );
        assert_eq!(best.segment_urls.len(), 4); // 70 s / 20 s segments, rounded up
        assert_eq!(
            best.segment_urls[0].as_str(),
            "https://cdn.example.com/radio/hi/A128/1.m4s"
        );
        assert_eq!(manifest.audio[1].segment_urls.len(), 4);
        assert_eq!(
            manifest.audio[1].init_url.as_ref().unwrap().as_str(),
            "https://cdn.example.com/radio/A48/init.mp4"
        );
    }

    #[test]
    fn parses_segment_list_and_rejects_dynamic() {
        let xml = r#"<MPD type="static"><Period><AdaptationSet mimeType="audio/mp4"><SegmentList><SegmentURL media="init.mp4"/></SegmentList><Representation id="a" bandwidth="64000" codecs="mp4a.40.2"><SegmentList timescale="48000" duration="960000"><Initialization sourceURL="init.mp4"/><SegmentURL media="s1.m4s"/><SegmentURL media="s2.m4s"/></SegmentList></Representation></AdaptationSet></Period></MPD>"#;
        let manifest = parse_mpd(xml, &base()).unwrap();
        let rep = manifest.best().unwrap();
        assert_eq!(
            rep.init_url.as_ref().unwrap().as_str(),
            "https://cdn.example.com/radio/init.mp4"
        );
        assert_eq!(rep.segment_urls.len(), 2);
        assert_eq!(parse_duration("PT1H2M3.5S"), Some(3723.5));
        assert_eq!(parse_duration("PT10M"), Some(600.0));
        assert!(parse_mpd(r#"<MPD type="dynamic"></MPD>"#, &base())
            .unwrap_err()
            .to_string()
            .contains("dynamic"));
        assert_eq!(expand("$RepresentationID$/$Number$", "A1", 7), "A1/7");
    }
}
