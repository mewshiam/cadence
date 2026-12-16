//! TeamSpeak chat commands (`!play`, `!skip`, `!queue`…) with permission checks.
//! [`parse`] turns a chat line into a [`ChatCommand`]; [`CommandHandler`] runs it for an
//! [`Actor`] and returns the lines to send back to the chat. Every command first checks the
//! permission it needs, so a listener without the `skip` permission gets a vote instead of a
//! skip, and an unknown user gets the default role's permissions.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cadence_cache::AudioCache;
use cadence_core::{
    format_duration, parse_position, Actor, CommandSettings, Error, Permission, RadioStation,
    RepeatMode, Result, Track,
};
use cadence_providers::ProviderRegistry;
use cadence_storage::Storage;
use chrono::Utc;
use rand::{seq::SliceRandom, Rng};
use tokio::sync::{Mutex, RwLock};

use crate::player::{AddOutcome, Player};

/// Search results are remembered per chat scope for this long.
const SEARCH_MEMORY: Duration = Duration::from_secs(10 * 60);
const SEARCH_RESULTS: usize = 8;
/// Queue entries and history lines listed in chat.
const LIST_LINES: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatCommand {
    Play(String),
    PlayNext(String),
    Pause,
    Resume,
    Stop,
    Skip,
    Previous,
    Seek(u64),
    /// `None` shows the volume; `Some(delta)` with a sign adds or subtracts, without one it sets.
    Volume(Option<VolumeChange>),
    NowPlaying,
    Queue,
    History,
    Clear,
    Remove(u64),
    Move(u64, u64),
    Shuffle,
    /// `None` shows the mode.
    Repeat(Option<RepeatMode>),
    Search(String),
    Pick(u64),
    Playlist(Vec<String>),
    Radio(Vec<String>),
    /// `!clip` lists the soundboard clips, `!clip <name>` plays one over the track.
    Clip(Vec<String>),
    Help(String),
    Stats,
    Ping,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeChange {
    Set(i16),
    By(i16),
}

/// Parse one chat line. Returns `None` when the line is not a command for this bot.
pub fn parse(prefix: &str, text: &str) -> Option<ChatCommand> {
    let text = text.trim();
    if prefix.is_empty() || !text.starts_with(prefix) {
        return None;
    }
    let rest = text[prefix.len()..].trim_start();
    let (name, argument) = match rest.find(char::is_whitespace) {
        Some(at) => (&rest[..at], rest[at..].trim_start()),
        None => (rest, ""),
    };
    let name = name.to_ascii_lowercase();
    let number = || argument.parse::<u64>().ok();
    Some(match name.as_str() {
        "play" | "p" => ChatCommand::Play(argument.to_string()),
        "playnext" | "pn" => ChatCommand::PlayNext(argument.to_string()),
        "pause" => ChatCommand::Pause,
        "resume" | "unpause" | "continue" => ChatCommand::Resume,
        "stop" => ChatCommand::Stop,
        "skip" | "next" | "s" => ChatCommand::Skip,
        "previous" | "prev" | "back" => ChatCommand::Previous,
        "seek" => ChatCommand::Seek(parse_position(argument)?),
        "volume" | "vol" | "v" => {
            if argument.is_empty() {
                ChatCommand::Volume(None)
            } else if let Some(delta) = argument
                .strip_prefix('+')
                .and_then(|value| value.trim().parse::<i16>().ok())
            {
                ChatCommand::Volume(Some(VolumeChange::By(delta)))
            } else if let Some(delta) = argument
                .strip_prefix('-')
                .and_then(|value| value.trim().parse::<i16>().ok())
            {
                ChatCommand::Volume(Some(VolumeChange::By(-delta)))
            } else {
                ChatCommand::Volume(Some(VolumeChange::Set(argument.parse::<i16>().ok()?)))
            }
        }
        "nowplaying" | "np" | "song" => ChatCommand::NowPlaying,
        "queue" | "q" | "list" | "upcoming" => ChatCommand::Queue,
        "history" | "recent" => ChatCommand::History,
        "clear" => ChatCommand::Clear,
        "remove" | "rm" | "del" => ChatCommand::Remove(number()?),
        "move" | "mv" => {
            let (from, to) = argument.split_once(char::is_whitespace)?;
            ChatCommand::Move(from.trim().parse().ok()?, to.trim().parse().ok()?)
        }
        "shuffle" | "random" => ChatCommand::Shuffle,
        "repeat" | "loop" => {
            if argument.is_empty() {
                ChatCommand::Repeat(None)
            } else {
                ChatCommand::Repeat(Some(RepeatMode::parse(argument)?))
            }
        }
        "search" | "find" | "yt" => ChatCommand::Search(argument.to_string()),
        "pick" | "select" => ChatCommand::Pick(number()?),
        "playlist" | "pl" => {
            ChatCommand::Playlist(argument.split_whitespace().map(str::to_string).collect())
        }
        "radio" => ChatCommand::Radio(argument.split_whitespace().map(str::to_string).collect()),
        "clip" | "sound" | "sfx" => {
            ChatCommand::Clip(argument.split_whitespace().map(str::to_string).collect())
        }
        "help" | "commands" | "?" => ChatCommand::Help(argument.to_ascii_lowercase()),
        "stats" | "info" => ChatCommand::Stats,
        "ping" => ChatCommand::Ping,
        "settings" | "config" => ChatCommand::Settings,
        _ => return None,
    })
}

/// The permission a command needs, used by `!help` to list only what the user may do.
fn permission_of(command: &ChatCommand) -> Permission {
    match command {
        ChatCommand::Play(_) | ChatCommand::Search(_) | ChatCommand::Pick(_) => {
            Permission::RequestMusic
        }
        ChatCommand::PlayNext(_) => Permission::PlayNext,
        ChatCommand::Pause
        | ChatCommand::Resume
        | ChatCommand::Stop
        | ChatCommand::Seek(_)
        | ChatCommand::Volume(_) => Permission::ControlPlayback,
        ChatCommand::Skip => Permission::VoteSkip,
        ChatCommand::Previous => Permission::PreviousTrack,
        ChatCommand::Shuffle | ChatCommand::Repeat(_) => Permission::ControlQueueMode,
        ChatCommand::Clear | ChatCommand::Remove(_) | ChatCommand::Move(_, _) => {
            Permission::ManageQueue
        }
        ChatCommand::Playlist(words) => match words.first().map(String::as_str) {
            Some("play") => Permission::LoadPlaylists,
            Some("save") | Some("delete") | Some("shuffle") => Permission::ManagePlaylists,
            _ => Permission::ViewQueue,
        },
        ChatCommand::Radio(words) => match words.first().map(String::as_str) {
            Some("play") => Permission::ControlRadio,
            Some("add") | Some("remove") => Permission::ManageRadio,
            _ => Permission::ViewQueue,
        },
        ChatCommand::Clip(words) => match words.first().map(String::as_str) {
            None | Some("list") => Permission::ViewQueue,
            Some(_) => Permission::UseSoundboard,
        },
        _ => Permission::ViewQueue,
    }
}

/// Stable key of a TeamSpeak user (the unique id), so queue limits and playlists follow the
/// person and not the nickname.
fn actor_key(actor: &Actor) -> String {
    actor
        .ts_unique_id
        .clone()
        .unwrap_or_else(|| actor.name.clone())
}

fn describe(track: &Track) -> String {
    if track.live {
        format!("{} (live)", track.display_title())
    } else if track.duration_ms > 0 {
        format!(
            "{} [{}]",
            track.display_title(),
            format_duration(track.duration_ms)
        )
    } else {
        track.display_title()
    }
}

fn ago(at: chrono::DateTime<Utc>) -> String {
    let seconds = (Utc::now() - at).num_seconds().max(0);
    uptime(Duration::from_secs(seconds as u64))
}

fn uptime(duration: Duration) -> String {
    let seconds = duration.as_secs();
    let (days, hours, minutes, secs) = (
        seconds / 86_400,
        seconds % 86_400 / 3_600,
        seconds % 3_600 / 60,
        seconds % 60,
    );
    match (days, hours, minutes) {
        (0, 0, 0) => format!("{secs}s"),
        (0, 0, _) => format!("{minutes}m {secs:02}s"),
        (0, _, _) => format!("{hours}h {minutes:02}m"),
        _ => format!("{days}d {hours:02}h"),
    }
}

/// Runs chat commands for TeamSpeak users.
pub struct CommandHandler {
    player: Player,
    storage: Arc<Storage>,
    registry: Arc<RwLock<ProviderRegistry>>,
    cache: Arc<AudioCache>,
    settings: std::sync::Mutex<CommandSettings>,
    /// Searches per chat scope (`channel:12`), with the time they were made.
    searches: Mutex<HashMap<String, (Vec<Track>, Instant)>>,
    /// Skip votes per running track: the client ids that voted.
    votes: Mutex<HashMap<String, HashSet<u16>>>,
    /// Where the soundboard clips are stored; `!clip` is unavailable without it.
    soundboard_dir: Option<std::path::PathBuf>,
    started_at: Instant,
}

impl CommandHandler {
    pub fn new(
        player: Player,
        storage: Arc<Storage>,
        registry: Arc<RwLock<ProviderRegistry>>,
        cache: Arc<AudioCache>,
        settings: CommandSettings,
    ) -> Self {
        Self {
            player,
            storage,
            registry,
            cache,
            settings: std::sync::Mutex::new(settings),
            searches: Mutex::new(HashMap::new()),
            votes: Mutex::new(HashMap::new()),
            soundboard_dir: None,
            started_at: Instant::now(),
        }
    }

    /// Serve the soundboard clips in `!clip` from this directory.
    pub fn with_soundboard(mut self, dir: impl Into<std::path::PathBuf>) -> Self {
        self.soundboard_dir = Some(dir.into());
        self
    }

    pub fn set_settings(&self, settings: CommandSettings) {
        *self
            .settings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = settings;
    }

    pub(crate) fn with_settings<T>(&self, read: impl FnOnce(&CommandSettings) -> T) -> T {
        read(
            &self
                .settings
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    /// Run a chat line. `scope` tells apart the chats (a channel, a private message) so
    /// `!pick` refers to the search made in the same chat.
    pub async fn handle(&self, actor: &Actor, text: &str, scope: &str) -> Vec<String> {
        let Some(command) = self.with_settings(|settings| parse(&settings.prefix, text)) else {
            return Vec::new();
        };
        match self.run(actor, &command, scope).await {
            Ok(lines) => lines,
            Err(error) => vec![describe_error(&error)],
        }
    }

    async fn run(&self, actor: &Actor, command: &ChatCommand, scope: &str) -> Result<Vec<String>> {
        actor.require(permission_of(command))?;
        Ok(match command {
            ChatCommand::Play(query) => self.play(actor, query, false).await?,
            ChatCommand::PlayNext(query) => self.play(actor, query, true).await?,
            ChatCommand::Pause => {
                self.player.pause().await;
                vec!["Playback paused.".into()]
            }
            ChatCommand::Resume => {
                self.player.resume().await;
                vec!["Playback resumed.".into()]
            }
            ChatCommand::Stop => {
                self.player.stop().await;
                vec!["Playback stopped. The queue is kept; `!resume` starts the next track.".into()]
            }
            ChatCommand::Skip => self.skip(actor).await?,
            ChatCommand::Previous => {
                self.player
                    .send(crate::player::PlayerCommand::Previous)
                    .await?;
                vec!["Playing the previous track.".into()]
            }
            ChatCommand::Seek(position) => {
                self.player.seek(*position).await?;
                vec![format!("Seeking to {}.", format_duration(*position))]
            }
            ChatCommand::Volume(change) => {
                let current = self.player.state().volume as i16;
                let Some(change) = change else {
                    return Ok(vec![format!("Volume: {current}%.")]);
                };
                let target = match *change {
                    VolumeChange::Set(value) => value,
                    VolumeChange::By(delta) => current + delta,
                }
                .clamp(0, 150) as u8;
                let applied = self.player.set_volume(target).await?;
                vec![format!("Volume is now {applied}%.")]
            }
            ChatCommand::NowPlaying => vec![self.now_playing_line()],
            ChatCommand::Queue => self.queue_lines(),
            ChatCommand::History => self.history_lines().await,
            ChatCommand::Clear => {
                self.player.queue_clear().await?;
                vec!["The queue is now empty.".into()]
            }
            ChatCommand::Remove(position) => {
                let removed = self.player.queue_remove(*position as i64).await?;
                vec![format!(
                    "Removed {} from the queue.",
                    removed.track.display_title()
                )]
            }
            ChatCommand::Move(from, to) => {
                self.player.queue_move(*from as i64, *to as i64).await?;
                vec![format!("Moved the track from position {from} to {to}.")]
            }
            ChatCommand::Shuffle => {
                let enabled = !self.player.state().shuffle;
                self.player.set_shuffle(enabled);
                vec![if enabled {
                    "Shuffle is on; the queue was shuffled.".into()
                } else {
                    "Shuffle is off.".into()
                }]
            }
            ChatCommand::Repeat(mode) => match mode {
                None => vec![format!("Repeat: {}.", self.player.state().repeat.as_str())],
                Some(mode) => {
                    self.player.set_repeat(*mode);
                    vec![format!("Repeat is now {}.", mode.as_str())]
                }
            },
            ChatCommand::Search(query) => self.search(query, scope).await?,
            ChatCommand::Pick(number) => self.pick(actor, *number, scope).await?,
            ChatCommand::Playlist(words) => self.playlist(actor, words).await?,
            ChatCommand::Radio(words) => self.radio(actor, words).await?,
            ChatCommand::Clip(words) => self.clip(actor, words).await?,
            ChatCommand::Help(topic) => vec![self.help(actor, topic)],
            ChatCommand::Stats => vec![self.stats_line().await],
            ChatCommand::Ping => vec![format!(
                "Pong! Uptime: {}.",
                uptime(self.started_at.elapsed())
            )],
            ChatCommand::Settings => self.settings_lines(),
        })
    }

    fn acknowledge(outcome: AddOutcome) -> String {
        match outcome {
            AddOutcome::Started => "Playing now.".to_string(),
            AddOutcome::Queued { position } => format!("Added to the queue as number {position}."),
        }
    }

    async fn play(&self, actor: &Actor, query: &str, next: bool) -> Result<Vec<String>> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(vec!["Usage: !play <link or search words>".into()]);
        }
        let tracks = self.registry.read().await.resolve(query, 1).await?;
        let Some(track) = tracks.into_iter().next() else {
            return Ok(vec!["Nothing found for that.".into()]);
        };
        let outcome = if next {
            self.player
                .queue_add_next(track, Some(actor_key(actor)), Some(actor.name.clone()))
                .await?
        } else {
            self.player
                .queue_add(track, Some(actor_key(actor)), Some(actor.name.clone()))
                .await?
        };
        Ok(vec![Self::acknowledge(outcome)])
    }

    /// `!skip`: skips with the `skip` permission, otherwise counts a vote.
    async fn skip(&self, actor: &Actor) -> Result<Vec<String>> {
        let state = self.player.state().clone();
        if state.track.is_none() || state.status == cadence_core::PlaybackStatus::Stopped {
            return Ok(vec!["Nothing is playing.".into()]);
        }
        if actor.can(Permission::SkipTrack) {
            self.player.skip().await;
            return Ok(vec!["Skipped.".into()]);
        }
        let Some(client_id) = actor.ts_client_id else {
            return Err(Error::PermissionDenied(
                "only TeamSpeak users can vote to skip".into(),
            ));
        };
        let key = format!(
            "{}:{}",
            state.track.as_ref().map(Track::key).unwrap_or_default(),
            state
                .started_at
                .map(|at| at.timestamp_millis())
                .unwrap_or(0)
        );
        let mut votes = self.votes.lock().await;
        votes.retain(|_, voters| !voters.is_empty());
        let entry = votes.entry(key).or_default();
        entry.insert(client_id);
        let needed = state.listeners.max(1) as usize / 2 + 1;
        let count = entry.len();
        drop(votes);
        if count >= needed {
            self.player.skip().await;
            return Ok(vec![format!(
                "The vote to skip passed ({count} of {needed} needed); skipping."
            )]);
        }
        Ok(vec![format!(
            "Your vote to skip was counted ({count} of {needed})."
        )])
    }

    fn now_playing_line(&self) -> String {
        let state = self.player.state().clone();
        let position = state.position();
        let Some(track) = state.track else {
            return "Nothing is playing.".to_string();
        };
        let progress = if track.live {
            String::new()
        } else if track.duration_ms == 0 {
            format!(" [{position}]")
        } else {
            format!(" [{position}/{}]", format_duration(track.duration_ms))
        };
        let status = match state.status {
            cadence_core::PlaybackStatus::Paused => " (paused)",
            cadence_core::PlaybackStatus::Buffering => " (buffering)",
            _ => "",
        };
        let requester = if self.show_requester() {
            state.requested_by_name.clone()
        } else {
            None
        };
        let requester = requester
            .map(|name| format!(" requested by {name}"))
            .unwrap_or_default();
        format!(
            "Now playing: {}{progress}{status}{requester}",
            describe(&track)
        )
    }

    fn queue_lines(&self) -> Vec<String> {
        let state = self.player.state().clone();
        let mut lines = Vec::new();
        if let Some(track) = &state.track {
            lines.push(format!("Playing: {}", describe(track)));
        }
        if state.queue.is_empty() {
            lines.push("The queue is empty.".into());
            return lines;
        }
        lines.push(format!("Upcoming ({}):", state.queue.len()));
        for (index, entry) in state.queue.iter().take(LIST_LINES).enumerate() {
            let requester = (!self.show_requester() || entry.requested_by_name.is_none())
                .then(String::new)
                .unwrap_or_else(|| {
                    format!(
                        " (requested by {})",
                        entry.requested_by_name.as_deref().unwrap_or("someone")
                    )
                });
            lines.push(format!(
                "{}. {}{requester}",
                index + 1,
                describe(&entry.track)
            ));
        }
        if state.queue.len() > LIST_LINES {
            lines.push(format!("… and {} more.", state.queue.len() - LIST_LINES));
        }
        lines
    }

    async fn history_lines(&self) -> Vec<String> {
        match self.storage.history(5).await {
            Ok(history) if !history.is_empty() => {
                let mut lines = vec!["Recently played:".into()];
                for entry in history {
                    lines.push(format!(
                        "• {} ({} ago)",
                        describe(&entry.track),
                        ago(entry.played_at)
                    ));
                }
                lines
            }
            _ => vec!["Nothing has been played yet.".into()],
        }
    }

    async fn search(&self, query: &str, scope: &str) -> Result<Vec<String>> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(vec!["Usage: !search <words>".into()]);
        }
        let tracks = self
            .registry
            .read()
            .await
            .search(query, SEARCH_RESULTS)
            .await?;
        if tracks.is_empty() {
            return Ok(vec!["Nothing found.".into()]);
        }
        self.searches
            .lock()
            .await
            .insert(scope.to_string(), (tracks.clone(), Instant::now()));
        let mut lines = vec!["Search results (!pick <number> queues one):".into()];
        for (index, track) in tracks.iter().enumerate() {
            lines.push(format!("{}. {}", index + 1, describe(track)));
        }
        Ok(lines)
    }

    async fn pick(&self, actor: &Actor, number: u64, scope: &str) -> Result<Vec<String>> {
        let track = {
            let mut searches = self.searches.lock().await;
            searches.retain(|_, (_, at)| at.elapsed() < SEARCH_MEMORY);
            searches
                .get(scope)
                .and_then(|(tracks, _)| tracks.get(number.checked_sub(1)? as usize))
                .cloned()
        };
        let Some(track) = track else {
            return Ok(vec!["That search result is gone. Run !search again.".into()]);
        };
        let outcome = self
            .player
            .queue_add(track, Some(actor_key(actor)), Some(actor.name.clone()))
            .await?;
        Ok(vec![Self::acknowledge(outcome)])
    }

    async fn playlist(&self, actor: &Actor, words: &[String]) -> Result<Vec<String>> {
        let (action, argument) = words
            .split_first()
            .map(|(first, rest)| (first.as_str(), rest.join(" ").trim().to_string()))
            .unwrap_or(("", String::new()));
        match action {
            "" | "list" | "ls" => {
                let playlists = self.storage.playlists(Some(&actor_key(actor))).await?;
                let shared = self.storage.playlists(None).await?;
                let mut lines = vec![format!("Playlists ({}):", playlists.len() + shared.len())];
                for playlist in shared.iter().chain(playlists.iter()) {
                    lines.push(format!(
                        "• {} ({} tracks){}",
                        playlist.name,
                        playlist.tracks.len(),
                        if playlist.owner.is_some() {
                            " (yours)"
                        } else {
                            ""
                        }
                    ));
                }
                if lines.len() == 1 {
                    lines.push("No playlists yet. Create one with !playlist save <name>.".into());
                }
                Ok(lines)
            }
            "play" => {
                let playlist = self.find_playlist(&argument, actor).await?;
                let count = playlist.tracks.len();
                for track in playlist.tracks {
                    self.player
                        .queue_add(track, Some(actor_key(actor)), Some(actor.name.clone()))
                        .await?;
                }
                Ok(vec![format!(
                    "Queued {count} tracks from {}.",
                    playlist.name
                )])
            }
            "save" => {
                let name = argument.trim();
                if name.is_empty() {
                    return Ok(vec!["Usage: !playlist save <name>".into()]);
                }
                let state = self.player.state().clone();
                let mut tracks: Vec<Track> = state
                    .queue
                    .iter()
                    .map(|entry| entry.track.clone())
                    .collect();
                if tracks.is_empty() {
                    if let Some(track) = state.track {
                        tracks.push(track);
                    }
                }
                if tracks.is_empty() {
                    return Ok(vec!["Nothing to save: the queue is empty.".into()]);
                }
                let owner = actor_key(actor);
                let id = self
                    .storage
                    .playlist_create(name, Some(&owner), &tracks)
                    .await?;
                Ok(vec![format!(
                    "Saved {} tracks as {} (number {id}).",
                    tracks.len(),
                    name
                )])
            }
            "delete" => {
                let playlist = self.find_playlist(&argument, actor).await?;
                self.storage.playlist_delete(playlist.id).await?;
                Ok(vec![format!("Deleted the playlist {}.", playlist.name)])
            }
            "shuffle" => {
                let playlist = self.find_playlist(&argument, actor).await?;
                let mut order = playlist.tracks.clone();
                order.shuffle(&mut rand::thread_rng());
                self.storage
                    .playlist_replace_tracks(playlist.id, &order)
                    .await?;
                Ok(vec![format!("Shuffled the playlist {}.", playlist.name)])
            }
            other => Ok(vec![format!(
                "Unknown playlist command `{other}`. Use list, play, save, delete or shuffle."
            )]),
        }
    }

    /// A playlist by number or by name; TeamSpeak users only find their own and the shared
    /// ones.
    async fn find_playlist(&self, query: &str, actor: &Actor) -> Result<cadence_core::Playlist> {
        let query = query.trim();
        if query.is_empty() {
            return Err(Error::InvalidInput("name a playlist".into()));
        }
        if let Ok(id) = query.parse::<i64>() {
            let playlist = self.storage.playlist(id).await?;
            if playlist
                .owner
                .as_deref()
                .is_none_or(|owner| owner == actor_key(actor))
                || actor.is_admin
            {
                return Ok(playlist);
            }
            return Err(Error::NotFound(
                "a playlist of yours with that number".into(),
            ));
        }
        let candidates = self.storage.playlists(Some(&actor_key(actor))).await?;
        let shared = self.storage.playlists(None).await?;
        candidates
            .iter()
            .chain(shared.iter())
            .find(|playlist| playlist.name.eq_ignore_ascii_case(query))
            .cloned()
            .ok_or_else(|| Error::NotFound(format!("a playlist named `{query}`")))
    }

    async fn radio(&self, _actor: &Actor, words: &[String]) -> Result<Vec<String>> {
        let (action, argument) = words
            .split_first()
            .map(|(first, rest)| (first.as_str(), rest.join(" ").trim().to_string()))
            .unwrap_or(("", String::new()));
        match action {
            "" | "list" | "ls" => {
                let stations = self.storage.radio_stations().await?;
                if stations.is_empty() {
                    return Ok(vec![
                        "No radio stations saved. Add one with !radio add <name> <url>.".into(),
                    ]);
                }
                let mut lines = vec![format!("Radio stations ({}):", stations.len())];
                for station in stations {
                    lines.push(format!(
                        "• {} [{}] {}",
                        station.name, station.id, station.genre
                    ));
                }
                Ok(lines)
            }
            "play" => {
                let stations = self.storage.radio_stations().await?;
                let query = argument.trim().to_string();
                let station = stations
                    .iter()
                    .find(|station| {
                        station.id == query || station.name.eq_ignore_ascii_case(&query)
                    })
                    .cloned()
                    .ok_or_else(|| Error::NotFound(format!("a radio station named `{query}`")))?;
                self.player.radio_start(station.id.clone()).await?;
                Ok(vec![format!("Playing radio: {}.", station.name)])
            }
            "stop" => {
                self.player.radio_stop().await;
                Ok(vec!["Radio stopped.".into()])
            }
            "add" => {
                let argument = argument.trim();
                let (name, url) = argument
                    .split_once(char::is_whitespace)
                    .ok_or_else(|| Error::InvalidInput("usage: !radio add <name> <url>".into()))?;
                let url = url.trim().to_string();
                if name.trim().is_empty()
                    || !(url.starts_with("http://") || url.starts_with("https://"))
                {
                    return Err(Error::InvalidInput("usage: !radio add <name> <url> — a station needs a name and an http(s) stream URL".into()));
                }
                let station = RadioStation {
                    id: new_station_id(name),
                    name: name.trim().to_string(),
                    url,
                    genre: String::new(),
                    notes: String::new(),
                    added_at: Some(Utc::now()),
                };
                self.storage.radio_save(&station).await?;
                Ok(vec![format!(
                    "Saved the radio station {} ({}).",
                    station.name, station.id
                )])
            }
            "remove" | "delete" => {
                let stations = self.storage.radio_stations().await?;
                let query = argument.trim();
                let station = stations
                    .iter()
                    .find(|station| station.id == query || station.name.eq_ignore_ascii_case(query))
                    .ok_or_else(|| Error::NotFound(format!("a radio station named `{query}`")))?;
                let name = station.name.clone();
                self.storage.radio_delete(&station.id).await?;
                Ok(vec![format!("Removed the radio station {name}.")])
            }
            other => Ok(vec![format!(
                "Unknown radio command `{other}`. Use list, play, stop, add or remove."
            )]),
        }
    }

    fn help(&self, actor: &Actor, topic: &str) -> String {
        let commands: [(&str, Permission, &str); 24] = [
            (
                "play <link or words>",
                Permission::RequestMusic,
                "play a track, or queue it when something already plays",
            ),
            (
                "search <words>",
                Permission::RequestMusic,
                "search YouTube and SoundCloud",
            ),
            (
                "pick <number>",
                Permission::RequestMusic,
                "queue a search result",
            ),
            ("queue", Permission::ViewQueue, "show the queue"),
            (
                "nowplaying",
                Permission::ViewQueue,
                "show the current track",
            ),
            ("history", Permission::ViewQueue, "recently played tracks"),
            ("pause", Permission::ControlPlayback, "pause"),
            ("resume", Permission::ControlPlayback, "resume"),
            (
                "stop",
                Permission::ControlPlayback,
                "stop the current track",
            ),
            ("skip", Permission::VoteSkip, "skip, or vote to skip"),
            (
                "previous",
                Permission::PreviousTrack,
                "play the previous track",
            ),
            (
                "seek <1:30>",
                Permission::ControlPlayback,
                "seek inside the track",
            ),
            (
                "volume [0-150 | +10 | -10]",
                Permission::ControlPlayback,
                "show or change the volume",
            ),
            (
                "playnext <link or words>",
                Permission::PlayNext,
                "queue a track to play next",
            ),
            ("clear", Permission::ManageQueue, "empty the queue"),
            (
                "remove <number>",
                Permission::ManageQueue,
                "remove a queue entry",
            ),
            (
                "move <from> <to>",
                Permission::ManageQueue,
                "move a queue entry",
            ),
            ("shuffle", Permission::ControlQueueMode, "toggle shuffle"),
            (
                "repeat [off|track|queue]",
                Permission::ControlQueueMode,
                "show or set the repeat mode",
            ),
            (
                "playlist [list|play|save|delete|shuffle]",
                Permission::ViewQueue,
                "playlists",
            ),
            (
                "radio [list|play|stop|add|remove]",
                Permission::ViewQueue,
                "radio stations",
            ),
            (
                "clip [list|<name>]",
                Permission::UseSoundboard,
                "play a soundboard clip over the music",
            ),
            ("stats", Permission::ViewQueue, "bot statistics"),
            ("ping", Permission::ViewQueue, "check that the bot answers"),
        ];
        let prefix = self.with_settings(|settings| settings.prefix.clone());
        match topic {
            "playlist" => format!("Playlists: {prefix}playlist list, {prefix}playlist play <name>, {prefix}playlist save <name>, {prefix}playlist delete <name>, {prefix}playlist shuffle <name>."),
            "radio" => format!("Radio: {prefix}radio list, {prefix}radio play <name>, {prefix}radio stop, {prefix}radio add <name> <url>, {prefix}radio remove <name>."),
            "clip" => format!("Soundboard: {prefix}clip lists the clips, {prefix}clip <name> plays one."),
            _ => {
                let mut lines = Vec::new();
                for (command, permission, text) in commands {
                    if actor.can(permission) {
                        lines.push(format!("{prefix}{command} — {text}"));
                    }
                }
                if lines.is_empty() {
                    return "You have no chat commands. Ask a moderator for a role.".to_string();
                }
                lines.join("\n")
            }
        }
    }

    /// `!clip` lists the saved soundboard clips, `!clip <name>` plays one over the music.
    async fn clip(&self, _actor: &Actor, words: &[String]) -> Result<Vec<String>> {
        match words.first().map(String::as_str) {
            None | Some("list") => {
                let clips = self.storage.sound_clips().await?;
                if clips.is_empty() {
                    return Ok(vec![
                        "No soundboard clips saved. Add one in the dashboard.".into()
                    ]);
                }
                let names: Vec<String> = clips
                    .iter()
                    .map(|clip| {
                        if clip.category.is_empty() {
                            clip.name.clone()
                        } else {
                            format!("{} ({})", clip.name, clip.category)
                        }
                    })
                    .collect();
                Ok(vec![format!("Soundboard: {}.", names.join(", "))])
            }
            Some(name) => {
                let Some(dir) = self.soundboard_dir.as_deref() else {
                    return Err(Error::PermissionDenied(
                        "the soundboard is not available here".into(),
                    ));
                };
                let clip = self
                    .storage
                    .sound_clips()
                    .await?
                    .into_iter()
                    .find(|clip| clip.name.eq_ignore_ascii_case(name) || clip.id == name)
                    .ok_or_else(|| Error::NotFound(format!("no soundboard clip named {name}")))?;
                self.player
                    .play_clip(dir.join(&clip.file_name), &clip.name, clip.volume, true)
                    .await?;
                Ok(vec![format!("Playing {}.", clip.name)])
            }
        }
    }

    async fn stats_line(&self) -> String {
        let state = self.player.state().clone();
        let played = self
            .storage
            .history(1000)
            .await
            .map(|history| history.len())
            .unwrap_or(0);
        let stations = self
            .storage
            .radio_stations()
            .await
            .map(|stations| stations.len())
            .unwrap_or(0);
        let cache = match self.cache.stats() {
            Ok(stats) if stats.enabled => {
                format!("{} entries, {} MiB", stats.entries, stats.bytes / 1_048_576)
            }
            _ => "disabled".to_string(),
        };
        format!(
            "Uptime {}. Tracks in the history: {played}. Queue: {} tracks. Radio stations: {stations}. Cache: {cache}.",
            uptime(self.started_at.elapsed()),
            state.queue.len()
        )
    }

    fn settings_lines(&self) -> Vec<String> {
        let state = self.player.state().clone();
        vec![
            format!(
                "Volume: {}. Repeat: {}. Shuffle: {}.",
                state.volume,
                state.repeat.as_str(),
                if state.shuffle { "on" } else { "off" }
            ),
            "Settings are changed on the web dashboard.".to_string(),
        ]
    }

    /// Whether chat replies name the user who requested a track.
    pub fn show_requester(&self) -> bool {
        self.with_settings(|settings| settings.show_requester)
    }
}

fn describe_error(error: &Error) -> String {
    match error {
        Error::PermissionDenied(message) => format!("You cannot do that: {message}."),
        other => other.to_string(),
    }
}

/// Id of a new radio station: a readable slug and a random suffix.
fn new_station_id(name: &str) -> String {
    let slug: String = name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-').to_string();
    let slug = if slug.is_empty() {
        "station".to_string()
    } else {
        slug.chars().take(24).collect()
    };
    format!("{slug}-{:04x}", rand::thread_rng().gen::<u16>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_parse_with_their_arguments() {
        let parse = |text| super::parse("!", text);
        assert_eq!(
            parse("!play https://example.com/a.mp3"),
            Some(ChatCommand::Play("https://example.com/a.mp3".into()))
        );
        assert_eq!(
            parse("  !PLAY   never gonna give you up "),
            Some(ChatCommand::Play("never gonna give you up".into()))
        );
        assert_eq!(parse("!skip"), Some(ChatCommand::Skip));
        assert_eq!(parse("!seek 1:30"), Some(ChatCommand::Seek(90_000)));
        assert_eq!(
            parse("!seek soon"),
            None,
            "an invalid position is not a command"
        );
        assert_eq!(parse("!volume"), Some(ChatCommand::Volume(None)));
        assert_eq!(
            parse("!vol +10"),
            Some(ChatCommand::Volume(Some(VolumeChange::By(10))))
        );
        assert_eq!(
            parse("!volume -5"),
            Some(ChatCommand::Volume(Some(VolumeChange::By(-5))))
        );
        assert_eq!(
            parse("!v 80"),
            Some(ChatCommand::Volume(Some(VolumeChange::Set(80))))
        );
        assert_eq!(parse("!move 3 1"), Some(ChatCommand::Move(3, 1)));
        assert_eq!(
            parse("!repeat queue"),
            Some(ChatCommand::Repeat(Some(RepeatMode::Queue)))
        );
        assert_eq!(parse("!repeat"), Some(ChatCommand::Repeat(None)));
        assert_eq!(
            parse("!playlist save Road trip"),
            Some(ChatCommand::Playlist(vec![
                "save".into(),
                "Road".into(),
                "trip".into()
            ]))
        );
        assert_eq!(
            parse("!radio add Jazz http://stream.example.com/jazz"),
            Some(ChatCommand::Radio(vec![
                "add".into(),
                "Jazz".into(),
                "http://stream.example.com/jazz".into()
            ]))
        );
        assert_eq!(
            parse("!radio add Jazz"),
            Some(ChatCommand::Radio(vec!["add".into(), "Jazz".into()]))
        );
        assert_eq!(parse("hello"), None);
        assert_eq!(parse("!unknown"), None);
        assert_eq!(
            super::parse("/", "!play x"),
            None,
            "another prefix ignores the line"
        );
    }

    #[test]
    fn uptime_and_station_ids_read_well() {
        assert_eq!(uptime(Duration::from_secs(5)), "5s");
        assert_eq!(uptime(Duration::from_secs(65)), "1m 05s");
        assert_eq!(uptime(Duration::from_secs(3_725)), "1h 02m");
        assert_eq!(uptime(Duration::from_secs(90_061)), "1d 01h");
        let id = new_station_id("Jazz FM!");
        assert!(id.starts_with("jazz-fm-"), "{id}");
        assert_ne!(new_station_id("Jazz FM!"), id);
        assert!(new_station_id("!!!").starts_with("station-"));
    }
}
