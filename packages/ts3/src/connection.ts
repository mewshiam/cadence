/** Minimal event bus surface (satisfied by @cadence/core EventBus). */
export interface BusLike {
	on(channel: string, handler: (payload: unknown) => void): unknown;
	emit(channel: string, payload?: unknown): void;
}
import { existsSync } from 'node:fs';
import { logger } from '@cadence/core';
import type { ConfigManager } from '@cadence/core';
import type {
	SidecarChannel,
	SidecarClient as SidecarClientInfo,
	SidecarCommand,
	SidecarEvent,
	Ts3ChannelInfo,
	Ts3ClientInfo,
} from '@cadence/shared';
import { SidecarClient } from './sidecar-client.js';

export interface Ts3State {
	connected: boolean;
	connecting: boolean;
	serverName: string;
	host: string;
	port: number;
	nickname: string;
	clientId: number | null;
	/** Partial until the full channel list resolves it. */
	channel: { id: number; name: string; parentId?: number; clientCount?: number } | null;
	channels: Ts3ChannelInfo[];
	channelClients: Ts3ClientInfo[];
	error?: string;
}

interface Deps {
	config: ConfigManager;
	events: BusLike;
	binaryPath: string;
	/** Extra args for the sidecar binary (dev/test: fake sidecar). */
	sidecarArgs?: string[];
}

/**
 * TeamSpeak connection manager. Owns the sidecar process and exposes a
 * stable facade: connect/disconnect, channel + client state, text
 * messaging and the audio pipe. All TS3 networking stays inside the
 * sidecar (never proxied).
 */
export class Ts3Connection {
	client: SidecarClient | null = null;
	state: Ts3State = {
		connected: false,
		connecting: false,
		serverName: '',
		host: '',
		port: 9987,
		nickname: '',
		clientId: null,
		channel: null,
		channels: [],
		channelClients: [],
	};
	private lastInteractionAt = Date.now();
	private away = false;
	private idleTimer: NodeJS.Timeout | null = null;
	private lastConnectParams: SidecarCommand | null = null;

	constructor(private deps: Deps) {
		// Automatic reconnection policy (the sidecar only reports state).
		this.deps.events.on('ts3:disconnected', (raw) => {
			const info = raw as { error?: string; code?: string } | undefined;
			const s = this.deps.config.get().teamspeak;
			if (!s.autoReconnect || this.manuallyDisconnected) return;
			// Kicked/banned recovery follows the same path unless disabled.
			if (info?.code === 'KICKED' && !s.recoverFromKick) return;
			this.scheduleReconnect();
		});
	}

	private reconnectTimer: NodeJS.Timeout | null = null;
	private manuallyDisconnected = false;
	private reconnectAttempt = 0;

	private scheduleReconnect(): void {
		if (this.reconnectTimer) return;
		const s = this.deps.config.get().teamspeak;
		this.reconnectAttempt += 1;
		const delay = Math.min(s.reconnectIntervalSec * 1000 * Math.min(this.reconnectAttempt, 5), 60_000);
		logger.component('ts3').info(
			`Reconnecting in ${Math.round(delay / 1000)}s (attempt ${this.reconnectAttempt})`,
		);
		this.reconnectTimer = setTimeout(() => {
			this.reconnectTimer = null;
			if (!this.state.connected) void this.connect();
		}, delay);
	}

	async start(): Promise<void> {
		const { config, binaryPath } = this.deps;
		if (!existsSync(binaryPath)) {
			logger.component('ts3').warn(
				`Sidecar binary not found at ${binaryPath} — TeamSpeak connection disabled. ` +
					'(Build it with: cd sidecar && cargo build --release)',
			);
			return;
		}
		this.client = new SidecarClient(binaryPath, this.deps.sidecarArgs ?? []);
		this.client.on('event', (event) => this.onEvent(event));
		await this.client.start();
		const ts3 = config.get().teamspeak;
		if (ts3.host) {
			await this.connect();
		} else {
			logger.component('ts3').info('No TeamSpeak host configured yet — waiting for configuration.');
		}
		this.startIdleWatcher();
	}

	/** (Re)connect with current settings. */
	async connect(): Promise<void> {
		if (!this.client) throw new Error('Sidecar not running');
		this.manuallyDisconnected = false;
		if (this.reconnectTimer) {
			clearTimeout(this.reconnectTimer);
			this.reconnectTimer = null;
		}
		if (this.state.connected) this.reconnectAttempt = 0;
		const s = this.deps.config.get();
		const params: Extract<SidecarCommand, { t: 'connect' }> = {
			t: 'connect',
			host: s.teamspeak.host,
			port: s.teamspeak.port,
			nickname: s.general.nickname,
			serverPassword: s.teamspeak.serverPassword || undefined,
			channelPath: s.channel.channelPath || undefined,
			channelId: s.channel.channelId || undefined,
			channelPassword: s.channel.channelPassword || undefined,
			identity: s.identity.identity || undefined,
			connectTimeoutSec: s.teamspeak.connectTimeoutSec,
			reconnectIntervalSec: s.teamspeak.reconnectIntervalSec,
			autoReconnect: s.teamspeak.autoReconnect,
			recoverFromKick: s.teamspeak.recoverFromKick,
			opusBitrateKbps: s.audio.bitrateKbps,
			bufferMs: s.audio.bufferMs,
			channels: s.audio.channels,
		};
		this.lastConnectParams = params;
		this.state.connecting = true;
		this.state.host = params.host;
		this.state.port = params.port;
		this.state.nickname = params.nickname;
		this.state.error = undefined;
		this.client.sendCommand(params);
		this.deps.events.emit('ts3:connecting');
		logger.component('ts3').info(`Connecting to ${params.host}:${params.port} as "${params.nickname}"`);
	}

	async disconnect(): Promise<void> {
		this.manuallyDisconnected = true;
		if (this.reconnectTimer) {
			clearTimeout(this.reconnectTimer);
			this.reconnectTimer = null;
		}
		if (!this.client?.ready) return;
		this.client.sendCommand({ t: 'disconnect' });
	}

	/** Apply reconnect-required settings now (after dashboard confirmation). */
	async reconnect(): Promise<void> {
		if (!this.client?.ready) {
			if (this.deps.config.get().teamspeak.host) {
				await this.connect();
			}
			return;
		}
		logger.component('ts3').info('Reconnecting to apply new connection settings');
		if (this.state.connected || this.state.connecting) {
			this.client.sendCommand({ t: 'disconnect' });
		}
		if (this.deps.config.get().teamspeak.host) {
			await this.connect();
		}
	}

	async stop(): Promise<void> {
		this.idleTimer && clearInterval(this.idleTimer);
		this.client?.stop();
		this.client = null;
	}

	private onEvent(event: SidecarEvent): void {
		const bus = this.deps.events;
		switch (event.t) {
			case 'state': {
				const wasConnected = this.state.connected;
				this.state.connected = event.connected;
				this.state.connecting = event.connecting;
				this.state.error = event.error;
				if (event.serverName) this.state.serverName = event.serverName;
				if (event.nickname) this.state.nickname = event.nickname;
				if (event.clientId !== undefined) this.state.clientId = event.clientId;
				if (event.channel) this.state.channel = event.channel;
				else if (!event.connected) this.state.channel = null;
				if (event.connected && !wasConnected) {
					logger.component('ts3').info(`Connected to "${this.state.serverName}"${this.state.channel ? `, channel "${this.state.channel.name}"` : ''}`);
					bus.emit('ts3:connected');
				} else if (!event.connected && wasConnected) {
					logger.component('ts3').warn(`Disconnected from TeamSpeak${event.error ? `: ${event.error}` : ''}`);
					bus.emit('ts3:disconnected', { error: event.error, code: event.errorCode });
				}
				bus.emit('ts3:state');
				break;
			}
			case 'channels': {
				this.state.channels = event.channels.map(mapChannel);
				// Resolve the bot's channel name if we only know the id.
				if (this.state.channel) {
					const full = this.state.channels.find((c) => c.id === this.state.channel?.id);
					if (full) this.state.channel = full;
				}
				bus.emit('ts3:channels', this.state.channels);
				break;
			}
			case 'clients': {
				this.state.channelClients = event.channelClients.map(mapClient);
				bus.emit('ts3:clients', this.state.channelClients);
				break;
			}
			case 'clientJoined': {
				const client = mapClient(event.client);
				if (this.state.channel && event.toChannelId === this.state.channel.id) {
					this.state.channelClients.push(client);
					bus.emit('ts3:clients', this.state.channelClients);
					this.maybeGreet(client);
				}
				break;
			}
			case 'clientLeft': {
				if (this.state.channel) {
					this.state.channelClients = this.state.channelClients.filter((c) => c.uid !== event.uid);
					bus.emit('ts3:clients', this.state.channelClients);
				}
				break;
			}
			case 'clientMoved': {
				if (this.state.channel && this.state.channel.id === event.toChannelId) {
					if (!this.state.channelClients.some((c) => c.uid === event.uid)) {
						this.state.channelClients.push({
							clientId: event.clientId,
							uid: event.uid,
							nickname: event.nickname,
							channelId: event.toChannelId,
							away: false,
							inputMuted: false,
							outputMuted: false,
						});
						bus.emit('ts3:clients', this.state.channelClients);
					}
				} else if (this.state.channel) {
					this.state.channelClients = this.state.channelClients.filter((c) => c.uid !== event.uid);
					bus.emit('ts3:clients', this.state.channelClients);
				}
				// Follow-user feature.
				const follow = this.deps.config.get().channel.followUserUid;
				if (follow && event.uid === follow && this.state.channel?.id !== event.toChannelId) {
					logger.component('ts3').info(`Following ${event.nickname} to channel ${event.toChannelId}`);
					this.moveToChannel(event.toChannelId);
				}
				break;
			}
			case 'textMessage': {
				this.lastInteractionAt = Date.now();
				bus.emit('ts3:textMessage', {
					from: event.from,
					targetMode: event.targetMode,
					text: event.text,
				});
				break;
			}
			case 'ready': {
				// A freshly spawned sidecar: (re)connect if we have a host.
				if (this.state.host && !this.state.connected && !this.state.connecting) {
					void this.connect();
				}
				break;
			}
			case 'identity': {
				// A newly generated identity — persist it (main.ts listens).
				bus.emit('ts3:identity', event.identity);
				break;
			}
			case 'error': {
				logger.component('ts3').error(`Sidecar error ${event.code}: ${event.message}`);
				if (!event.fatal) break;
				// Fatal config errors should not hammer-restart.
				this.state.error = `${event.code}: ${event.message}`;
				break;
			}
			default:
				break;
		}
	}

	private maybeGreet(client: Ts3ClientInfo): void {
		const s = this.deps.config.get().automation;
		if (!s.greetingsEnabled) return;
		const messages = s.greetingMessages.filter((m) => m.trim().length > 0);
		if (messages.length === 0) return;
		const template = messages[Math.floor(Math.random() * messages.length)];
		if (template) {
			this.sendChannelText(template.replaceAll('{name}', client.nickname));
		}
	}

	sendChannelText(text: string): void {
		this.client?.sendCommand({ t: 'sendChannelText', text });
	}

	sendPrivateText(clientId: number, text: string): void {
		this.client?.sendCommand({ t: 'sendPrivateText', clientId, text });
	}

	async moveToChannel(channelId: number): Promise<void> {
		this.client?.sendCommand({ t: 'moveToChannel', channelId });
	}

	setAway(away: boolean, message?: string): void {
		if (this.away === away) return;
		this.away = away;
		this.client?.sendCommand({ t: 'setAway', away, message });
	}

	// ---- audio pipe (used by the playback engine) --------------------------

	writePcm(chunk: Buffer): boolean {
		return this.client?.writePcm(chunk) ?? false;
	}

	audioStart(): void {
		const s = this.deps.config.get().audio;
		this.client?.sendCommand({ t: 'audioStart', channels: s.channels });
	}

	audioStop(): void {
		this.client?.sendCommand({ t: 'stopAudio' });
	}

	/** Expose the connection as an AudioSink for the playback controller. */
	asAudioSink(): {
		startAudio(channels: 'stereo' | 'mono'): void;
		stopAudio(): void;
		writePcm(chunk: Buffer): boolean;
		onBufferLevel(cb: (ms: number, high: boolean) => void): void;
	} {
		return {
			startAudio: () => this.audioStart(),
			stopAudio: () => this.audioStop(),
			writePcm: (chunk) => this.writePcm(chunk),
			onBufferLevel: (cb) => {
				this.client?.on('event', (event) => {
					if (event.t === 'audioBuffer') cb(event.ms, event.high);
				});
			},
		};
	}

	/** Human listeners = clients in the bot's channel other than the bot. */
	listeners(): Ts3ClientInfo[] {
		return this.state.channelClients.filter((c) => c.clientId !== this.state.clientId);
	}

	private startIdleWatcher(): void {
		this.idleTimer = setInterval(() => {
			const s = this.deps.config.get().teamspeak;
			if (!s.awayOnIdle || !this.state.connected) return;
			const idleMs = Date.now() - this.lastInteractionAt;
			if (idleMs > s.idleAfterMin * 60_000) {
				this.setAway(true, this.deps.config.get().general.statusMessage);
			} else {
				this.setAway(false);
			}
		}, 30_000);
	}

	/** Called by any user interaction (chat or web action) to reset idle. */
	markInteraction(): void {
		this.lastInteractionAt = Date.now();
		this.setAway(false);
	}
}

function mapChannel(c: SidecarChannel): Ts3ChannelInfo {
	return { id: c.id, name: c.name, parentId: c.parentId, clientCount: c.clientCount };
}

function mapClient(c: SidecarClientInfo): Ts3ClientInfo {
	return {
		clientId: c.clientId,
		uid: c.uid,
		nickname: c.nickname,
		channelId: c.channelId,
		away: c.away,
		inputMuted: c.inputMuted,
		outputMuted: c.outputMuted,
		serverGroups: c.serverGroups,
	};
}
