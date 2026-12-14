//! The TeamSpeak connection task: owns the tsclientlib connection (through
//! its `SyncConnection` wrapper), the PCM jitter buffer, the Opus pacer
//! and the event → JSON translation.
//!
//! Concurrency model: one select loop. The `SyncConnection` stream is
//! polled as one select branch; all other branches (commands, PCM, the
//! 20 ms audio tick) run their handlers *after* the select completes, so
//! they may borrow the connection mutably (the pattern used by
//! tsclientlib's own audio example).

use anyhow::{anyhow, Result};
use futures::prelude::*;
use std::collections::VecDeque;
use std::sync::mpsc::Sender as StdSender;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedReceiver;

use audiopus::{Application, Bitrate, Channels as OpusChannels, SampleRate};
use tsclientlib::prelude::*;
use tsclientlib::sync::SyncConnection;
use tsclientlib::sync::SyncStreamItem;
use tsclientlib::{Connection, DisconnectOptions, Identity, MessageTarget};
use tsclientlib::events::Event as BookEvent;
use tsproto_packets::packets::{AudioData, CodecType, OutAudio};

use crate::ipc::{AudioChannels, Command, ConnectParams, Event, IpcChannel, IpcChannelRef, IpcClient, IpcFrom, StdinFrame};

const SAMPLE_RATE: u32 = 48_000;
/// 20 ms frames: 960 samples per channel.
const FRAME_MS: u64 = 20;
const VERSION: &str = env!("CARGO_PKG_VERSION");

pub struct Ts3Sidecar {
	out: StdSender<String>,
	params: Option<ConnectParams>,
	identity: Option<String>,
	connecting_since: Option<Instant>,
	audio: AudioState,
	last_report: Instant,
}

struct AudioState {
	active: bool,
	channels: AudioChannels,
	samples: VecDeque<i16>,
	encoder: Option<audiopus::coder::Encoder>,
	buffer_target_ms: u32,
	high_reported: bool,
}

impl Ts3Sidecar {
	pub fn new(out: StdSender<String>) -> Self {
		Self {
			out,
			params: None,
			identity: None,
			connecting_since: None,
			audio: AudioState {
				active: false,
				channels: AudioChannels::Stereo,
				samples: VecDeque::new(),
				encoder: None,
				buffer_target_ms: 1500,
				high_reported: false,
			},
			last_report: Instant::now(),
		}
	}

	fn emit(&self, event: Event) {
		if let Ok(line) = serde_json::to_string(&event) {
			let _ = self.out.send(line);
		}
	}

	pub async fn run(&mut self, mut rx: UnboundedReceiver<StdinFrame>) {
		self.emit(Event::Ready { version: VERSION.to_string() });
		let mut sync: Option<SyncConnection> = None;
		let mut tick = tokio::time::interval(Duration::from_millis(FRAME_MS));
		tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

		loop {
			tokio::select! {
				frame = rx.recv() => {
					match frame {
						None => break,
						Some(StdinFrame::Pcm(bytes)) => self.push_pcm(&bytes),
						Some(StdinFrame::Control(cmd)) => {
							if let Err(err) = self.handle_command(cmd, &mut sync) {
								eprintln!("ERROR command failed: {err:#}");
							}
						}
					}
				}
				_ = tick.tick() => {
					if let Some(sync) = sync.as_mut() {
						self.pump_audio(sync);
					}
					self.check_connect_timeout(&mut sync);
					self.report_buffer();
				}
				item = async {
					match sync.as_mut() {
						Some(s) => s.next().await,
						None => std::future::pending().await,
					}
				} => {
					match item {
						None => {
							if sync.is_some() {
								sync = None;
								self.emit_disconnected(None);
							}
						}
						Some(Err(err)) => {
							if sync.is_some() {
								sync = None;
								self.emit_disconnected(Some(err.to_string()));
							}
						}
						Some(Ok(item)) => {
							if let Err(err) = self.handle_stream_item(item, sync.as_mut()) {
								eprintln!("ERROR event handling failed: {err:#}");
							}
						}
					}
				}
			}
		}

		// Graceful disconnect on shutdown.
		if let Some(sync) = sync.as_mut() {
			let _ = sync.disconnect(DisconnectOptions::new());
			while sync.next().await.is_some() {}
		}
	}

	// ---- commands ------------------------------------------------------

	fn handle_command(&mut self, cmd: Command, sync: &mut Option<SyncConnection>) -> Result<()> {
		match cmd {
			Command::Connect { params } => self.handle_connect(params, sync),
			Command::Disconnect => {
				if let Some(sync) = sync.as_mut() {
					let _ = sync.disconnect(DisconnectOptions::new());
				}
				*sync = None;
				self.connecting_since = None;
				self.emit_disconnected(None);
				Ok(())
			}
			Command::Reconnect => {
				let params = self
					.params
					.clone()
					.ok_or_else(|| anyhow!("Not connected yet — nothing to reconnect to"))?;
				self.handle_connect(params, sync)
			}
			Command::SendChannelText { text: message } => {
				let sync = sync.as_mut().ok_or_else(|| anyhow!("not connected"))?;
				tsclientlib::messages::c2s::OutSendTextMessageMessage::new(&mut std::iter::once(
					tsclientlib::messages::c2s::OutSendTextMessagePart {
						target: tsproto_types::TextMessageTargetMode::Channel,
						target_client_id: None,
						message: message.into(),
					},
				))
				.send(&mut *sync).map_err(anyhow::Error::from)
			}
			Command::SendPrivateText { client_id, text: message } => {
				let sync = sync.as_mut().ok_or_else(|| anyhow!("not connected"))?;
				tsclientlib::messages::c2s::OutSendTextMessageMessage::new(&mut std::iter::once(
					tsclientlib::messages::c2s::OutSendTextMessagePart {
						target: tsproto_types::TextMessageTargetMode::Client,
						target_client_id: Some(tsproto_types::ClientId(client_id)),
						message: message.into(),
					},
				))
				.send(&mut *sync).map_err(anyhow::Error::from)
			}
			Command::MoveToChannel { channel_id } => {
				let sync = sync.as_mut().ok_or_else(|| anyhow!("not connected"))?;
				let own = sync.get_state()?.own_client;
				tsclientlib::messages::c2s::OutClientMoveMessage::new(&mut std::iter::once(
					tsclientlib::messages::c2s::OutClientMovePart {
						client_id: own,
						channel_id: tsproto_types::ChannelId(channel_id),
						channel_password: None,
					},
				))
				.send(&mut *sync).map_err(anyhow::Error::from)
			}
			Command::SetAway { away, message } => {
				let sync = sync.as_mut().ok_or_else(|| anyhow!("not connected"))?;
				tsclientlib::messages::c2s::OutClientUpdateMessage::new(&mut std::iter::once(
					tsclientlib::messages::c2s::OutClientUpdatePart {
						name: None,
						input_muted: None,
						output_muted: None,
						is_away: Some(away),
						away_message: if away { message.map(Into::into) } else { None },
						input_hardware_enabled: None,
						output_hardware_enabled: None,
						is_channel_commander: None,
						avatar_hash: None,
						phonetic_name: None,
						talk_power_request: None,
						talk_power_request_message: None,
						is_recording: None,
						badges: None,
					},
				))
				.send(&mut *sync).map_err(anyhow::Error::from)
			}
			Command::AudioStart { channels } => {
				let bitrate = self.params.as_ref().map(|p| p.opus_bitrate_kbps).unwrap_or(96);
				let buffer_ms = self.params.as_ref().map(|p| p.buffer_ms).unwrap_or(1500);
				let opus_channels = match channels {
					AudioChannels::Mono => OpusChannels::Mono,
					AudioChannels::Stereo => OpusChannels::Stereo,
				};
				let mut encoder =
					audiopus::coder::Encoder::new(SampleRate::Hz48000, opus_channels, Application::Audio)?;
				encoder.set_bitrate(Bitrate::BitsPerSecond((bitrate.max(16) * 1000) as i32))?;
				self.audio.encoder = Some(encoder);
				self.audio.channels = channels;
				self.audio.samples.clear();
				self.audio.active = true;
				self.audio.buffer_target_ms = buffer_ms.max(200);
				self.emit(Event::AudioStarted {
					sample_rate: SAMPLE_RATE,
					channels: channels.count() as u32,
				});
				Ok(())
			}
			Command::StopAudio | Command::FlushAudio => {
				self.audio.active = false;
				self.audio.samples.clear();
				self.emit(Event::AudioStopped);
				Ok(())
			}
			Command::Ping { nonce } => {
				self.emit(Event::Pong { nonce });
				Ok(())
			}
		}
	}

	fn handle_connect(&mut self, params: ConnectParams, sync: &mut Option<SyncConnection>) -> Result<()> {
		// Drop any previous connection first.
		if let Some(old) = sync.as_mut() {
			let _ = old.disconnect(DisconnectOptions::new());
		}
		*sync = None;

		// Identity: cached → param → generate (and report for persistence).
		let identity_str = match params.identity.as_deref().filter(|s| !s.is_empty()) {
			Some(s) => Some(s.to_string()),
			None => self.identity.clone(),
		};
		let identity = match identity_str.as_deref().filter(|s| !s.is_empty()) {
			Some(s) => Identity::new_from_ts_str(s)?,
			None => {
				let id = Identity::create();
				let serialized = format!("{}V{}", id.counter(), id.key().to_ts());
				self.identity = Some(serialized.clone());
				self.emit(Event::Identity { identity: serialized });
				id
			}
		};

		let mut opts = Connection::build(format!("{}:{}", params.host, params.port))
			.identity(identity)
			.name(params.nickname.clone());
		if let Some(path) = params.channel_path.as_deref().filter(|s| !s.is_empty()) {
			opts = opts.channel(path.to_string());
		}
		if let Some(id) = params.channel_id.filter(|v| *v > 0) {
			opts = opts.channel_id(tsproto_types::ChannelId(id));
		}
		if let Some(pwd) = params.channel_password.as_deref().filter(|s| !s.is_empty()) {
			opts = opts.channel_password(pwd.to_string());
		}
		if let Some(pwd) = params.server_password.as_deref().filter(|s| !s.is_empty()) {
			opts = opts.password(pwd.to_string());
		}

		let con = opts.connect()?;
		*sync = Some(SyncConnection::from(con));
		self.params = Some(params);
		self.connecting_since = Some(Instant::now());
		self.audio.active = false;
		self.emit(Event::State {
			connected: false,
			connecting: true,
			server_name: None,
			client_id: None,
			channel: None,
			nickname: None,
			error: None,
			error_code: None,
		});
		Ok(())
	}

	fn check_connect_timeout(&mut self, sync: &mut Option<SyncConnection>) {
		let Some(since) = self.connecting_since else { return };
		let Some(params) = self.params.as_ref() else { return };
		if since.elapsed() > Duration::from_secs(params.connect_timeout_sec.max(2)) {
			if let Some(old) = sync.as_mut() {
				let _ = old.disconnect(DisconnectOptions::new());
			}
			*sync = None;
			self.connecting_since = None;
			self.emit_disconnected(Some(format!(
				"connection timed out after {}s",
				params.connect_timeout_sec
			)));
		}
	}

	fn emit_disconnected(&mut self, error: Option<String>) {
		self.audio.active = false;
		self.emit(Event::State {
			connected: false,
			connecting: false,
			server_name: None,
			client_id: None,
			channel: None,
			nickname: None,
			error,
			error_code: Some("DISCONNECTED".to_string()),
		});
	}

	// ---- events from TeamSpeak -------------------------------------------

	fn handle_stream_item(&mut self, item: SyncStreamItem, sync: Option<&mut SyncConnection>) -> Result<()> {
		match item {
			SyncStreamItem::BookEvents(events) => {
				let mut dirty = false;
				for event in events {
					match event {
						BookEvent::Message { target, invoker, message } => {
							let target_mode = match target {
								MessageTarget::Server => "server",
								MessageTarget::Channel => "channel",
								MessageTarget::Client(_) => "client",
								MessageTarget::Poke(_) => "poke",
							};
							self.emit(Event::TextMessage {
								from: IpcFrom {
									client_id: invoker.id.0,
									uid: invoker
										.uid
										.as_ref()
										.map(|u| u.to_string())
										.unwrap_or_default(),
									nickname: invoker.name,
								},
								target_mode: target_mode.to_string(),
								text: message,
							});
						}
						_ => dirty = true,
					}
				}
				if dirty || self.connecting_since.is_some() {
					self.emit_state_and_snapshots(sync)?;
				}
				Ok(())
			}
			SyncStreamItem::MessageEvent(_) => Ok(()),
			SyncStreamItem::Audio(_) => Ok(()),
			SyncStreamItem::IdentityLevelIncreasing(_) => Ok(()),
			SyncStreamItem::IdentityLevelIncreased => Ok(()),
			SyncStreamItem::DisconnectedTemporarily(_) => Ok(()),

			SyncStreamItem::NetworkStatsUpdated => Ok(()),
			SyncStreamItem::AudioChange(_) => Ok(()),
			_ => Ok(()),
		}
	}

	fn emit_state_and_snapshots(&mut self, sync: Option<&mut SyncConnection>) -> Result<()> {
		let Some(sync) = sync else { return Ok(()) };
		let first_connect = self.connecting_since.is_some();
		let book = sync.get_state()?;
		let own_client = book.own_client;
		let own_channel = book.clients.get(&own_client).map(|c| c.channel);
		let nickname = book
			.clients
			.get(&own_client)
			.map(|c| c.name.clone())
			.unwrap_or_default();
		let server_name = book.server.name.clone();

		let mut channels: Vec<IpcChannel> = book
			.channels
			.values()
			.map(|ch| IpcChannel {
				id: ch.id.0,
				name: ch.name.clone(),
				parent_id: ch.parent.0,
				client_count: book
					.clients
					.values()
					.filter(|c| c.channel == ch.id)
					.count() as u32,
			})
			.collect();
		channels.sort_by_key(|c| c.id);

		let channel_ref = own_channel.and_then(|cid| {
			book.channels.get(&cid).map(|ch| IpcChannelRef {
				id: ch.id.0,
				name: ch.name.clone(),
			})
		});

		if first_connect {
			self.connecting_since = None;
			self.emit(Event::State {
				connected: true,
				connecting: false,
				server_name: Some(server_name),
				client_id: Some(own_client.0),
				channel: channel_ref,
				nickname: Some(nickname),
				error: None,
				error_code: None,
			});
		}

		let mut clients: Vec<IpcClient> = book
			.clients
			.values()
			.filter(|c| Some(c.channel) == own_channel)
			.map(|c| IpcClient {
				client_id: c.id.0,
				uid: c.uid.as_ref().map(|u| u.to_string()).unwrap_or_default(),
				nickname: c.name.clone(),
				channel_id: c.channel.0,
				away: c.away_message.is_some(),
				input_muted: c.input_muted,
				output_muted: c.output_muted,
				server_groups: Some(c.server_groups.iter().map(|g| g.0).collect()),
			})
			.collect();
		clients.sort_by_key(|c| c.client_id);

		self.emit(Event::Clients {
			channel_clients: clients,
			bot_channel_id: own_channel.map(|c| c.0),
		});
		self.emit(Event::Channels { channels });
		Ok(())
	}

	// ---- audio -------------------------------------------------------------

	fn push_pcm(&mut self, bytes: &[u8]) {
		if !self.audio.active {
			return;
		}
		for chunk in bytes.chunks_exact(2) {
			self.audio
				.samples
				.push_back(i16::from_le_bytes([chunk[0], chunk[1]]));
		}
		// Hard cap to protect memory: 10 s worth of samples.
		let cap = SAMPLE_RATE as usize * self.audio.channels.count() * 10;
		if self.audio.samples.len() > cap {
			let excess = self.audio.samples.len() - cap;
			self.audio.samples.drain(0..excess);
		}
	}

	fn samples_to_ms(samples: usize, channels: usize) -> u64 {
		if channels == 0 {
			return 0;
		}
		(samples / channels) as u64 * 1000 / SAMPLE_RATE as u64
	}

	fn pump_audio(&mut self, sync: &mut SyncConnection) {
		if !self.audio.active {
			return;
		}
		let frame_samples = (SAMPLE_RATE as usize / (1000 / FRAME_MS as usize)) * self.audio.channels.count();
		while self.audio.samples.len() >= frame_samples {
			let Some(encoder) = self.audio.encoder.as_mut() else { return };
			let input: Vec<i16> = self.audio.samples.drain(0..frame_samples).collect();
			let mut encoded = [0u8; 1275];
			let Ok(len) = encoder.encode(&input, &mut encoded) else { return };
			let packet = OutAudio::new(&AudioData::C2S {
				id: 0,
				codec: CodecType::OpusMusic,
				data: &encoded[..len],
			});
			if let Err(err) = sync.send_audio(packet) {
				eprintln!("WARN send_audio failed: {err}");
				return;
			}
			// One frame per tick keeps real-time pace; surplus data is
			// drained by subsequent ticks.
			break;
		}
	}

	fn report_buffer(&mut self) {
		if !self.audio.active {
			return;
		}
		if self.last_report.elapsed() < Duration::from_millis(500) {
			return;
		}
		self.last_report = Instant::now();
		let ms = Self::samples_to_ms(self.audio.samples.len(), self.audio.channels.count());
		let target = self.audio.buffer_target_ms as u64;
		let high = ms >= target * 85 / 100;
		// Report every interval so the Node core can compute the real
		// playback position (it subtracts this buffered amount).
		self.emit(Event::AudioBuffer { ms, high });
	}
}
