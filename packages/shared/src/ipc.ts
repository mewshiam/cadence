import type { ProxyProtocol } from './settings.js';

/**
 * Node ↔ sidecar IPC protocol (see docs/ARCHITECTURE.md §5.2).
 *
 * Node → sidecar: stdin, length-prefixed binary frames:
 *   [u8 frameType][u32 BE length][payload]
 *   0x01 = JSON control message (SidecarCommand)
 *   0x02 = PCM audio (s16le interleaved, 48 kHz, stereo)
 *
 * Sidecar → Node: stdout, one JSON object per line (SidecarEvent);
 * stderr carries human-readable log lines.
 */

export const IPC_FRAME_CONTROL = 0x01;
export const IPC_FRAME_PCM = 0x02;

export interface SidecarConnectParams {
	host: string;
	port: number;
	nickname: string;
	serverPassword?: string;
	channelPath?: string;
	channelId?: number;
	channelPassword?: string;
	identity?: string;
	connectTimeoutSec: number;
	reconnectIntervalSec: number;
	autoReconnect: boolean;
	recoverFromKick: boolean;
	/** Opus bitrate in kbps. */
	opusBitrateKbps: number;
	/** Target jitter buffer in ms. */
	bufferMs: number;
	channels: 'stereo' | 'mono';
}

export type SidecarCommand =
	| ({ t: 'connect' } & SidecarConnectParams)
	| { t: 'disconnect' }
	| { t: 'reconnect' }
	| { t: 'sendChannelText'; text: string }
	| { t: 'sendPrivateText'; clientId: number; text: string }
	| { t: 'moveToChannel'; channelId: number }
	| { t: 'setAway'; away: boolean; message?: string }
	| { t: 'audioStart'; channels: 'stereo' | 'mono' }
	| { t: 'stopAudio' }
	| { t: 'flushAudio' }
	| { t: 'ping'; nonce: number };

export interface SidecarClient {
	clientId: number;
	uid: string;
	nickname: string;
	channelId: number;
	away: boolean;
	inputMuted: boolean;
	outputMuted: boolean;
	serverGroups?: number[];
}

export interface SidecarChannel {
	id: number;
	name: string;
	parentId: number;
	clientCount: number;
}

export type SidecarEvent =
	| { t: 'ready'; version: string }
	| { t: 'identity'; identity: string }
	| {
			t: 'state';
			connected: boolean;
			connecting: boolean;
			serverName?: string;
			clientId?: number;
			channel?: { id: number; name: string };
			nickname?: string;
			error?: string;
			errorCode?: string;
	  }
	| {
			t: 'textMessage';
			from: { clientId: number; uid: string; nickname: string };
			targetMode: 'channel' | 'server' | 'client';
			text: string;
	  }
	| { t: 'clients'; channelClients: SidecarClient[]; botChannelId?: number }
	| { t: 'channels'; channels: SidecarChannel[] }
	| { t: 'clientJoined'; client: SidecarClient; toChannelId: number }
	| { t: 'clientLeft'; uid: string; fromChannelId: number; nickname: string }
	| { t: 'clientMoved'; uid: string; nickname: string; toChannelId: number; clientId: number }
	| { t: 'audioBuffer'; ms: number; high: boolean }
	| { t: 'audioStarted'; sampleRate: number; channels: number }
	| { t: 'audioStopped'; reason?: string }
	| { t: 'error'; code: string; message: string; fatal?: boolean }
	| { t: 'pong'; nonce: number };

/** Map a Cadence proxy protocol to the URL scheme yt-dlp understands. */
export function proxyProtocolToUrlScheme(protocol: ProxyProtocol): string {
	switch (protocol) {
		case 'socks5':
			return 'socks5';
		case 'socks5h':
			return 'socks5h';
		default:
			return protocol;
	}
}
