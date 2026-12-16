//! YouTube through InnerTube, the API that YouTube's own web, phone and TV players use.
//!
//! Players identify themselves with a client name and version; YouTube treats them
//! differently (which videos they may play, whether the stream URLs carry a challenge). The
//! provider asks them in turn until one answers with streams ([`CLIENTS`]). As of December
//! 2026 `ANDROID_VR` is the only client that serves datacenter addresses without a
//! proof-of-origin token, so it is first; from a home network the others answer as well.
//!
//! Search and playlists use the web client with the key and version the YouTube page publishes.
//! Stream URLs are signed and expire, so they are only resolved when a track starts.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use cadence_core::{Error, ProviderKind, Result, Track};
use cadence_net::MediaHttpClient;
use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;
use url::Url;

use crate::{challenge, Delivery, MusicProvider, StreamSource};

const INNERTUBE: &str = "https://www.youtube.com/youtubei/v1";
const HOME: &str = "https://www.youtube.com/";
const IFRAME_API: &str = "https://www.youtube.com/iframe_api";
/// Upper bound for playlists: longer lists are cut.
const MAX_PLAYLIST_TRACKS: usize = 300;
const MAX_PLAYLIST_PAGES: usize = 12;
/// How long the web page's key and version are reused.
const WEB_CONFIG_LIFETIME: Duration = Duration::from_secs(12 * 3600);

/// Player clients, in the order they are tried. `id` is the numeric client name YouTube
/// expects in the `X-YouTube-Client-Name` header.
struct Client {
    name: &'static str,
    version: &'static str,
    id: &'static str,
}

const CLIENTS: &[Client] = &[
    Client {
        name: "ANDROID_VR",
        version: "1.60.19",
        id: "28",
    },
    Client {
        name: "IOS",
        version: "19.45.4",
        id: "5",
    },
    Client {
        name: "ANDROID",
        version: "19.09.37",
        id: "3",
    },
    Client {
        name: "TVHTML5_SIMPLY_EMBEDDED_PLAYER",
        version: "2.0",
        id: "85",
    },
];

/// The context that tells InnerTube which player is asking.
pub fn context(client_name: &str, client_version: &str) -> Value {
    let mut client = json!({ "clientName": client_name, "clientVersion": client_version, "hl": "en", "gl": "US" });
    match client_name {
        "ANDROID_VR" => {
            client["androidSdkVersion"] = json!(32);
            client["osName"] = json!("Android");
            client["osVersion"] = json!("12L");
        }
        "ANDROID" => {
            client["androidSdkVersion"] = json!(30);
            client["osName"] = json!("Android");
            client["osVersion"] = json!("11");
        }
        "IOS" => {
            client["deviceModel"] = json!("iPhone16,2");
            client["osName"] = json!("iPhone");
            client["osVersion"] = json!("18.1.0.22B83");
        }
        _ => {}
    }
    json!({ "client": client, "thirdParty": { "embedUrl": "https://www.youtube.com/" } })
}

fn valid_video_id(id: &str) -> bool {
    id.len() == 11
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// The video a YouTube link names, when it names one.
pub fn video_id(url: &Url) -> Option<String> {
    let host = url
        .host_str()?
        .trim_start_matches("www.")
        .trim_start_matches("m.")
        .trim_start_matches("music.");
    if host == "youtu.be" {
        return url
            .path_segments()?
            .next()
            .filter(|id| valid_video_id(id))
            .map(str::to_string);
    }
    if host != "youtube.com" && host != "youtube-nocookie.com" {
        return None;
    }
    let path: Vec<&str> = url
        .path_segments()?
        .filter(|part| !part.is_empty())
        .collect();
    let candidate = match path.first() {
        Some(&"watch") => url
            .query_pairs()
            .find(|(key, _)| key == "v")
            .map(|(_, value)| value.into_owned()),
        Some(&"shorts") | Some(&"live") | Some(&"embed") | Some(&"v") | Some(&"e") => {
            path.get(1).map(|part| part.to_string())
        }
        _ => None,
    };
    candidate.filter(|id| valid_video_id(id))
}

/// The playlist a YouTube link names. Mixes (`RD...`, endless radio lists) do not count.
pub fn playlist_id(url: &Url) -> Option<String> {
    url.query_pairs()
        .find(|(key, _)| key == "list")
        .map(|(_, value)| value.into_owned())
        .filter(|id| {
            !id.is_empty()
                && !id.starts_with("RD")
                && id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        })
}

/// `1:02:03` in milliseconds.
pub fn parse_duration(text: &str) -> Option<u64> {
    let mut total: u64 = 0;
    for part in text.trim().split(':') {
        let seconds: u64 = part.trim().parse().ok()?;
        total = total * 60 + seconds;
    }
    Some(total * 1000)
}

fn text_of(value: &Value) -> Option<&str> {
    value
        .as_str()
        .or_else(|| value["simpleText"].as_str())
        .or_else(|| value["runs"][0]["text"].as_str())
}

fn thumbnail(value: &Value) -> Option<String> {
    value["thumbnails"]
        .as_array()
        .and_then(|list| list.last())
        .and_then(|last| last["url"].as_str())
        .map(str::to_string)
}

fn watch_url(id: &str) -> String {
    format!("https://www.youtube.com/watch?v={id}")
}

/// The track described by a player response.
pub fn track_from_player(video_id: &str, player: &Value) -> Track {
    let details = &player["videoDetails"];
    Track {
        id: video_id.to_string(),
        provider: ProviderKind::Youtube,
        title: details["title"]
            .as_str()
            .unwrap_or("YouTube video")
            .to_string(),
        artist: details["author"].as_str().unwrap_or("").to_string(),
        album: None,
        duration_ms: details["lengthSeconds"]
            .as_str()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0)
            * 1000,
        url: watch_url(video_id),
        artwork_url: thumbnail(&details["thumbnail"]),
        live: details["isLiveContent"].as_str() == Some("true"),
        content_type: None,
    }
}

/// Lower is better: AAC in MP4 first (seekable, cached as one file), then Opus in WebM.
fn itag_rank(itag: u64) -> u32 {
    match itag {
        140 => 0,
        251 => 1,
        250 => 2,
        249 => 3,
        139 => 4,
        _ => 5,
    }
}

/// The audio-only streams of a player response, best first. A video that cannot be watched
/// anywhere has none.
pub fn audio_formats(streaming: &Value) -> Vec<&Value> {
    let mut formats: Vec<&Value> = streaming["adaptiveFormats"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(streaming["formats"].as_array().into_iter().flatten())
        .collect();
    formats.retain(|format| {
        format["mimeType"]
            .as_str()
            .is_some_and(|mime| mime.starts_with("audio/"))
            && (format["url"].is_string()
                || format["signatureCipher"].is_string()
                || format["cipher"].is_string())
    });
    formats.sort_by_key(|format| {
        (
            itag_rank(format["itag"].as_u64().unwrap_or(0)),
            format["bitrate"].as_u64().unwrap_or(0),
        )
    });
    formats
}

/// Container of a stream: from its MIME type.
pub fn extension_of(format: &Value) -> &'static str {
    match format["mimeType"].as_str().unwrap_or("") {
        mime if mime.starts_with("audio/webm") => "webm",
        mime if mime.starts_with("audio/mp4") => "m4a",
        _ => "bin",
    }
}

/// Every object stored under `key`, anywhere in a response.
fn walk<'a>(value: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
    match value {
        Value::Object(map) => {
            if let Some(hit) = map.get(key) {
                out.push(hit);
            }
            for (name, child) in map {
                if name != key {
                    walk(child, key, out);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|child| walk(child, key, out)),
        _ => {}
    }
}

/// A search result (`videoRenderer`).
pub fn track_from_search(renderer: &Value) -> Option<Track> {
    let id = renderer["videoId"]
        .as_str()
        .filter(|id| valid_video_id(id))?;
    let title = text_of(&renderer["title"])?;
    let duration_ms =
        parse_duration(text_of(&renderer["lengthText"]).filter(|text| *text != "N/A")?)?;
    if renderer["isLiveContent"].as_bool() == Some(true) {
        return None;
    }
    Some(Track {
        id: id.to_string(),
        provider: ProviderKind::Youtube,
        title: title.to_string(),
        artist: text_of(&renderer["ownerText"]).unwrap_or("").to_string(),
        album: None,
        duration_ms,
        url: watch_url(id),
        artwork_url: thumbnail(&renderer["thumbnail"]),
        live: false,
        content_type: None,
    })
}

/// The videos of a search response, without repeats.
pub fn parse_search(value: &Value) -> Vec<Track> {
    let mut renderers = Vec::new();
    walk(value, "videoRenderer", &mut renderers);
    let mut seen = HashSet::new();
    renderers
        .iter()
        .filter_map(|r| track_from_search(r))
        .filter(|track| seen.insert(track.id.clone()))
        .collect()
}

/// An entry of a playlist page (a normal playlist or a YouTube Music playlist).
pub fn track_from_playlist_item(item: &Value) -> Option<Track> {
    let (id, title, artist, length) = if let Some(id) = item["videoId"].as_str() {
        (
            id,
            text_of(&item["title"]),
            text_of(&item["shortBylineText"]),
            text_of(&item["lengthText"]),
        )
    } else {
        let columns = item["flexColumns"].as_array()?;
        let column = |index: usize| {
            columns
                .get(index)
                .and_then(|c| text_of(&c["musicResponsiveListItemRenderer"]["text"]))
        };
        (
            item["playlistItemData"]["videoId"].as_str()?,
            column(0),
            column(1),
            column(columns.len().saturating_sub(1)),
        )
    };
    if !valid_video_id(id) || title.is_none_or(|t| t.starts_with('[')) {
        // Private and deleted videos are listed with a bracketed title.
        return None;
    }
    let duration_ms = parse_duration(length.filter(|text| *text != "N/A").unwrap_or("0:00"))?;
    Some(Track {
        id: id.to_string(),
        provider: ProviderKind::Youtube,
        title: title.unwrap_or_default().to_string(),
        artist: artist.unwrap_or("").to_string(),
        album: None,
        duration_ms,
        url: watch_url(id),
        artwork_url: None,
        live: false,
        content_type: None,
    })
}

/// The token that asks for the next page of a playlist.
pub fn continuation_token(value: &Value) -> Option<String> {
    let mut commands = Vec::new();
    walk(value, "continuationCommand", &mut commands);
    commands
        .iter()
        .find_map(|command| command["token"].as_str())
        .map(str::to_string)
}

/// The tracks of a playlist page (or of a page loaded with a continuation token).
pub fn parse_playlist_page(value: &Value) -> Vec<Track> {
    let mut items = Vec::new();
    walk(value, "playlistVideoRenderer", &mut items);
    walk(value, "musicResponsiveListItemRenderer", &mut items);
    items
        .iter()
        .filter_map(|item| track_from_playlist_item(item))
        .collect()
}

/// The player version published by the iframe API bootstrap script.
pub fn player_version(iframe_api: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re =
        RE.get_or_init(|| Regex::new(r"player[/\\]+([0-9a-f]{8})[/\\]+").expect("valid regex"));
    re.captures(iframe_api)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

/// The value after a quoted key in the web page (`"INNERTUBE_API_KEY":"..."`).
pub fn page_value(page: &str, key: &str) -> Option<String> {
    let marker = format!("\"{key}\":\"");
    let start = page.find(&marker)? + marker.len();
    let end = page[start..].find('"')? + start;
    Some(page[start..end].to_string())
}

struct WebConfig {
    key: String,
    version: String,
    at: Instant,
}

/// Runs the challenge functions of a player script on one blocking thread (the JavaScript
/// engine is not `Send`).
struct ChallengeRunner {
    requests: std::sync::mpsc::Sender<(bool, String, tokio::sync::oneshot::Sender<Option<String>>)>,
}

impl ChallengeRunner {
    /// Start the thread for a player script; `None` when the script holds no challenges.
    fn start(script: String) -> Option<Self> {
        let (requests, receiver) = std::sync::mpsc::channel::<(
            bool,
            String,
            tokio::sync::oneshot::Sender<Option<String>>,
        )>();
        let (ready, ready_rx) = tokio::sync::oneshot::channel::<bool>();
        tokio::task::spawn_blocking(move || {
            let Some(mut solver) = challenge::Solver::new(&script) else {
                let _ = ready.send(false);
                return;
            };
            let _ = ready.send(true);
            for (signature, value, reply) in receiver {
                let _ = reply.send(if signature {
                    solver.signature(&value)
                } else {
                    solver.n_transform(&value)
                });
            }
        });
        ready_rx.blocking_recv().ok().filter(|ok| *ok)?;
        Some(Self { requests })
    }

    async fn signature(&self, cipher: &str) -> Option<String> {
        self.run(true, cipher).await
    }

    async fn n_transform(&self, value: &str) -> Option<String> {
        self.run(false, value).await
    }

    async fn run(&self, signature: bool, value: &str) -> Option<String> {
        let (reply, reply_rx) = tokio::sync::oneshot::channel();
        self.requests
            .send((signature, value.to_string(), reply))
            .ok()?;
        reply_rx.await.ok()?
    }
}

enum Challenge {
    /// Not loaded yet.
    Unloaded,
    /// The player script holds no challenge functions.
    Absent,
    Ready(ChallengeRunner),
}

pub struct YoutubeProvider {
    client: Arc<MediaHttpClient>,
    /// Key and version published by the YouTube web page.
    web: tokio::sync::RwLock<Option<WebConfig>>,
    challenge: tokio::sync::Mutex<Challenge>,
}

impl YoutubeProvider {
    pub fn new(client: Arc<MediaHttpClient>) -> Self {
        Self {
            client,
            web: tokio::sync::RwLock::new(None),
            challenge: tokio::sync::Mutex::new(Challenge::Unloaded),
        }
    }

    /// The API key and client version the YouTube page publishes (no key is built into the bot).
    async fn web_config(&self) -> Result<(String, String)> {
        if let Some(config) = self.web.read().await.as_ref() {
            if config.at.elapsed() < WEB_CONFIG_LIFETIME {
                return Ok((config.key.clone(), config.version.clone()));
            }
        }
        let home = Url::parse(HOME).expect("constant URL");
        let page = self
            .client
            .bytes(&home, &[("Accept-Language", "en-US,en;q=0.9")])
            .await?;
        let text = String::from_utf8_lossy(&page).into_owned();
        let key = page_value(&text, "INNERTUBE_API_KEY").ok_or_else(|| Error::Provider {
            provider: "youtube".into(),
            message: "the YouTube page did not publish its API key".into(),
        })?;
        let version = page_value(&text, "INNERTUBE_CLIENT_VERSION").unwrap_or_default();
        *self.web.write().await = Some(WebConfig {
            key: key.clone(),
            version: version.clone(),
            at: Instant::now(),
        });
        Ok((key, version))
    }

    /// Call InnerTube as one player, or as the web page's own client when `client` is `None`.
    async fn call(&self, client: Option<&Client>, endpoint: &str, body: &Value) -> Result<Value> {
        let (key, name, version, id): (String, &str, String, &str) = match client {
            Some(client) => {
                let (key, _) = self.web_config().await.unwrap_or_default();
                (key, client.name, client.version.to_string(), client.id)
            }
            None => {
                let (key, version) = self.web_config().await?;
                (key, "WEB", version, "1")
            }
        };
        let mut address = format!(
            "{INNERTUBE}/{endpoint}?prettyPrint=false&contentCheckOk=true&racyCheckOk=true"
        );
        if !key.is_empty() {
            address.push_str("&key=");
            address.push_str(&key);
        }
        let url = Url::parse(&address).expect("constant address");
        let response = self
            .client
            .post_json(
                &url,
                body,
                &[
                    ("X-YouTube-Client-Name", id),
                    ("X-YouTube-Client-Version", version.as_str()),
                ],
            )
            .await?;
        let status = response.status();
        if !status.is_success() {
            return Err(Error::Provider {
                provider: "youtube".into(),
                message: format!("the YouTube API answered {status} to the {name} player"),
            });
        }
        let bytes = response.bytes().await.map_err(|e| {
            Error::Network(format!("the YouTube API answer could not be read: {e}"))
        })?;
        serde_json::from_slice(&bytes).map_err(|e| Error::Provider {
            provider: "youtube".into(),
            message: format!("the YouTube API sent something that is not JSON: {e}"),
        })
    }

    /// A player response with streams, from the first client that has one.
    pub async fn player(&self, video_id: &str) -> Result<Value> {
        let mut reasons = Vec::new();
        for client in CLIENTS {
            let body = json!({ "context": context(client.name, client.version), "videoId": video_id, "contentCheckOk": true, "racyCheckOk": true });
            let value = match self.call(Some(client), "player", &body).await {
                Ok(value) => value,
                Err(error) => {
                    reasons.push(error.to_string());
                    continue;
                }
            };
            let status = &value["playabilityStatus"];
            if status["status"].as_str() != Some("OK") {
                reasons.push(format!(
                    "{}: {}",
                    client.name,
                    status["reason"].as_str().unwrap_or("no reason given")
                ));
                continue;
            }
            if !value["streamingData"].is_object() {
                reasons.push(format!("{}: the answer holds no streams", client.name));
                continue;
            }
            if let Some(reason) = status["reason"]
                .as_str()
                .filter(|reason| !reason.is_empty())
            {
                tracing::debug!(target: "cadence::providers", "the {name} player plays {video_id} with a note: {reason}", name = client.name);
            }
            return Ok(value);
        }
        Err(Error::Provider {
            provider: "youtube".into(),
            message: format!("YouTube would not play {video_id}: {}", reasons.join("; ")),
        })
    }

    /// Load the player script and start its challenge functions, once.
    async fn challenge(&self) -> Option<tokio::sync::MutexGuard<'_, Challenge>> {
        let mut guard = self.challenge.lock().await;
        if matches!(*guard, Challenge::Unloaded) {
            *guard = match self.load_challenge().await {
                Some(runner) => Challenge::Ready(runner),
                None => Challenge::Absent,
            };
        }
        Some(guard)
    }

    async fn load_challenge(&self) -> Option<ChallengeRunner> {
        let api = self
            .client
            .bytes(&Url::parse(IFRAME_API).expect("constant URL"), &[])
            .await
            .ok()?;
        let version = player_version(&String::from_utf8_lossy(&api))?;
        let script_url = Url::parse(&format!(
            "https://www.youtube.com/s/player/{version}/player_ias.vflset/en_US/base.js"
        ))
        .ok()?;
        let script = self.client.bytes(&script_url, &[]).await.ok()?;
        ChallengeRunner::start(String::from_utf8_lossy(&script).into_owned())
    }

    /// The ready-to-use URL of a stream: deciphered and with a transformed `n` when needed.
    async fn stream_url(&self, format: &Value) -> Result<Url> {
        let needs_solver = format["url"].is_null()
            || format["url"]
                .as_str()
                .is_some_and(|url| url.contains("&n=") || url.contains("?n="));
        let runner = if needs_solver {
            self.challenge().await
        } else {
            None
        };
        let runner = runner.filter(|guard| matches!(**guard, Challenge::Ready(_)));
        let mut url = if let Some(url) = format["url"].as_str() {
            Url::parse(url).map_err(|e| Error::Provider {
                provider: "youtube".into(),
                message: format!("bad stream address: {e}"),
            })?
        } else {
            let cipher = challenge::parse_cipher(
                format["signatureCipher"]
                    .as_str()
                    .or_else(|| format["cipher"].as_str())
                    .unwrap_or(""),
            )
            .ok_or_else(|| Error::Provider {
                provider: "youtube".into(),
                message: "the stream has neither an address nor a cipher".into(),
            })?;
            let Some(runner) = &runner else {
                return Err(Error::Provider {
                    provider: "youtube".into(),
                    message:
                        "the stream address is enciphered and the player script holds no solver"
                            .into(),
                });
            };
            let signature = match &**runner {
                Challenge::Ready(runner) => runner.signature(&cipher.s).await,
                _ => None,
            }
            .ok_or_else(|| Error::Provider {
                provider: "youtube".into(),
                message: "the stream signature could not be solved".into(),
            })?;
            let mut url = Url::parse(&cipher.url).map_err(|e| Error::Provider {
                provider: "youtube".into(),
                message: format!("bad stream address: {e}"),
            })?;
            url.query_pairs_mut().append_pair(&cipher.sp, &signature);
            url
        };
        let Some(n) = url
            .query_pairs()
            .find(|(key, _)| key == "n")
            .map(|(_, value)| value.into_owned())
        else {
            return Ok(url);
        };
        let Some(runner) = runner else {
            // Without the transform YouTube may throttle the stream; it is still the best answer.
            tracing::debug!(target: "cadence::providers", "stream address carries an n parameter but the player script holds no transform");
            return Ok(url);
        };
        let transformed = match &*runner {
            Challenge::Ready(runner) => runner.n_transform(&n).await,
            _ => None,
        };
        if let Some(transformed) = transformed {
            let pairs: Vec<(String, String)> = url
                .query_pairs()
                .map(|(key, value)| {
                    let value = if key == "n" {
                        transformed.clone()
                    } else {
                        value.into_owned()
                    };
                    (key.into_owned(), value)
                })
                .collect();
            url.set_query(Some(
                &pairs
                    .iter()
                    .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v)))
                    .collect::<Vec<_>>()
                    .join("&"),
            ));
        }
        Ok(url)
    }

    /// The videos of a playlist, in order.
    pub async fn playlist(&self, id: &str) -> Result<Vec<Track>> {
        let (_, version) = self.web_config().await?;
        let mut body =
            json!({ "context": context("WEB", &version), "browseId": format!("VL{id}") });
        let mut tracks: Vec<Track> = Vec::new();
        let mut seen = HashSet::new();
        for page in 0..MAX_PLAYLIST_PAGES {
            let value = self.call(None, "browse", &body).await?;
            for track in parse_playlist_page(&value) {
                if seen.insert(track.id.clone()) {
                    tracks.push(track);
                }
            }
            if tracks.len() >= MAX_PLAYLIST_TRACKS {
                break;
            }
            let Some(token) = continuation_token(&value) else {
                break;
            };
            if page + 1 == MAX_PLAYLIST_PAGES {
                break;
            }
            body = json!({ "context": context("WEB", &version), "continuation": token });
        }
        tracks.truncate(MAX_PLAYLIST_TRACKS);
        if tracks.is_empty() {
            return Err(Error::Provider {
                provider: "youtube".into(),
                message: "the playlist holds no playable videos, or it is private".into(),
            });
        }
        Ok(tracks)
    }

    async fn single(&self, id: &str) -> Result<Track> {
        let player = self.player(id).await?;
        Ok(track_from_player(id, &player))
    }
}

#[async_trait]
impl MusicProvider for YoutubeProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Youtube
    }

    fn matches_url(&self, url: &Url) -> bool {
        matches!(crate::detect(url), Some(ProviderKind::Youtube))
    }

    async fn resolve_url(&self, url: &Url) -> Result<Vec<Track>> {
        if let Some(list) = playlist_id(url) {
            return self.playlist(&list).await;
        }
        let id = video_id(url).ok_or_else(|| Error::Provider {
            provider: "youtube".into(),
            message: "this is not a YouTube video or playlist link".into(),
        })?;
        Ok(vec![self.single(&id).await?])
    }

    async fn search(&self, query: &str, limit: usize) -> Result<Vec<Track>> {
        let body =
            json!({ "context": context("WEB", &self.web_config().await?.1), "query": query });
        let value = self.call(None, "search", &body).await?;
        let mut tracks = parse_search(&value);
        if tracks.is_empty() && value.get("error").is_none() {
            // Some networks only get results from a player client.
            let fallback =
                json!({ "context": context(CLIENTS[0].name, CLIENTS[0].version), "query": query });
            if let Ok(value) = self.call(Some(&CLIENTS[0]), "search", &fallback).await {
                tracks = parse_search(&value);
            }
        }
        tracks.truncate(limit);
        Ok(tracks)
    }

    async fn stream(&self, track: &Track) -> Result<StreamSource> {
        let player = self.player(&track.id).await?;
        if let Some(hls) = player["streamingData"]["hlsManifestUrl"]
            .as_str()
            .filter(|_| track.live)
        {
            return Ok(StreamSource {
                url: Url::parse(hls).map_err(|e| Error::Provider {
                    provider: "youtube".into(),
                    message: format!("bad live stream address: {e}"),
                })?,
                headers: vec![],
                extension: "m3u8".into(),
                cache_key: format!("youtube:{}:live", track.id),
                cacheable: false,
                delivery: Delivery::Hls,
            });
        }
        let formats = audio_formats(&player["streamingData"]);
        if formats.is_empty() {
            return Err(Error::Provider {
                provider: "youtube".into(),
                message: format!("\"{}\" has no audio stream", track.title),
            });
        }
        let mut last = None;
        for format in &formats {
            match self.stream_url(format).await {
                Ok(url) => {
                    return Ok(StreamSource {
                        url,
                        headers: vec![],
                        extension: extension_of(format).into(),
                        cache_key: format!(
                            "youtube:{}:itag{}",
                            track.id,
                            format["itag"].as_u64().unwrap_or(0)
                        ),
                        cacheable: true,
                        delivery: Delivery::File,
                    });
                }
                Err(error) => {
                    tracing::debug!(target: "cadence::providers", "stream itag {} is unusable: {error}", format["itag"].as_u64().unwrap_or(0));
                    last = Some(error);
                }
            }
        }
        Err(last.unwrap_or_else(|| Error::Provider {
            provider: "youtube".into(),
            message: format!("\"{}\" has no usable audio stream", track.title),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_name_videos_and_playlists() {
        assert_eq!(
            video_id(&Url::parse("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=43").unwrap())
                .as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            video_id(&Url::parse("https://youtu.be/dQw4w9WgXcQ?si=x").unwrap()).as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            video_id(&Url::parse("https://youtube.com/shorts/dQw4w9WgXcQ").unwrap()).as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            video_id(
                &Url::parse("https://music.youtube.com/watch?v=dQw4w9WgXcQ&list=RDx").unwrap()
            )
            .as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            video_id(&Url::parse("https://www.youtube.com/watch?v=short").unwrap()),
            None
        );
        assert_eq!(
            video_id(&Url::parse("https://www.youtube.com/playlist?list=PLx").unwrap()),
            None
        );
        assert_eq!(
            playlist_id(
                &Url::parse(
                    "https://www.youtube.com/playlist?list=PLbpi6ZahtOH6Blw3RGYpWkSByi_T7Rygb"
                )
                .unwrap()
            )
            .as_deref(),
            Some("PLbpi6ZahtOH6Blw3RGYpWkSByi_T7Rygb")
        );
        assert_eq!(
            playlist_id(&Url::parse("https://www.youtube.com/watch?v=x&list=RDAMVMx").unwrap()),
            None,
            "a mix is endless and not a playlist"
        );
    }

    #[test]
    fn durations_are_parsed() {
        assert_eq!(parse_duration("3:21"), Some(201_000));
        assert_eq!(parse_duration("1:02:03"), Some(3_723_000));
        assert_eq!(parse_duration("N/A"), None);
    }

    #[test]
    fn the_context_names_the_player() {
        let vr = context("ANDROID_VR", "1.60.19");
        assert_eq!(vr["client"]["clientName"], "ANDROID_VR");
        assert_eq!(vr["client"]["androidSdkVersion"], 32);
        let web = context("WEB", "2.20261214.00.00");
        assert_eq!(web["client"]["clientVersion"], "2.20261214.00.00");
        assert_eq!(web["thirdParty"]["embedUrl"], "https://www.youtube.com/");
    }

    #[test]
    fn tracks_follow_the_player_response() {
        let player = json!({"videoDetails": {"title": "Rick Astley - Never Gonna Give You Up", "author": "Rick Astley", "lengthSeconds": "213", "isLiveContent": "false", "thumbnail": {"thumbnails": [{"url": "https://i.ytimg.com/vi/x/default.jpg"}, {"url": "https://i.ytimg.com/vi/x/hq.jpg"}]}}, "streamingData": {"adaptiveFormats": [
            {"itag": 251, "mimeType": r#"audio/webm; codecs="opus""#, "bitrate": 142000, "url": "https://rr.googlevideo.com/a"},
            {"itag": 140, "mimeType": r#"audio/mp4; codecs="mp4a.40.2""#, "bitrate": 130000, "url": "https://rr.googlevideo.com/b"},
            {"itag": 137, "mimeType": r#"video/mp4; codecs="avc1""#, "url": "https://rr.googlevideo.com/v"}
        ], "formats": [{"itag": 18, "mimeType": r#"video/mp4; codecs="avc1.42E01E, mp4a.40.2""#, "url": "https://rr.googlevideo.com/m"}]}});
        let track = track_from_player("dQw4w9WgXcQ", &player);
        assert_eq!(track.duration_ms, 213_000);
        assert_eq!(track.artist, "Rick Astley");
        assert_eq!(
            track.artwork_url.as_deref(),
            Some("https://i.ytimg.com/vi/x/hq.jpg")
        );
        assert!(!track.live);
        let formats = audio_formats(&player["streamingData"]);
        assert_eq!(
            formats
                .iter()
                .map(|f| f["itag"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            vec![140, 251],
            "audio only, MP4 before WebM, no muxed video"
        );
        assert_eq!(extension_of(formats[0]), "m4a");
        assert_eq!(extension_of(formats[1]), "webm");
    }

    #[test]
    fn search_results_are_read_wherever_they_are() {
        let items = json!([
            {"videoRenderer": {"videoId": "dQw4w9WgXcQ", "title": {"runs": [{"text": "Rick Astley - Never Gonna Give You Up (Official Video)"}]}, "ownerText": {"runs": [{"text": "Rick Astley"}]}, "lengthText": {"simpleText": "3:33"}}},
            {"videoRenderer": {"videoId": "dQw4w9WgXcQ", "title": {"runs": [{"text": "the same video again"}]}, "lengthText": {"simpleText": "3:33"}}},
            {"videoRenderer": {"videoId": "zzzzzzzzzzz", "title": {"runs": [{"text": "a live stream"}]}, "isLiveContent": true}},
            {"channelRenderer": {"channelId": "x"}}
        ]);
        let section = json!({"itemSectionRenderer": {"contents": items}});
        let list = json!({"sectionListRenderer": {"contents": [section]}});
        let value =
            json!({"contents": {"twoColumnSearchResultsRenderer": {"primaryContents": list}}});
        let tracks = parse_search(&value);
        assert_eq!(
            tracks.len(),
            1,
            "one video, no repeat, no live stream without a length"
        );
        assert_eq!(
            tracks[0].title,
            "Rick Astley - Never Gonna Give You Up (Official Video)"
        );
        assert_eq!(tracks[0].duration_ms, 213_000);
        assert_eq!(tracks[0].artist, "Rick Astley");
    }

    #[test]
    fn playlist_pages_list_their_videos() {
        let shelf = json!({"playlistVideoListRenderer": {"contents": [
            {"playlistVideoRenderer": {"videoId": "aaaaaaaaaaa", "title": {"runs": [{"text": "First"}]}, "shortBylineText": {"runs": [{"text": "One"}]}, "lengthText": {"simpleText": "4:05"}}},
            {"playlistVideoRenderer": {"videoId": "bbbbbbbbbbb", "title": {"runs": [{"text": "[Private video]"}]}, "lengthText": {"simpleText": "N/A"}}}
        ]}});
        let section = json!({"sectionListRenderer": {"contents": [shelf], "continuations": [{"continuationCommand": {"token": "4qmF"}}]}});
        let tab = json!({"tabRenderer": {"content": section}});
        let value = json!({"contents": {"twoColumnBrowseResultsRenderer": {"tabs": [tab]}}});
        let tracks = parse_playlist_page(&value);
        assert_eq!(tracks.len(), 1, "a private video is not listed");
        assert_eq!(tracks[0].id, "aaaaaaaaaaa");
        assert_eq!(tracks[0].duration_ms, 245_000);
        assert_eq!(continuation_token(&value).as_deref(), Some("4qmF"));

        let columns = json!([
            {"musicResponsiveListItemRenderer": {"text": {"runs": [{"text": "Song"}]}}},
            {"musicResponsiveListItemRenderer": {"text": {"runs": [{"text": "Singer"}]}}},
            {"musicResponsiveListItemRenderer": {"text": {"runs": [{"text": "3:00"}]}}}
        ]);
        let item = json!({"musicResponsiveListItemRenderer": {"playlistItemData": {"videoId": "ccccccccccc"}, "flexColumns": columns}});
        let shelf = json!({"musicPlaylistShelfRenderer": {"contents": [item]}});
        let section = json!({"sectionListRenderer": {"contents": [shelf]}});
        let tab = json!({"tabRenderer": {"content": section}});
        let music = json!({"contents": {"twoColumnBrowseResultsRenderer": {"tabs": [tab]}}});
        let tracks = parse_playlist_page(&music);
        assert_eq!(tracks.len(), 1);
        assert_eq!(
            (
                tracks[0].id.as_str(),
                tracks[0].title.as_str(),
                tracks[0].artist.as_str(),
                tracks[0].duration_ms
            ),
            ("ccccccccccc", "Song", "Singer", 180_000)
        );
    }

    #[test]
    fn the_page_publishes_its_key_and_player_version() {
        let page = r#"ytcfg.set({"INNERTUBE_API_KEY":"AIzaExample","INNERTUBE_CLIENT_VERSION":"2.20261214.00.00","x":1});"#;
        assert_eq!(
            page_value(page, "INNERTUBE_API_KEY").as_deref(),
            Some("AIzaExample")
        );
        assert_eq!(
            page_value(page, "INNERTUBE_CLIENT_VERSION").as_deref(),
            Some("2.20261214.00.00")
        );
        assert_eq!(page_value(page, "MISSING"), None);
        assert_eq!(player_version(r#"scriptUrl='https:\/\/www.youtube.com\/s\/player\/6a2b8527\/www-widgetapi.vflset\/www-widgetapi.js';"#).as_deref(), Some("6a2b8527"));
        assert_eq!(
            player_version("/s/player/1a2b3c4d/player_ias.vflset/en_US/base.js").as_deref(),
            Some("1a2b3c4d")
        );
        assert_eq!(player_version("no version here"), None);
    }
}
