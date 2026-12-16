//! The connection engine.
//!
//! `TsEngine` owns the TeamSpeak connection in one task. Other parts of the application talk
//! to it through a command channel and observe it through a broadcast stream of
//! [`BotEvent`]s and a [`TsStatus`] watch channel.
//!
//! The engine connects directly to the voice port; it never receives the media proxy
//! settings. It reconnects by itself after a timeout or a server restart, and after a kick
//! when the settings ask for it.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    time::Duration,
};

use cadence_core::{TsConnectionState, TsSettings};
use chrono::Utc;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, watch};
use tsclientlib::{
    events::{Event, PropertyId, PropertyValue},
    AudioEvent, ChannelId, ClientId, Connection, DisconnectOptions, Identity, Invoker,
    MessageTarget, OutCommandExt, Reason, StreamItem, Version,
};
use tsproto_packets::packets::{Direction, Flags, OutCommand, PacketType};
use tsproto_types::crypto::encode_password;

use crate::{
    audio::VoiceSender,
    backoff::Backoff,
    identity::uid_of,
    model::{channel_path, find_channel, ChannelInfo, ClientInfo, TsStatus},
};

/// Where a chat message goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageKind {
    Channel,
    Server,
    Client(u16),
}

impl MessageKind {
    fn target(self) -> MessageTarget {
        match self {
            MessageKind::Channel => MessageTarget::Channel,
            MessageKind::Server => MessageTarget::Server,
            MessageKind::Client(id) => MessageTarget::Client(ClientId(id)),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            MessageKind::Channel => "channel",
            MessageKind::Server => "server",
            MessageKind::Client(_) => "client",
        }
    }
}

/// Something that happened on the TeamSpeak connection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BotEvent {
    Connected {
        server: String,
        channel: String,
    },
    /// The connection ended; the engine may reconnect on its own afterwards.
    Disconnected {
        reason: String,
    },
    Chat {
        target: MessageKind,
        invoker_id: u16,
        invoker_name: String,
        invoker_uid: Option<String>,
        text: String,
    },
    ClientJoined(ClientInfo),
    ClientLeft {
        id: u16,
        name: String,
        unique_id: Option<String>,
        reason: String,
    },
    ClientMoved {
        id: u16,
        name: String,
        channel: String,
    },
    /// The bot was moved (by itself or by someone with the permission).
    BotMoved {
        channel: String,
    },
    /// Whether the server currently forwards the bot's voice packets.
    CanSendAudio(bool),
    /// An operation failed; shown in the logs and the dashboard.
    Error(String),
}

/// An instruction for the engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum EngineCommand {
    SendMessage {
        target: MessageKind,
        text: String,
    },
    /// Join a channel given by id or path.
    MoveToChannel {
        channel: String,
    },
    SetNickname {
        nickname: String,
    },
    SetDescription {
        description: String,
    },
    /// One encoded Opus frame (20 ms).
    SendVoice(Vec<u8>),
    /// End of the transmission.
    EndVoice,
    /// Disconnect and stay disconnected until `Connect`.
    Disconnect,
    Connect,
    /// Apply new settings (disconnects first when connected).
    Reconfigure(Box<TsSettings>),
}

#[derive(Debug, Clone)]
pub struct TsEngine {
    commands: mpsc::Sender<EngineCommand>,
    events: broadcast::Sender<BotEvent>,
    status: watch::Sender<TsStatus>,
}

impl TsEngine {
    /// Starts the engine task. The identity is stored again under `identity_path` when the
    /// server asks for a higher hash cash level.
    pub fn spawn(
        settings: TsSettings,
        identity: Identity,
        identity_path: Option<PathBuf>,
    ) -> (Self, tokio::task::JoinHandle<()>) {
        let (commands, command_rx) = mpsc::channel(1024);
        let (events, _) = broadcast::channel(1024);
        let initial = TsStatus {
            state: initial_state(&settings),
            nickname: settings.nickname.clone(),
            unique_id: uid_of(&identity),
            ..TsStatus::default()
        };
        let (status, _) = watch::channel(initial);
        let engine = Self {
            commands,
            events: events.clone(),
            status: status.clone(),
        };
        let task = tokio::spawn(run(
            settings,
            identity,
            identity_path,
            command_rx,
            events,
            status,
        ));
        (engine, task)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<BotEvent> {
        self.events.subscribe()
    }

    pub fn status(&self) -> watch::Ref<'_, TsStatus> {
        self.status.borrow()
    }

    pub fn watch(&self) -> watch::Receiver<TsStatus> {
        self.status.subscribe()
    }

    /// Queues a command, waiting when the queue is full.
    pub async fn send(&self, command: EngineCommand) -> Result<(), EngineCommand> {
        self.commands.send(command).await.map_err(|e| e.0)
    }

    /// Queues a command without waiting; `Err` when the queue is full or the engine stopped.
    pub fn try_send(&self, command: EngineCommand) -> Result<(), EngineCommand> {
        self.commands.try_send(command).map_err(|e| match e {
            mpsc::error::TrySendError::Full(command)
            | mpsc::error::TrySendError::Closed(command) => command,
        })
    }

    /// Sends a chat message to the bot's channel.
    pub async fn say(&self, text: impl Into<String>) {
        let _ = self
            .send(EngineCommand::SendMessage {
                target: MessageKind::Channel,
                text: text.into(),
            })
            .await;
    }
}

fn initial_state(settings: &TsSettings) -> TsConnectionState {
    if settings.enabled && settings.is_configured() {
        TsConnectionState::Connecting
    } else {
        TsConnectionState::Disabled
    }
}

enum Outcome {
    /// Try again after the back-off delay.
    Retry(String),
    /// Stay disconnected until asked to connect.
    Stop(String),
    Reconfigure(TsSettings),
    Shutdown,
}

struct Context {
    settings: TsSettings,
    identity: Identity,
    identity_path: Option<PathBuf>,
    status: TsStatus,
    reconnects: u32,
}

async fn run(
    settings: TsSettings,
    identity: Identity,
    identity_path: Option<PathBuf>,
    mut commands: mpsc::Receiver<EngineCommand>,
    events: broadcast::Sender<BotEvent>,
    status: watch::Sender<TsStatus>,
) {
    let mut context = Context {
        settings: settings.clone(),
        identity,
        identity_path,
        status: TsStatus {
            state: initial_state(&settings),
            nickname: settings.nickname.clone(),
            ..TsStatus::default()
        },
        reconnects: 0,
    };
    context.status.unique_id = uid_of(&context.identity);
    let mut backoff = Backoff::new(
        Duration::from_secs(settings.reconnect_min_seconds),
        Duration::from_secs(settings.reconnect_max_seconds),
    );
    publish(&status, &context.status);

    loop {
        if !context.settings.enabled || !context.settings.is_configured() {
            context.status.state = if context.settings.enabled && context.settings.is_configured() {
                TsConnectionState::Disconnected
            } else {
                TsConnectionState::Disabled
            };
            context.status.connected_since = None;
            publish(&status, &context.status);
            match commands.recv().await {
                Some(EngineCommand::Connect) => {
                    backoff.reset();
                }
                Some(EngineCommand::Reconfigure(settings)) => {
                    apply_settings(&mut context, *settings);
                    backoff.reset();
                }
                Some(_) => {}
                None => break,
            }
            continue;
        }

        context.status.state = TsConnectionState::Connecting;
        publish(&status, &context.status);
        match connect(&context.settings, context.identity.clone()).await {
            Ok(connection) => {
                backoff.reset();
                let outcome =
                    connected(connection, &mut context, &mut commands, &events, &status).await;
                match outcome {
                    Outcome::Retry(reason) => {
                        context.reconnects += 1;
                        context.status.reconnects = context.reconnects;
                        context.status.last_event = Some(reason);
                        if !wait_before_retry(&mut backoff, &mut context, &mut commands, &status)
                            .await
                        {
                            break;
                        }
                    }
                    Outcome::Stop(reason) => {
                        context.status.last_event = Some(reason);
                        context.settings.enabled = false;
                    }
                    Outcome::Reconfigure(settings) => {
                        apply_settings(&mut context, settings);
                        backoff.reset();
                        // The server drops the old session when it acknowledges the
                        // disconnect; without the acknowledgement give it a moment anyway.
                        tokio::time::sleep(Duration::from_millis(300)).await;
                    }
                    Outcome::Shutdown => break,
                }
            }
            Err(error) => {
                tracing::warn!(%error, "TeamSpeak connection failed");
                context.status.last_error = Some(error.clone());
                context.status.last_event = Some(error.clone());
                let _ = events.send(BotEvent::Error(error));
                // A session the server has not dropped yet needs time to expire; retrying at
                // the normal pace would only collect failures (and an anti-flood ban).
                if context
                    .status
                    .last_event
                    .as_deref()
                    .is_some_and(|e| e.contains("ClientTooManyClonesConnected"))
                {
                    tokio::time::sleep(CLONE_GRACE).await;
                }
                if !wait_before_retry(&mut backoff, &mut context, &mut commands, &status).await {
                    break;
                }
            }
        }
    }
    context.status.state = TsConnectionState::Disconnected;
    publish(&status, &context.status);
}

fn apply_settings(context: &mut Context, settings: TsSettings) {
    context.settings = settings;
    context.status.nickname = context.settings.nickname.clone();
}

fn publish(status: &watch::Sender<TsStatus>, value: &TsStatus) {
    status.send_if_modified(|current| {
        if current == value {
            false
        } else {
            *current = value.clone();
            true
        }
    });
}

/// Waits for the next attempt while still following `Reconfigure` and `Disconnect` commands.
/// Returns `false` when the engine should stop.
async fn wait_before_retry(
    backoff: &mut Backoff,
    context: &mut Context,
    commands: &mut mpsc::Receiver<EngineCommand>,
    status: &watch::Sender<TsStatus>,
) -> bool {
    let delay = backoff.next_delay();
    context.status.state = TsConnectionState::Disconnected;
    publish(status, &context.status);
    let sleep = tokio::time::sleep(delay);
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            _ = &mut sleep => return true,
            command = commands.recv() => match command {
                Some(EngineCommand::Reconfigure(settings)) => {
                    apply_settings(context, *settings);
                    backoff.reset();
                    return context.settings.enabled && context.settings.is_configured();
                }
                Some(EngineCommand::Disconnect) => {
                    context.settings.enabled = false;
                    return false;
                }
                Some(EngineCommand::Connect) => { backoff.reset(); return true; }
                Some(_) => {}
                None => return false,
            },
        }
    }
}

/// Builds the connection options and waits for the server's first answer.
async fn connect(settings: &TsSettings, identity: Identity) -> Result<Connection, String> {
    let mut options = Connection::build(settings.address())
        .identity(identity)
        .name(settings.nickname.clone())
        .version(Version::Linux_3_6_0__5);
    if !settings.password.is_empty() {
        options = options.password(settings.password.clone());
    }
    let channel = settings.default_channel.trim();
    if !channel.is_empty() {
        options = match channel.parse::<u64>() {
            Ok(id) => options.channel_id(ChannelId(id)),
            Err(_) => options.channel(channel.to_string()),
        };
    }
    if !settings.channel_password.is_empty() {
        options = options.channel_password(settings.channel_password.clone());
    }
    let mut connection = options.connect().map_err(|e| e.to_string())?;
    let handshake = async {
        while let Some(item) = connection.events().next().await {
            match item {
                Ok(StreamItem::BookEvents(events)) => {
                    if events.iter().any(|event| {
                        matches!(
                            event,
                            Event::PropertyAdded {
                                id: PropertyId::Server,
                                ..
                            }
                        )
                    }) {
                        return Ok(());
                    }
                }
                Ok(_) => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        Err("the server closed the connection during the handshake".to_string())
    };
    match tokio::time::timeout(
        Duration::from_secs(settings.connect_timeout_seconds.max(1) as u64),
        handshake,
    )
    .await
    {
        Ok(Ok(())) => Ok(connection),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(format!(
            "no answer from {} within {} seconds",
            settings.address(),
            settings.connect_timeout_seconds
        )),
    }
}

/// Drives an established connection until it ends or the settings change.
async fn connected(
    mut connection: Connection,
    context: &mut Context,
    commands: &mut mpsc::Receiver<EngineCommand>,
    events: &broadcast::Sender<BotEvent>,
    status: &watch::Sender<TsStatus>,
) -> Outcome {
    let mut voice = VoiceSender::new();
    let mut pending = VecDeque::new();
    context.status.state = TsConnectionState::Connected;
    context.status.connected_since = Some(Utc::now());
    context.status.last_error = None;
    refresh(&connection, context);
    publish(status, &context.status);
    let _ = events.send(BotEvent::Connected {
        server: context.status.server_name.clone(),
        channel: context.status.channel_path.clone(),
    });

    loop {
        enum Step {
            Event(Option<Result<StreamItem, tsclientlib::Error>>),
            Command(Option<EngineCommand>),
        }
        let step = {
            let mut stream = connection.events();
            tokio::select! {
                item = stream.next() => Step::Event(item),
                command = commands.recv() => Step::Command(command),
            }
        };
        let mut outcome = None;
        match step {
            Step::Command(None) => return Outcome::Shutdown,
            Step::Command(Some(command)) => pending.push_back(command),
            Step::Event(None) => {
                tracing::info!(target: "cadence::ts3", "the event stream ended after {:?} of being connected", Utc::now().signed_duration_since(context.status.connected_since.unwrap_or_else(Utc::now)));
                let _ = events.send(BotEvent::Disconnected {
                    reason: "connection closed".to_string(),
                });
                return Outcome::Retry("connection closed".to_string());
            }
            Step::Event(Some(Ok(item))) => match item {
                StreamItem::BookEvents(book_events) => {
                    for event in book_events {
                        match handle_event(event, &connection, context, events) {
                            EventOutcome::Nothing => {}
                            EventOutcome::Reconnected => {
                                context.status.state = TsConnectionState::Connected;
                                context.status.connected_since = Some(Utc::now());
                                let _ = events.send(BotEvent::Connected {
                                    server: context.status.server_name.clone(),
                                    channel: context.status.channel_path.clone(),
                                });
                            }
                            EventOutcome::Retry(reason) => outcome = Some(Outcome::Retry(reason)),
                            EventOutcome::Stop(reason) => outcome = Some(Outcome::Stop(reason)),
                        }
                        if outcome.is_some() {
                            break;
                        }
                    }
                    refresh(&connection, context);
                }
                StreamItem::DisconnectedTemporarily(reason) => {
                    let reason = format!("{reason:?}");
                    tracing::warn!(%reason, "TeamSpeak connection lost; reconnecting");
                    context.status.state = TsConnectionState::Reconnecting;
                    context.reconnects += 1;
                    context.status.reconnects = context.reconnects;
                    context.status.last_event = Some(format!("connection lost ({reason})"));
                    let _ = events.send(BotEvent::Disconnected { reason });
                }
                StreamItem::AudioChange(AudioEvent::CanSendAudio(can)) => {
                    context.status.can_send_audio = can;
                    let _ = events.send(BotEvent::CanSendAudio(can));
                }
                StreamItem::IdentityLevelIncreased => persist_identity(&connection, context),
                StreamItem::MessageResult(_, Err(error)) => {
                    let _ = events.send(BotEvent::Error(describe_command_error(&error)));
                }
                StreamItem::NetworkStatsUpdated => {
                    if let Ok(stats) = connection.get_network_stats() {
                        context.status.packet_loss = stats.get_packetloss();
                    }
                }
                _ => {}
            },
            Step::Event(Some(Err(error))) => {
                let reason = error.to_string();
                tracing::warn!(%reason, "TeamSpeak connection failed");
                let _ = events.send(BotEvent::Disconnected {
                    reason: reason.clone(),
                });
                return Outcome::Retry(reason);
            }
        }
        if let Some(outcome) = outcome {
            return outcome;
        }
        while let Some(command) = pending.pop_front() {
            match handle_command(command, &mut connection, context, events, &mut voice) {
                CommandOutcome::Nothing => {}
                CommandOutcome::Failed(error) => {
                    context.status.last_error = Some(error.clone());
                    let _ = events.send(BotEvent::Error(error));
                }
                CommandOutcome::Stop(reason) => {
                    await_disconnect_ack(&mut connection).await;
                    return Outcome::Stop(reason);
                }
                CommandOutcome::Reconfigure(settings) => {
                    await_disconnect_ack(&mut connection).await;
                    return Outcome::Reconfigure(settings);
                }
            }
        }
        refresh(&connection, context);
        publish(status, &context.status);
    }
}

/// Waits until the server has acknowledged a disconnect that was just sent. Only then has it
/// removed the old session; a new connection of the same identity made earlier is refused
/// with `ClientTooManyClonesConnected`, and retrying that quickly can trip the server's
/// anti-flood ban. Returns `false` when no acknowledgement arrived within three seconds.
async fn await_disconnect_ack(connection: &mut Connection) -> bool {
    let deadline = tokio::time::sleep(Duration::from_secs(3));
    tokio::pin!(deadline);
    let mut stream = connection.events();
    loop {
        tokio::select! {
            item = stream.next() => match item {
                None
                | Some(Ok(StreamItem::DisconnectedTemporarily(_)))
                | Some(Err(_)) => return true,
                Some(Ok(_)) => {}
            },
            _ = &mut deadline => return false,
        }
    }
}

/// How long to wait before connecting again while the server still lists an earlier
/// session of this identity.
const CLONE_GRACE: Duration = Duration::from_secs(5);

enum EventOutcome {
    Nothing,
    Reconnected,
    Retry(String),
    Stop(String),
}

fn handle_event(
    event: Event,
    connection: &Connection,
    context: &mut Context,
    events: &broadcast::Sender<BotEvent>,
) -> EventOutcome {
    let Ok(book) = connection.get_state() else {
        return EventOutcome::Nothing;
    };
    match event {
        Event::PropertyAdded {
            id: PropertyId::Server,
            ..
        } => EventOutcome::Reconnected,
        Event::PropertyAdded {
            id: PropertyId::Client(id),
            ..
        } => {
            if let Some(client) = book.clients.get(&id) {
                let _ = events.send(BotEvent::ClientJoined(client_info(client)));
            }
            EventOutcome::Nothing
        }
        Event::PropertyRemoved {
            id: PropertyId::Client(id),
            old,
            invoker,
            extra,
            ..
        } => {
            if id == book.own_client {
                let reason = describe_reason(extra.reason.as_ref(), invoker.as_ref());
                let retry = match extra.reason {
                    Some(Reason::KickChannel)
                    | Some(Reason::KickServer)
                    | Some(Reason::KickServerBan) => context.settings.recover_after_kick,
                    _ => true,
                };
                tracing::warn!(%reason, "TeamSpeak bot left the server");
                let _ = events.send(BotEvent::Disconnected {
                    reason: reason.clone(),
                });
                return if retry {
                    EventOutcome::Retry(reason)
                } else {
                    EventOutcome::Stop(reason)
                };
            }
            let (name, unique_id) = match old {
                PropertyValue::Client(client) => {
                    (client.name, client.uid.map(|uid| uid.to_string()))
                }
                _ => (String::new(), None),
            };
            let _ = events.send(BotEvent::ClientLeft {
                id: id.0,
                name,
                unique_id,
                reason: describe_reason(extra.reason.as_ref(), invoker.as_ref()),
            });
            EventOutcome::Nothing
        }
        Event::PropertyChanged {
            id: PropertyId::ClientChannel(id),
            ..
        } => {
            let Some(client) = book.clients.get(&id) else {
                return EventOutcome::Nothing;
            };
            let channel = book
                .channels
                .get(&client.channel)
                .map(|c| c.name.clone())
                .unwrap_or_default();
            let name = client.name.clone();
            if id == book.own_client {
                let _ = events.send(BotEvent::BotMoved { channel });
            } else {
                let _ = events.send(BotEvent::ClientMoved {
                    id: id.0,
                    name,
                    channel,
                });
            }
            EventOutcome::Nothing
        }
        Event::Message {
            target,
            invoker,
            message,
        } => {
            let kind = match target {
                MessageTarget::Channel => MessageKind::Channel,
                MessageTarget::Server => MessageKind::Server,
                // Private messages and pokes are addressed to the bot itself.
                MessageTarget::Client(_) | MessageTarget::Poke(_) => {
                    MessageKind::Client(invoker.id.0)
                }
            };
            let _ = events.send(BotEvent::Chat {
                target: kind,
                invoker_id: invoker.id.0,
                invoker_name: invoker.name,
                invoker_uid: invoker.uid.map(|uid| uid.to_string()),
                text: message,
            });
            EventOutcome::Nothing
        }
        _ => EventOutcome::Nothing,
    }
}

enum CommandOutcome {
    Nothing,
    Failed(String),
    Stop(String),
    Reconfigure(TsSettings),
}

fn handle_command(
    command: EngineCommand,
    connection: &mut Connection,
    context: &mut Context,
    _events: &broadcast::Sender<BotEvent>,
    voice: &mut VoiceSender,
) -> CommandOutcome {
    match command {
        EngineCommand::SendMessage { target, text } => {
            let send = connection
                .get_state()
                .map(|book| book.send_message(target.target(), &text));
            match send {
                Ok(packet) => match packet.send(connection) {
                    Ok(()) => CommandOutcome::Nothing,
                    Err(error) => {
                        CommandOutcome::Failed(format!("cannot send the message: {error}"))
                    }
                },
                Err(error) => CommandOutcome::Failed(error.to_string()),
            }
        }
        EngineCommand::MoveToChannel { channel } => {
            let found = connection.get_state().ok().and_then(|book| {
                let channels = channel_infos(&book.channels);
                find_channel(&channels, &channel).map(|id| (book.own_client, ChannelId(id)))
            });
            let Some((client, channel)) = found else {
                return CommandOutcome::Failed(format!("no channel named {channel}"));
            };
            match clientmove(client, channel, &context.settings.channel_password)
                .send_with_result(connection)
            {
                Ok(_) => CommandOutcome::Nothing,
                Err(error) => CommandOutcome::Failed(format!("cannot join the channel: {error}")),
            }
        }
        EngineCommand::SetNickname { nickname } => {
            match clientupdate("client_nickname", &nickname).send_with_result(connection) {
                Ok(_) => {
                    context.status.nickname = nickname;
                    CommandOutcome::Nothing
                }
                Err(error) => {
                    CommandOutcome::Failed(format!("cannot change the nickname: {error}"))
                }
            }
        }
        EngineCommand::SetDescription { description } => {
            match clientupdate("client_description", &description).send(connection) {
                Ok(()) => CommandOutcome::Nothing,
                Err(error) => {
                    CommandOutcome::Failed(format!("cannot change the description: {error}"))
                }
            }
        }
        EngineCommand::SendVoice(frame) => {
            if !context.status.can_send_audio {
                return CommandOutcome::Nothing;
            }
            match connection.send_audio(voice.frame(&frame)) {
                Ok(()) => CommandOutcome::Nothing,
                Err(error) => CommandOutcome::Failed(format!("cannot send audio: {error}")),
            }
        }
        EngineCommand::EndVoice => match connection.send_audio(voice.end()) {
            Ok(()) => CommandOutcome::Nothing,
            Err(error) => CommandOutcome::Failed(format!("cannot send audio: {error}")),
        },
        EngineCommand::Disconnect => {
            let result =
                connection.disconnect(DisconnectOptions::new().reason(Reason::Clientdisconnect));
            match result {
                Ok(()) => CommandOutcome::Stop("disconnected".to_string()),
                Err(error) => CommandOutcome::Failed(error.to_string()),
            }
        }
        EngineCommand::Connect => CommandOutcome::Nothing,
        EngineCommand::Reconfigure(settings) => {
            let result =
                connection.disconnect(DisconnectOptions::new().reason(Reason::Clientdisconnect));
            match result {
                Ok(()) => CommandOutcome::Reconfigure(*settings),
                Err(error) => CommandOutcome::Failed(error.to_string()),
            }
        }
    }
}

/// Fills the status from the current book.
fn refresh(connection: &Connection, context: &mut Context) {
    let Ok(book) = connection.get_state() else {
        return;
    };
    let status = &mut context.status;
    status.server_name = book.server.name.clone();
    status.clients_online = book.clients.len() as u32;
    let own = book.clients.get(&book.own_client);
    status.client_id = Some(book.own_client.0);
    if let Some(own) = own {
        status.nickname = own.name.clone();
        status.channel_id = Some(own.channel.0);
        status.listeners = book
            .clients
            .values()
            .filter(|client| {
                client.channel == own.channel
                    && client.id != own.id
                    && matches!(client.client_type, tsclientlib::ClientType::Normal)
            })
            .count() as u32;
    } else {
        status.channel_id = None;
        status.listeners = 0;
    }
    let mut channels = channel_infos(&book.channels);
    for channel in &mut channels {
        let mut clients: Vec<u16> = book
            .clients
            .values()
            .filter(|client| client.channel.0 == channel.id)
            .map(|client| client.id.0)
            .collect();
        clients.sort_unstable();
        channel.clients = clients;
    }
    status.channel_name = status
        .channel_id
        .and_then(|id| channels.iter().find(|c| c.id == id))
        .map(|c| c.name.clone())
        .unwrap_or_default();
    status.channel_path = status
        .channel_id
        .map(|id| channel_path(&channels, id))
        .unwrap_or_default();
    status.channels = channels;
    let mut clients: Vec<ClientInfo> = book.clients.values().map(client_info).collect();
    clients.sort_by_key(|client| client.id);
    status.clients = clients;
    status.can_send_audio = connection.can_send_audio();
}

fn channel_infos(channels: &HashMap<ChannelId, tsclientlib::data::Channel>) -> Vec<ChannelInfo> {
    let mut result: Vec<ChannelInfo> = channels
        .values()
        .map(|channel| ChannelInfo {
            id: channel.id.0,
            name: channel.name.clone(),
            parent_id: channel.parent.0,
            has_password: channel.has_password.unwrap_or(false),
            needed_talk_power: channel.needed_talk_power,
            is_default: channel.is_default.unwrap_or(false),
            clients: Vec::new(),
            subscribed: channel.subscribed,
        })
        .collect();
    result.sort_by_key(|channel| channel.id);
    result
}

fn client_info(client: &tsclientlib::data::Client) -> ClientInfo {
    let mut server_groups: Vec<u64> = client.server_groups.iter().map(|group| group.0).collect();
    server_groups.sort_unstable();
    ClientInfo {
        id: client.id.0,
        name: client.name.clone(),
        unique_id: client.uid.as_ref().map(|uid| uid.to_string()),
        server_groups,
        channel_id: client.channel.0,
        is_query: matches!(client.client_type, tsclientlib::ClientType::Query { .. }),
        away: client.away_message.is_some(),
        output_muted: client.output_muted || client.output_only_muted,
        country: client.country_code.clone(),
    }
}

fn persist_identity(connection: &Connection, context: &mut Context) {
    let Some(path) = context.identity_path.clone() else {
        return;
    };
    if let Some(identity) = connection.get_options().get_identity() {
        let identity = identity.clone();
        context.identity = identity.clone();
        context.status.unique_id = uid_of(&identity);
        if let Err(error) = crate::IdentityStore::new(path).save(&identity) {
            tracing::warn!(%error, "cannot store the increased TeamSpeak identity");
        }
    }
}

fn describe_reason(reason: Option<&Reason>, invoker: Option<&Invoker>) -> String {
    let by = invoker
        .map(|invoker| format!(" by {}", invoker.name))
        .unwrap_or_default();
    match reason {
        Some(Reason::KickChannel) => format!("kicked from the channel{by}"),
        Some(Reason::KickServer) => format!("kicked from the server{by}"),
        Some(Reason::KickServerBan) => format!("banned from the server{by}"),
        Some(Reason::Serverstop) | Some(Reason::ClientdisconnectServerShutdown) => {
            "the server was shut down".to_string()
        }
        Some(Reason::LostConnection) => "the connection was lost".to_string(),
        Some(Reason::Clientdisconnect) | None => "disconnected".to_string(),
        Some(other) => format!("left the server ({other:?}){by}"),
    }
}

fn describe_command_error(error: &tsclientlib::CommandError) -> String {
    match error.missing_permission {
        Some(permission) => format!("{} (missing permission {:?})", error.error, permission),
        None => error.error.to_string(),
    }
}

fn clientmove(client: ClientId, channel: ChannelId, password: &str) -> OutCommand {
    let mut command = OutCommand::new(
        Direction::C2S,
        Flags::empty(),
        PacketType::Command,
        "clientmove",
    );
    command.write_arg("clid", &client.0);
    command.write_arg("cid", &channel.0);
    if !password.is_empty() {
        command.write_arg("cpw", &encode_password(password.as_bytes()));
    }
    command
}

fn clientupdate(key: &str, value: &str) -> OutCommand {
    let mut command = OutCommand::new(
        Direction::C2S,
        Flags::empty(),
        PacketType::Command,
        "clientupdate",
    );
    command.write_arg(key, &value);
    command
}

/// The server groups of a client that the permission mappings refer to.
pub fn server_group_ids(groups: &HashSet<tsclientlib::ServerGroupId>) -> Vec<u64> {
    let mut ids: Vec<u64> = groups.iter().map(|group| group.0).collect();
    ids.sort_unstable();
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_commands_carry_their_arguments() {
        let escaped = |value: &str| {
            value
                .replace('\\', "\\\\")
                .replace('/', "\\/")
                .replace(' ', "\\s")
                .replace('|', "\\p")
        };
        let command = clientmove(ClientId(7), ChannelId(12), "secret");
        let text = String::from_utf8_lossy(command.0.content()).to_string();
        assert!(text.starts_with("clientmove clid=7 cid=12 cpw="), "{text}");
        assert!(
            text.trim_end()
                .ends_with(&escaped(&encode_password(b"secret"))),
            "{text}"
        );
        let plain = clientmove(ClientId(1), ChannelId(2), "");
        assert_eq!(
            String::from_utf8_lossy(plain.0.content()).trim_end(),
            "clientmove clid=1 cid=2"
        );
        let update = clientupdate("client_description", "playing a|b /c");
        assert_eq!(
            String::from_utf8_lossy(update.0.content()).trim_end(),
            "clientupdate client_description=playing\\sa\\pb\\s\\/c"
        );
    }

    #[test]
    fn reasons_are_described() {
        let invoker = Some(Invoker {
            name: "Admin".to_string(),
            id: ClientId(3),
            uid: None,
        });
        assert_eq!(
            describe_reason(Some(&Reason::KickServer), invoker.as_ref()),
            "kicked from the server by Admin"
        );
        assert_eq!(
            describe_reason(Some(&Reason::Serverstop), None),
            "the server was shut down"
        );
        assert_eq!(describe_reason(None, None), "disconnected");
    }

    #[tokio::test]
    async fn an_unreachable_server_is_reported_and_the_engine_stops_on_request() {
        let settings = TsSettings {
            enabled: true,
            host: "127.0.0.1".to_string(),
            // A port nothing listens on.
            port: 1,
            connect_timeout_seconds: 1,
            reconnect_min_seconds: 1,
            reconnect_max_seconds: 1,
            ..TsSettings::default()
        };
        let (engine, task) = TsEngine::spawn(settings, Identity::create(), None);
        let mut events = engine.subscribe();
        let error = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .expect("the engine reports the failure")
            .expect("channel open");
        match error {
            BotEvent::Error(message) => assert!(!message.is_empty()),
            other => panic!("expected an error event, got {other:?}"),
        }
        engine.send(EngineCommand::Disconnect).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the engine stops")
            .unwrap();
        assert_eq!(engine.status().state, TsConnectionState::Disconnected);
    }
}
