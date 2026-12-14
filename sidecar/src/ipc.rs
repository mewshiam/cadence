//! IPC protocol types: length-prefixed binary frames on stdin (Node →
//! sidecar) and JSON lines on stdout (sidecar → Node). See
//! docs/ARCHITECTURE.md §5.2.

use serde::{Deserialize, Serialize};
use std::io::Read;
use tokio::sync::mpsc::UnboundedSender;

pub const FRAME_CONTROL: u8 = 0x01;
pub const FRAME_PCM: u8 = 0x02;

/// One incoming frame from Node.
pub enum StdinFrame {
	Control(Command),
	Pcm(Vec<u8>),
}

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ConnectParams {
	pub host: String,
	pub port: u16,
	pub nickname: String,
	#[serde(default)]
	pub server_password: Option<String>,
	#[serde(default)]
	pub channel_path: Option<String>,
	#[serde(default)]
	pub channel_id: Option<u64>,
	#[serde(default)]
	pub channel_password: Option<String>,
	#[serde(default)]
	pub identity: Option<String>,
	#[serde(default = "default_timeout")]
	pub connect_timeout_sec: u64,
	#[serde(default)]
	pub opus_bitrate_kbps: u32,
	#[serde(default = "default_buffer_ms")]
	pub buffer_ms: u32,
	#[serde(default = "default_channels")]
	pub channels: AudioChannels,
}

fn default_timeout() -> u64 {
	15
}
fn default_buffer_ms() -> u32 {
	1500
}
fn default_channels() -> AudioChannels {
	AudioChannels::Stereo
}

#[derive(Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum AudioChannels {
	Mono,
	Stereo,
}

impl AudioChannels {
	pub fn count(self) -> usize {
		match self {
			AudioChannels::Mono => 1,
			AudioChannels::Stereo => 2,
		}
	}
}

#[derive(Deserialize, Debug)]
#[serde(tag = "t", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Command {
	Connect { #[serde(flatten)] params: ConnectParams },
	Disconnect,
	Reconnect,
	SendChannelText { text: String },
	SendPrivateText { client_id: u16, text: String },
	MoveToChannel { channel_id: u64 },
	SetAway { away: bool, message: Option<String> },
	AudioStart { channels: AudioChannels },
	StopAudio,
	FlushAudio,
	Ping { nonce: u64 },
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct IpcClient {
	pub client_id: u16,
	pub uid: String,
	pub nickname: String,
	pub channel_id: u64,
	pub away: bool,
	pub input_muted: bool,
	pub output_muted: bool,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub server_groups: Option<Vec<u64>>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct IpcChannel {
	pub id: u64,
	pub name: String,
	pub parent_id: u64,
	pub client_count: u32,
}

/// Events emitted to Node (one JSON object per line on stdout).
#[derive(Serialize, Debug)]
#[serde(tag = "t", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Event {
	Ready { version: String },
	State {
		connected: bool,
		connecting: bool,
		#[serde(skip_serializing_if = "Option::is_none")]
		server_name: Option<String>,
		#[serde(skip_serializing_if = "Option::is_none")]
		client_id: Option<u16>,
		#[serde(skip_serializing_if = "Option::is_none")]
		channel: Option<IpcChannelRef>,
		#[serde(skip_serializing_if = "Option::is_none")]
		nickname: Option<String>,
		#[serde(skip_serializing_if = "Option::is_none")]
		error: Option<String>,
		#[serde(skip_serializing_if = "Option::is_none")]
		error_code: Option<String>,
	},
	Identity { identity: String },
	TextMessage {
		from: IpcFrom,
		target_mode: String,
		text: String,
	},
	Clients {
		channel_clients: Vec<IpcClient>,
		#[serde(skip_serializing_if = "Option::is_none")]
		bot_channel_id: Option<u64>,
	},
	Channels { channels: Vec<IpcChannel> },
	AudioBuffer { ms: u64, high: bool },
	AudioStarted { sample_rate: u32, channels: u32 },
	AudioStopped,
	Error {
		code: String,
		message: String,
		#[serde(default)]
		fatal: bool,
	},
	Pong { nonce: u64 },
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct IpcFrom {
	pub client_id: u16,
	pub uid: String,
	pub nickname: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct IpcChannelRef {
	pub id: u64,
	pub name: String,
}

/// Blocking stdin reader: [u8 frameType][u32 BE length][payload].
/// Runs on a dedicated OS thread; exits the process when stdin closes
/// (Node is gone → the sidecar must not linger).
pub fn read_stdin_frames(tx: UnboundedSender<StdinFrame>) -> std::io::Result<()> {
	let mut stdin = std::io::stdin().lock();
	let mut header = [0u8; 5];
	loop {
		read_exact(&mut stdin, &mut header)?;
		let frame_type = header[0];
		let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
		if len > 64 * 1024 * 1024 {
			return Err(std::io::Error::new(
				std::io::ErrorKind::InvalidData,
				"IPC frame too large",
			));
		}
		let mut payload = vec![0u8; len];
		read_exact(&mut stdin, &mut payload)?;
		match frame_type {
			FRAME_CONTROL => {
				let cmd: Command = match serde_json::from_slice(&payload) {
					Ok(cmd) => cmd,
					Err(err) => {
						eprintln!("WARN unparseable control frame: {err}");
						continue;
					}
				};
				if tx.send(StdinFrame::Control(cmd)).is_err() {
					return Ok(());
				}
			}
			FRAME_PCM => {
				if tx.send(StdinFrame::Pcm(payload)).is_err() {
					return Ok(());
				}
			}
			other => {
				eprintln!("WARN unknown IPC frame type {other:#x}");
			}
		}
	}
}

fn read_exact<R: Read>(r: &mut R, buf: &mut [u8]) -> std::io::Result<()> {
	let mut filled = 0;
	while filled < buf.len() {
		let n = r.read(&mut buf[filled..])?;
		if n == 0 {
			return Err(std::io::Error::new(
				std::io::ErrorKind::UnexpectedEof,
				"stdin closed",
			));
		}
		filled += n;
	}
	Ok(())
}
