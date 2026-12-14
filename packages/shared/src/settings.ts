export type ProxyProtocol = 'http' | 'https' | 'socks5' | 'socks5h';

/** Per-media-source proxy override (source = provider id or "ytdlp"). */
export interface ProxyOverride {
	enabled: boolean;
	protocol: ProxyProtocol;
	host: string;
	port: number;
	username?: string;
	password?: string;
}

/**
 * The full settings tree. Section ids and keys match `SETTINGS_SCHEMA`
 * (verified by test). Values are validated through the schema before
 * persistence, so anything read from here is either a default or has
 * passed validation.
 */
export interface Settings {
	general: {
		nickname: string;
		welcomeMessage: string;
		statusMessage: string;
	};
	teamspeak: {
		host: string;
		port: number;
		serverPassword: string;
		autoReconnect: boolean;
		reconnectIntervalSec: number;
		connectTimeoutSec: number;
		recoverFromKick: boolean;
		awayOnIdle: boolean;
		idleAfterMin: number;
	};
	identity: {
		/** TeamSpeak identity string (counterVbase64). Empty = keep stored/generate. */
		identity: string;
	};
	channel: {
		channelId: number;
		channelPath: string;
		channelPassword: string;
		rejoinChannel: boolean;
		followUserUid: string;
	};
	proxy: {
		enabled: boolean;
		protocol: ProxyProtocol;
		host: string;
		port: number;
		username: string;
		password: string;
		testUrl: string;
		/** Optional per-source overrides; keys are provider ids or "ytdlp". */
		sourceOverrides: Record<string, ProxyOverride>;
	};
	providers: {
		youtube: boolean;
		soundcloud: boolean;
		direct: boolean;
		radio: boolean;
		spotifyMetadata: boolean;
		/** Provider ids in priority order (first = preferred source). */
		priority: string[];
		resolveTimeoutSec: number;
		retries: number;
		fallbackEnabled: boolean;
		/** Minimum match confidence [0..1] to auto-play an alternative track. */
		fallbackThreshold: number;
		/** Below fallbackThreshold but at least this, offer alternatives. */
		fallbackOfferThreshold: number;
		circuitBreakerFailures: number;
		circuitBreakerCooldownSec: number;
	};
	audio: {
		/** OpusMusic always operates at 48 kHz; field kept for clarity + validation. */
		sampleRate: 48000;
		bitrateKbps: number;
		channels: 'stereo' | 'mono';
		volume: number;
		loudnessNormalization: boolean;
		loudnessTargetLUFS: number;
		/** Sidecar jitter buffer target, ms. */
		bufferMs: number;
		/** Start decoding the next track when this many seconds remain. */
		prefetchSec: number;
	};
	queue: {
		maxSize: number;
		perUserLimit: number;
		duplicates: 'allow' | 'reject';
		historySize: number;
	};
	radio: {
		enabled: boolean;
		autoPlayWhenEmpty: boolean;
		announceTransitions: boolean;
		reconnectAttempts: number;
		reconnectDelaySec: number;
		/** Move to the next station in the preset chain after this many failed attempts. */
		chainFallbackAfterFailures: number;
	};
	permissions: {
		unknownUserRole: 'listener' | 'dj' | 'moderator';
		voteSkipEnabled: boolean;
		/** Share of channel clients required (percent, exclusive). */
		voteSkipThresholdPct: number;
		voteSkipExcludeRequester: boolean;
	};
	chatcommands: {
		prefix: string;
		cooldownSec: number;
		/** command name → alias word (one alias per command). */
		aliases: Record<string, string>;
		/** command name → role id required to run it. */
		commandPermissions: Record<string, string>;
	};
	automation: {
		pauseWhenAlone: boolean;
		resumeOnReturn: boolean;
		mode247: boolean;
		restorePlaybackState: boolean;
		cleanupTempFiles: boolean;
		prefetchNext: boolean;
		greetingsEnabled: boolean;
		greetingMessages: string[];
	};
	advanced: {
		logLevel: 'debug' | 'info' | 'warn' | 'error';
		logFile: boolean;
		snapshotIntervalSec: number;
		statsIntervalSec: number;
		/** Allow media fetches to private/loopback networks (self-hosted media). */
		allowPrivateNetworks: boolean;
	};
}

export const DEFAULT_SETTINGS: Settings = {
	general: {
		nickname: 'Cadence',
		welcomeMessage: 'Cadence connected. Type !help for commands.',
		statusMessage: 'Cadence — TeamSpeak 3 music bot',
	},
	teamspeak: {
		host: '',
		port: 9987,
		serverPassword: '',
		autoReconnect: true,
		reconnectIntervalSec: 5,
		connectTimeoutSec: 15,
		recoverFromKick: true,
		awayOnIdle: false,
		idleAfterMin: 10,
	},
	identity: {
		identity: '',
	},
	channel: {
		channelId: 0,
		channelPath: '',
		channelPassword: '',
		rejoinChannel: true,
		followUserUid: '',
	},
	proxy: {
		enabled: false,
		protocol: 'socks5h',
		host: '127.0.0.1',
		port: 10808,
		username: '',
		password: '',
		testUrl: 'https://example.com',
		sourceOverrides: {},
	},
	providers: {
		youtube: true,
		soundcloud: true,
		direct: true,
		radio: true,
		spotifyMetadata: true,
		priority: ['youtube', 'soundcloud', 'direct', 'radio'],
		resolveTimeoutSec: 30,
		retries: 2,
		fallbackEnabled: true,
		fallbackThreshold: 0.75,
		fallbackOfferThreshold: 0.5,
		circuitBreakerFailures: 3,
		circuitBreakerCooldownSec: 120,
	},
	audio: {
		sampleRate: 48000,
		bitrateKbps: 96,
		channels: 'stereo',
		volume: 80,
		loudnessNormalization: true,
		loudnessTargetLUFS: -16,
		bufferMs: 1500,
		prefetchSec: 10,
	},
	queue: {
		maxSize: 200,
		perUserLimit: 3,
		duplicates: 'reject',
		historySize: 500,
	},
	radio: {
		enabled: true,
		autoPlayWhenEmpty: true,
		announceTransitions: true,
		reconnectAttempts: 3,
		reconnectDelaySec: 5,
		chainFallbackAfterFailures: 2,
	},
	permissions: {
		unknownUserRole: 'listener',
		voteSkipEnabled: true,
		voteSkipThresholdPct: 50,
		voteSkipExcludeRequester: true,
	},
	chatcommands: {
		prefix: '!',
		cooldownSec: 2,
		aliases: { nowplaying: 'np', previous: 'prev' },
		commandPermissions: {},
	},
	automation: {
		pauseWhenAlone: true,
		resumeOnReturn: true,
		mode247: false,
		restorePlaybackState: true,
		cleanupTempFiles: true,
		prefetchNext: true,
		greetingsEnabled: false,
		greetingMessages: ['Welcome, {name}!'],
	},
	advanced: {
		logLevel: 'info',
		logFile: true,
		snapshotIntervalSec: 5,
		statsIntervalSec: 5,
		allowPrivateNetworks: false,
	},
};

/** Environment variables that seed settings at bootstrap. */
export const ENV_SETTING_MAP: Record<string, { section: keyof Settings; key: string; type: 'string' | 'number' | 'boolean' }> = {
	CADENCE_TS3_HOST: { section: 'teamspeak', key: 'host', type: 'string' },
	CADENCE_TS3_PORT: { section: 'teamspeak', key: 'port', type: 'number' },
	CADENCE_TS3_PASSWORD: { section: 'teamspeak', key: 'serverPassword', type: 'string' },
	CADENCE_TS3_NICKNAME: { section: 'general', key: 'nickname', type: 'string' },
	CADENCE_TS3_CHANNEL_ID: { section: 'channel', key: 'channelId', type: 'number' },
	CADENCE_TS3_CHANNEL_PATH: { section: 'channel', key: 'channelPath', type: 'string' },
	CADENCE_TS3_CHANNEL_PASSWORD: { section: 'channel', key: 'channelPassword', type: 'string' },
	CADENCE_PROXY_ENABLED: { section: 'proxy', key: 'enabled', type: 'boolean' },
	CADENCE_PROXY_PROTOCOL: { section: 'proxy', key: 'protocol', type: 'string' },
	CADENCE_PROXY_HOST: { section: 'proxy', key: 'host', type: 'string' },
	CADENCE_PROXY_PORT: { section: 'proxy', key: 'port', type: 'number' },
	CADENCE_PROXY_USERNAME: { section: 'proxy', key: 'username', type: 'string' },
	CADENCE_PROXY_PASSWORD: { section: 'proxy', key: 'password', type: 'string' },
};
