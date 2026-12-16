//! Wires the TeamSpeak engine, the player and the chat commands into one running bot.
//!
//! The bot task forwards chat lines to the [`CommandHandler`], announces tracks in the
//! channel, keeps the listener count of the player up to date and applies the channel
//! automation (pause when the channel is empty, resume when listeners return, pause while
//! the connection is lost).

use std::sync::Arc;
use std::time::{Duration, Instant};

use cadence_core::{Actor, PlaybackStatus, TsConnectionState};
use cadence_storage::Storage;
use cadence_ts3::engine::MessageKind;
use tokio::sync::watch;

use crate::commands::CommandHandler;
use crate::greetings;
use crate::player::{EndReason, Player, PlayerEvent, Source};

/// Chat and channel automation switches, taken from the settings.
#[derive(Debug, Clone, PartialEq)]
pub struct BotSettings {
    /// Say "Now playing: …" in the channel when a track starts.
    pub announce_track: bool,
    /// Show the current track in the bot's TeamSpeak description.
    pub set_description: bool,
    /// Pause when nobody else is in the bot's channel.
    pub pause_when_channel_empty: bool,
    /// Seconds the channel must stay empty before pausing.
    pub empty_channel_grace_seconds: u64,
    /// Resume when somebody enters the channel again (only after an automatic pause).
    pub resume_when_listeners_return: bool,
    /// Keep playing with an empty channel (24/7 mode).
    pub always_on: bool,
    /// Welcome clients who enter the server with a private message.
    pub greetings_enabled: bool,
    /// The message; `{name}` is the client's nickname, `random` picks a preset.
    pub greeting_template: String,
}

/// Clients who are listed while the connection is being set up are not greeted: the bot
/// would welcome everybody who is already there.
const JOIN_SETTLE: Duration = Duration::from_secs(3);

/// Everything the bot task drives.
pub struct MusicBot {
    engine: cadence_ts3::TsEngine,
    player: Player,
    storage: Arc<Storage>,
    commands: Arc<CommandHandler>,
    settings: BotSettings,
    /// Settings changes while the bot runs.
    settings_rx: watch::Receiver<BotSettings>,
    /// When the current connection was established.
    connected_at: Option<Instant>,
    /// Paused by the automation; resumed when listeners return.
    paused_by_automation: bool,
    /// Paused because the connection was lost; resumed when it is back.
    paused_by_disconnect: bool,
    empty_since: Option<Instant>,
}

impl MusicBot {
    pub fn new(
        engine: cadence_ts3::TsEngine,
        player: Player,
        storage: Arc<Storage>,
        commands: Arc<CommandHandler>,
        mut settings: watch::Receiver<BotSettings>,
    ) -> Self {
        let current = settings.borrow_and_update().clone();
        Self {
            engine,
            player,
            storage,
            commands,
            settings: current,
            settings_rx: settings,
            connected_at: None,
            paused_by_automation: false,
            paused_by_disconnect: false,
            empty_since: None,
        }
    }

    /// Run until `shutdown` resolves to true. The engine and the player tasks keep running.
    pub async fn run(mut self, mut shutdown: watch::Receiver<bool>) {
        let mut events = self.engine.subscribe();
        let mut player_events = self.player.subscribe();
        let mut tick = tokio::time::interval(Duration::from_millis(1_000));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    Ok(event) => self.on_engine_event(event).await,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(count)) => {
                        tracing::warn!(target: "cadence::bot", "skipped {count} TeamSpeak events");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                },
                event = player_events.recv() => match event {
                    Ok(event) => self.on_player_event(event).await,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(count)) => {
                        tracing::warn!(target: "cadence::bot", "skipped {count} player events");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {}
                },
                _ = tick.tick() => self.on_tick().await,
                changed = self.settings_rx.changed() => {
                    if changed.is_ok() {
                        self.settings = self.settings_rx.borrow_and_update().clone();
                    }
                }
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
            }
        }
    }

    async fn on_engine_event(&mut self, event: cadence_ts3::BotEvent) {
        use cadence_ts3::BotEvent;
        match event {
            BotEvent::Chat {
                target,
                invoker_id,
                invoker_name,
                invoker_uid,
                text,
            } => {
                let status = self.engine.status();
                let own_uid = status.unique_id.clone();
                let server_groups = status
                    .clients
                    .iter()
                    .find(|client| client.id == invoker_id)
                    .map(|client| client.server_groups.clone())
                    .unwrap_or_default();
                drop(status);
                if invoker_uid.as_deref() == Some(own_uid.as_str()) {
                    return;
                }
                let unique_id = invoker_uid.unwrap_or_default();
                let roles = self.storage.list_roles().await.unwrap_or_default();
                let actor =
                    Actor::teamspeak(&invoker_name, &unique_id, invoker_id, server_groups, &roles);
                let scope = match target {
                    MessageKind::Client(id) => format!("client:{id}"),
                    MessageKind::Channel => "channel".to_string(),
                    MessageKind::Server => "server".to_string(),
                };
                let reply_target =
                    reply_target(target, invoker_id, self.commands.reply_in_channel());
                let lines = self.commands.handle(&actor, &text, &scope).await;
                for line in lines {
                    let _ = self
                        .engine
                        .send(cadence_ts3::EngineCommand::SendMessage {
                            target: reply_target,
                            text: line,
                        })
                        .await;
                }
            }
            BotEvent::Connected { server, channel } => {
                self.connected_at = Some(Instant::now());
                let _ = self
                    .storage
                    .activity_add("teamspeak", &format!("Connected to {server} in {channel}"))
                    .await;
                if self.paused_by_disconnect {
                    self.paused_by_disconnect = false;
                    if !self.paused_by_automation {
                        self.player.resume().await;
                    }
                }
            }
            BotEvent::Disconnected { reason } => {
                self.connected_at = None;
                let _ = self
                    .storage
                    .activity_add("teamspeak", &format!("Disconnected: {reason}"))
                    .await;
                if self.player.state().status == PlaybackStatus::Playing {
                    self.paused_by_disconnect = true;
                    self.player.pause().await;
                }
            }
            BotEvent::Error(error) => {
                tracing::warn!(target: "cadence::bot", "TeamSpeak: {error}");
            }
            BotEvent::ClientJoined(info) => self.greet(info).await,
            BotEvent::CanSendAudio(_)
            | BotEvent::ClientLeft { .. }
            | BotEvent::ClientMoved { .. }
            | BotEvent::BotMoved { .. } => {}
        }
    }

    /// Send the greeting to a client who joined, unless it is the bot itself, a server
    /// query, or one of the clients listed while the connection was set up.
    async fn greet(&mut self, info: cadence_ts3::ClientInfo) {
        if !self.settings.greetings_enabled || info.is_query {
            return;
        }
        if !self
            .connected_at
            .is_some_and(|since| since.elapsed() >= JOIN_SETTLE)
        {
            return;
        }
        let status = self.engine.status();
        let own_id = status.client_id;
        let own_uid = status.unique_id.clone();
        drop(status);
        if own_id == Some(info.id) || info.unique_id.as_deref() == Some(own_uid.as_str()) {
            return;
        }
        let Some(text) = greetings::render(&self.settings.greeting_template, &info.name) else {
            return;
        };
        let _ = self
            .engine
            .send(cadence_ts3::EngineCommand::SendMessage {
                target: MessageKind::Client(info.id),
                text,
            })
            .await;
        tracing::debug!(target: "cadence::bot", "greeted {}", info.name);
    }

    async fn on_player_event(&mut self, event: PlayerEvent) {
        match event {
            PlayerEvent::TrackStarted {
                track,
                source,
                requested_by_name,
                ..
            } => {
                let _ = self
                    .storage
                    .activity_add("player", &format!("Playing {}", track.display_title()))
                    .await;
                if self.settings.set_description {
                    let _ = self
                        .engine
                        .send(cadence_ts3::EngineCommand::SetDescription {
                            description: format!("♪ {}", track.display_title()),
                        })
                        .await;
                }
                if !self.settings.announce_track {
                    return;
                }
                if source == Source::Radio {
                    self.engine
                        .say(format!("Radio: {}", track.display_title()))
                        .await;
                } else {
                    let requester = requested_by_name
                        .filter(|_| self.commands.show_requester())
                        .map(|name| format!(" (requested by {name})"))
                        .unwrap_or_default();
                    self.engine
                        .say(format!("Now playing: {}{requester}", track.display_title()))
                        .await;
                }
            }
            PlayerEvent::TrackFinished {
                reason: EndReason::Stopped,
                ..
            } => {
                if self.settings.set_description {
                    let _ = self
                        .engine
                        .send(cadence_ts3::EngineCommand::SetDescription {
                            description: String::new(),
                        })
                        .await;
                }
            }
            PlayerEvent::RadioStarted(station) => {
                let _ = self
                    .storage
                    .activity_add("radio", &format!("Radio {}", station.name))
                    .await;
            }
            PlayerEvent::Error(message) => {
                let _ = self.storage.activity_add("error", &message).await;
            }
            PlayerEvent::RadioStopped
            | PlayerEvent::QueueChanged
            | PlayerEvent::TrackFinished { .. }
            | PlayerEvent::ClipStarted { .. }
            | PlayerEvent::ClipFinished { .. } => {}
        }
    }

    /// Listener count and the empty-channel automation, once a second.
    async fn on_tick(&mut self) {
        let status = self.engine.status();
        let listeners = status.listeners;
        let connected = status.state == TsConnectionState::Connected;
        drop(status);
        self.player.set_listeners(listeners);
        let playing = self.player.state().status == PlaybackStatus::Playing;
        let empty = connected && listeners == 0;
        let may_pause = self.settings.pause_when_channel_empty && !self.settings.always_on;
        if empty && playing && may_pause {
            let since = *self.empty_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= Duration::from_secs(self.settings.empty_channel_grace_seconds) {
                self.empty_since = None;
                self.paused_by_automation = true;
                self.player.pause().await;
                tracing::info!(target: "cadence::bot", "paused: the channel is empty");
            }
        } else if !empty {
            self.empty_since = None;
            if listeners > 0
                && self.paused_by_automation
                && self.settings.resume_when_listeners_return
            {
                self.paused_by_automation = false;
                self.player.resume().await;
                tracing::info!(target: "cadence::bot", "resumed: listeners are back");
            }
        }
    }
}

/// Where a reply goes: private messages are answered privately; channel messages in the
/// channel unless the settings say otherwise (then privately, to the sender).
fn reply_target(target: MessageKind, invoker_id: u16, reply_in_channel: bool) -> MessageKind {
    match target {
        MessageKind::Client(id) => MessageKind::Client(id),
        _ if reply_in_channel => MessageKind::Channel,
        _ => MessageKind::Client(invoker_id),
    }
}

impl CommandHandler {
    pub fn reply_in_channel(&self) -> bool {
        self.with_settings(|settings| settings.reply_in_channel)
    }
}
